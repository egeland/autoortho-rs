// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Tile resolution pipeline.
//!
//! Orchestrates the full tile resolution flow:
//! cache check → fallback → generate → cache store.
//! Used by the real-files materializer and the streamer worker.

use crate::pipeline::cache::DdsCacheMetadata;
use crate::services::{FallbackService, StatsService};
use crate::tiles::tile_cache::TileCache;
use crate::tiles::tile_generator::{TileGenerator, TileGeneratorError};
use std::borrow::Cow;
use std::sync::Arc;
use tracing::{debug, warn};

/// Result of resolving a tile.
pub struct ResolvedTile {
    /// The DDS data bytes.
    pub data: Vec<u8>,
    /// Whether this was a cache hit.
    pub cache_hit: bool,
    /// Whether fallback was used.
    pub used_fallback: bool,
    /// Whether the tile has chunks filled with fallback color (incomplete).
    /// The healer uses this to find tiles worth re-generating; the file
    /// bridge uses it to avoid overwriting good pack files with worse ones.
    pub needs_healing: bool,
}

/// Orchestrates tile resolution: cache → fallback → generate → store.
///
/// Composes `TileCache`, `TileGenerator`, `FallbackService`, and `StatsService`.
pub struct TileResolution {
    tile_cache: Arc<TileCache>,
    tile_generator: Arc<TileGenerator>,
    fallback: Option<Arc<dyn FallbackService>>,
    stats: Option<Arc<dyn StatsService>>,
    solid_color: [u8; 3],
}

impl TileResolution {
    /// Health snapshot of the underlying provider chain when it has failover
    /// (bead-1wm pass-through for the streamer gate).
    pub fn provider_health(&self) -> Option<crate::tiles::provider::ProviderHealth> {
        self.tile_generator.provider_health()
    }

    pub fn new(tile_cache: Arc<TileCache>, tile_generator: Arc<TileGenerator>) -> Self {
        Self {
            tile_cache,
            tile_generator,
            fallback: None,
            stats: None,
            solid_color: [66, 77, 55],
        }
    }

    pub fn fallback(mut self, fallback: Arc<dyn FallbackService>) -> Self {
        self.fallback = Some(fallback);
        self
    }

    pub fn stats(mut self, stats: Arc<dyn StatsService>) -> Self {
        self.stats = Some(stats);
        self
    }

    pub fn solid_color(mut self, color: [u8; 3]) -> Self {
        self.solid_color = color;
        self
    }

    /// Get a reference to the tile generator.
    pub fn tile_generator(&self) -> &TileGenerator {
        &self.tile_generator
    }

    /// Get a reference to the tile cache.
    pub fn tile_cache(&self) -> &TileCache {
        &self.tile_cache
    }

    /// Resolve a tile: check cache, try fallback, generate if needed, store result.
    pub async fn resolve(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
    ) -> Result<ResolvedTile, TileGeneratorError> {
        let tile_key = crate::pipeline::cache::DdsCache::tile_key(row, col, maptype, zoom);

        // Check tile cache (memory → disk → upserving)
        if let Some(dds_arc) = self.tile_cache.get(&tile_key) {
            if let Some(ref stats) = self.stats {
                stats.record_cache_hit().await;
            }
            return Ok(ResolvedTile {
                data: dds_arc.as_ref().clone(),
                cache_hit: true,
                used_fallback: false,
                needs_healing: self
                    .tile_cache
                    .disk_metadata(&tile_key)
                    .is_some_and(|m| m.needs_healing()),
            });
        }

        // Try fallback if configured and no cache hit
        if let Some(fb) = &self.fallback
            && let Some((fallback_data, fallback_zoom)) =
                fb.find_fallback(row, col, maptype, zoom).await
        {
            debug!(
                "DDS fallback from zoom {} to {}: {}_{}_{}_{}",
                fallback_zoom, zoom, row, col, maptype, zoom
            );
            self.tile_cache
                .put_memory_only(tile_key, fallback_data.clone());
            if let Some(ref stats) = self.stats {
                stats.record_cache_miss().await;
            }
            return Ok(ResolvedTile {
                data: fallback_data,
                cache_hit: false,
                used_fallback: true,
                needs_healing: false,
            });
        }
        if let Some(ref stats) = self.stats {
            stats.record_cache_miss().await;
        }

        self.generate_and_store(row, col, maptype, zoom, 0).await
    }

    /// Re-generate a tile, bypassing the cache lookup. Used by the healer to
    /// refresh incomplete tiles: the new build overwrites the cached data and
    /// records `prior_attempts + 1` so repeated failures eventually stop.
    pub async fn regenerate(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
        prior_attempts: u32,
    ) -> Result<ResolvedTile, TileGeneratorError> {
        self.generate_and_store(row, col, maptype, zoom, prior_attempts + 1)
            .await
    }

    async fn generate_and_store(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
        attempts: u32,
    ) -> Result<ResolvedTile, TileGeneratorError> {
        let tile_key = crate::pipeline::cache::DdsCache::tile_key(row, col, maptype, zoom);

        let result = self
            .tile_generator
            .generate_tile(row, col, maptype, zoom)
            .await?;
        let dds_data = result.dds_data;

        // Record download in stats store
        if let Some(ref stats) = self.stats {
            stats.record_download(dds_data.len() as u64).await;
        }
        // Tiles with missing chunks keep the fetched imagery: the generator
        // already fills failed chunks with the fallback color. Replacing the
        // whole tile with a solid color tile would discard valid imagery
        // (ocean chunks have no imagery, but land chunks do).

        // Write to disk cache and store in memory
        let tile_size = 4096u32;
        let needs_healing = !result.failed_indices.is_empty();
        let metadata = DdsCacheMetadata {
            v: 3,
            w: tile_size,
            h: tile_size,
            mm: result.mipmap_count,
            zl: zoom,
            max_zl: zoom,
            fmt: format!("{:?}", self.tile_generator.dds_format()),
            map: maptype.to_string(),
            built: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
            tile_row: row,
            tile_col: col,
            populated_mipmaps: (0..result.mipmap_count).collect(),
            missing_indices: vec![],
            fallback_indices: result.failed_indices,
            attempts,
            disk_compression: "zstd".to_string(),
        };
        if let Err(e) = self.tile_cache.put(tile_key, dds_data.clone(), &metadata) {
            warn!("Failed to write DDS disk cache: {}", e);
        }

        Ok(ResolvedTile {
            data: dds_data,
            cache_hit: false,
            // The fallback service was not used; the generator filled missing
            // chunks with the fallback color (logged separately as a warning).
            used_fallback: false,
            needs_healing,
        })
    }

    /// Extract a byte range from data, handling bounds correctly.
    pub fn slice_range<'a>(data: &'a [u8], offset: u64, size: u32) -> Cow<'a, [u8]> {
        let offset = offset as usize;
        let size = size as usize;
        if offset >= data.len() {
            return Cow::Owned(Vec::new());
        }
        let end = (offset + size).min(data.len());
        if end - offset == size {
            Cow::Borrowed(&data[offset..end])
        } else {
            Cow::Owned(data[offset..end].to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::fallback_service::tests::FakeFallbackService;
    use crate::services::stats_service::tests::FakeStatsService;
    use crate::test_utils::MockProvider;
    use crate::tiles::tile_cache::TileCache;
    use std::sync::Arc;

    fn make_resolution() -> TileResolution {
        let provider = Arc::new(MockProvider);
        let fetcher = crate::tiles::fetcher::TileFetcher::new(provider, "ARC");
        let generator = Arc::new(TileGenerator::new(Arc::new(fetcher), "ARC"));
        let cache = Arc::new(TileCache::new(64));
        TileResolution::new(cache, generator)
    }

    fn make_disk_resolution(tmp: &tempfile::TempDir) -> TileResolution {
        let provider = Arc::new(MockProvider);
        let fetcher = crate::tiles::fetcher::TileFetcher::new(provider, "ARC");
        let generator = Arc::new(TileGenerator::new(Arc::new(fetcher), "ARC"));
        let dds_cache =
            crate::pipeline::cache::DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = Arc::new(TileCache::with_disk(64, dds_cache));
        TileResolution::new(cache, generator)
    }

    /// Incomplete tiles must be marked in metadata so the healer can find
    /// and re-generate them. Mock JPEGs are too small to decode, so all 256
    /// chunks fall back.
    #[tokio::test]
    async fn test_resolve_persists_fallback_indices_in_metadata() {
        let tmp = crate::test_utils::temp_dir();
        let res = make_disk_resolution(&tmp);

        res.resolve(100, 200, "BI", 16).await.unwrap();

        let meta = res
            .tile_cache()
            .disk_metadata("100_200_BI_16")
            .expect("tile should be disk-cached");
        assert_eq!(meta.fallback_indices.len(), 256);
        assert!(meta.needs_healing(), "incomplete tile must be marked");
        assert_eq!(meta.attempts, 0, "fresh build has no healing attempts");
    }

    /// bead-ntj: a tile written by resolve must survive a "restart" — a
    /// freshly opened DdsCache on the same dir finds it under the canonical
    /// key. This is the persistence streamer/prepare/healer now inherit.
    #[tokio::test]
    async fn test_resolve_tile_survives_cache_reopen() {
        let tmp = crate::test_utils::temp_dir();
        let res = make_disk_resolution(&tmp);
        res.resolve(100, 200, "BI", 16).await.unwrap();
        drop(res);

        let dds_dir = tmp.path().join("dds");
        let mut reopened =
            crate::pipeline::cache::DdsCache::open(dds_dir, 64 * 1024 * 1024).unwrap();
        let key = crate::pipeline::cache::DdsCache::tile_key(100, 200, "BI", 16);
        assert_eq!(key, "100_200_BI_16", "canonical key shape");
        let (_dds, meta) = reopened
            .get(&key)
            .expect("tile must persist across cache reopen");
        assert!(meta.needs_healing());
    }

    #[tokio::test]
    async fn test_resolve_cache_miss_generates_tile() {
        let res = make_resolution();
        let result = res.resolve(100, 200, "BI", 16).await.unwrap();

        assert!(!result.data.is_empty());
        assert_eq!(&result.data[0..4], b"DDS ");
        assert!(!result.cache_hit);
        assert!(!result.used_fallback);
    }

    #[tokio::test]
    async fn test_resolve_cache_hit_on_second_call() {
        let res = make_resolution();

        // First call — cache miss, generates tile
        let r1 = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(!r1.cache_hit);

        // Second call — cache hit
        let r2 = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(r2.cache_hit);
        assert_eq!(r1.data, r2.data);
    }

    /// Healing must bump the persisted attempt counter so perpetually
    /// failing tiles eventually stop being retried.
    #[tokio::test]
    async fn test_regenerate_increments_attempts() {
        let tmp = crate::test_utils::temp_dir();
        let res = make_disk_resolution(&tmp);

        res.resolve(100, 200, "BI", 16).await.unwrap();
        let meta = res.tile_cache().disk_metadata("100_200_BI_16").unwrap();
        assert_eq!(meta.attempts, 0);

        // Mock JPEGs never decode, so the tile stays incomplete, but the
        // attempt count must increase and persist to the disk cache.
        res.regenerate(100, 200, "BI", 16, meta.attempts)
            .await
            .unwrap();
        let meta = res.tile_cache().disk_metadata("100_200_BI_16").unwrap();
        assert_eq!(meta.attempts, 1);
        assert!(meta.needs_healing());
    }

    #[tokio::test]
    async fn test_resolve_records_stats() {
        let stats = Arc::new(FakeStatsService::new());
        let res = make_resolution().stats(stats.clone());

        // Cache miss
        res.resolve(100, 200, "BI", 16).await.unwrap();
        let snap = stats.snapshot().await;
        assert_eq!(snap.cache_misses, 1);
        assert_eq!(snap.tiles_downloaded, 1);

        // Cache hit
        res.resolve(100, 200, "BI", 16).await.unwrap();
        let snap = stats.snapshot().await;
        assert_eq!(snap.cache_hits, 1);
    }

    #[tokio::test]
    async fn test_resolve_keeps_composed_tile_on_chunk_failure() {
        let fallback = Arc::new(FakeFallbackService::new(true));
        let res = make_resolution().fallback(fallback);

        // Mock JPEGs are too small to decode → all chunks fail → the composed
        // tile is kept (fallback color fills the chunks) instead of being
        // replaced by a solid color tile that discards valid imagery.
        let result = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(!result.used_fallback, "fallback service was not used");
        assert!(
            result.data.len() > 1_000_000,
            "composed tile expected, got {} bytes",
            result.data.len()
        );
    }

    #[tokio::test]
    async fn test_resolve_no_fallback_when_not_configured() {
        let res = make_resolution();

        // No fallback service configured — generates tile with fallback color chunks
        let result = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(!result.used_fallback);
    }

    #[tokio::test]
    async fn test_slice_range_within_bounds() {
        let data = vec![1, 2, 3, 4, 5];
        let sliced = TileResolution::slice_range(&data, 1, 3);
        assert_eq!(&*sliced, &[2, 3, 4]);
    }

    #[tokio::test]
    async fn test_slice_range_out_of_bounds() {
        let data = vec![1, 2, 3];
        let sliced = TileResolution::slice_range(&data, 10, 5);
        assert!(sliced.is_empty());
    }

    fn disk_resolution_with(
        tmp: &tempfile::TempDir,
        provider: std::sync::Arc<dyn crate::tiles::provider::TileProvider>,
    ) -> TileResolution {
        // High rate limit: tests exercise the heal/resolve logic, not the
        // provider rate limiter (which has its own tests). At the 5 rps
        // default, 256 chunk fetches would take ~51s per tile.
        let fetcher =
            crate::tiles::fetcher::TileFetcher::with_rate_limit(provider, "ARC", 10_000.0);
        let generator =
            std::sync::Arc::new(TileGenerator::new(std::sync::Arc::new(fetcher), "ARC"));
        let dds_cache =
            crate::pipeline::cache::DdsCache::new(tmp.path().join("dds"), 64 * 1024 * 1024);
        let cache = std::sync::Arc::new(TileCache::with_disk(64, dds_cache));
        TileResolution::new(cache, generator)
    }

    /// A tile whose chunks all fell back must be flagged `needs_healing` so
    /// the healer (and the file bridge) can find it; a fully-composed tile
    /// must not be. Cache hits must preserve the flag from metadata.
    #[tokio::test]
    async fn test_resolve_flags_needs_healing() {
        let tmp = crate::test_utils::temp_dir();
        let provider = std::sync::Arc::new(crate::test_utils::FlakyProvider::new(true));
        let res = disk_resolution_with(&tmp, provider.clone());

        // Throttled: every chunk fails -> incomplete.
        let incomplete = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(
            incomplete.needs_healing,
            "all-chunks-failed tile must be flagged"
        );

        // Cache hit on the incomplete tile must still report needs_healing.
        let hit = res.resolve(100, 200, "BI", 16).await.unwrap();
        assert!(hit.cache_hit);
        assert!(
            hit.needs_healing,
            "cache hit on incomplete tile must stay flagged"
        );

        // Provider recovers -> a fresh tile composes fully -> not flagged.
        provider.set_fail(false);
        let complete = res.resolve(300, 400, "BI", 16).await.unwrap();
        assert!(
            !complete.needs_healing,
            "fully composed tile must not be flagged"
        );
    }
}
