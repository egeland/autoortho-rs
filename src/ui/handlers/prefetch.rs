// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use iced::Task;
use tokio::sync::oneshot;

use crate::ui::AutoOrthoApp;
use crate::ui::Message;

pub fn handle_prefetch_route(app: &mut AutoOrthoApp) -> Task<Message> {
    let Some(flight_plan) = app.state.simbrief.flight_plan.clone() else {
        app.state.prefetch.status = Some("No flight plan loaded".to_string());
        return Task::none();
    };

    // bead-5pr: unless auto-start is enabled, surface the cost estimate and
    // require confirmation before committing to the prefetch.
    if !app.state.config.flight.prefetch_auto_start {
        let tiles = crate::ui::generate_route_tiles(&flight_plan, &app.state.config).len() as u32;
        let est = crate::ui::prefetch_state::estimate_route_cost(tiles);
        // bead-v76: proactive disk-space check against the cache/pack volume.
        let free = crate::ui::helpers::available_space(&app.state.config.cache_dir);
        app.state.prefetch.pending_estimate_warning =
            crate::ui::prefetch_state::space_warning(est.disk_gb, free);
        app.state.prefetch.pending_estimate = Some(est);
        return Task::none();
    }

    start_prefetch(app, flight_plan)
}

/// Start a route prefetch (state setup + background task). Shared by the
/// auto-start path and the confirm-dialog path (bead-5pr).
fn start_prefetch(
    app: &mut AutoOrthoApp,
    flight_plan: crate::xplane::simbrief::FlightPlan,
) -> Task<Message> {
    let num_fixes = app.state.simbrief.fixes.len();
    app.state.prefetch.waypoint_progress.init(num_fixes);
    app.state.prefetch.waypoint_status =
        vec![crate::ui::state::WaypointPrefetchStatus::NotStarted; num_fixes];

    app.state.prefetch.running = true;
    app.state.prefetch.status = None;
    app.state.prefetch.completed = 0;
    app.state.prefetch.total = 0;

    let cancel = tokio_util::sync::CancellationToken::new();
    app.state.prefetch.cancel = Some(cancel.clone());

    let config = app.state.config.clone();
    let waypoint_progress = app.state.prefetch.waypoint_progress.clone();
    let (tx, rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        let result =
            crate::ui::prefetch_route_impl(&flight_plan, &config, &cancel, waypoint_progress).await;
        let _ = tx.send(result);
    });

    Task::perform(
        async { rx.await.unwrap_or(Err("Channel closed".into())) },
        |result| match result {
            Ok(msg) if msg.contains("cache 90") => Message::PrefetchCompleteCacheFull(msg),
            Ok(msg) => Message::PrefetchComplete(msg),
            Err(e) => Message::PrefetchFailed(e),
        },
    )
}

/// Confirm the pending cost estimate and start the prefetch (bead-5pr).
pub fn handle_confirm_prefetch_start(app: &mut AutoOrthoApp) -> Task<Message> {
    app.state.prefetch.pending_estimate = None;
    app.state.prefetch.pending_estimate_warning = None;
    match app.state.simbrief.flight_plan.clone() {
        Some(flight_plan) => start_prefetch(app, flight_plan),
        None => {
            app.state.prefetch.status = Some("No flight plan loaded".to_string());
            Task::none()
        }
    }
}

/// Dismiss the pending cost estimate without starting (bead-5pr).
pub fn handle_cancel_prefetch_start(app: &mut AutoOrthoApp) {
    app.state.prefetch.pending_estimate = None;
    app.state.prefetch.pending_estimate_warning = None;
}

pub fn handle_stop_prefetch(app: &mut AutoOrthoApp) {
    if let Some(cancel) = app.state.prefetch.cancel.take() {
        cancel.cancel();
    }
    app.state.prefetch.running = false;
    app.state.prefetch.status = Some("Prefetch cancelled".to_string());
}

pub fn handle_prefetch_progress(app: &mut AutoOrthoApp, completed: u32, total: u32) {
    app.state.prefetch.completed = completed;
    app.state.prefetch.total = total;
}

pub fn handle_prefetch_complete(app: &mut AutoOrthoApp, msg: String) {
    app.state.prefetch.running = false;
    app.state.prefetch.cancel = None;
    app.state.prefetch.status = Some(msg);
}

pub fn handle_prefetch_complete_cache_full(app: &mut AutoOrthoApp, msg: String) {
    app.state.prefetch.running = false;
    app.state.prefetch.cancel = None;
    app.state.prefetch.status = Some(msg);
}

pub fn handle_prefetch_failed(app: &mut AutoOrthoApp, err: String) {
    app.state.prefetch.running = false;
    app.state.prefetch.cancel = None;
    app.state.prefetch.status = Some(format!("Error: {}", err));
}
