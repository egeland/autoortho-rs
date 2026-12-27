// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use iced::Task;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

use crate::ui::AutoOrthoApp;
use crate::ui::Message;
use crate::ui::service_state::StreamerLive;
use crate::ui::state::ServiceStatus;

pub fn handle_start_services(app: &mut AutoOrthoApp) -> Task<Message> {
    app.state.services.web_server = ServiceStatus::Starting;
    app.state.services.xplane_tracker = ServiceStatus::Starting;
    app.state.clear_error();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    app.shutdown_tx = Some(shutdown_tx);

    let xplane_host = app.state.config.network.xplane_host.clone();
    let xplane_port = app.state.config.network.xplane_port;
    let config = app.state.config.clone();

    let (result_tx, result_rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        let result = crate::ui::start_all_services(
            crate::webui::WEB_UI_PORT,
            &xplane_host,
            xplane_port,
            config,
            shutdown_rx,
        )
        .await;
        let _ = result_tx.send(result);
    });

    Task::perform(
        async {
            result_rx
                .await
                .unwrap_or(Err("Runtime channel closed".into()))
        },
        |result| match result {
            Ok((url, tracker, tile_progress, dds_cache, stats)) => Message::ServicesStarted(
                url,
                Some(crate::xplane::Tracker(tracker)),
                tile_progress,
                dds_cache,
                stats,
            ),
            Err(e) => Message::ServicesFailed(e),
        },
    )
}

pub fn handle_stop_services(app: &mut AutoOrthoApp) {
    if let Some(tx) = app.shutdown_tx.take() {
        let _ = tx.send(true);
    }
    // The streamer rides the same stop: one button tears everything down.
    if let Some(tx) = app.streamer_tx.take() {
        let _ = tx.send(true);
    }
    app.state.services.web_server = ServiceStatus::Stopped;
    app.state.services.web_server_url = None;
    app.state.services.xplane_tracker = ServiceStatus::Stopped;
    app.state.services.stop_streamer();
}

pub fn handle_services_started(
    app: &mut AutoOrthoApp,
    url: String,
    tracker: Option<crate::xplane::Tracker>,
    tile_progress: std::sync::Arc<crate::ui::state::TileProgress>,
    dds_cache: Option<std::sync::Arc<parking_lot::Mutex<crate::pipeline::cache::DdsCache>>>,
    stats: std::sync::Arc<crate::stats::StatsStore>,
) {
    app.state.services.web_server = ServiceStatus::Running;
    app.state.services.web_server_url = Some(url);
    app.state.services.xplane_tracker = ServiceStatus::Running;
    app.state.tracker = tracker;
    app.state.tile_progress = tile_progress;
    app.state.dds_cache = dds_cache;
    app.state.stats = stats;
}

pub fn handle_services_failed(app: &mut AutoOrthoApp, err: String) {
    app.state.services.web_server = ServiceStatus::Error;
    app.state.services.xplane_tracker = ServiceStatus::Error;
    app.state.set_error(format!("Failed to start: {}", err));
}

// ---------------------------------------------------------------------------
// Streamer service (bead-wct): in-process `autoortho stream` semantics on the
// dashboard, driven by the [streaming] config section + discovered packs.
// ---------------------------------------------------------------------------

pub fn handle_start_streamer(app: &mut AutoOrthoApp) -> Task<Message> {
    app.state.services.set_streamer(ServiceStatus::Starting);
    app.state.clear_error();

    let config = app.state.config.clone();
    let stream = config.streaming.clone();

    let packs = crate::streamer::installed_pack_roots(&config.cache_dir);
    if packs.is_empty() {
        app.state.services.set_streamer(ServiceStatus::Error);
        app.state.set_error(
            "No installed packs to stream — install scenery first (Scenery screen).".into(),
        );
        return Task::none();
    }

    let gate_bind = match stream.gate_bind.parse::<SocketAddr>() {
        Ok(addr) => addr,
        Err(e) => {
            app.state.services.set_streamer(ServiceStatus::Error);
            app.state.set_error(format!(
                "Invalid streaming.gate_bind \"{}\": {}",
                stream.gate_bind, e
            ));
            return Task::none();
        }
    };
    let xplane = match format!(
        "{}:{}",
        config.network.xplane_host, config.network.xplane_port
    )
    .parse::<SocketAddr>()
    {
        Ok(addr) => addr,
        Err(e) => {
            app.state.services.set_streamer(ServiceStatus::Error);
            app.state
                .set_error(format!("Invalid X-Plane address in network config: {}", e));
            return Task::none();
        }
    };

    let stream_cfg = crate::streamer::StreamConfig {
        packs,
        xplane,
        gate_bind,
        provider: config.tile.provider.clone(),
        fallback: stream.fallback_lat.zip(stream.fallback_lon),
        ahead_km: stream.ahead_km,
        ready_km: stream.ready_km,
        move_threshold_km: stream.move_threshold_km,
        ahead_lateral_km: stream.ahead_lateral_km,
        simbrief_user_id: config.flight.simbrief_user_id.clone(),
        // bead-ntj: share the GUI disk cache so streamer tiles persist and
        // route-prefetch entries are reused instead of re-downloaded.
        dds_cache: crate::app_context::AppContext::new_cache(&config),
        // bead-0x4: configurable fill rate from [streaming].tile_rate_per_second.
        tile_rate: Some(stream.tile_rate_per_second),
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    app.streamer_tx = Some(shutdown_tx);

    // Bridge the plugin SDK position feed into the GUI/webui tracker
    // (bead-2gq). None when services haven't started yet — the streamer
    // then runs without the bridge until services start.
    let telemetry = app.state.tracker.as_ref().map(|t| t.0.clone());

    let (result_tx, result_rx) = oneshot::channel();
    let rt = app.runtime.clone();

    rt.spawn(async move {
        match crate::streamer::start_service(stream_cfg, shutdown_rx, telemetry).await {
            Ok(svc) => {
                let gate_addr = svc.gate_addr;
                let pos = svc.pos_store.clone();
                let latest: Arc<parking_lot::Mutex<Option<crate::streamer::GateStatus>>> =
                    Arc::new(parking_lot::Mutex::new(None));
                let _ = result_tx.send(Ok((gate_addr, pos, latest)));
                svc.join().await;
            }
            Err(e) => {
                let _ = result_tx.send(Err(e));
            }
        }
    });

    Task::perform(
        async {
            result_rx
                .await
                .unwrap_or(Err("Runtime channel closed".into()))
        },
        |result| match result {
            Ok((gate_addr, pos, latest)) => Message::StreamerStarted(gate_addr, pos, latest),
            Err(e) => Message::StreamerFailed(e),
        },
    )
}

/// 1 Hz local gate query — the same AOQ1/AOR1 exchange the gate plugin does —
/// so the dashboard shows live queue state and notices a dead streamer.
async fn poll_gate(
    gate_addr: SocketAddr,
    latest: Arc<parking_lot::Mutex<Option<crate::streamer::GateStatus>>>,
    health: Arc<parking_lot::Mutex<Option<crate::tiles::provider::ProviderHealth>>>,
    shutdown: watch::Receiver<bool>,
) {
    let socket = match tokio::net::UdpSocket::bind("127.0.0.1:0").await {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut buf = [0u8; 64];
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if *shutdown.borrow() {
            break;
        }
        // Ask the gate like the plugin does; no reply (streamer dead) clears
        // the snapshot so the row shows nothing rather than stale numbers.
        if socket
            .send_to(crate::streamer::GATE_QUERY_PACKET, gate_addr)
            .await
            .is_err()
        {
            *latest.lock() = None;
            *health.lock() = None;
            continue;
        }
        let reply =
            tokio::time::timeout(std::time::Duration::from_millis(500), socket.recv(&mut buf))
                .await
                .ok()
                .and_then(|r| r.ok())
                .and_then(|n| crate::streamer::parse_reply(&buf[..n]));
        *latest.lock() = reply;
        // Provider failover health (bead-1wm): AOQ2 -> AOR2. Silence leaves
        // health None and the row hides the provider part.
        if socket
            .send_to(crate::streamer::GATE_HEALTH_QUERY_PACKET, gate_addr)
            .await
            .is_err()
        {
            continue;
        }
        let hreply =
            tokio::time::timeout(std::time::Duration::from_millis(500), socket.recv(&mut buf))
                .await
                .ok()
                .and_then(|r| r.ok())
                .and_then(|n| crate::streamer::parse_health_reply(&buf[..n]));
        *health.lock() = hreply;
    }
}

pub fn handle_stop_streamer(app: &mut AutoOrthoApp) {
    if let Some(tx) = app.streamer_tx.take() {
        let _ = tx.send(true);
    }
    app.state.services.stop_streamer();
}

pub fn handle_streamer_started(
    app: &mut AutoOrthoApp,
    gate_addr: SocketAddr,
    pos: crate::streamer::PositionStore,
    latest: Arc<parking_lot::Mutex<Option<crate::streamer::GateStatus>>>,
) {
    // Stopped while starting: the service is already shutting down — don't
    // resurrect its UI state.
    let Some(tx) = app.streamer_tx.as_ref() else {
        return;
    };
    app.state.services.set_streamer(ServiceStatus::Running);
    let health: Arc<parking_lot::Mutex<Option<crate::tiles::provider::ProviderHealth>>> =
        Arc::new(parking_lot::Mutex::new(None));
    app.state.services.streamer_live = Some(StreamerLive {
        gate_addr,
        pos,
        latest: latest.clone(),
        health: health.clone(),
    });
    // The status poller stops when the streamer's shutdown channel fires.
    let rx = tx.subscribe();
    let rt = app.runtime.clone();
    rt.spawn(async move {
        poll_gate(gate_addr, latest, health, rx).await;
    });
}

pub fn handle_streamer_failed(app: &mut AutoOrthoApp, err: String) {
    app.state.services.set_streamer(ServiceStatus::Error);
    app.state.services.streamer_live = None;
    app.state.set_error(format!("Streamer failed: {}", err));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn poll_gate_picks_up_live_gate_status() {
        // The dashboard row must reflect what the real gate server answers —
        // poll_gate, parse_reply and the streamer protocol have to stay
        // aligned or the UI silently shows nothing (bead-wct).
        use crate::streamer::{StreamConfig, start_service};
        let dir = std::env::temp_dir().join(format!("ao-poll-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let svc = start_service(
            StreamConfig {
                packs: vec![dir.clone()], // no terrain/ -> zero pack tiles
                xplane: "127.0.0.1:14901".parse().unwrap(),
                gate_bind: "127.0.0.1:0".parse().unwrap(),
                provider: "ARC".into(),
                fallback: Some((-33.94, 151.18)),
                ahead_km: 3.0,
                ready_km: 1.0,
                move_threshold_km: 1.0,
                ahead_lateral_km: 0.0,
                simbrief_user_id: "".into(),
                dds_cache: None,
                tile_rate: None,
            },
            shutdown_rx,
            None,
        )
        .await
        .unwrap();

        let latest: Arc<parking_lot::Mutex<Option<crate::streamer::GateStatus>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let health: Arc<parking_lot::Mutex<Option<crate::tiles::provider::ProviderHealth>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let (poll_tx, poll_rx) = tokio::sync::watch::channel(false);
        let poller = tokio::spawn(poll_gate(
            svc.gate_addr,
            latest.clone(),
            health.clone(),
            poll_rx,
        ));

        // First poll lands within ~1s: position known, empty pack -> ready
        // with nothing pending (matches the AOR1 1 0 0 contract).
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if latest.lock().is_some() && health.lock().is_some() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "poller never produced a gate snapshot or health reply"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let st = *latest.lock();
        assert_eq!(
            st,
            Some(crate::streamer::GateStatus {
                ready: true,
                done: 0,
                total: 0
            })
        );
        // The real service wraps its provider in failover (bead-p8y), so the
        // health poll must land with the configured primary id (bead-1wm).
        let h = health.lock().clone().expect("health reply");
        assert_eq!(h.primary_id, "ARC");
        assert!(!h.demoted);

        poll_tx.send(true).unwrap();
        poller.await.unwrap();
        shutdown_tx.send(true).unwrap();
        svc.join().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// bead-iut: "Prepare for flight" — start services and streamer in one go.
/// Idempotent: components already running are left alone. Failures surface
/// through the existing per-component error paths (fail loud).
pub fn handle_prepare_for_flight(app: &mut AutoOrthoApp) -> Task<Message> {
    let mut tasks = Vec::new();
    if !app.state.any_service_running() {
        tasks.push(handle_start_services(app));
    }
    if app.state.services.streamer != ServiceStatus::Running {
        tasks.push(handle_start_streamer(app));
    }
    Task::batch(tasks)
}
