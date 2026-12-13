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
}

impl std::fmt::Display for MaterializeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MaterializeError::InvalidZoom => write!(f, "invalid zoom (must be <= 28)"),
            MaterializeError::InvalidMaptype => write!(f, "invalid maptype"),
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
}
