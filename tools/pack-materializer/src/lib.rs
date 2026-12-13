//! PROTOTYPE (bead-ayx, phase 2) — materializer for plugin-gated real-files
//! serving. Throwaway spike crate per docs/adr/plugin-real-files-backend.md;
//! graduates into the streamer daemon if phase 2 exits green.
//!
//! Slice 1: tile → real-pack-path mapping (the reverse of the FUSE
//! `DdsPathParser`): a tile (row, col, maptype, zoom) materializes at
//! `<pack>/textures/<row>_<col>_<maptype><zoom>.dds`.

use std::io;
use std::path::{Path, PathBuf};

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
/// Format mirrors `src/fuse/mod.rs` DdsPathParser: `<row>_<col>_<maptype><zoom>.dds`.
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

/// Anything that can produce DDS bytes for a tile: the cache/fallback/
/// generate pipeline (`TileResolution`) in production, fakes in tests.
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

/// Production tile source: the existing cache → fallback → generate pipeline.
impl TileSource for autoortho_lib::tiles::tile_resolution::TileResolution {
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

#[cfg(test)]
mod tests {
    use super::*;
    use autoortho_lib::fuse::DdsPathParser;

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
    fn generated_name_roundtrips_through_fuse_parser() {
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

    struct FakeSource {
        bytes: Vec<u8>,
        fail: bool,
        calls: std::sync::Arc<std::sync::Mutex<Vec<(u32, u32, String, u32)>>>,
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
}
