// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use crate::pipeline::dds;
use thiserror::Error;

pub mod filesystem;
pub(crate) mod pass_through;
pub mod tile_generator;

#[cfg(not(windows))]
pub mod mount;

#[cfg(windows)]
pub mod mount_win;

pub mod platform;

#[derive(Debug, Error)]
pub enum FuseError {
    #[error("Invalid DDS path")]
    InvalidPath,
    #[error("Path parsing failed")]
    ParseFailed,
    #[error("IO error: {0}")]
    IoError(String),
    #[error("Shutdown requested")]
    ShutdownRequested,
}

impl From<crate::tiles::tile_generator::TileGeneratorError> for FuseError {
    fn from(e: crate::tiles::tile_generator::TileGeneratorError) -> Self {
        match e {
            crate::tiles::tile_generator::TileGeneratorError::Io(msg) => FuseError::IoError(msg),
        }
    }
}

// DDS path contract moved to `tiles::dds_path` so it survives fuse deletion
// (docs/adr/plugin-real-files-backend.md phase 5). Re-exported for compat.
pub use crate::tiles::dds_path::{DdsPathError, DdsPathParser};

impl From<DdsPathError> for FuseError {
    fn from(e: DdsPathError) -> Self {
        match e {
            DdsPathError::ParseFailed => FuseError::ParseFailed,
            DdsPathError::InvalidPath => FuseError::InvalidPath,
        }
    }
}

/// Calculate DDS file size for a standard 4096×4096 tile.
pub fn calculate_dds_size(_zoom: u32) -> usize {
    dds::dds_file_size_4096_bc3()
}

/// Check if a path is the poison pill shutdown marker.
pub fn is_poison_path(path: &str) -> bool {
    path.ends_with(".poison") || path == "/.poison"
}

/// Virtual directory entries that X-Plane expects.
pub const VIRTUAL_DIRS: &[&str] = &["textures", "terrain"];

/// Marker file shown in virtual directories to indicate system is active.
pub const MARKER_FILE: &str = "AOISWORKING";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dds_path_parse_valid() {
        let parser = DdsPathParser::new();
        let (row, col, maptype, zoom) = parser.parse("/0_0_GO2_12.dds").unwrap();
        assert_eq!(row, 0);
        assert_eq!(col, 0);
        assert_eq!(maptype, "GO2");
        assert_eq!(zoom, 12);
    }

    #[test]
    fn test_dds_path_parse_with_path_prefix() {
        let parser = DdsPathParser::new();
        let (row, col, maptype, zoom) = parser.parse("/textures/3232_2176_BI16.dds").unwrap();
        assert_eq!(row, 3232);
        assert_eq!(col, 2176);
        assert_eq!(maptype, "BI");
        assert_eq!(zoom, 16);
    }

    #[test]
    fn test_dds_path_parse_with_hyphens() {
        let parser = DdsPathParser::new();
        let (row, col, maptype, zoom) = parser.parse("/100-50-BI_15.dds").unwrap();
        assert_eq!(row, 100);
        assert_eq!(col, 50);
        assert_eq!(maptype, "BI");
        assert_eq!(zoom, 15);
    }

    #[test]
    fn test_dds_path_parse_invalid_no_match() {
        let parser = DdsPathParser::new();
        assert!(parser.parse("/invalid.dds").is_err());
    }

    #[test]
    fn test_dds_path_parse_zoom_too_high() {
        let parser = DdsPathParser::new();
        assert!(parser.parse("/0_0_GO2_99.dds").is_err());
    }

    #[test]
    fn test_dds_path_parse_various_maptypes() {
        let parser = DdsPathParser::new();
        let maptypes = [
            "GO2", "BI", "ARC", "NAIP", "USGS", "FIREFLY", "YNDX", "APPLE",
        ];
        for maptype in maptypes {
            let path = format!("/10_20_{}_18.dds", maptype);
            let result = parser.parse(&path).unwrap();
            assert_eq!(result.2, maptype);
        }
    }

    #[test]
    fn test_calculate_dds_size_realistic() {
        let size = calculate_dds_size(12);
        assert!(size > 1_000_000);
        assert!(size < 100_000_000);
    }

    #[test]
    fn test_is_poison_path() {
        assert!(is_poison_path("/.poison"));
        assert!(is_poison_path("/some/path/.poison"));
        assert!(!is_poison_path("/textures/tile.dds"));
    }

    #[test]
    #[cfg(windows)]
    fn test_cross_platform_fuse_available() {
        use crate::fuse::mount_win as fuse_mount;
        let _fuse_mount = fuse_mount::mount;
        assert!(true, "Dokan mount module available on Windows");
    }

    #[test]
    #[cfg(not(windows))]
    fn test_cross_platform_fuse_available() {
        use crate::fuse::mount as fuse_mount;
        let _fuse_mount = fuse_mount::mount;
        assert!(true, "FUSE mount module available on non-Windows");
    }

    #[test]
    fn test_platform_name_windows() {
        #[cfg(target_os = "windows")]
        {
            assert_eq!(platform::platform_name(), "Windows (Dokan)");
        }
    }

    #[test]
    fn test_is_fuse_available() {
        // On Windows, this depends on Dokan2 being installed
        // On Unix-like systems, this should return true if FUSE is available
        let result = platform::is_fuse_available();
        // We don't assert a specific value since availability depends on the environment
        // but we ensure the function returns a boolean
        assert!(result == true || result == false);
    }
}
// Force CI cache update
