// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Scenery orchestration — business logic for region discovery, download, and installation.
//!
//! Extracted from `ui/mod.rs` to keep UI layer thin and scenery logic testable
//! independently of the iced framework.

use crate::scenery::discovery;
use crate::scenery::download;
use crate::scenery::installer;
use crate::ui::scenery_state::{InstalledPackInfo, SceneryRegionInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;
use tracing::info;

/// Progress tracking for a scenery region download.
///
/// All fields are atomic so the download task can update them
/// while the UI polls for display.
pub struct DownloadProgress {
    pub cancel: CancellationToken,
    pub bytes_downloaded: Arc<AtomicU64>,
    pub current_file: Arc<parking_lot::Mutex<String>>,
    pub files_done: Arc<AtomicU32>,
    pub extract_done: Arc<AtomicU32>,
    pub extract_total: Arc<AtomicU32>,
    pub extracting: Arc<AtomicBool>,
    pub pack_current: Arc<AtomicU32>,
    pub pack_total: Arc<AtomicU32>,
}

impl DownloadProgress {
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            bytes_downloaded: Arc::new(AtomicU64::new(0)),
            current_file: Arc::new(parking_lot::Mutex::new(String::new())),
            files_done: Arc::new(AtomicU32::new(0)),
            extract_done: Arc::new(AtomicU32::new(0)),
            extract_total: Arc::new(AtomicU32::new(0)),
            extracting: Arc::new(AtomicBool::new(false)),
            pack_current: Arc::new(AtomicU32::new(0)),
            pack_total: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self::new()
    }
}

/// Fetch available regions from GitHub and list installed packs.
///
/// Returns `(regions, installed_packs)` — regions for the UI to display,
/// installed packs for status display.
pub async fn fetch_regions_and_installed(
    data_dir: &str,
    download_dir: &str,
) -> Result<(Vec<SceneryRegionInfo>, Vec<InstalledPackInfo>), String> {
    let regions = discovery::discover_regions()
        .await
        .map_err(|e| e.to_string())?;

    let dl_path = Path::new(download_dir);
    let ui_regions: Vec<SceneryRegionInfo> = regions
        .iter()
        .map(|r| SceneryRegionInfo {
            id: r.id.clone(),
            name: r.name.clone(),
            version: r.version.clone(),
            package_count: r.packages.len(),
            total_size_bytes: r.packages.iter().map(|p| p.size_bytes).sum(),
            has_partial_download: installer::has_partial_downloads(dl_path, &r.id),
            packages: r
                .packages
                .iter()
                .map(|p| crate::ui::scenery_state::PackageInfo {
                    filename: p.filename.clone(),
                    size_bytes: p.size_bytes,
                })
                .collect(),
        })
        .collect();

    let packs = installer::list_installed_packs(Path::new(data_dir));
    let ui_packs: Vec<InstalledPackInfo> = packs
        .into_iter()
        .map(|p| InstalledPackInfo {
            id: p.id,
            name: p.name,
            version: p.ver,
        })
        .collect();

    Ok((ui_regions, ui_packs))
}

/// Download and install a scenery region.
///
/// Downloads all packages for the region, verifies SHA256 hashes,
/// extracts ZIPs, and saves pack metadata.
#[allow(clippy::too_many_arguments)]
pub async fn download_and_install_region(
    region_id: &str,
    download_dir: &str,
    data_dir: &str,
    progress: &DownloadProgress,
) -> Result<String, String> {
    download_and_install_packages(region_id, &[], download_dir, data_dir, progress).await
}

/// 1-based zip ordinals paired with each entry's index in `files`, for the
/// entries that are actual `.zip` archives. The pack counter and the pack
/// total MUST come from this one filter: the catalog can list non-zip assets
/// next to the zips (split-volume parts like `y_*_overlays.zip.00`), and
/// counting `current` from the raw entry index while `total` counted only
/// zips made the UI show "Extracting pack 15/14" (user report 2026-12-24).
fn zip_pack_ordinals(files: &[PathBuf]) -> Vec<(usize, u32)> {
    let mut ordinal = 0u32;
    files
        .iter()
        .enumerate()
        .filter(|(_, p)| p.to_string_lossy().ends_with(".zip"))
        .map(|(i, _)| {
            ordinal += 1;
            (i, ordinal)
        })
        .collect()
}

/// Download + install a region, optionally restricted to named packages
/// (e.g. ["z_na_08"]) so the user can install only the area they fly.
/// An empty slice installs every package in the region.
pub async fn download_and_install_packages(
    region_id: &str,
    packages: &[String],
    download_dir: &str,
    data_dir: &str,
    progress: &DownloadProgress,
) -> Result<String, String> {
    // Discover to get download URLs
    let regions = discovery::discover_regions()
        .await
        .map_err(|e| e.to_string())?;

    let region = regions
        .iter()
        .find(|r| r.id == region_id)
        .ok_or_else(|| format!("Region '{}' not found", region_id))?;

    let download_path = Path::new(download_dir);
    let data_path = Path::new(data_dir);
    let mut downloaded_files = Vec::new();

    // Download all packages in the region
    let mut verified = 0u32;
    let mut unverified = 0u32;

    for package in &region.packages {
        if !packages.is_empty() && !packages.contains(&package.filename) {
            continue;
        }
        if progress.cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }

        *progress.current_file.lock() = package.filename.clone();

        let path = installer::download_package(
            package,
            download_path,
            &progress.cancel,
            &progress.bytes_downloaded,
        )
        .await
        .map_err(|e| format!("{}", e))?;

        // Download and verify SHA256 hash if available
        let has_hash = installer::download_hash_file(package, download_path)
            .await
            .unwrap_or(false);

        if has_hash {
            match installer::verify_file_hash(&path) {
                Ok(true) => verified += 1,
                Ok(false) => unverified += 1,
                Err(e) => {
                    return Err(format!(
                        "Verification failed for {}: {}",
                        package.filename, e
                    ));
                }
            }
        } else {
            unverified += 1;
        }

        downloaded_files.push(path);
        progress.files_done.fetch_add(1, Ordering::Relaxed);
    }

    // Extract ZIP files — pack ordinals and total derive from the same
    // filter (see zip_pack_ordinals), so "current/total" can never overshoot.
    let pack_ordinals: std::collections::HashMap<usize, u32> =
        zip_pack_ordinals(&downloaded_files).into_iter().collect();
    let total_packs = pack_ordinals.len() as u32;
    progress.pack_total.store(total_packs, Ordering::Relaxed);
    progress.extracting.store(true, Ordering::Relaxed);

    for (pack_idx, path) in downloaded_files.iter().enumerate() {
        if progress.cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }

        if let Some(&current_pack) = pack_ordinals.get(&pack_idx) {
            progress.pack_current.store(current_pack, Ordering::Relaxed);

            let target = data_path
                .join("scenery")
                .join(format!("z_ao_{}", region_id));
            installer::extract_zip_with_pack_progress(
                path,
                &target,
                progress.extract_done.clone(),
                progress.extract_total.clone(),
                current_pack,
                total_packs,
            )
            .map_err(|e| format!("Extract failed: {}", e))?;
        }
    }
    progress.extracting.store(false, Ordering::Relaxed);
    progress.pack_current.store(total_packs, Ordering::Relaxed);

    // bead-jj4: now that the newest zips extracted fine, older ones for this
    // region are superseded. The newest zip is kept (reinstall/fallback).
    download::clean_superseded_zips(download_path, region_id, &downloaded_files);

    // Save metadata
    let info = installer::PackInfo {
        id: region_id.to_string(),
        name: region.name.clone(),
        ver: region.version.clone(),
        ortho_prefix: format!("z_{}_", region_id),
        overlay_prefix: format!("y_{}_overlays", region_id),
        ortho_dirs: vec![],
        info_ver: "v1".to_string(),
    };
    installer::save_pack_info(&info, data_path)
        .map_err(|e| format!("Failed to save metadata: {}", e))?;

    let verify_msg = if verified > 0 && unverified == 0 {
        format!(", {} verified", verified)
    } else if verified > 0 {
        format!(", {} verified, {} unverified", verified, unverified)
    } else {
        String::new()
    };

    info!(
        "Installed {} v{} ({} packages{})",
        region.name,
        region.version,
        region.packages.len(),
        verify_msg
    );

    Ok(format!(
        "Installed {} v{} ({} packages{})",
        region.name,
        region.version,
        region.packages.len(),
        verify_msg
    ))
}

/// Wire an installed region into X-Plane for the real-files backend: junction
/// `<Custom Scenery>/z_ao_<region>` -> `<data>/scenery/z_ao_<region>` and
/// append the pack to scenery_packs.ini (end of file — ortho packs sit below
/// airports/landmarks). Idempotent. Windows junctions need no admin rights.
///
/// `data_dir` is the install data root (`scenery_data_dir(cache_dir)`): the
/// same directory that holds `<region>_info.json` and the `scenery/` level
/// where `download_and_install_packages` extracts the packs.
pub fn link_region_into_xplane(
    region_id: &str,
    data_dir: &Path,
    xplane_dir: &Path,
) -> Result<String, String> {
    let source = data_dir.join("scenery").join(format!("z_ao_{region_id}"));
    if !source.exists() {
        return Err(format!("installed pack not found: {}", source.display()));
    }
    let target = xplane_dir
        .join("Custom Scenery")
        .join(format!("z_ao_{region_id}"));
    if !target.exists() {
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&target)
                .arg(&source)
                .output()
                .map_err(|e| format!("junction spawn failed: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "junction failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
        }
        #[cfg(not(windows))]
        {
            std::os::unix::fs::symlink(&source, &target)
                .map_err(|e| format!("symlink failed: {e}"))?;
        }
    }
    crate::scenery::packs_ini::ensure_pack_entry(
        xplane_dir,
        &format!(
            "Custom Scenery/{}",
            target.file_name().unwrap_or_default().to_string_lossy()
        ),
        true,
    )
    .map_err(|e| format!("scenery_packs.ini update failed: {e}"))?;
    Ok(format!(
        "linked {} -> {}",
        target.display(),
        source.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The link must point at where packs ACTUALLY land: the orchestrator
    /// extracts zips to `<data>/scenery/z_ao_<region>`, so the junction
    /// source has to include the `scenery/` level (bead-osh pack-path fix).
    #[test]
    fn test_link_region_into_xplane_points_at_scenery_subdir() {
        let tmp = TempDir::new().unwrap();
        let pack = tmp.path().join("scenery").join("z_ao_na");
        std::fs::create_dir_all(pack.join("terrain")).unwrap();
        let xplane = tmp.path().join("xplane");
        std::fs::create_dir_all(xplane.join("Custom Scenery")).unwrap();
        // Real X-Plane installs always ship a scenery_packs.ini; the linker
        // appends to it rather than creating one.
        std::fs::write(xplane.join("Custom Scenery").join("scenery_packs.ini"), "").unwrap();

        let msg = link_region_into_xplane("na", tmp.path(), &xplane).unwrap();
        assert!(msg.contains("z_ao_na"), "msg: {msg}");

        let link = xplane.join("Custom Scenery").join("z_ao_na");
        assert!(link.symlink_metadata().is_ok(), "link not created");
        assert_eq!(std::fs::read_link(&link).unwrap(), pack);
        assert!(link.join("terrain").is_dir(), "pack reachable through link");

        let ini = std::fs::read_to_string(xplane.join("Custom Scenery").join("scenery_packs.ini"))
            .unwrap();
        assert!(ini.contains("Custom Scenery/z_ao_na"), "ini: {ini}");
    }

    /// A missing install must fail loudly, not create a dangling junction.
    #[test]
    fn test_link_region_into_xplane_missing_pack_errors() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("xplane");
        std::fs::create_dir_all(xplane.join("Custom Scenery")).unwrap();
        let err = link_region_into_xplane("na", tmp.path(), &xplane).unwrap_err();
        assert!(err.contains("installed pack not found"), "err: {err}");
    }

    #[test]
    fn test_download_progress_defaults() {
        let p = DownloadProgress::new();
        assert!(!p.cancel.is_cancelled());
        assert_eq!(p.bytes_downloaded.load(Ordering::Relaxed), 0);
        assert!(p.current_file.lock().is_empty());
        assert_eq!(p.files_done.load(Ordering::Relaxed), 0);
        assert_eq!(p.extract_done.load(Ordering::Relaxed), 0);
        assert_eq!(p.extract_total.load(Ordering::Relaxed), 0);
        assert!(!p.extracting.load(Ordering::Relaxed));
        assert_eq!(p.pack_current.load(Ordering::Relaxed), 0);
        assert_eq!(p.pack_total.load(Ordering::Relaxed), 0);
    }

    /// The catalog can list non-zip assets next to the region zips (e.g. the
    /// `y_*_overlays.zip.00` split part in release 0.0.42). Pack ordinals and
    /// the pack total must come from the SAME filter — deriving `current` from
    /// the raw entry index made the UI show "Extracting pack 15/14" when a
    /// split part sat ahead of the 14 zips (user report, ao-pc 2026-12-24).
    #[test]
    fn test_pack_ordinals_never_exceed_total_with_non_zip_entries() {
        let files: Vec<std::path::PathBuf> = [
            "y_aus_pac_overlays.zip.00", // split part: not a .zip
            "z_aus_pac_00.zip",
            "z_aus_pac_01.zip",
        ]
        .iter()
        .map(std::path::PathBuf::from)
        .collect();

        let ordinals = zip_pack_ordinals(&files);
        assert_eq!(ordinals, vec![(1, 1), (2, 2)]);

        // The invariant the UI relies on: max ordinal == total, so
        // "current/total" can never read 3/2 (or 15/14).
        let total = ordinals.len();
        let max = ordinals.iter().map(|(_, o)| *o).max().unwrap_or(0);
        assert_eq!(max as usize, total);
    }

    #[test]
    fn test_pack_ordinals_all_zips_are_sequential() {
        let files: Vec<std::path::PathBuf> = ["a.zip", "b.zip", "c.zip"]
            .iter()
            .map(std::path::PathBuf::from)
            .collect();
        assert_eq!(zip_pack_ordinals(&files), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn test_download_progress_cancel() {
        let p = DownloadProgress::new();
        assert!(!p.cancel.is_cancelled());
        p.cancel.cancel();
        assert!(p.cancel.is_cancelled());
    }

    #[test]
    fn test_download_progress_files_done() {
        let p = DownloadProgress::new();
        p.files_done.fetch_add(1, Ordering::Relaxed);
        p.files_done.fetch_add(1, Ordering::Relaxed);
        assert_eq!(p.files_done.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn test_download_progress_extract_tracking() {
        let p = DownloadProgress::new();
        p.extract_total.store(10, Ordering::Relaxed);
        p.extracting.store(true, Ordering::Relaxed);
        p.extract_done.store(5, Ordering::Relaxed);

        assert!(p.extracting.load(Ordering::Relaxed));
        assert_eq!(p.extract_done.load(Ordering::Relaxed), 5);
        assert_eq!(p.extract_total.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn test_download_progress_pack_tracking() {
        let p = DownloadProgress::new();
        p.pack_total.store(3, Ordering::Relaxed);
        p.pack_current.store(2, Ordering::Relaxed);
        assert_eq!(p.pack_current.load(Ordering::Relaxed), 2);
        assert_eq!(p.pack_total.load(Ordering::Relaxed), 3);
    }
}
