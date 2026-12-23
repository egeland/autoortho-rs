// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use iced::Task;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::oneshot;

use crate::ui::AutoOrthoApp;
use crate::ui::Message;
use crate::ui::state;

pub fn handle_refresh_available_regions(app: &mut AutoOrthoApp) -> Task<Message> {
    app.state.scenery.refreshing = true;
    app.state.scenery.status = Some("Fetching available regions...".to_string());

    let data_dir = app.state.scenery.data_dir.clone();
    let download_dir = app.state.scenery.download_dir.clone();
    let (tx, rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        let result =
            crate::scenery::orchestrator::fetch_regions_and_installed(&data_dir, &download_dir)
                .await;
        let _ = tx.send(result);
    });

    Task::perform(
        async { rx.await.unwrap_or(Err("Channel closed".into())) },
        |result| match result {
            Ok((regions, _installed)) => Message::RegionsLoaded(regions),
            Err(e) => Message::RegionsLoadFailed(e),
        },
    )
}

pub fn handle_regions_loaded(app: &mut AutoOrthoApp, regions: Vec<state::SceneryRegionInfo>) {
    app.state.scenery.refreshing = false;
    app.state.scenery.available_regions = regions;
    app.state.scenery.status = Some(format!(
        "Found {} regions available for download",
        app.state.scenery.available_regions.len()
    ));
    let packs = crate::scenery::installer::list_installed_packs(std::path::Path::new(
        &app.state.scenery.data_dir,
    ));
    app.state.scenery.installed_packs = packs
        .into_iter()
        .map(|p| state::InstalledPackInfo {
            id: p.id,
            name: p.name,
            version: p.ver,
        })
        .collect();
}

pub fn handle_regions_load_failed(app: &mut AutoOrthoApp, err: String) {
    app.state.scenery.refreshing = false;
    app.state.scenery.status = Some(format!("Error: {}", err));
}

/// bead-05b: warn-only pre-download space check. Free space must comfortably
/// hold the download plus extraction headroom (2x the zip estimate); below
/// that the status line gains a WARNING but the download proceeds (user
/// policy: warn, never block — eviction of materialized tiles risks
/// missing textures mid-flight).
pub fn download_space_warning(free: Option<u64>, estimated_bytes: u64) -> Option<String> {
    let free = free?;
    if estimated_bytes == 0 || free >= estimated_bytes * 2 {
        return None;
    }
    Some(format!(
        "WARNING: only {:.1} GiB free for a {:.1} GiB download — disk may fill",
        free as f64 / (1024.0 * 1024.0 * 1024.0),
        estimated_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    ))
}

pub fn handle_download_region(
    app: &mut AutoOrthoApp,
    region_id: String,
    packages: Vec<String>,
) -> Task<Message> {
    // Package filter: empty = whole region; otherwise only named packages
    // (sizes recomputed so the progress bar reflects the selection).
    let region_info = app
        .state
        .scenery
        .available_regions
        .iter()
        .find(|r| r.id == region_id)
        .cloned();
    let (total_bytes, files_total, pkg_names) = match &region_info {
        Some(r) if packages.is_empty() => (
            r.total_size_bytes,
            r.package_count as u32,
            r.packages
                .iter()
                .map(|p| p.filename.clone())
                .collect::<Vec<_>>(),
        ),
        Some(r) => {
            let selected: Vec<_> = r
                .packages
                .iter()
                .filter(|p| packages.iter().any(|n| n == &p.filename))
                .collect();
            (
                selected.iter().map(|p| p.size_bytes).sum(),
                selected.len() as u32,
                selected.iter().map(|p| p.filename.clone()).collect(),
            )
        }
        None => (0, 0, vec![]),
    };

    let cancel = tokio_util::sync::CancellationToken::new();
    let dl_state = state::DownloadState {
        cancel: cancel.clone(),
        bytes_downloaded: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        total_bytes,
        current_file: Arc::new(Mutex::new(String::new())),
        files_done: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        files_total,
        extract_files_done: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        extract_files_total: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        extracting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        pack_current: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        pack_total: Arc::new(std::sync::atomic::AtomicU32::new(0)),
    };
    app.state
        .scenery
        .downloading
        .insert(region_id.clone(), dl_state.clone());
    // bead-05b: warn (don't block) when free space can't hold the download
    // plus extraction headroom.
    let space_note = download_space_warning(
        crate::ui::helpers::available_space(&app.state.scenery.download_dir),
        total_bytes,
    );
    app.state.scenery.status = Some(match space_note {
        Some(w) => format!("Downloading {}... {w}", region_id),
        None => format!("Downloading {}...", region_id),
    });

    let download_dir = app.state.scenery.download_dir.clone();
    let data_dir = app.state.scenery.data_dir.clone();
    let rid = region_id.clone();
    let progress_bytes = dl_state.bytes_downloaded.clone();
    let progress_file = dl_state.current_file.clone();
    let progress_files_done = dl_state.files_done.clone();
    let (tx, rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        let result = crate::scenery::orchestrator::download_and_install_packages(
            &rid,
            &pkg_names,
            &download_dir,
            &data_dir,
            &crate::scenery::orchestrator::DownloadProgress {
                cancel,
                bytes_downloaded: progress_bytes,
                current_file: progress_file,
                files_done: progress_files_done,
                extract_done: dl_state.extract_files_done,
                extract_total: dl_state.extract_files_total,
                extracting: dl_state.extracting,
                pack_current: dl_state.pack_current,
                pack_total: dl_state.pack_total,
            },
        )
        .await;
        let _ = tx.send((rid, result));
    });

    Task::perform(
        async {
            rx.await
                .unwrap_or(("unknown".into(), Err("Channel closed".into())))
        },
        |(rid, result)| match result {
            Ok(msg) => Message::DownloadComplete(rid, msg),
            Err(e) => Message::DownloadFailed(rid, e),
        },
    )
}

pub fn handle_cancel_download(app: &mut AutoOrthoApp, region_id: String) {
    if let Some(dl) = app.state.scenery.downloading.get(&region_id) {
        dl.cancel.cancel();
    }
    app.state.scenery.status = Some(format!(
        "Cancelling {}... (partial files kept for resume)",
        region_id
    ));
}

pub fn handle_clean_region_downloads(app: &mut AutoOrthoApp, region_id: String) {
    let download_dir = std::path::Path::new(&app.state.scenery.download_dir);
    match crate::scenery::installer::clean_downloads(download_dir, &region_id) {
        Ok(bytes) => {
            if let Some(r) = app
                .state
                .scenery
                .available_regions
                .iter_mut()
                .find(|r| r.id == region_id)
            {
                r.has_partial_download = false;
            }
            app.state.scenery.status = Some(format!(
                "Cleaned {:.1} MB of downloads for {}",
                bytes as f64 / 1_048_576.0,
                region_id
            ));
        }
        Err(e) => {
            app.state.scenery.status = Some(format!("Clean failed: {}", e));
        }
    }
}

pub fn handle_uninstall_region(app: &mut AutoOrthoApp, region_id: String) {
    let data_dir = std::path::Path::new(&app.state.scenery.data_dir);
    match crate::scenery::installer::uninstall_region(&region_id, data_dir) {
        Ok(()) => {
            app.state.scenery.status = Some(format!("Uninstalled {}", region_id));
            let packs = crate::scenery::installer::list_installed_packs(data_dir);
            app.state.scenery.installed_packs = packs
                .into_iter()
                .map(|p| state::InstalledPackInfo {
                    id: p.id,
                    name: p.name,
                    version: p.ver,
                })
                .collect();
        }
        Err(e) => {
            app.state.scenery.status = Some(format!("Uninstall failed: {}", e));
        }
    }
}

pub fn handle_download_complete(app: &mut AutoOrthoApp, region_id: String, msg: String) {
    app.state.scenery.downloading.remove(&region_id);
    app.state.scenery.status = Some(msg.clone());
    // bead-05b: fresh footprint right after an install.
    app.state.scenery.footprint_checked = None;
    app.state.scenery.maybe_refresh_footprint();

    // Real-files backend wiring: junction the installed pack into Custom
    // Scenery + register it in scenery_packs.ini (the mount did this
    // implicitly; without it X-Plane never sees the installed pack).
    let xplane_dir = std::path::Path::new(&app.state.config.xplane_path);
    if !app.state.config.xplane_path.is_empty() {
        let data_scenery = crate::scenery::paths::scenery_data_dir(&app.state.config.cache_dir);
        match crate::scenery::orchestrator::link_region_into_xplane(
            &region_id,
            &data_scenery,
            xplane_dir,
        ) {
            Ok(link_msg) => {
                app.state.scenery.status = Some(format!("{msg}; {link_msg}"));
            }
            Err(e) => {
                app.state.scenery.status = Some(format!("{msg}; linking FAILED: {e}"));
            }
        }
    }

    let packs = crate::scenery::installer::list_installed_packs(std::path::Path::new(
        &app.state.scenery.data_dir,
    ));
    app.state.scenery.installed_packs = packs
        .into_iter()
        .map(|p| state::InstalledPackInfo {
            id: p.id,
            name: p.name,
            version: p.ver,
        })
        .collect();
}

/// Whole-pack placeholder coverage for an installed pack: hardlink one
/// master placeholder per ~1000 tiles so X-Plane never sees a missing DDS.
/// Runs in a blocking thread (1.3M .ter reads); completion via CoverPackDone.
pub fn handle_cover_pack(app: &mut AutoOrthoApp, region_id: String) -> Task<Message> {
    if app.state.scenery.covering.is_some() {
        return Task::none();
    }
    let pack_dir = crate::scenery::paths::scenery_data_dir(&app.state.config.cache_dir)
        .join("scenery")
        .join(format!("z_ao_{region_id}"));
    if !pack_dir.exists() {
        app.state.scenery.status =
            Some(format!("Installed pack not found: {}", pack_dir.display()));
        return Task::none();
    }
    app.state.scenery.covering = Some(region_id.clone());
    app.state.scenery.status = Some(format!(
        "Covering pack {region_id} with placeholders (this reads every .ter file; may take ~10-20 min)..."
    ));

    let rid = region_id.clone();
    Task::perform(
        async move {
            let joined = tokio::task::spawn_blocking(move || {
                crate::scenery::materialize::cover_pack_from_ter_files(&pack_dir)
            });
            match joined.await {
                Ok(Ok((linked, unparsed))) => (
                    rid,
                    Ok(format!(
                        "Linked {linked} placeholders ({unparsed} unparseable .ter)"
                    )),
                ),
                Ok(Err(e)) => (rid, Err(format!("cover failed: {e}"))),
                Err(e) => (rid, Err(format!("cover task failed: {e}"))),
            }
        },
        |(rid, result)| Message::CoverPackDone(rid, result),
    )
}

pub fn handle_cover_pack_done(
    app: &mut AutoOrthoApp,
    _region_id: String,
    result: Result<String, String>,
) {
    app.state.scenery.covering = None;
    match result {
        Ok(msg) => app.state.scenery.status = Some(msg),
        Err(e) => app.state.scenery.status = Some(format!("Error: {e}")),
    }
}

pub fn handle_package_filter_changed(app: &mut AutoOrthoApp, region_id: String, text: String) {
    app.state.scenery.package_filter = Some((region_id, text));
}

pub fn handle_download_failed(app: &mut AutoOrthoApp, region_id: String, err: String) {
    app.state.scenery.downloading.remove(&region_id);
    if err.contains("Cancelled") {
        if let Some(r) = app
            .state
            .scenery
            .available_regions
            .iter_mut()
            .find(|r| r.id == region_id)
        {
            r.has_partial_download = true;
        }
        app.state.scenery.status = Some(format!(
            "{} cancelled. Click Resume to continue, or Clean for a fresh start.",
            region_id
        ));
    } else {
        app.state.scenery.status = Some(format!("Error downloading {}: {}", region_id, err));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// bead-05b: warn-only pre-download space check. Warn when free space
    /// cannot comfortably hold the download plus extraction headroom (2x);
    /// unknown free space stays silent (doctor covers it).
    #[test]
    fn test_download_space_warning() {
        assert!(download_space_warning(None, 1000).is_none());
        assert!(download_space_warning(Some(5000), 1000).is_none());
        let w = download_space_warning(Some(1500), 1000).expect("warns under 2x headroom");
        assert!(w.contains("free"), "warning mentions free space: {w}");
    }

    #[test]
    fn test_download_space_warning_zero_estimate() {
        // Nothing selected -> nothing to warn about.
        assert!(download_space_warning(Some(10), 0).is_none());
    }

    fn fixture_regions() -> Vec<state::SceneryRegionInfo> {
        vec![state::SceneryRegionInfo {
            id: "na".into(),
            name: "North America".into(),
            version: "0.0.54".into(),
            package_count: 1,
            total_size_bytes: 2_000_000,
            has_partial_download: false,
            packages: vec![crate::ui::scenery_state::PackageInfo {
                filename: "z_na_08.zip".into(),
                size_bytes: 2_000_000,
            }],
        }]
    }

    /// bead-x91: suggestion message construction — all three lookup
    /// outcomes, no network needed.
    #[test]
    fn test_suggestion_result_message_found() {
        let msg = suggestion_result_message(
            Ok(Some(("na".into(), "z_na_08.zip".into()))),
            "+36-115.dsf",
            &fixture_regions(),
        );
        match msg {
            Message::RegionSuggested(Some(s), None) => {
                assert_eq!(s.region_id, "na");
                assert_eq!(s.package, "z_na_08.zip");
                assert_eq!(s.size_bytes, 2_000_000, "size from catalog");
            }
            other => panic!("expected suggestion, got {other:?}"),
        }
    }

    #[test]
    fn test_suggestion_result_message_no_coverage() {
        let msg = suggestion_result_message(Ok(None), "+90-179.dsf", &fixture_regions());
        match msg {
            Message::RegionSuggested(None, Some(err)) => {
                assert!(err.contains("+90-179.dsf"), "names the cell: {err}");
            }
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn test_suggestion_result_message_fetch_error() {
        let msg = suggestion_result_message(
            Err(crate::scenery::discovery::DiscoveryError::Http(
                "404".into(),
            )),
            "+36-115.dsf",
            &fixture_regions(),
        );
        match msg {
            Message::RegionSuggested(None, Some(err)) => {
                assert!(err.contains("404"), "surfaces the failure: {err}");
            }
            other => panic!("expected error, got {other:?}"),
        }
    }
}

/// bead-x91: pure construction of the suggestion result message —
/// lookup outcome + catalog -> Message (tested without network).
pub(crate) fn suggestion_result_message(
    result: Result<Option<(String, String)>, crate::scenery::discovery::DiscoveryError>,
    cell: &str,
    regions: &[state::SceneryRegionInfo],
) -> Message {
    match result {
        Ok(Some((region_id, package))) => {
            let size = regions
                .iter()
                .find(|r| r.id == region_id)
                .and_then(|r| r.packages.iter().find(|p| p.filename == package))
                .map(|p| p.size_bytes)
                .unwrap_or(0);
            Message::RegionSuggested(
                Some(state::RouteSuggestion {
                    region_id,
                    package,
                    size_bytes: size,
                }),
                None,
            )
        }
        Ok(None) => Message::RegionSuggested(
            None,
            Some(format!(
                "No catalog region covers {cell} — the departure may be outside \
                 available ortho coverage"
            )),
        ),
        Err(e) => Message::RegionSuggested(None, Some(format!("Tile list lookup failed: {e}"))),
    }
}

/// bead-x91: recommend the scenery package covering the SimBrief departure
/// airport's DSF cell. Probes the catalog source repo's per-region tile
/// lists (async); failures and no-coverage surface as `suggestion_error`.
pub fn handle_suggest_region(app: &mut AutoOrthoApp) -> Task<Message> {
    let Some(plan) = app.state.simbrief.flight_plan.clone() else {
        app.state.scenery.suggestion = None;
        app.state.scenery.suggestion_error =
            Some("Fetch a flight plan first (Flight Plan section on the Dashboard)".into());
        return Task::none();
    };
    let dep_pos = plan
        .fixes
        .iter()
        .find(|f| f.fix_type == "apt")
        .or_else(|| plan.fixes.first())
        .map(|f| (f.lat, f.lon));
    let Some((dep_lat, dep_lon)) = dep_pos else {
        app.state.scenery.suggestion = None;
        app.state.scenery.suggestion_error = Some("Flight plan has no fixes".into());
        return Task::none();
    };
    let region_ids: Vec<String> = app
        .state
        .scenery
        .available_regions
        .iter()
        .map(|r| r.id.clone())
        .collect();
    if region_ids.is_empty() {
        app.state.scenery.suggestion = None;
        app.state.scenery.suggestion_error = Some("Refresh the scenery catalog first".into());
        return Task::none();
    }

    app.state.scenery.suggesting = true;
    app.state.scenery.suggestion = None;
    app.state.scenery.suggestion_error = None;

    let regions = app.state.scenery.available_regions.clone();
    let (tx, rx) = oneshot::channel();
    let rt = app.runtime.clone();
    rt.spawn(async move {
        let cell = crate::scenery::discovery::dsf_cell_for(dep_lat, dep_lon);
        let result = crate::scenery::discovery::suggest_package_for_cell(&cell, &region_ids).await;
        let _ = tx.send(suggestion_result_message(result, &cell, &regions));
    });

    Task::perform(
        async {
            rx.await.unwrap_or(Message::RegionSuggested(
                None,
                Some("Channel closed".into()),
            ))
        },
        |m| m,
    )
}

/// bead-x91: apply the suggestion lookup result.
pub fn handle_region_suggested(
    app: &mut AutoOrthoApp,
    suggestion: Option<state::RouteSuggestion>,
    error: Option<String>,
) {
    app.state.scenery.suggesting = false;
    app.state.scenery.suggestion = suggestion;
    app.state.scenery.suggestion_error = error;
}
