// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Streamer daemon binary (phase 3, docs/adr/plugin-real-files-backend.md).
//!
//! Materializes real DDS tiles around the aircraft while X-Plane flies (no
//! mount running) and answers the gate plugin's readiness queries over UDP:
//! query `AOQ1\n` → reply `AOR1 <ready:0|1> <done> <total>\n`.
//!
//! Run:
//!   streamer --pack "<X-Plane>/Custom Scenery/yAutoOrtho_TEST" \
//!            --xplane 127.0.0.1:49000 --gate-bind 127.0.0.1:4390 \
//!            [--lat -33.94 --lon 151.18]   # departure area fallback

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use autoortho_lib::streamer::{
    GateStatus, WorkQueue, load_packs, run_worker, serve_queries, tile_is_materialized,
};
use autoortho_lib::tiles::tile_resolution::TileResolution;
use autoortho_lib::xplane::traits::FlightDataTracker;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // NOTE: no explicit tracing_log::LogTracer::init() here —
    // tracing-subscriber's default features already bridge the log facade,
    // and a second install panics with SetLoggerError (seen on Windows).
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut packs = Vec::new();
    let mut xplane: SocketAddr = "127.0.0.1:49000".parse().unwrap();
    let mut gate_bind: SocketAddr = "127.0.0.1:4390".parse().unwrap();
    let mut provider = "ARC".to_string();
    let mut lat: Option<f64> = None;
    let mut lon: Option<f64> = None;
    let mut ahead_km = 3.0f64;
    let mut ready_km = 1.0f64;

    // Support both "--opt value" and "--opt=value" (PowerShell quoting
    // makes the = form much easier to pass over ssh).
    let args = std::env::args().skip(1).flat_map(|a| {
        let a = a.to_string();
        match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => vec![k.to_string(), v.to_string()],
            _ => vec![a],
        }
    });
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--pack" => packs.push(PathBuf::from(args.next().expect("--pack value"))),
            "--xplane" => xplane = args.next().expect("--xplane value").parse()?,
            "--gate-bind" => gate_bind = args.next().expect("--gate-bind value").parse()?,
            "--provider" => provider = args.next().expect("--provider value"),
            "--lat" => lat = Some(args.next().expect("--lat value").parse()?),
            "--lon" => lon = Some(args.next().expect("--lon value").parse()?),
            "--ahead-km" => ahead_km = args.next().expect("--ahead-km value").parse()?,
            "--ready-km" => ready_km = args.next().expect("--ready-km value").parse()?,
            other => return Err(format!("unknown arg {other}").into()),
        }
    }
    if packs.is_empty() {
        return Err("no --pack given (at least one installed pack root)".into());
    }

    let pack_set = load_packs(&packs)?;
    println!(
        "streamer: {} pack tile definitions, gate on {gate_bind}, X-Plane at {xplane}",
        pack_set.entries.len()
    );

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // Shared telemetry: the worker consumes it, the gate status reads it.
    let tracker: Arc<dyn FlightDataTracker> =
        Arc::new(autoortho_lib::xplane::dataref::DatarefTracker::new());
    tokio::spawn(autoortho_lib::xplane::udp_loop::run_tracker(
        tracker.clone(),
        xplane,
        shutdown_rx.clone(),
    ));

    // Gate query server: readiness over the current packs + position
    // (live telemetry wins; primary area is the cold-start fallback).
    // Live aircraft position arrives as AOPOS datagrams from the gate
    // plugin (SDK position feed; RREF is broken on XP12.4.5-b1 — bead-2gq).
    let pos_store: autoortho_lib::streamer::PositionStore = Arc::new(std::sync::Mutex::new(None));

    let status_packs = pack_set.clone();
    let status_pos = pos_store.clone();
    let status_pos2 = pos_store.clone();
    let status_tracker = tracker.clone();
    let socket = Arc::new(tokio::net::UdpSocket::bind(gate_bind).await?);
    let server = tokio::spawn(serve_queries(
        socket,
        move || {
            // Plugin position wins, then RREF telemetry, then primary area.
            let packet = *status_pos.lock().unwrap();
            let center = packet.as_ref().map(|p| (p.lat, p.lon)).or_else(|| {
                let d = status_tracker.get_flight_data();
                (d.connected && d.data_valid)
                    .then_some((d.lat, d.lon))
                    .or_else(|| lat.zip(lon))
            });
            match center {
                Some(c) => {
                    let (track, gs) = packet
                        .map(|p| (f64::from(p.track_deg), f64::from(p.gs_mps)))
                        .unwrap_or((0.0, 0.0));
                    let look = (gs * 90.0).clamp(2.0, 80.0);
                    let path = autoortho_lib::streamer::path_ahead(c.0, c.1, track as f32, look);
                    let q = WorkQueue::new(&status_packs, c, &path, ready_km);
                    q.status(tile_is_materialized)
                }
                None => GateStatus {
                    ready: false,
                    done: 0,
                    total: 0,
                },
            }
        },
        move |bytes| {
            if let Some(pos) = autoortho_lib::streamer::parse_position(bytes) {
                info!(
                    "position update: ({:.4}, {:.4}) gs {:.0} m/s track {:.0}",
                    pos.lat, pos.lon, pos.gs_mps, pos.track_deg
                );
                *status_pos2.lock().unwrap() = Some(pos);
            }
        },
        shutdown_rx.clone(),
    ));

    // Materialization worker: position store (plugin feed) first, then the
    // primary area fallback until the first datagram arrives.
    let source: Arc<TileResolution> = Arc::new(
        autoortho_lib::scenery::materialize::production_source(&provider)?,
    );
    let worker = tokio::spawn(run_worker(
        source,
        pack_set,
        pos_store,
        lat.zip(lon),
        autoortho_lib::streamer::WorkerConfig {
            ahead_km,
            ready_km,
            move_threshold_km: 1.0, // recompute when the aircraft moves > 1 km
        },
        shutdown_rx.clone(),
    ));

    println!("streamer: running — Ctrl+C to stop");
    tokio::signal::ctrl_c().await.ok();
    println!("streamer: shutting down");
    shutdown_tx.send(true).ok();
    let _ = tokio::join!(server, worker);
    Ok(())
}
