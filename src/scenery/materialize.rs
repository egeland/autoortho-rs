// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Materialize real DDS tile files into installed scenery packs — the
//! replacement for on-demand FUSE/Dokan serving
//! (docs/adr/plugin-real-files-backend.md, phase 2+).
//!
//! X-Plane reads `<pack>/textures/<row>_<col>_<maptype><zoom>.dds` when a
//! pack's `.ter` file references it. The materializer resolves each tile
//! through the production pipeline ([`TileResolution`]: memory cache →
//! fallback → generate) and writes it atomically to that real path.
//!
//! Contract: the path format mirrors `tiles::dds_path::DdsPathParser` (the
//! path parser the mount used) and is locked by roundtrip tests. The mount
//! has been deleted (phase 5); this module is the sole serving-path prep.

use std::io;
use std::path::{Path, PathBuf};

use crate::config::RateLimitConfig;
use crate::tiles::fetcher::TileFetcher;
use crate::tiles::provider::ProviderFactory;
use crate::tiles::tile_cache::TileCache;
use crate::tiles::tile_generator::TileGenerator;
use crate::tiles::tile_resolution::TileResolution;

#[derive(Debug, PartialEq, Eq)]
pub enum MaterializeError {
    /// Mirrors DdsPathParser: zoom > 28 is invalid.
    InvalidZoom,
    /// Maptype must not contain path separators.
    InvalidMaptype,
    /// Tile source (cache/fallback/generate) failed.
    Source(String),
    /// Filesystem write failed.
    Io(String),
}

impl std::error::Error for MaterializeError {}

impl std::fmt::Display for MaterializeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MaterializeError::InvalidZoom => write!(f, "invalid zoom (must be <= 28)"),
            MaterializeError::InvalidMaptype => write!(f, "invalid maptype"),
            MaterializeError::Source(e) => write!(f, "tile source failed: {e}"),
            MaterializeError::Io(e) => write!(f, "write failed: {e}"),
        }
    }
}

/// File name X-Plane expects for this tile inside a pack's `textures/` dir.
/// Format mirrors `tiles::dds_path::DdsPathParser`: `<row>_<col>_<maptype><zoom>.dds`.
pub fn dds_file_name(row: u32, col: u32, maptype: &str, zoom: u32) -> String {
    format!("{row}_{col}_{maptype}{zoom:02}.dds")
}

/// Real path where this tile must materialize inside `pack_root`.
pub fn materialize_path(
    pack_root: &Path,
    row: u32,
    col: u32,
    maptype: &str,
    zoom: u32,
) -> Result<PathBuf, MaterializeError> {
    if zoom > 28 {
        return Err(MaterializeError::InvalidZoom);
    }
    if maptype.contains(['/', '\\', '.']) {
        return Err(MaterializeError::InvalidMaptype);
    }
    Ok(pack_root
        .join("textures")
        .join(dds_file_name(row, col, maptype, zoom)))
}

/// Atomically write tile bytes to `path`: temp file in the same directory,
/// then rename over the target. X-Plane must never observe a half-written
/// DDS (it reads files directly once materialized; there is no mount
/// intercepting partial reads).
pub fn write_tile_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent dir"))?;
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad file name"))?;
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Side length of solid-color placeholder DDS files written by
/// `--placeholder-fill` (X-Plane needs SOME file at the path to avoid a
/// missing-texture alert; real tiles are 4096 and overwrite these later).
pub const PLACEHOLDER_SIZE: u32 = 1024;

/// Is this DDS a placeholder (1024px header) rather than a real tile?
/// Cheap check: reads only the header's width field.
pub fn is_placeholder(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 20];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    let width = u32::from_le_bytes(head[16..20].try_into().expect("4-byte slice"));
    width == PLACEHOLDER_SIZE
}

/// Anything that can produce DDS bytes for a tile: the cache/fallback/
/// generate pipeline ([`TileResolution`]) in production, fakes in tests.
pub trait TileSource {
    fn resolve_tile(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, String>> + Send;
}

/// Resolve a tile through `source` and materialize it at its real pack path.
/// Path validation happens before resolution so bad requests never fetch.
pub async fn materialize_tile<S: TileSource>(
    source: &S,
    pack_root: &Path,
    row: u32,
    col: u32,
    maptype: &str,
    zoom: u32,
) -> Result<PathBuf, MaterializeError> {
    // Validate first: bad requests must never trigger a provider fetch.
    let path = materialize_path(pack_root, row, col, maptype, zoom)?;
    let data = source
        .resolve_tile(row, col, maptype, zoom)
        .await
        .map_err(MaterializeError::Source)?;
    write_tile_atomic(&path, &data).map_err(|e| MaterializeError::Io(e.to_string()))?;
    Ok(path)
}

/// Arc-wrapped sources work too (streamer daemon spawns with owned state).
impl<S: TileSource + Send + Sync> TileSource for std::sync::Arc<S> {
    fn resolve_tile(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, String>> + Send {
        (**self).resolve_tile(row, col, maptype, zoom)
    }
}

/// Production tile source: the existing cache → fallback → generate pipeline.
impl TileSource for TileResolution {
    async fn resolve_tile(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
    ) -> Result<Vec<u8>, String> {
        self.resolve(row, col, maptype, zoom)
            .await
            .map(|t| t.data)
            .map_err(|e| e.to_string())
    }
}

/// Build the production [`TileResolution`] source for a named provider
/// (e.g. "ARC"). Used by the CLI prepare command and the phase-3 streamer
/// daemon; wiring matches the serving path the mount used to construct.
///
/// `dds_cache`: when given, generated tiles persist to the shared disk
/// cache (bead-ntj) so the healer finds incomplete tiles and GUI route
/// prefetch entries are reused instead of re-downloaded. `None` =
/// memory-only (64 entries), the pre-ntj behavior.
pub fn production_source(
    provider: &str,
    dds_cache: Option<std::sync::Arc<parking_lot::Mutex<crate::pipeline::cache::DdsCache>>>,
    tile_rate: Option<f64>,
) -> Result<TileResolution, String> {
    let prov = ProviderFactory::create_failover(provider)
        .ok_or_else(|| format!("unknown tile provider: {provider}"))?;
    let rate = tile_rate.unwrap_or(RateLimitConfig::default().requests_per_second);
    let fetcher = std::sync::Arc::new(TileFetcher::with_rate_limit(prov, provider, rate));
    let generator = std::sync::Arc::new(TileGenerator::new(fetcher, provider));
    let tile_cache = match dds_cache {
        Some(cache) => TileCache::from_disk_arc(64, cache),
        None => TileCache::new(64),
    };
    Ok(TileResolution::new(
        std::sync::Arc::new(tile_cache),
        generator,
    ))
}

/// Basic structural facts parsed from a DDS file header.
#[derive(Debug, PartialEq, Eq)]
pub struct DdsInfo {
    pub width: u32,
    pub height: u32,
    pub fourcc: String,
    pub linear_size: u32,
}

/// Validate raw DDS bytes: magic, required header fields, and a DX10-free
/// four-character-code (our pipeline emits BC3/DXT5 4096×4096 tiles).
/// Cheap structural check — not a full surface-format decoder.
pub fn validate_dds(bytes: &[u8]) -> Result<DdsInfo, String> {
    if bytes.len() < 128 {
        return Err(format!("too short for DDS header: {} bytes", bytes.len()));
    }
    if &bytes[0..4] != b"DDS " {
        return Err(format!(
            "bad magic: {:?}",
            String::from_utf8_lossy(&bytes[0..4])
        ));
    }
    let u32le =
        |off: usize| u32::from_le_bytes(bytes[off..off + 4].try_into().expect("4-byte slice"));
    let height = u32le(12);
    let width = u32le(16);
    let linear_size = u32le(20);
    let fourcc = String::from_utf8_lossy(&bytes[84..88])
        .trim_end_matches('\0')
        .to_string();
    if width == 0 || height == 0 {
        return Err(format!("degenerate dimensions {width}x{height}"));
    }
    if fourcc.is_empty() {
        return Err("missing pixel format fourCC".to_string());
    }
    Ok(DdsInfo {
        width,
        height,
        fourcc,
        linear_size,
    })
}

// ---------------------------------------------------------------------------
// Pack tile enumeration + region preparation.
// ---------------------------------------------------------------------------

/// One materializable tile declared by a pack's `terrain/` directory.
/// The `.ter` file name encodes the DDS the pack expects:
/// `<row>_<col>_BI<zoom>.ter` → `../textures/<row>_<col>_BI<zoom>.dds`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct PackTile {
    pub row: u32,
    pub col: u32,
    pub zoom: u32,
}

/// Parse a `.ter` file name into its tile. Returns `None` for anything that
/// is not a BI tile definition (junk files, other maptypes) — enumeration
/// must skip them, not fail.
pub fn parse_ter_name(name: &str) -> Option<PackTile> {
    let base = name.strip_suffix(".ter")?;
    let mut parts = base.splitn(3, ['_', '-']);
    let row = parts.next()?.parse::<u32>().ok()?;
    let col = parts.next()?.parse::<u32>().ok()?;
    let rest = parts.next()?;
    // `rest` is e.g. "BI18": BI maptype prefix + exactly 2-digit zoom.
    let maptype = rest.trim_end_matches(|c: char| c.is_ascii_digit());
    if maptype != "BI" {
        return None;
    }
    let digits = &rest[maptype.len()..];
    if digits.len() != 2 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let zoom = digits.parse::<u32>().ok()?;
    if zoom > 28 {
        return None; // Same zoom cap as DdsPathParser.
    }
    Some(PackTile { row, col, zoom })
}

/// Enumerate all materializable tiles in a pack by scanning `terrain/*.ter`.
/// Missing `terrain/` dir yields an empty list (nothing to materialize).
pub fn pack_tiles(pack_root: &Path) -> io::Result<Vec<PackTile>> {
    let terrain = pack_root.join("terrain");
    let mut tiles = Vec::new();
    let entries = match std::fs::read_dir(&terrain) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(tiles),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(t) = parse_ter_name(&name) {
            tiles.push(t);
        }
    }
    tiles.sort_by_key(|t| (t.row, t.col, t.zoom));
    Ok(tiles)
}

/// Geographic box: (south, west, north, east) in degrees.
pub type LatLonBox = (f64, f64, f64, f64);

/// Number of provider tiles per side of a pack `.ter` block.
/// Ortho4XP convention: the `.ter` name is the NW CORNER of a 16×16 block
/// of provider tiles at the tile's zoom (proven by pack LOAD_CENTER values,
/// e.g. 157376_241152_BI18 → centre -33.95247 151.18286 = the block middle).
pub const PACK_BLOCK: u32 = 16;

/// Geographic bounds (north, west, south, east) of a pack tile's FULL block
/// coverage: `[row, row+PACK_BLOCK) × [col, col+PACK_BLOCK)` at the tile's
/// zoom, with (row, col) as the NW corner. NOT a single provider tile —
/// that would be 16× too small and ~1 km off (the old bug).
pub fn pack_tile_bounds(
    tile: &PackTile,
) -> Result<(f64, f64, f64, f64), crate::tiles::coords::CoordError> {
    use std::f64::consts::PI;
    if tile.zoom > 28 {
        return Err(crate::tiles::coords::CoordError::InvalidZoom(tile.zoom));
    }
    let n = 2_f64.powi(tile.zoom as i32);
    let lat_of = |y: f64| ((PI * (1.0 - 2.0 * y)).sinh().atan()).to_degrees();
    let north = lat_of(tile.row as f64 / n);
    let south = lat_of((tile.row + PACK_BLOCK) as f64 / n);
    let west = tile.col as f64 / n * 360.0 - 180.0;
    let east = (tile.col + PACK_BLOCK) as f64 / n * 360.0 - 180.0;
    Ok((north, west, south, east))
}

/// Does this pack tile's coverage overlap the box? Uses the tile's FULL
/// 16×16-block Web Mercator bounds; lon wrap-around is not handled
/// (ortho packs are regional, boxes never straddle the antimeridian in
/// practice).
pub fn tile_overlaps_box(tile: &PackTile, bbox: &LatLonBox) -> bool {
    let Ok((north, west, south, east)) = pack_tile_bounds(tile) else {
        return false;
    };
    let (b_south, b_west, b_north, b_east) = *bbox;
    north > b_south && south < b_north && west < b_east && east > b_west
}

/// Progress report for one finished tile in a prepare run.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct PrepareTick {
    pub done: usize,
    pub total: usize,
    pub tile: PackTile,
    /// false = already on disk, skipped (not re-fetched).
    pub materialized: bool,
}

/// Write solid-color placeholder DDS for every selected tile that has no
/// real DDS yet (placeholders included — they get refreshed). Offline and
/// fast; the real materialization pass replaces them.
pub fn write_placeholders(
    pack_root: &Path,
    tiles: &[PackTile],
    bbox: &LatLonBox,
) -> std::io::Result<usize> {
    let mut written = 0;
    for tile in tiles.iter().filter(|t| tile_overlaps_box(t, bbox)) {
        let path = match materialize_path(pack_root, tile.row, tile.col, "BI", tile.zoom) {
            Ok(p) => p,
            Err(e) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    e.to_string(),
                ));
            }
        };
        if !is_placeholder(&path) && path.exists() {
            continue; // real tile on disk - never overwrite with a placeholder
        }
        let dds = crate::pipeline::dds::build_fallback_dds(
            PLACEHOLDER_SIZE,
            PLACEHOLDER_SIZE,
            crate::pipeline::dds::DdsFormat::BC3,
            [66, 77, 55],
        );
        write_tile_atomic(&path, &dds)?;
        written += 1;
    }
    Ok(written)
}

/// The DDS filename a `.ter` file references, from its
/// `BASE_TEX_NOWRAP ../textures/<name>.dds` line. Authoritative — covers all
/// .ter variants (water overlays, decals) whose FILENAMES don't parse as
/// plain BI tiles (bead-ayx: `_BI18_water_overlay.ter` crashed X-Plane
/// because filename-based enumeration skipped it).
pub fn ter_referenced_dds(ter_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(ter_path).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("BASE_TEX_NOWRAP ") {
            let p = rest.split_whitespace().next()?;
            return Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
        }
    }
    None
}

/// Whole-pack placeholder coverage driven by the .ter files themselves: for
/// every `terrain/*.ter`, ensure the DDS it references exists (hardlink to a
/// master placeholder when missing). Returns (links_created, parse_failures).
pub fn cover_pack_from_ter_files(pack_root: &Path) -> std::io::Result<(usize, usize)> {
    let terrain = pack_root.join("terrain");
    let mut master_n = 0usize;
    let mut links_on_master = 0usize;
    let write_master = |n: usize| -> std::io::Result<PathBuf> {
        let master = master_placeholder_path(pack_root, n);
        if !master.exists() {
            let dds = crate::pipeline::dds::build_fallback_dds(
                PLACEHOLDER_SIZE,
                PLACEHOLDER_SIZE,
                crate::pipeline::dds::DdsFormat::BC3,
                [66, 77, 55],
            );
            write_tile_atomic(&master, &dds)?;
        }
        Ok(master)
    };
    let mut master = write_master(0)?;
    let mut linked = 0usize;
    let mut unparsed = 0usize;
    for entry in std::fs::read_dir(&terrain)? {
        let entry = entry?;
        let ter_path = entry.path();
        if ter_path.extension().and_then(|e| e.to_str()) != Some("ter") {
            continue;
        }
        let Some(dds_name) = ter_referenced_dds(&ter_path) else {
            unparsed += 1;
            continue;
        };
        let path = pack_root.join("textures").join(&dds_name);
        if path.exists() {
            continue; // real tile or already-linked placeholder
        }
        if links_on_master >= 1000 {
            master_n += 1;
            links_on_master = 0;
            master = write_master(master_n)?;
        }
        match std::fs::hard_link(&master, &path) {
            Ok(()) => {
                linked += 1;
                links_on_master += 1;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == std::io::ErrorKind::TooManyLinks => {
                master_n += 1;
                links_on_master = 0;
                master = write_master(master_n)?;
                std::fs::hard_link(&master, &path)?;
                linked += 1;
                links_on_master += 1;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((linked, unparsed))
}

/// Path of the master placeholder file `n` inside the pack. NTFS caps
/// hardlinks per file (~1024), so coverage shards across masters.
fn master_placeholder_path(pack_root: &Path, n: usize) -> PathBuf {
    if n == 0 {
        pack_root.join("textures").join(".ao_placeholder.dds")
    } else {
        pack_root
            .join("textures")
            .join(format!(".ao_placeholder.{n}.dds"))
    }
}

fn write_master_placeholder(pack_root: &Path, n: usize) -> std::io::Result<()> {
    let master = master_placeholder_path(pack_root, n);
    if master.exists() {
        return Ok(());
    }
    let dds = crate::pipeline::dds::build_fallback_dds(
        PLACEHOLDER_SIZE,
        PLACEHOLDER_SIZE,
        crate::pipeline::dds::DdsFormat::BC3,
        [66, 77, 55],
    );
    write_tile_atomic(&master, &dds)
}

/// Cover EVERY tile in `tiles` with a placeholder via hardlinks to master
/// files: near-zero extra disk, so a whole 876k-tile pack gets total
/// coverage in one pass. X-Plane then never sees a missing DDS (the old
/// mount always answered every read — this restores that guarantee for real
/// files). NTFS caps links per file (~1024), so masters rotate when the
/// limit is hit. Real fetches replace each tile's link individually via
/// tmp+rename, leaving the other links (and masters) untouched.
/// Returns the number of links created.
pub fn ensure_placeholder_coverage(pack_root: &Path, tiles: &[PackTile]) -> std::io::Result<usize> {
    ensure_placeholder_coverage_with_cap(pack_root, tiles, 1000)
}

fn ensure_placeholder_coverage_with_cap(
    pack_root: &Path,
    tiles: &[PackTile],
    max_links_per_master: usize,
) -> std::io::Result<usize> {
    let mut master_n = 0usize;
    let mut links_on_master = 0usize;
    write_master_placeholder(pack_root, master_n)?;
    let mut linked = 0;
    for tile in tiles {
        let path = match materialize_path(pack_root, tile.row, tile.col, "BI", tile.zoom) {
            Ok(p) => p,
            Err(e) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    e.to_string(),
                ));
            }
        };
        if path.exists() {
            continue; // real tile or already-linked placeholder
        }
        if links_on_master >= max_links_per_master {
            master_n += 1;
            links_on_master = 0;
            write_master_placeholder(pack_root, master_n)?;
        }
        let master = master_placeholder_path(pack_root, master_n);
        match std::fs::hard_link(&master, &path) {
            Ok(()) => {
                linked += 1;
                links_on_master += 1;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Raced with a concurrent fill writing a real tile: fine.
            }
            Err(e) if e.kind() == std::io::ErrorKind::TooManyLinks => {
                // Hardlink ceiling on this master: rotate and retry once.
                master_n += 1;
                links_on_master = 0;
                write_master_placeholder(pack_root, master_n)?;
                std::fs::hard_link(master_placeholder_path(pack_root, master_n), &path)?;
                linked += 1;
                links_on_master += 1;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(linked)
}

/// Outcome of a prepare run.
#[derive(Debug, PartialEq, Eq, Default)]
pub struct PreparedArea {
    pub total: usize,
    pub materialized: usize,
    pub skipped_existing: usize,
    /// (tile, error) for each tile that failed; the run continues past
    /// failures so one bad tile never blocks the whole area.
    pub failed: Vec<(PackTile, String)>,
}

/// Materialize every pack tile overlapping `bbox`. Tiles whose DDS already
/// exists (non-empty) are skipped — re-running a partial prepare resumes.
/// Calls `on_tick` after each tile for progress display.
/// Count the deduplicated pack tiles overlapping any box (bead-p5y).
/// Used by the cost-estimate confirm dialog so it shows what WOULD be
/// fetched.
pub fn count_prefetch_tiles(entries: &[(PathBuf, PackTile)], boxes: &[LatLonBox]) -> usize {
    let mut seen = std::collections::HashSet::new();
    for (root, t) in entries {
        if boxes.iter().any(|b| tile_overlaps_box(t, b)) {
            seen.insert((root.clone(), t.row, t.col, t.zoom));
        }
    }
    seen.len()
}

/// Materialize pack tiles overlapping ANY of `boxes`, across all packs,
/// deduplicated (bead-p5y). One mechanism for airport-area and route
/// prefetch: the caller builds the boxes, this fills the packs.
/// Same contract as `prepare_region`: placeholders count as missing,
/// existing real DDS is skipped (resumable).
pub async fn prefetch_packs<S, F>(
    source: &S,
    entries: &[(PathBuf, PackTile)],
    boxes: &[LatLonBox],
    cancel: &tokio_util::sync::CancellationToken,
    mut on_tick: F,
) -> PreparedArea
where
    S: TileSource,
    F: FnMut(PrepareTick),
{
    // Select first so the tick callback reports a real total (progress bar).
    let mut seen = std::collections::HashSet::new();
    let selected: Vec<(PathBuf, PackTile)> = entries
        .iter()
        .filter(|(_root, t)| boxes.iter().any(|b| tile_overlaps_box(t, b)))
        .filter(|(root, t)| seen.insert((root.clone(), t.row, t.col, t.zoom)))
        .cloned()
        .collect();
    let total = selected.len();
    let mut out = PreparedArea {
        total,
        ..Default::default()
    };
    for (root, tile) in selected {
        // Cooperative cancel: Stop must actually stop, not just relabel.
        if cancel.is_cancelled() {
            break;
        }
        let already = materialize_path(&root, tile.row, tile.col, "BI", tile.zoom)
            .ok()
            .filter(|p| !is_placeholder(p))
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len() > 0)
            .unwrap_or(false);
        if already {
            out.skipped_existing += 1;
        } else {
            match materialize_tile(source, &root, tile.row, tile.col, "BI", tile.zoom).await {
                Ok(_) => out.materialized += 1,
                Err(e) => out.failed.push((tile, e.to_string())),
            }
        }
        on_tick(PrepareTick {
            done: out.skipped_existing + out.materialized + out.failed.len(),
            total,
            tile,
            materialized: !already,
        });
    }
    out
}

pub async fn prepare_region<S, F>(
    source: &S,
    pack_root: &Path,
    tiles: &[PackTile],
    bbox: &LatLonBox,
    mut on_tick: F,
) -> PreparedArea
where
    S: TileSource,
    F: FnMut(PrepareTick),
{
    let selected: Vec<&PackTile> = tiles
        .iter()
        .filter(|t| tile_overlaps_box(t, bbox))
        .collect();
    let total = selected.len();
    let mut out = PreparedArea {
        total,
        ..Default::default()
    };
    for (done, tile) in selected.into_iter().enumerate() {
        // A placeholder counts as missing: it exists only so X-Plane does
        // not alert, and must be replaced by a real fetch.
        let already = materialize_path(pack_root, tile.row, tile.col, "BI", tile.zoom)
            .ok()
            .filter(|p| !is_placeholder(p))
            .and_then(|p| std::fs::metadata(&p).ok())
            .map(|m| m.len() > 0)
            .unwrap_or(false);
        if already {
            out.skipped_existing += 1;
        } else {
            match materialize_tile(source, pack_root, tile.row, tile.col, "BI", tile.zoom).await {
                Ok(_) => out.materialized += 1,
                Err(e) => out.failed.push((*tile, e.to_string())),
            }
        }
        on_tick(PrepareTick {
            done: done + 1,
            total,
            tile: *tile,
            materialized: !already,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::coords::TileCoord;
    use crate::tiles::dds_path::DdsPathParser;
    use std::sync::{Arc, Mutex};

    #[test]
    fn test_production_source_exposes_provider_health() {
        // bead-1wm pass-through chain: production_source -> TileResolution ->
        // TileGenerator -> TileFetcher -> FailoverProvider.
        let src = production_source("ARC", None, None).unwrap();
        let h = src.provider_health().expect("failover-wrapped");
        assert_eq!(h.primary_id, "ARC");
        assert!(!h.demoted);
    }

    /// bead-ntj: the streamer/healer/prepare source must carry the disk
    /// cache when one is supplied — otherwise heal_pass scans an empty
    /// index and prefetched tiles are re-downloaded.
    #[test]
    fn test_production_source_attaches_disk_cache() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = Arc::new(parking_lot::Mutex::new(
            crate::pipeline::cache::DdsCache::open(tmp.path().join("dds"), 64 * 1024 * 1024)
                .unwrap(),
        ));
        let src = production_source("ARC", Some(cache), None).unwrap();
        assert!(src.tile_cache().has_disk());

        let src = production_source("ARC", None, None).unwrap();
        assert!(!src.tile_cache().has_disk());
    }

    // -----------------------------------------------------------------------
    // Path contract (locked to tiles::dds_path::DdsPathParser — no fuse dep).
    // -----------------------------------------------------------------------

    fn roundtrips(row: u32, col: u32, maptype: &str, zoom: u32) {
        let name = dds_file_name(row, col, maptype, zoom);
        // DdsPathParser parses mount-style full paths; feed it one like
        // X-Plane does.
        let parsed = DdsPathParser::new()
            .parse(&format!("/textures/{name}"))
            .unwrap_or_else(|e| panic!("parser rejected generated name {name}: {e}"));
        assert_eq!(
            parsed.0, row,
            "row mismatch: generated {name}, parsed {parsed:?}"
        );
        assert_eq!(parsed.1, col, "col mismatch for {name}");
        assert_eq!(parsed.2, maptype, "maptype mismatch for {name}");
        assert_eq!(parsed.3, zoom, "zoom mismatch for {name}");
    }

    #[test]
    fn generated_name_roundtrips_through_path_parser() {
        roundtrips(3232, 2176, "BI", 16);
    }

    #[test]
    fn generated_names_roundtrip_across_grid_and_zooms() {
        for zoom in [8u32, 12, 14, 16, 18] {
            for (row, col) in [(0u32, 0u32), (1, 2), (3232, 2176), (65535, 65535)] {
                roundtrips(row, col, "BI", zoom);
            }
        }
    }

    #[test]
    fn materialize_path_is_pack_textures_dir() {
        let p = materialize_path(
            Path::new("/xp/Custom Scenery/yAutoOrtho_TEST"),
            3232,
            2176,
            "BI",
            16,
        )
        .expect("valid tile");
        assert_eq!(
            p,
            Path::new("/xp/Custom Scenery/yAutoOrtho_TEST/textures/3232_2176_BI16.dds")
        );
    }

    #[test]
    fn materialize_path_rejects_zoom_above_28() {
        assert_eq!(
            materialize_path(Path::new("/pack"), 1, 1, "BI", 29),
            Err(MaterializeError::InvalidZoom)
        );
    }

    #[test]
    fn materialize_path_rejects_maptype_with_separators() {
        assert_eq!(
            materialize_path(Path::new("/pack"), 1, 1, "BI/../evil", 16),
            Err(MaterializeError::InvalidMaptype)
        );
    }

    // -----------------------------------------------------------------------
    // Atomic write.
    // -----------------------------------------------------------------------

    #[test]
    fn write_tile_atomic_creates_dirs_and_file() {
        let dir = std::env::temp_dir().join(format!("ao_mat_test_{}", std::process::id()));
        let path = dir.join("textures").join("3232_2176_BI16.dds");
        write_tile_atomic(&path, b"DDS bytes").expect("write ok");
        assert_eq!(std::fs::read(&path).unwrap(), b"DDS bytes");
        // No temp residue.
        let residue: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(residue.is_empty(), "temp files left behind: {residue:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_tile_atomic_overwrites_existing() {
        let dir = std::env::temp_dir().join(format!("ao_mat_test2_{}", std::process::id()));
        let path = dir.join("tile.dds");
        write_tile_atomic(&path, b"old").unwrap();
        write_tile_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // Materialize through a source.
    // -----------------------------------------------------------------------

    struct FakeSource {
        bytes: Vec<u8>,
        fail: bool,
        calls: Arc<Mutex<Vec<(u32, u32, String, u32)>>>,
    }

    impl FakeSource {
        fn ok(bytes: &[u8]) -> Self {
            Self {
                bytes: bytes.to_vec(),
                fail: false,
                calls: Default::default(),
            }
        }
        fn failing() -> Self {
            Self {
                bytes: vec![],
                fail: true,
                calls: Default::default(),
            }
        }
    }

    impl TileSource for FakeSource {
        async fn resolve_tile(
            &self,
            row: u32,
            col: u32,
            maptype: &str,
            zoom: u32,
        ) -> Result<Vec<u8>, String> {
            self.calls
                .lock()
                .unwrap()
                .push((row, col, maptype.to_string(), zoom));
            if self.fail {
                Err("provider down".into())
            } else {
                Ok(self.bytes.clone())
            }
        }
    }

    #[tokio::test]
    async fn materialize_tile_resolves_and_writes_real_path() {
        let dir = std::env::temp_dir().join(format!("ao_mat_test3_{}", std::process::id()));
        let src = FakeSource::ok(b"DDS-CONTENT");
        let p = materialize_tile(&src, Path::new(&dir), 3232, 2176, "BI", 16)
            .await
            .expect("materialize ok");
        assert_eq!(
            p,
            dir.join("textures").join("3232_2176_BI16.dds"),
            "must land at the pack's real path"
        );
        assert_eq!(std::fs::read(&p).unwrap(), b"DDS-CONTENT");
        assert_eq!(src.calls.lock().unwrap().len(), 1, "exactly one resolve");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn materialize_tile_propagates_source_errors() {
        let src = FakeSource::failing();
        let err = materialize_tile(&src, Path::new("/nonexistent-root"), 1, 1, "BI", 16)
            .await
            .unwrap_err();
        assert_eq!(err, MaterializeError::Source("provider down".into()));
    }

    #[tokio::test]
    async fn materialize_tile_rejects_invalid_zoom_before_fetching() {
        let src = FakeSource::ok(b"x");
        let err = materialize_tile(&src, Path::new("/pack"), 1, 1, "BI", 99)
            .await
            .unwrap_err();
        assert_eq!(err, MaterializeError::InvalidZoom);
        assert!(
            src.calls.lock().unwrap().is_empty(),
            "must not fetch for invalid request"
        );
    }

    // -----------------------------------------------------------------------
    // DDS validation.
    // -----------------------------------------------------------------------

    /// 128-byte DDS header: magic, dwSize, flags, h/w/linear, fourCC DXT5.
    fn fake_dds_header(width: u32, height: u32, fourcc: &[u8; 4]) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[0..4].copy_from_slice(b"DDS ");
        b[4..8].copy_from_slice(&124u32.to_le_bytes()); // dwSize
        b[12..16].copy_from_slice(&height.to_le_bytes());
        b[16..20].copy_from_slice(&width.to_le_bytes());
        b[20..24].copy_from_slice(&(width * height).to_le_bytes());
        b[84..88].copy_from_slice(fourcc);
        b.extend_from_slice(b"\x00\x01\x02\x03"); // some BC3 payload
        b
    }

    #[test]
    fn validate_dds_accepts_bc3_4096_tile() {
        let dds = fake_dds_header(4096, 4096, b"DXT5");
        let info = validate_dds(&dds).expect("valid DDS");
        assert_eq!(info.width, 4096);
        assert_eq!(info.height, 4096);
        assert_eq!(info.fourcc, "DXT5");
        assert_eq!(info.linear_size, 4096 * 4096);
    }

    #[test]
    fn validate_dds_rejects_bad_magic() {
        let mut dds = fake_dds_header(64, 64, b"DXT5");
        dds[0..4].copy_from_slice(b"PNG\x89");
        assert!(validate_dds(&dds).is_err());
    }

    #[test]
    fn validate_dds_rejects_truncated_header() {
        assert!(validate_dds(&vec![0u8; 64]).is_err());
    }

    #[test]
    fn validate_dds_rejects_degenerate_dimensions() {
        assert!(validate_dds(&fake_dds_header(0, 64, b"DXT5")).is_err());
    }

    #[test]
    fn validate_dds_rejects_missing_fourcc() {
        assert!(validate_dds(&fake_dds_header(64, 64, b"\0\0\0\0")).is_err());
    }

    // -----------------------------------------------------------------------
    // Pack tile enumeration.
    // -----------------------------------------------------------------------

    #[test]
    fn parse_ter_name_reads_row_col_zoom() {
        assert_eq!(
            parse_ter_name("100000_42224_BI18.ter"),
            Some(PackTile {
                row: 100000,
                col: 42224,
                zoom: 18
            })
        );
        assert_eq!(
            parse_ter_name("39325-60294-BI16.ter"),
            Some(PackTile {
                row: 39325,
                col: 60294,
                zoom: 16
            })
        );
    }

    #[test]
    fn parse_ter_name_skips_junk_and_other_maptypes() {
        assert_eq!(parse_ter_name("Terrain.def"), None);
        assert_eq!(parse_ter_name("README.txt"), None);
        assert_eq!(parse_ter_name("1_2_BI.ter"), None, "missing zoom");
        assert_eq!(parse_ter_name("1_2_BI186.ter"), None, "zoom not 2 digits");
        assert_eq!(parse_ter_name("1_2_GO2_16.ter"), None, "not a BI tile");
        assert_eq!(parse_ter_name("1_2_BI29.ter"), None, "zoom above cap");
        assert_eq!(parse_ter_name("x_2_BI16.ter"), None, "non-numeric row");
        assert_eq!(parse_ter_name(".ter"), None);
    }

    fn make_pack(root: &Path, ter_names: &[&str]) {
        let terrain = root.join("terrain");
        std::fs::create_dir_all(&terrain).unwrap();
        for n in ter_names {
            std::fs::write(terrain.join(n), "A\n800\nTERRAIN\n").unwrap();
        }
    }

    #[test]
    fn pack_tiles_enumerates_terrain_dir_sorted() {
        let dir = std::env::temp_dir().join(format!("ao_pack_enum_{}", std::process::id()));
        make_pack(
            &dir,
            &[
                "9_2_BI16.ter",
                "3_1_BI16.ter",
                "3_1_BI18.ter",
                "junk.txt",
                "1_1_BI29.ter",
            ],
        );
        let tiles = pack_tiles(&dir).expect("enumeration ok");
        assert_eq!(
            tiles,
            vec![
                PackTile {
                    row: 3,
                    col: 1,
                    zoom: 16
                },
                PackTile {
                    row: 3,
                    col: 1,
                    zoom: 18
                },
                PackTile {
                    row: 9,
                    col: 2,
                    zoom: 16
                },
            ],
            "sorted, junk and invalid-zoom .ter files skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_tiles_missing_terrain_dir_is_empty_not_error() {
        let dir = std::env::temp_dir().join(format!("ao_pack_empty_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(pack_tiles(&dir).unwrap(), Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // Region selection + prepare.
    // -----------------------------------------------------------------------

    #[test]
    fn pack_tile_bounds_spans_16x16_block_with_nw_corner_numbering() {
        // YSSY block from the live pack: terrain/157376_241152_BI18.ter carries
        // LOAD_CENTER -33.95247 151.18286 (block centre). The .ter name is the
        // NW CORNER of a 16x16 block of provider tiles at the tile's zoom
        // (Ortho4XP convention, confirmed by the pack file itself).
        let t = PackTile {
            row: 157376,
            col: 241152,
            zoom: 18,
        };
        let (n, w, s, e) = pack_tile_bounds(&t).expect("bounds");
        // Block centre must match the pack's LOAD_CENTER within ~0.005 deg.
        assert!(
            ((n + s) / 2.0 - (-33.95247)).abs() < 0.005,
            "lat centre {n}/{s}"
        );
        assert!(
            ((w + e) / 2.0 - 151.18286).abs() < 0.005,
            "lon centre {w}/{e}"
        );
        // Block is ~2 km wide (16 x ~127 m at this latitude): 0.015-0.025 deg.
        let dlat = n - s;
        assert!(dlat > 0.015 && dlat < 0.025, "block dlat {dlat}");
    }

    #[test]
    fn tile_overlaps_box_uses_block_extent_not_single_tile() {
        // A point ~1 km SE of the corner is inside the block but NOT inside the
        // single corner tile — single-tile bounds would wrongly say no overlap.
        let t = PackTile {
            row: 157376,
            col: 241152,
            zoom: 18,
        };
        // YSSY runway threshold area, inside the block, ~1 km from the corner tile.
        assert!(
            tile_overlaps_box(&t, &(-33.955, 151.185, -33.954, 151.186)),
            "runway-area box must overlap the block that covers it"
        );
        // A block 16 tiles south-east must NOT overlap.
        assert!(!tile_overlaps_box(&t, &(-33.97, 151.21, -33.96, 151.22)));
    }

    #[test]
    fn tile_overlaps_box_matches_block_bounds() {
        // Sydney block 39325_60294 at zoom 16 (from the live proof run).
        // The .ter covers the FULL 16×16 block with this corner, not one tile.
        let t = PackTile {
            row: 39325,
            col: 60294,
            zoom: 16,
        };
        let (n, w, s, e) = pack_tile_bounds(&t).expect("bounds");
        // The block's own bounds (as a box) must overlap it.
        assert!(tile_overlaps_box(&t, &(s, w, n, e)));
        // A box on the other side of the planet must not.
        assert!(!tile_overlaps_box(&t, &(-50.0, 10.0, -40.0, 20.0)));
        // Touching the block's east edge only (west == block east) is no overlap.
        assert!(!tile_overlaps_box(&t, &(s, e, n, e + 1.0)));
    }

    #[tokio::test]
    async fn prefetch_packs_unions_boxes_and_dedupes_across_packs() {
        // bead-p5y: airport + route prefetch share one mechanism — a list
        // of boxes over a set of packs. A tile overlapping TWO boxes must
        // materialize exactly once (one resolve per tile), and tiles from
        // both packs must be covered.
        let dir_a = std::env::temp_dir().join(format!("ao_pp_a_{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("ao_pp_b_{}", std::process::id()));
        make_pack(&dir_a, &["3_1_BI16.ter"]);
        make_pack(&dir_b, &["3_2_BI16.ter"]);
        let a = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let b = TileCoord {
            row: 3,
            col: 2,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        // bounds = (north, west, south, east); box = (south, west, north, east)
        let box_a: LatLonBox = (a.2, a.1, a.0, a.3);
        let box_b: LatLonBox = (b.2, b.1, b.0, b.3);

        let entries = vec![
            (dir_a.clone(), pack_tiles(&dir_a).unwrap()[0]),
            (dir_b.clone(), pack_tiles(&dir_b).unwrap()[0]),
        ];
        let src = FakeSource::ok(b"DDS-DATA");
        let summary = prefetch_packs(
            &src,
            &entries,
            &[box_a.clone(), box_b.clone(), box_a],
            &tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await;

        assert_eq!(summary.total, 2, "two distinct tiles despite 3 boxes");
        assert_eq!(summary.materialized, 2);
        assert_eq!(src.calls.lock().unwrap().len(), 2, "no duplicate resolves");
        assert!(dir_a.join("textures/3_1_BI16.dds").exists());
        assert!(dir_b.join("textures/3_2_BI16.dds").exists());
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn prefetch_packs_skips_existing_and_counts() {
        // Preflight prefetch must be resumable: an already-materialized
        // (non-placeholder) tile is skipped, not re-fetched — and the pure
        // counter used for the cost-estimate dialog must agree with what
        // would be fetched.
        let dir = std::env::temp_dir().join(format!("ao_pp_c_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter"]);
        let b = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let bbox: LatLonBox = (b.2, b.1, b.0, b.3 + 2.0 * (360.0 / (1u32 << 16) as f64));

        // Pre-materialize tile (3,1) with real data.
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        std::fs::write(dir.join("textures/3_1_BI16.dds"), b"REAL-DDS").unwrap();

        let entries = vec![
            (dir.clone(), pack_tiles(&dir).unwrap()[0]),
            (dir.clone(), pack_tiles(&dir).unwrap()[1]),
        ];
        let src = FakeSource::ok(b"DDS-DATA");
        let summary = prefetch_packs(
            &src,
            &entries,
            &[bbox],
            &tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await;

        assert_eq!(summary.skipped_existing, 1);
        assert_eq!(summary.materialized, 1);
        assert_eq!(
            src.calls.lock().unwrap().len(),
            1,
            "existing not re-fetched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefetch_tile_count_matches_box_selection() {
        // The estimate dialog must show the tiles that WOULD be fetched.
        let dir = std::env::temp_dir().join(format!("ao_pp_d_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter", "9_9_BI16.ter"]);
        let tiles = pack_tiles(&dir).unwrap();
        let b = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let bbox: LatLonBox = (b.2, b.1, b.0, b.3 + 2.0 * (360.0 / (1u32 << 16) as f64));
        let entries = vec![
            (dir.clone(), tiles[0]),
            (dir.clone(), tiles[1]),
            (dir.clone(), tiles[2]),
        ];
        let n = count_prefetch_tiles(&entries, &[bbox, bbox]);
        assert_eq!(n, 2, "deduped box selection, far tile excluded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prepare_region_materializes_only_overlapping_tiles() {
        let dir = std::env::temp_dir().join(format!("ao_prep_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter", "9_1_BI16.ter"]);
        // Box around tiles (3,1) and (3,2) at zoom 16 only.
        let a = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let b = TileCoord {
            row: 3,
            col: 2,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        // bounds = (north, west, south, east); box = (south, west, north, east)
        let bbox: LatLonBox = (a.2.min(b.2), a.1.min(b.1), a.0.max(b.0), a.3.max(b.3));

        let src = FakeSource::ok(b"DDS-DATA");
        let ticks = Arc::new(Mutex::new(Vec::new()));
        let ticks2 = ticks.clone();
        let summary = prepare_region(&src, &dir, &pack_tiles(&dir).unwrap(), &bbox, move |t| {
            ticks2.lock().unwrap().push(t)
        })
        .await;

        assert_eq!(summary.total, 2, "only the two tiles in the box");
        assert_eq!(summary.materialized, 2);
        assert_eq!(summary.skipped_existing, 0);
        assert!(summary.failed.is_empty());
        assert_eq!(src.calls.lock().unwrap().len(), 2, "two resolves");
        assert!(dir.join("textures/3_1_BI16.dds").exists());
        assert!(dir.join("textures/3_2_BI16.dds").exists());
        assert!(
            !dir.join("textures/9_1_BI16.dds").exists(),
            "outside box untouched"
        );
        let t = ticks.lock().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].done, 2);
        assert_eq!(t[1].total, 2);
        assert!(t.iter().all(|t| t.materialized));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prepare_region_skips_existing_dds_and_resumes() {
        let dir = std::env::temp_dir().join(format!("ao_prep2_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter"]);
        let b = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        // Whole pack (both tiles) via the first tile's zoom-16 bounds is too
        // small; use a box spanning both by zoom-16 tile size steps.
        let bbox: LatLonBox = (b.2, b.1, b.0, b.3 + 2.0 * (360.0 / (1u32 << 16) as f64));

        let src = FakeSource::ok(b"DDS-DATA");
        let s1 = prepare_region(&src, &dir, &pack_tiles(&dir).unwrap(), &bbox, |_| {}).await;
        assert_eq!(s1.materialized, 2, "first run fetches both");

        // Re-run: everything already on disk, no source calls.
        let src2 = FakeSource::ok(b"DDS-DATA");
        let s2 = prepare_region(&src2, &dir, &pack_tiles(&dir).unwrap(), &bbox, |_| {}).await;
        assert_eq!(s2.skipped_existing, 2, "resume skips existing");
        assert_eq!(s2.materialized, 0);
        assert!(
            src2.calls.lock().unwrap().is_empty(),
            "no fetches on resume"
        );

        // Zero-byte DDS counts as missing (crash residue) and is redone.
        let path = dir.join("textures/3_1_BI16.dds");
        std::fs::write(&path, b"").unwrap();
        let src3 = FakeSource::ok(b"DDS-DATA");
        let s3 = prepare_region(&src3, &dir, &pack_tiles(&dir).unwrap(), &bbox, |_| {}).await;
        assert_eq!(s3.materialized, 1, "zero-byte tile redone");
        assert_eq!(s3.skipped_existing, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prepare_region_collects_failures_and_continues() {
        let dir = std::env::temp_dir().join(format!("ao_prep3_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter"]);
        let b = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let bbox: LatLonBox = (b.2, b.1, b.0, b.3 + 2.0 * (360.0 / (1u32 << 16) as f64));

        // Failing source: both tiles fail, run still completes with failures
        // recorded and every tick reported.
        let src = FakeSource::failing();
        let ticks = Arc::new(Mutex::new(0usize));
        let ticks2 = ticks.clone();
        let summary = prepare_region(&src, &dir, &pack_tiles(&dir).unwrap(), &bbox, move |_| {
            *ticks2.lock().unwrap() += 1
        })
        .await;
        assert_eq!(summary.failed.len(), 2, "both failures recorded");
        assert_eq!(summary.materialized, 0);
        assert_eq!(*ticks.lock().unwrap(), 2, "tick per tile even on failure");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn placeholders_are_written_detected_and_redone() {
        let dir = std::env::temp_dir().join(format!("ao_ph_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter"]);
        let b = TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let bbox: LatLonBox = (b.2, b.1, b.0, b.3);

        let n = write_placeholders(&dir, &pack_tiles(&dir).unwrap(), &bbox).expect("fill ok");
        assert_eq!(n, 1, "one placeholder written");
        let path = dir.join("textures/3_1_BI16.dds");
        assert!(path.exists());
        assert!(
            is_placeholder(&path),
            "written file must be detected as placeholder"
        );
        assert_eq!(
            validate_dds(&std::fs::read(&path).unwrap()).unwrap().width,
            PLACEHOLDER_SIZE
        );

        // A real tile (4096) is never treated as a placeholder.
        write_tile_atomic(&path, b"real-4096-payload-not-a-header").unwrap();
        assert!(!is_placeholder(&path));

        // Re-running placeholder fill on a real tile must not clobber it.
        let n2 = write_placeholders(&dir, &pack_tiles(&dir).unwrap(), &bbox).unwrap();
        assert_eq!(n2, 0, "real tile untouched");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"real-4096-payload-not-a-header"
        );

        // prepare_region treats a placeholder as missing (redo with source).
        write_tile_atomic(&path, &{
            let mut b = vec![0u8; 128];
            b[0..4].copy_from_slice(b"DDS ");
            b[12..16].copy_from_slice(&1024u32.to_le_bytes());
            b[16..20].copy_from_slice(&1024u32.to_le_bytes());
            b[84..88].copy_from_slice(b"DXT5");
            b
        });
        let src = FakeSource::ok(b"REAL-DATA");
        let summary = prepare_region(&src, &dir, &pack_tiles(&dir).unwrap(), &bbox, |_| {}).await;
        assert_eq!(summary.materialized, 1, "placeholder redone as real tile");
        assert_eq!(std::fs::read(&path).unwrap(), b"REAL-DATA");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ter_referenced_dds_reads_base_tex_line() {
        let dir = std::env::temp_dir().join(format!("ao_ter_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ter = dir.join("104288_47776_BI18_water_overlay.ter");
        std::fs::write(
            &ter,
            "A\n800\nTERRAIN\nBASE_TEX_NOWRAP ../textures/104288_47776_BI18.dds\nNO_ALPHA\n",
        )
        .unwrap();
        assert_eq!(
            ter_referenced_dds(&ter).as_deref(),
            Some("104288_47776_BI18.dds")
        );
        // No BASE_TEX_NOWRAP -> None.
        let plain = dir.join("plain.ter");
        std::fs::write(&plain, "A\n800\nTERRAIN\n").unwrap();
        assert_eq!(ter_referenced_dds(&plain), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cover_pack_from_ter_files_covers_water_overlay_variants() {
        let dir = std::env::temp_dir().join(format!("ao_covter_{}", std::process::id()));
        let terrain = dir.join("terrain");
        std::fs::create_dir_all(&terrain).unwrap();
        // A normal BI18 tile and a water-overlay variant referencing the SAME DDS.
        std::fs::write(
            terrain.join("104288_47776_BI18.ter"),
            "A\n800\nTERRAIN\nBASE_TEX_NOWRAP ../textures/104288_47776_BI18.dds\n",
        )
        .unwrap();
        std::fs::write(
            terrain.join("104288_47776_BI18_water_overlay.ter"),
            "A\n800\nTERRAIN\nBASE_TEX_NOWRAP ../textures/104288_47776_BI18.dds\nNO_ALPHA\n",
        )
        .unwrap();
        // A .ter whose DDS name does not parse from the filename.
        std::fs::write(
            terrain.join("999_999_BI16_decal.ter"),
            "A\n800\nTERRAIN\nBASE_TEX_NOWRAP ../textures/decal_weird_name.dds\n",
        )
        .unwrap();

        let (linked, unparsed) = cover_pack_from_ter_files(&dir).expect("coverage ok");
        assert_eq!(linked, 2, "2 unique DDS names (both water .ter share one)");
        assert_eq!(unparsed, 0);
        assert!(dir.join("textures/104288_47776_BI18.dds").exists());
        assert!(dir.join("textures/decal_weird_name.dds").exists());

        // Idempotent.
        let (linked2, _) = cover_pack_from_ter_files(&dir).unwrap();
        assert_eq!(linked2, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn placeholder_coverage_hardlinks_whole_pack_and_survives_real_fetch() {
        let dir = std::env::temp_dir().join(format!("ao_cov_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter", "9_9_BI16.ter"]);
        let tiles = pack_tiles(&dir).unwrap();

        let n = ensure_placeholder_coverage(&dir, &tiles).expect("coverage ok");
        assert_eq!(n, 3, "all three tiles linked");
        for t in &tiles {
            let p = dir
                .join("textures")
                .join(dds_file_name(t.row, t.col, "BI", t.zoom));
            assert!(p.exists(), "{} linked", p.display());
            assert!(is_placeholder(&p));
        }
        // Master exists exactly once and is itself a placeholder.
        assert!(is_placeholder(&dir.join("textures/.ao_placeholder.dds")));

        // Idempotent: second run links nothing.
        assert_eq!(ensure_placeholder_coverage(&dir, &tiles).unwrap(), 0);

        // Real fetch replaces EACH tile's link individually (tmp+rename over
        // the path); the master survives untouched.
        let src = FakeSource::ok(b"REAL-DATA");
        let summary =
            prepare_region(&src, &dir, &tiles, &(-90.0, -180.0, 90.0, 180.0), |_| {}).await;
        assert_eq!(
            summary.materialized, 3,
            "placeholders count as missing -> refetched"
        );
        assert_eq!(
            std::fs::read(dir.join("textures/3_1_BI16.dds")).unwrap(),
            b"REAL-DATA"
        );
        assert_eq!(
            std::fs::read(dir.join("textures/3_2_BI16.dds")).unwrap(),
            b"REAL-DATA"
        );
        assert_eq!(
            std::fs::read(dir.join("textures/9_9_BI16.dds")).unwrap(),
            b"REAL-DATA"
        );
        assert!(
            is_placeholder(&dir.join("textures/.ao_placeholder.dds")),
            "master untouched"
        );

        // Master rotation: with a 2-link cap, 3 tiles need 2 masters.
        let dir2 = std::env::temp_dir().join(format!("ao_cov_rot_{}", std::process::id()));
        make_pack(&dir2, &["3_1_BI16.ter", "3_2_BI16.ter", "9_9_BI16.ter"]);
        let tiles2 = pack_tiles(&dir2).unwrap();
        let n = ensure_placeholder_coverage_with_cap(&dir2, &tiles2, 2).unwrap();
        assert_eq!(n, 3);
        assert!(dir2.join("textures/.ao_placeholder.dds").exists());
        assert!(dir2.join("textures/.ao_placeholder.1.dds").exists());
        assert!(
            !dir2.join("textures/.ao_placeholder.2.dds").exists(),
            "rotation only on demand"
        );
        for t in &tiles2 {
            let p = dir2
                .join("textures")
                .join(dds_file_name(t.row, t.col, "BI", t.zoom));
            assert!(is_placeholder(&p));
        }
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[tokio::test]
    async fn prepare_region_empty_selection_is_noop() {
        let dir = std::env::temp_dir().join(format!("ao_prep4_{}", std::process::id()));
        make_pack(&dir, &["3_1_BI16.ter"]);
        let src = FakeSource::ok(b"x");
        let summary = prepare_region(
            &src,
            &dir,
            &pack_tiles(&dir).unwrap(),
            &(-50.0, 10.0, -40.0, 20.0),
            |_| {},
        )
        .await;
        assert_eq!(
            summary,
            PreparedArea {
                total: 0,
                ..Default::default()
            }
        );
        assert!(src.calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
