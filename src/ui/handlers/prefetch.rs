// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use iced::Task;
use tokio::sync::oneshot;

use crate::scenery::materialize::LatLonBox;
use crate::ui::AutoOrthoApp;
use crate::ui::Message;

/// Geographic box around (lat, lon) with the given radius in km.
pub fn box_around(lat: f64, lon: f64, radius_km: f64) -> LatLonBox {
    let dlat = radius_km / 111.32;
    let dlon = radius_km / (111.32 * lat.to_radians().cos().max(0.01));
    (lat - dlat, lon - dlon, lat + dlat, lon + dlon)
}

/// Corridor boxes for a flight plan: one box per fix with the route
/// prefetch radius (bead-p5y: route prefetch materializes into packs,
/// same mechanism as airport prefetch).
fn route_boxes(plan: &crate::xplane::simbrief::FlightPlan, radius_km: f64) -> Vec<LatLonBox> {
    plan.fixes
        .iter()
        .map(|f| box_around(f.lat, f.lon, radius_km))
        .collect()
}

/// Load the installed packs' tile lists (empty when nothing is installed).
fn installed_entries(
    cache_dir: &str,
) -> Vec<(std::path::PathBuf, crate::scenery::materialize::PackTile)> {
    let roots = crate::streamer::installed_pack_roots(cache_dir);
    crate::streamer::load_packs(&roots)
        .map(|set| set.entries)
        .unwrap_or_default()
}

fn stage_or_start(app: &mut AutoOrthoApp, boxes: Vec<LatLonBox>) -> Task<Message> {
    // bead-5pr: unless auto-start is enabled, surface the cost estimate and
    // require confirmation before committing to the prefetch. The count is
    // the REAL number of pack tiles the run would materialize (bead-p5y —
    // no more static per-tile guesses on a wrong grid).
    if !app.state.config.flight.prefetch_auto_start {
        let entries = installed_entries(&app.state.config.cache_dir);
        let tiles = crate::scenery::materialize::count_prefetch_tiles(&entries, &boxes) as u32;
        let est = crate::ui::prefetch_state::estimate_route_cost(tiles);
        // bead-v76: proactive disk-space check against the cache/pack volume.
        let free = crate::ui::helpers::available_space(&app.state.config.cache_dir);
        app.state.prefetch.pending_estimate_warning =
            crate::ui::prefetch_state::space_warning(est.disk_gb, free);
        app.state.prefetch.pending_estimate = Some(est);
        app.state.prefetch.pending_boxes = Some(boxes);
        return Task::none();
    }

    start_prefetch(app, boxes)
}

pub fn handle_prefetch_route(app: &mut AutoOrthoApp) -> Task<Message> {
    let Some(flight_plan) = app.state.simbrief.flight_plan.clone() else {
        app.state.prefetch.status = Some("No flight plan loaded".to_string());
        return Task::none();
    };

    let radius_km = app.state.config.flight.route_prefetch_radius_nm as f64 * 1.852;
    let boxes = route_boxes(&flight_plan, radius_km);
    stage_or_start(app, boxes)
}

/// Prefetch imagery around a user-entered departure airport (bead-ih9,
/// re-pointed at pack materialization by bead-p5y). Resolves the ICAO code
/// via the bundled offline table and materializes ONE box around it into
/// the installed packs — real DDS files X-Plane reads directly.
pub fn handle_prefetch_airport(app: &mut AutoOrthoApp) -> Task<Message> {
    let code = app.state.prefetch.airport_code.trim().to_uppercase();
    if code.is_empty() {
        app.state.prefetch.status = Some("Enter an airport code first".to_string());
        return Task::none();
    }
    let Some((lat, lon)) = crate::airports::lookup(&code) else {
        app.state.prefetch.status = Some(format!("Unknown airport code: {code}"));
        return Task::none();
    };

    let radius_km = app.state.config.flight.airport_prefetch_radius_km;
    stage_or_start(app, vec![box_around(lat, lon, radius_km)])
}

/// Start a pack prefetch (state setup + background task). Shared by the
/// auto-start path and the confirm-dialog path (bead-5pr).
fn start_prefetch(app: &mut AutoOrthoApp, boxes: Vec<LatLonBox>) -> Task<Message> {
    app.state.prefetch.running = true;
    app.state.prefetch.started = Some(std::time::Instant::now());
    app.state.prefetch.status = None;
    app.state.prefetch.completed = 0;
    app.state.prefetch.total = 0;

    let cancel = tokio_util::sync::CancellationToken::new();
    app.state.prefetch.cancel = Some(cancel.clone());

    // Tile progress shared with the Tick sync (dashboard "Pre-caching X/Y").
    let progress = std::sync::Arc::new((
        std::sync::atomic::AtomicU64::new(0),
        std::sync::atomic::AtomicU64::new(0),
    ));
    app.state.prefetch.pack_progress = Some(progress.clone());

    let config = app.state.config.clone();
    let (tx, rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        let result = run_pack_prefetch(&config, &boxes, &cancel, progress).await;
        let _ = tx.send(result);
    });

    Task::perform(
        async { rx.await.unwrap_or(Err("Channel closed".into())) },
        |result| match result {
            Ok(msg) => Message::PrefetchComplete(msg),
            Err(e) => Message::PrefetchFailed(e),
        },
    )
}

/// Materialize the boxes into the installed packs. No DdsCache writes —
/// pack files are the canonical store (bead-p5y).
async fn run_pack_prefetch(
    config: &crate::config::AutoOrthoConfig,
    boxes: &[LatLonBox],
    cancel: &tokio_util::sync::CancellationToken,
    progress: std::sync::Arc<(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU64)>,
) -> Result<String, String> {
    use crate::scenery::materialize::{prefetch_packs, production_source};

    let roots = crate::streamer::installed_pack_roots(&config.cache_dir);
    if roots.is_empty() {
        return Ok("No installed scenery packs — nothing to prefetch".into());
    }
    let packs = crate::streamer::load_packs(&roots).map_err(|e| e.to_string())?;
    if packs.entries.is_empty() {
        return Ok("Installed packs contain no terrain tiles".into());
    }

    let rate = config.network.rate_limit.requests_per_second;
    let source = production_source(&config.tile.provider, None, Some(rate))?;

    let (done, total) = (&progress.0, &progress.1);
    let summary = prefetch_packs(&source, &packs.entries, boxes, cancel, |tick| {
        done.store(tick.done as u64, std::sync::atomic::Ordering::Relaxed);
        total.store(tick.total as u64, std::sync::atomic::Ordering::Relaxed);
    })
    .await;

    if cancel.is_cancelled() {
        // User pressed Stop — a clean outcome, not an error.
        return Ok("Prefetch cancelled".to_string());
    }
    Ok(format!(
        "Prefetched {}/{} tiles ({} already present, {} failed)",
        summary.materialized + summary.skipped_existing,
        summary.total,
        summary.skipped_existing,
        summary.failed.len()
    ))
}

/// Confirm the pending cost estimate and start the prefetch (bead-5pr).
pub fn handle_confirm_prefetch_start(app: &mut AutoOrthoApp) -> Task<Message> {
    app.state.prefetch.pending_estimate = None;
    app.state.prefetch.pending_estimate_warning = None;
    // bead-p5y: confirm runs the STAGED boxes (route corridor or airport
    // area) — never re-derives anything from state.
    match app.state.prefetch.pending_boxes.take() {
        Some(boxes) => start_prefetch(app, boxes),
        None => {
            app.state.prefetch.status = Some("No prefetch staged".to_string());
            Task::none()
        }
    }
}

/// Dismiss the pending cost estimate without starting (bead-5pr).
pub fn handle_cancel_prefetch_start(app: &mut AutoOrthoApp) {
    app.state.prefetch.pending_estimate = None;
    app.state.prefetch.pending_estimate_warning = None;
    app.state.prefetch.pending_boxes = None;
}

/// Store the user-entered departure airport code (bead-ih9).
pub fn set_prefetch_airport_code(state: &mut crate::ui::state::AppState, code: String) {
    state.prefetch.airport_code = code;
}

pub fn handle_stop_prefetch(app: &mut AutoOrthoApp) {
    if let Some(cancel) = app.state.prefetch.cancel.take() {
        cancel.cancel();
    }
    app.state.prefetch.running = false;
    app.state.prefetch.started = None;
    app.state.prefetch.status = Some("Prefetch cancelled".to_string());
}

pub fn handle_prefetch_complete(app: &mut AutoOrthoApp, msg: String) {
    app.state.prefetch.running = false;
    app.state.prefetch.started = None;
    app.state.prefetch.cancel = None;
    app.state.prefetch.pack_progress = None;
    app.state.prefetch.status = Some(msg);
}

pub fn handle_prefetch_failed(app: &mut AutoOrthoApp, err: String) {
    app.state.prefetch.running = false;
    app.state.prefetch.started = None;
    app.state.prefetch.cancel = None;
    app.state.prefetch.pack_progress = None;
    app.state.prefetch.status = Some(format!("Error: {}", err));
}
