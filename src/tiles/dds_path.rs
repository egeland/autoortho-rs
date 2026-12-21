// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! DDS virtual file path contract: parse X-Plane tile paths like
//! `/textures/3232_2176_BI16.dds` into `(row, col, maptype, zoom)`.
//!
//! This is the single source of truth for the tile path format. It lived in
//! the removed `fuse` module; after the plugin-gated backend
//! (docs/adr/plugin-real-files-backend.md) it lives here so every backend
//! parses X-Plane tile paths the same way.

use regex::Regex;

/// Path parse failures.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DdsPathError {
    /// Path does not match the DDS tile path pattern.
    ParseFailed,
    /// Parsed but semantically invalid (e.g. zoom > 28).
    InvalidPath,
}

impl std::fmt::Display for DdsPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DdsPathError::ParseFailed => write!(f, "not a DDS tile path"),
            DdsPathError::InvalidPath => write!(f, "invalid DDS tile path"),
        }
    }
}

impl std::error::Error for DdsPathError {}

/// DDS virtual file path parser.
///
/// Parses X-Plane tile paths like `/textures/3232_2176_BI16.dds`
/// into (row, col, maptype, zoom) tuples.
pub struct DdsPathParser {
    regex: Regex,
}

impl Default for DdsPathParser {
    fn default() -> Self {
        Self::new()
    }
}

impl DdsPathParser {
    pub fn new() -> Self {
        let regex = Regex::new(r".*/(\d+)[-_](\d+)[-_](\S*)(\d{2})\.dds")
            .expect("DDS path regex is a valid constant pattern");
        Self { regex }
    }

    /// Parse DDS path into (row, col, maptype, zoom)
    pub fn parse(&self, path: &str) -> Result<(u32, u32, String, u32), DdsPathError> {
        let caps = self.regex.captures(path).ok_or(DdsPathError::ParseFailed)?;

        let row = caps[1]
            .parse::<u32>()
            .map_err(|_| DdsPathError::ParseFailed)?;
        let col = caps[2]
            .parse::<u32>()
            .map_err(|_| DdsPathError::ParseFailed)?;
        let maptype = caps[3].trim_end_matches('_').to_string();
        let zoom = caps[4]
            .parse::<u32>()
            .map_err(|_| DdsPathError::ParseFailed)?;

        if zoom > 28 {
            return Err(DdsPathError::InvalidPath);
        }

        Ok((row, col, maptype, zoom))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_mount_style_path() {
        let parsed = DdsPathParser::new()
            .parse("/textures/3232_2176_BI16.dds")
            .expect("valid path");
        assert_eq!(parsed, (3232, 2176, "BI".to_string(), 16));
    }

    #[test]
    fn parses_dash_separator_and_path_prefix() {
        let parsed = DdsPathParser::new()
            .parse("z_ao_na/textures/100000-42224-BI18.dds")
            .expect("valid path");
        assert_eq!(parsed, (100000, 42224, "BI".to_string(), 18));
    }

    #[test]
    fn rejects_non_tile_paths() {
        assert_eq!(
            DdsPathParser::new().parse("/textures/AOISWORKING"),
            Err(DdsPathError::ParseFailed)
        );
        assert_eq!(
            DdsPathParser::new().parse("not a path"),
            Err(DdsPathError::ParseFailed)
        );
    }

    #[test]
    fn rejects_zoom_above_28() {
        assert_eq!(
            DdsPathParser::new().parse("/textures/1_1_BI29.dds"),
            Err(DdsPathError::InvalidPath)
        );
    }
}
