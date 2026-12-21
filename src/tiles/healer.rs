// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Tile healer: re-generates incomplete disk-cached tiles.
//!
//! Tiles generated while the tile provider is throttled can contain chunks
//! filled with the fallback color (see `AssemblyResult::failed_indices`).
//! Those tiles are cached as-is and would keep their dark-green patches
//! forever. The healer scans the disk cache for tiles whose metadata marks
//! them incomplete (`needs_healing()`) and re-generates a bounded number per
//! pass, persisting an attempt counter so perpetually failing tiles are
//! eventually left alone.

use crate::tiles::tile_resolution::TileResolution;
use tracing::{info, warn};

/// Maximum healing attempts per tile before it is left alone.
pub const MAX_ATTEMPTS: u32 = 3;

/// Tiles re-generated per pass. Keeps healing a gentle trickle so it never
/// competes meaningfully with X-Plane's own tile requests for bandwidth.
pub const TILES_PER_PASS: usize = 20;

/// How long to wait between the first and subsequent healing passes.
pub const PASS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Delay before the first pass, letting startup (and X-Plane's initial tile
/// flood) settle first.
pub const INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

/// Pause between healing individual tiles, to stay gentle on the provider.
const BETWEEN_TILES: std::time::Duration = std::time::Duration::from_secs(1);

/// Outcome of one healing pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HealReport {
    /// Tiles found in the disk cache
    pub scanned: usize,
    /// Tiles re-generated (regardless of whether they fully healed)
    pub healed: usize,
    /// Incomplete tiles skipped (attempt cap reached)
    pub skipped: usize,
    /// Re-generation attempts that errored
    pub failed: usize,
}

/// Parse a disk cache key into `(row, col, maptype, zoom)`.
///
/// Two key formats exist on disk:
/// - `row_col_MAP_zoom` (written by `TileResolution`)
/// - `col_row_MAP_zzoom` (written by fallback up-serving)
fn parse_tile_key(key: &str) -> Option<(u32, u32, String, u32)> {
    let parts: Vec<&str> = key.split('_').collect();
    if parts.len() != 4 {
        return None;
    }
    let (a, b, map, z) = (parts[0], parts[1], parts[2], parts[3]);
    if let Some(zoom) = z.strip_prefix('z') {
        // col_row_MAP_zzoom
        let col = a.parse().ok()?;
        let row = b.parse().ok()?;
        let zoom = zoom.parse().ok()?;
        Some((row, col, map.to_string(), zoom))
    } else {
        // row_col_MAP_zoom
        let row = a.parse().ok()?;
        let col = b.parse().ok()?;
        let zoom = z.parse().ok()?;
        Some((row, col, map.to_string(), zoom))
    }
}

/// Overwrite the pack file for a healed tile. Only writes when the tile is
/// complete (`complete`) — healing must never degrade a file with a worse
/// attempt — and the target already holds real imagery (exists and is not a
/// placeholder). Missing files are skipped: first-time materialization is
/// owned by the worker/prepare. Returns the number of files written.
pub fn rematerialize_healed(
    pack_roots: &[std::path::PathBuf],
    row: u32,
    col: u32,
    maptype: &str,
    zoom: u32,
    data: &[u8],
    complete: bool,
) -> usize {
    if !complete {
        return 0;
    }
    let mut written = 0;
    for root in pack_roots {
        let Ok(path) = crate::scenery::materialize::materialize_path(root, row, col, maptype, zoom)
        else {
            continue;
        };
        if !path.is_file() || crate::scenery::materialize::is_placeholder(&path) {
            continue;
        }
        if crate::scenery::materialize::write_tile_atomic(&path, data).is_ok() {
            written += 1;
        }
    }
    written
}

/// Run one healing pass over the disk cache.
///
/// `max_tiles` bounds the work per pass; `max_attempts` caps how often a
/// tile may be re-generated before it is skipped.
pub async fn heal_pass(
    resolution: &TileResolution,
    pack_roots: &[std::path::PathBuf],
    max_tiles: usize,
    max_attempts: u32,
) -> HealReport {
    let mut report = HealReport::default();

    for key in resolution.tile_cache().disk_keys() {
        report.scanned += 1;

        let Some((row, col, maptype, zoom)) = parse_tile_key(&key) else {
            continue;
        };
        let Some(meta) = resolution.tile_cache().disk_metadata(&key) else {
            continue;
        };
        if !meta.needs_healing() {
            continue;
        }
        if meta.attempts >= max_attempts {
            report.skipped += 1;
            continue;
        }
        if report.healed + report.failed >= max_tiles {
            break;
        }

        match resolution
            .regenerate(row, col, &maptype, zoom, meta.attempts)
            .await
        {
            Ok(tile) => {
                report.healed += 1;
                if tile.needs_healing {
                    info!(
                        "Healed tile {}: attempt {} (still incomplete)",
                        key,
                        meta.attempts + 1
                    );
                } else {
                    // Complete tile: refresh any real pack file so X-Plane
                    // sees the healed imagery, not the throttled best-effort.
                    let written = rematerialize_healed(
                        pack_roots, row, col, &maptype, zoom, &tile.data, true,
                    );
                    info!(
                        "Healed tile {}: attempt {} (complete, {} pack file(s) refreshed)",
                        key,
                        meta.attempts + 1,
                        written
                    );
                }
            }
            Err(e) => {
                warn!("Healing failed for {}: {}", key, e);
                report.failed += 1;
            }
        }

        tokio::time::sleep(BETWEEN_TILES).await;
    }

    report
}

/// Spawn the background healing loop. Runs one pass shortly after startup,
/// then periodically until the watch shutdown channel fires. Returns the
/// join handle so callers (and tests) can observe completion.
pub fn spawn_healer(
    resolution: std::sync::Arc<TileResolution>,
    pack_roots: Vec<std::path::PathBuf>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    initial_delay: std::time::Duration,
    interval: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(initial_delay) => {}
                _ = shutdown.changed() => return,
            }

            let report = heal_pass(&resolution, &pack_roots, TILES_PER_PASS, MAX_ATTEMPTS).await;
            if report.healed > 0 || report.skipped > 0 {
                info!(
                    "Healing pass done: scanned {}, healed {}, skipped {}, failed {}",
                    report.scanned, report.healed, report.skipped, report.failed
                );
            }

            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                _ = shutdown.changed() => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tile_key_resolution_format() {
        let parsed = parse_tile_key("100_200_BI_16");
        assert_eq!(parsed, Some((100, 200, "BI".to_string(), 16)));
    }

    #[test]
    fn test_parse_tile_key_fallback_format() {
        // col_row_MAP_zzoom (fallback up-serving format)
        let parsed = parse_tile_key("200_100_BI_z16");
        assert_eq!(parsed, Some((100, 200, "BI".to_string(), 16)));
    }

    #[test]
    fn test_parse_tile_key_rejects_garbage() {
        assert_eq!(parse_tile_key("not_a_key"), None);
        assert_eq!(parse_tile_key("100_200_x_y_z"), None);
        assert_eq!(parse_tile_key("100_200_XX_qq"), None);
    }

    /// The file bridge: a healed COMPLETE tile overwrites the real pack file;
    /// an incomplete tile, a placeholder, or a missing file is left alone so
    /// healing can never degrade what X-Plane sees. First-time materialization
    /// stays owned by the worker/prepare — the healer only refreshes existing
    /// real files.
    #[test]
    fn test_rematerialize_healed_only_overwrites_complete_real_files() {
        use crate::scenery::materialize::{PLACEHOLDER_SIZE, materialize_path};
        use crate::test_utils::temp_dir;
        let tmp = temp_dir();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("textures")).unwrap();

        // Real file (short bytes -> is_placeholder false).
        let real = materialize_path(&root, 100, 200, "BI", 16).unwrap();
        std::fs::write(&real, b"old-real").unwrap();
        // Placeholder file (DDS width header == PLACEHOLDER_SIZE).
        let ph = materialize_path(&root, 100, 201, "BI", 16).unwrap();
        let mut ph_bytes = vec![0u8; 24];
        ph_bytes[16..20].copy_from_slice(&PLACEHOLDER_SIZE.to_le_bytes());
        std::fs::write(&ph, &ph_bytes).unwrap();
        // 100_202 deliberately left missing.

        // Incomplete tile never overwrites anything.
        assert_eq!(
            rematerialize_healed(&[root.clone()], 100, 200, "BI", 16, b"new", false),
            0
        );
        assert_eq!(std::fs::read(&real).unwrap(), b"old-real");

        // Complete tile overwrites the real file only.
        assert_eq!(
            rematerialize_healed(&[root.clone()], 100, 200, "BI", 16, b"new-real", true),
            1
        );
        assert_eq!(std::fs::read(&real).unwrap(), b"new-real");

        // Complete tile skips a placeholder (content untouched).
        assert_eq!(
            rematerialize_healed(&[root.clone()], 100, 201, "BI", 16, b"x", true),
            0
        );
        assert_eq!(std::fs::read(&ph).unwrap(), ph_bytes);

        // Complete tile skips a missing file (first materialization is not the
        // healer's job).
        assert_eq!(
            rematerialize_healed(&[root], 100, 202, "BI", 16, b"x", true),
            0
        );
    }

    /// End-to-end: an incomplete cached tile is found and re-generated; once
    /// the attempt cap is hit it is skipped instead of retried forever.
    #[tokio::test]
    async fn test_heal_pass_regenerates_incomplete_tiles() {
        use crate::pipeline::cache::DdsCache;
        use crate::test_utils::temp_dir;
        use crate::tiles::tile_cache::TileCache;
        use crate::tiles::tile_generator::TileGenerator;
        use crate::tiles::tile_resolution::TileResolution;

        let tmp = temp_dir();
        let provider = std::sync::Arc::new(crate::test_utils::MockProvider);
        let fetcher = crate::tiles::fetcher::TileFetcher::new(provider, "ARC");
        let generator =
            std::sync::Arc::new(TileGenerator::new(std::sync::Arc::new(fetcher), "ARC"));
        let dds_cache = DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = std::sync::Arc::new(TileCache::with_disk(64, dds_cache));
        let resolution = TileResolution::new(cache, generator);

        // Mock JPEGs never decode -> tile is incomplete, attempts = 0
        resolution.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(
            resolution
                .tile_cache()
                .disk_metadata("100_200_BI_16")
                .unwrap()
                .needs_healing()
        );

        // Pass 1: heals the tile (attempt 1 of 3)
        let report = heal_pass(&resolution, &[], 10, MAX_ATTEMPTS).await;
        assert_eq!(report.healed, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(
            resolution
                .tile_cache()
                .disk_metadata("100_200_BI_16")
                .unwrap()
                .attempts,
            1
        );

        // Pass 2 with cap 1: skipped, not retried forever
        let report = heal_pass(&resolution, &[], 10, 1).await;
        assert_eq!(report.healed, 0);
        assert_eq!(report.skipped, 1);
    }

    /// End-to-end file bridge: a tile cached while the provider was throttled
    /// (best-effort file already materialized by the worker) is healed once
    /// the provider recovers, and the complete tile overwrites the pack file.
    #[tokio::test]
    async fn test_heal_pass_rematerializes_healed_tile_into_pack_file() {
        use crate::scenery::materialize::{materialize_path, write_tile_atomic};
        use crate::test_utils::temp_dir;
        use crate::tiles::tile_cache::TileCache;
        use crate::tiles::tile_generator::TileGenerator;
        use crate::tiles::tile_resolution::TileResolution;

        let tmp = temp_dir();
        let provider = std::sync::Arc::new(crate::test_utils::FlakyProvider::new(true));
        let fetcher =
            crate::tiles::fetcher::TileFetcher::with_rate_limit(provider.clone(), "ARC", 10_000.0);
        let generator =
            std::sync::Arc::new(TileGenerator::new(std::sync::Arc::new(fetcher), "ARC"));
        let dds_cache =
            crate::pipeline::cache::DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = std::sync::Arc::new(TileCache::with_disk(64, dds_cache));
        let resolution = TileResolution::new(cache, generator);

        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("textures")).unwrap();

        // Worker materialized a best-effort tile while throttled.
        let path = materialize_path(&root, 100, 200, "BI", 16).unwrap();
        write_tile_atomic(&path, b"best-effort").unwrap();

        // Throttled resolve caches an incomplete tile.
        resolution.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(
            resolution
                .tile_cache()
                .disk_metadata("100_200_BI_16")
                .unwrap()
                .needs_healing()
        );

        // Provider recovers; the healer heals + refreshes the pack file.
        provider.set_fail(false);
        let report = heal_pass(&resolution, &[root.clone()], 10, MAX_ATTEMPTS).await;
        assert_eq!(report.healed, 1);

        let meta = resolution
            .tile_cache()
            .disk_metadata("100_200_BI_16")
            .unwrap();
        assert!(!meta.needs_healing(), "healed tile must be complete");
        assert_eq!(meta.attempts, 1);

        // The pack file now holds the complete DDS tile, not best-effort.
        let bytes = std::fs::read(&path).unwrap();
        assert_ne!(bytes, b"best-effort");
        assert_eq!(
            &bytes[0..4],
            b"DDS ",
            "pack file must hold the healed DDS tile"
        );
    }

    /// Complete tiles are left alone: the healer only re-generates incomplete
    /// ones, so a healthy tile is never re-fetched and its pack file untouched.
    #[tokio::test]
    async fn test_heal_pass_skips_complete_tiles() {
        use crate::scenery::materialize::{materialize_path, write_tile_atomic};
        use crate::test_utils::temp_dir;
        use crate::tiles::tile_cache::TileCache;
        use crate::tiles::tile_generator::TileGenerator;
        use crate::tiles::tile_resolution::TileResolution;

        let tmp = temp_dir();
        // Provider healthy: the tile composes complete (no fallback chunks).
        let provider = std::sync::Arc::new(crate::test_utils::FlakyProvider::new(false));
        let fetcher =
            crate::tiles::fetcher::TileFetcher::with_rate_limit(provider, "ARC", 10_000.0);
        let generator =
            std::sync::Arc::new(TileGenerator::new(std::sync::Arc::new(fetcher), "ARC"));
        let dds_cache =
            crate::pipeline::cache::DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = std::sync::Arc::new(TileCache::with_disk(64, dds_cache));
        let resolution = TileResolution::new(cache, generator);

        // A healthy tile (complete) + its real pack file.
        resolution.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(
            !resolution
                .tile_cache()
                .disk_metadata("100_200_BI_16")
                .unwrap()
                .needs_healing()
        );

        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("textures")).unwrap();
        let path = materialize_path(&root, 100, 200, "BI", 16).unwrap();
        write_tile_atomic(&path, b"healthy-file").unwrap();

        // Heal pass: the complete tile is skipped, the file is untouched.
        let report = heal_pass(&resolution, &[root], 10, MAX_ATTEMPTS).await;
        assert_eq!(report.healed, 0, "complete tile must not be re-generated");
        assert_eq!(std::fs::read(&path).unwrap(), b"healthy-file");
    }

    /// The healer runs on the watch shutdown contract (same as run_tracker /
    /// the worker): signalling shutdown must terminate the spawned task.
    #[tokio::test]
    async fn test_spawn_healer_stops_on_watch_shutdown() {
        use crate::test_utils::temp_dir;
        use crate::tiles::tile_cache::TileCache;
        use crate::tiles::tile_generator::TileGenerator;
        use crate::tiles::tile_resolution::TileResolution;

        let tmp = temp_dir();
        let provider = std::sync::Arc::new(crate::test_utils::FlakyProvider::new(true));
        let fetcher =
            crate::tiles::fetcher::TileFetcher::with_rate_limit(provider, "ARC", 10_000.0);
        let generator =
            std::sync::Arc::new(TileGenerator::new(std::sync::Arc::new(fetcher), "ARC"));
        let dds_cache =
            crate::pipeline::cache::DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = std::sync::Arc::new(TileCache::with_disk(64, dds_cache));
        let resolution = std::sync::Arc::new(TileResolution::new(cache, generator));

        let (tx, rx) = tokio::sync::watch::channel(false);
        let handle = spawn_healer(
            resolution,
            vec![],
            rx,
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(10),
        );

        // Let it run at least one pass (empty cache -> fast), then shut down.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("healer task did not stop on watch shutdown")
            .unwrap();
    }
}
