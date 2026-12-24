// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! X-Plane gate plugin install/verify (bead-bdn).
//!
//! The gate plugin (`tools/xplane-plugin`, deployed as `ao_gate.xpl`) holds
//! flight load until the streamer has real imagery on disk. Install is fully
//! manual today; a missing plugin is a silent failure (X-Plane proceeds
//! immediately, loads before tiles exist). This module gives the GUI a
//! pure-filesystem status check and a one-click copy installer so the
//! dashboard can show "installed / missing" instead of the user discovering
//! it in-sim.
//!
//! `status()` is also the check `autoortho doctor` (bead-i4e) reuses.

use std::path::{Path, PathBuf};
use thiserror::Error;

/// Canonical deployed file name inside the plugin container
/// `Resources/plugins/ao_gate/<platform>/`.
pub const PLUGIN_FILE: &str = "ao_gate.xpl";

/// Legacy spike name still accepted for detection (pre-graduation deploys).
const LEGACY_PLUGIN_FILE: &str = "ao_spike.xpl";

/// X-Plane plugin platform subdirectory for the current OS.
/// X-Plane 12 on Apple Silicon runs x86_64 binaries via Rosetta, hence
/// `mac_x64` regardless of host arch.
pub fn platform_plugin_dir() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win_x64",
        "macos" => "mac_x64",
        _ => "linux_x64",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    /// Found in the container layout `Resources/plugins/<container>/<platform>/`
    /// (what X-Plane 12 loads), or the legacy flat/`ao_spike.xpl` locations;
    /// `legacy` = the pre-graduation `ao_spike.xpl` name.
    Installed {
        path: PathBuf,
        legacy: bool,
    },
    Missing,
}

impl PluginStatus {
    pub fn is_installed(&self) -> bool {
        matches!(self, PluginStatus::Installed { .. })
    }

    /// One-line dashboard rendering, e.g.
    /// `installed (mac_x64/ao_gate.xpl)` / `missing`.
    pub fn detail(&self) -> String {
        match self {
            PluginStatus::Installed { path, legacy } => {
                let name = if *legacy {
                    LEGACY_PLUGIN_FILE
                } else {
                    PLUGIN_FILE
                };
                let platform = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("installed ({platform}/{name})")
            }
            PluginStatus::Missing => "missing".to_string(),
        }
    }
}

/// Scan `<xplane_path>/Resources/plugins/` for the gate plugin.
///
/// X-Plane 12 loads the container layout
/// `plugins/<container>/<platform>/ao_gate.xpl` (e.g. `ao_gate/win_x64/`).
/// The flat `plugins/<platform>/ao_gate.xpl` was the original bead-bdn
/// install target but XP12 never loads from it (bead-alr) — reported only
/// when no container plugin exists. Legacy `ao_spike.xpl` is detected in
/// both layouts. Precedence: container > flat canonical > legacy.
pub fn status(xplane_path: &str) -> PluginStatus {
    let root = Path::new(xplane_path).join("Resources").join("plugins");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return PluginStatus::Missing;
    };
    let platform = platform_plugin_dir();

    let mut container: Option<PathBuf> = None;
    let mut flat: Option<PathBuf> = None;
    let mut legacy: Option<PathBuf> = None;

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let canonical_container = dir.join(platform).join(PLUGIN_FILE);
        if canonical_container.is_file() && container.is_none() {
            container = Some(canonical_container);
        }
        let canonical_flat = dir.join(PLUGIN_FILE);
        if canonical_flat.is_file() && flat.is_none() {
            flat = Some(canonical_flat);
        }
        if legacy.is_none() {
            let legacy_container = dir.join(platform).join(LEGACY_PLUGIN_FILE);
            if legacy_container.is_file() {
                legacy = Some(legacy_container);
            } else {
                let legacy_flat = dir.join(LEGACY_PLUGIN_FILE);
                if legacy_flat.is_file() {
                    legacy = Some(legacy_flat);
                }
            }
        }
    }

    container
        .or(flat)
        .map(|path| PluginStatus::Installed {
            path,
            legacy: false,
        })
        .or_else(|| legacy.map(|path| PluginStatus::Installed { path, legacy: true }))
        .unwrap_or(PluginStatus::Missing)
}

#[derive(Debug, Error)]
pub enum PluginInstallError {
    #[error("X-Plane path is not set")]
    NoXplanePath,
    #[error("plugin file not found: {0}")]
    SourceNotFound(PathBuf),
    #[error("plugin source is not a file: {0}")]
    SourceNotAFile(PathBuf),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Copy `source` to the container layout
/// `<xplane_path>/Resources/plugins/ao_gate/<platform>/ao_gate.xpl` — the
/// location X-Plane 12 actually loads from (bead-alr). Creates directories
/// as needed. Overwrites an existing plugin.
pub fn install(xplane_path: &str, source: &Path) -> Result<PathBuf, PluginInstallError> {
    if xplane_path.is_empty() {
        return Err(PluginInstallError::NoXplanePath);
    }
    if !source.exists() {
        return Err(PluginInstallError::SourceNotFound(source.to_path_buf()));
    }
    if !source.is_file() {
        return Err(PluginInstallError::SourceNotAFile(source.to_path_buf()));
    }

    let dir = Path::new(xplane_path)
        .join("Resources")
        .join("plugins")
        .join("ao_gate")
        .join(platform_plugin_dir());
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(PLUGIN_FILE);
    std::fs::copy(source, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn xplane_with_plugin(sub: &str, file: &str) -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("Resources").join("plugins").join(sub);
        std::fs::create_dir_all(&dir).unwrap();
        let plugin = dir.join(file);
        std::fs::write(&plugin, b"fake plugin").unwrap();
        (tmp, plugin)
    }

    #[test]
    fn test_status_missing_when_no_plugins_dir() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(status(tmp.path().to_str().unwrap()), PluginStatus::Missing);
    }

    #[test]
    fn test_status_finds_canonical_plugin() {
        let (tmp, plugin) = xplane_with_plugin("mac_x64", PLUGIN_FILE);
        assert_eq!(
            status(tmp.path().to_str().unwrap()),
            PluginStatus::Installed {
                path: plugin,
                legacy: false
            }
        );
    }

    #[test]
    fn test_status_finds_container_layout() {
        // X-Plane 12 loads plugins/<container>/<platform>/<file>. The flat
        // plugins/<platform>/<file> location is never loaded (bead-alr),
        // so detection must see the container layout.
        let tmp = TempDir::new().unwrap();
        let dir = tmp
            .path()
            .join("Resources")
            .join("plugins")
            .join("ao_gate")
            .join(platform_plugin_dir());
        std::fs::create_dir_all(&dir).unwrap();
        let plugin = dir.join(PLUGIN_FILE);
        std::fs::write(&plugin, b"fake plugin").unwrap();
        assert_eq!(
            status(tmp.path().to_str().unwrap()),
            PluginStatus::Installed {
                path: plugin,
                legacy: false
            }
        );
    }

    #[test]
    fn test_status_finds_legacy_spike_plugin() {
        let (tmp, plugin) = xplane_with_plugin("win_x64", LEGACY_PLUGIN_FILE);
        assert_eq!(
            status(tmp.path().to_str().unwrap()),
            PluginStatus::Installed {
                path: plugin,
                legacy: true
            }
        );
    }

    #[test]
    fn test_status_prefers_canonical_over_legacy() {
        let tmp = TempDir::new().unwrap();
        let legacy_dir = tmp
            .path()
            .join("Resources")
            .join("plugins")
            .join("aaa_legacy");
        let canonical_dir = tmp
            .path()
            .join("Resources")
            .join("plugins")
            .join("zzz_current");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::write(legacy_dir.join(LEGACY_PLUGIN_FILE), b"x").unwrap();
        let canonical = canonical_dir.join(PLUGIN_FILE);
        std::fs::write(&canonical, b"x").unwrap();

        assert_eq!(
            status(tmp.path().to_str().unwrap()),
            PluginStatus::Installed {
                path: canonical,
                legacy: false
            }
        );
    }

    #[test]
    fn test_install_copies_into_container_layout() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("X-Plane 12");
        let source = tmp.path().join("built.xpl");
        std::fs::write(&source, b"plugin bytes").unwrap();

        let dest = install(xplane.to_str().unwrap(), &source).unwrap();

        assert_eq!(
            dest,
            xplane
                .join("Resources")
                .join("plugins")
                .join("ao_gate")
                .join(platform_plugin_dir())
                .join(PLUGIN_FILE)
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"plugin bytes");
        assert!(status(xplane.to_str().unwrap()).is_installed());
    }

    #[test]
    fn test_install_overwrites_existing() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("X-Plane 12");
        let dir = xplane
            .join("Resources")
            .join("plugins")
            .join("ao_gate")
            .join(platform_plugin_dir());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLUGIN_FILE), b"old").unwrap();

        let source = tmp.path().join("new.xpl");
        std::fs::write(&source, b"new").unwrap();
        let dest = install(xplane.to_str().unwrap(), &source).unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
    }

    #[test]
    fn test_install_rejects_missing_source() {
        let tmp = TempDir::new().unwrap();
        let err = install(
            tmp.path().to_str().unwrap(),
            Path::new("/nonexistent/x.xpl"),
        );
        assert!(matches!(err, Err(PluginInstallError::SourceNotFound(_))));
    }

    #[test]
    fn test_install_rejects_empty_xplane_path() {
        let err = install("", Path::new("/whatever.xpl"));
        assert!(matches!(err, Err(PluginInstallError::NoXplanePath)));
    }

    #[test]
    fn test_platform_dir_is_valid_xplane_name() {
        assert!(matches!(
            platform_plugin_dir(),
            "win_x64" | "mac_x64" | "linux_x64"
        ));
    }
}
