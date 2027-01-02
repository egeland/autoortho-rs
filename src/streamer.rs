// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Streamer daemon (phase 3 of docs/adr/plugin-real-files-backend.md):
//! materializes real DDS tiles around the aircraft while X-Plane flies, and
//! answers the gate plugin's readiness queries over UDP.
//!
//! Protocol (mirrors `tools/xplane-plugin/src/gate.rs`): query `AOQ1\n`,
//! reply `AOR1 <ready:0|1> <done> <total>\n`. A second query `AOQ2\n`
//! (bead-1wm) replies `AOR2 <primary_id> <demoted:0|1> <remaining_secs|->
//! <consec_fails> <rate_hits>\n` with provider failover health. Any other
//! datagram is ignored (the plugin treats garbage as silence and fails safe).
//!
//! Readiness: every pack tile within `ready_km` of the aircraft position is
//! materialized. Until the tracker reports a valid position, a primary area
//! (e.g. the departure airport, given on the CLI) is used instead so the
//! cold-start gate can open without X-Plane telemetry.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::scenery::materialize::{
    PackTile, TileSource, materialize_path, production_source, tile_overlaps_box,
};
use crate::tiles::provider::ProviderHealth;
use crate::tiles::tile_resolution::TileResolution;
use crate::xplane::dataref::DatarefTracker;
use crate::xplane::simbrief::{FlightPlan, fetch_flight_plan};
use crate::xplane::traits::FlightDataTracker;

/// Gate query packet, byte-identical to tools/xplane-plugin gate.rs QUERY_PACKET.
pub const GATE_QUERY_PACKET: &[u8; 5] = b"AOQ1\n";

/// Gate health query packet (bead-1wm): asks the daemon for provider
/// failover health. Additive to AOQ1 — the gate plugin never sends it.
pub const GATE_HEALTH_QUERY_PACKET: &[u8; 5] = b"AOQ2\n";

/// Geographic box: (south, west, north, east) in degrees.
pub type LatLonBox = (f64, f64, f64, f64);

/// Kilometers per degree of latitude (good enough for box math).
const KM_PER_DEG_LAT: f64 = 111.32;

/// Bounding box of `radius_km` around (lat, lon).
pub fn position_box(lat: f64, lon: f64, radius_km: f64) -> LatLonBox {
    let dlat = radius_km / KM_PER_DEG_LAT;
    let dlon = radius_km / (KM_PER_DEG_LAT * lat.to_radians().cos().max(0.01));
    (lat - dlat, lon - dlon, lat + dlat, lon + dlon)
}

/// Tiles from every configured pack, remembering which pack each came from.
#[derive(Debug, Default, Clone)]
pub struct PackSet {
    pub entries: Vec<(PathBuf, PackTile)>,
}

/// Load tile lists from pack roots (missing `terrain/` is skipped — a pack
/// without tiles has nothing to materialize).
pub fn load_packs(roots: &[PathBuf]) -> std::io::Result<PackSet> {
    let mut set = PackSet::default();
    for root in roots {
        let tiles = crate::scenery::materialize::pack_tiles(root)?;
        if tiles.is_empty() {
            debug!("no tiles in {} (missing or empty terrain/)", root.display());
            continue;
        }
        info!("{}: {} tiles", root.display(), tiles.len());
        set.entries
            .extend(tiles.into_iter().map(|t| (root.clone(), t)));
    }
    Ok(set)
}

/// Roots of installed region packs: for every `<id>_info.json` under
/// `<cache_dir>/scenery/z_autoortho`, the pack dir `<data>/scenery/z_ao_<id>`
/// (only those that exist). Shared pack discovery for `autoortho stream`
/// without `--pack` and the GUI streaming toggle (bead-h3w).
pub fn installed_pack_roots(cache_dir: &str) -> Vec<PathBuf> {
    let data_dir = crate::scenery::paths::scenery_data_dir(cache_dir);
    crate::scenery::installer::list_installed_packs(&data_dir)
        .into_iter()
        .map(|info| data_dir.join("scenery").join(format!("z_ao_{}", info.id)))
        .filter(|p| p.exists())
        .collect()
}

impl PackSet {
    /// Tiles overlapping the box.
    pub fn tiles_in_box(&self, bbox: &LatLonBox) -> Vec<(PathBuf, PackTile)> {
        self.entries
            .iter()
            .filter(|(_, t)| tile_overlaps_box(t, bbox))
            .cloned()
            .collect()
    }
}

/// Is this tile already materialized with REAL imagery (non-empty DDS on
/// disk, not a placeholder)?
pub fn tile_is_materialized(pack_root: &Path, tile: &PackTile) -> bool {
    materialize_path(pack_root, tile.row, tile.col, "BI", tile.zoom)
        .ok()
        .filter(|p| !crate::scenery::materialize::is_placeholder(p))
        .and_then(|p| std::fs::metadata(&p).ok())
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

/// Snapshot the gate plugin asks about with each query.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct GateStatus {
    pub ready: bool,
    pub done: u32,
    pub total: u32,
}

/// Work queue for one center point: the tiles to materialize, ordered
/// nearest-first, and the readiness radius.
#[derive(Debug)]
pub struct WorkQueue {
    /// (pack_root, tile) pairs still to check/materialize, nearest first.
    pending: Vec<(PathBuf, PackTile)>,
    total: usize,
    center: (f64, f64),
    ready_box: LatLonBox,
}

impl WorkQueue {
    /// Build a queue for the aircraft's path ahead: candidates = pack tiles
    /// within `ahead_km` of the path, ordered by distance to the path (most
    /// urgent first — orthostudio-xp's rings model). Tiles beyond their
    /// zoom's sharp-read ring (ZL18 > 20 km, ZL16 > 81 km — X-Plane only
    /// reads <= 512 px there and the placeholder already exceeds that) are
    /// excluded: fetching them wastes the throttled bandwidth.
    pub fn new(
        packs: &PackSet,
        center: (f64, f64),
        path: &[(f64, f64)],
        ready_km: f64,
        lateral_km: f64,
    ) -> Self {
        let mut full_path = vec![center];
        full_path.extend_from_slice(path);
        // Candidate box: bounding box of the path, grown by the widest ring.
        let (mut s, mut w, mut n, mut e) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (la, lo) in &full_path {
            s = s.min(*la);
            n = n.max(*la);
            w = w.min(*lo);
            e = e.max(*lo);
        }
        let margin_deg = AHEAD_LOOK_KM / KM_PER_DEG_LAT;
        // bead-1cu: lateral corridor width around the path; 0 keeps the
        // historical bbox so side blocks outside it stay placeholder.
        let lateral_deg = lateral_km / (KM_PER_DEG_LAT * center.0.to_radians().cos().max(0.01));
        let bbox: LatLonBox = (
            s - margin_deg,
            w - margin_deg / 2.0 - lateral_deg,
            n + margin_deg,
            e + margin_deg / 2.0 + lateral_deg,
        );
        let mut pending: Vec<(PathBuf, PackTile)> = packs
            .tiles_in_box(&bbox)
            .into_iter()
            .filter(|(_, t)| {
                let ring = if t.zoom >= 18 { 20.0 } else { 81.0 };
                dist_to_path_km(tile_center_lat(t), tile_center_lon(t), &full_path) <= ring
            })
            .collect();
        pending.sort_by(|a, b| {
            let da = dist_to_path_km(tile_center_lat(&a.1), tile_center_lon(&a.1), &full_path);
            let db = dist_to_path_km(tile_center_lat(&b.1), tile_center_lon(&b.1), &full_path);
            tile_urgency(da, a.1.zoom)
                .partial_cmp(&tile_urgency(db, b.1.zoom))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total = pending.len();
        Self {
            pending,
            total,
            center,
            ready_box: position_box(center.0, center.1, ready_km),
        }
    }

    pub fn center(&self) -> (f64, f64) {
        self.center
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn remaining(&self) -> usize {
        self.pending.len()
    }

    /// Pop the next tile that is inside the readiness box (nearest-first).
    /// Returns None when nothing pending is inside it. The caller decides
    /// what to do with tiles outside the readiness box (materialize later,
    /// when the readiness zone is clear).
    pub fn next_in_ready_zone(&self) -> Option<(PathBuf, PackTile)> {
        self.pending
            .iter()
            .find(|(_, t)| tile_overlaps_box(t, &self.ready_box))
            .cloned()
    }

    /// Up to `limit` tiles to materialize this tick: ready-zone exclusive
    /// while the zone is non-empty (bead-jpv — ahead tiles must not share
    /// the rate limiter with work X-Plane is blocked on), else the ahead
    /// queue in urgency order. The pre-h4x worker popped ONE ready-zone tile
    /// per tick and never reached the ahead queue, so imagery trailed the
    /// aircraft at speed.
    pub fn next_batch(&self, limit: usize) -> Vec<(PathBuf, PackTile)> {
        let mut ready = Vec::new();
        let mut ahead = Vec::new();
        for (p, t) in &self.pending {
            if tile_overlaps_box(t, &self.ready_box) {
                ready.push((p.clone(), *t));
            } else {
                ahead.push((p.clone(), *t));
            }
        }
        // bead-jpv: ready-exclusive — ahead tiles wait until the ready zone
        // clears so they never share the rate limiter with work X-Plane is
        // blocked on (OrthoStreamXP FetchPriority rule).
        if !ready.is_empty() {
            ready.truncate(limit);
            return ready;
        }
        ahead.truncate(limit);
        ahead
    }

    /// Remove a tile from the queue (after materializing or skipping).
    pub fn remove(&mut self, pack_root: &Path, tile: &PackTile) {
        self.pending.retain(|(p, t)| !(p == pack_root && t == tile));
    }

    /// Gates for the plugin: ready = nothing pending within ready_km.
    /// `done` counts processed tiles PLUS tiles already filled on disk that
    /// are still in the queue: the gate status closure builds a FRESH queue
    /// per query (bead-swv), so removal-based counting alone would report 0
    /// forever even while the worker materializes.
    pub fn status(&self, materialized_pred: impl Fn(&Path, &PackTile) -> bool) -> GateStatus {
        let ready = !self
            .pending
            .iter()
            .any(|(p, t)| tile_overlaps_box(t, &self.ready_box) && !materialized_pred(p, t));
        let processed = self.total - self.remaining();
        let filled = self
            .pending
            .iter()
            .filter(|(p, t)| materialized_pred(p, t))
            .count();
        GateStatus {
            ready,
            done: processed as u32 + filled as u32,
            total: self.total as u32,
        }
    }
}

fn tile_center(tile: &PackTile) -> (f64, f64) {
    // Block centre, not corner-tile centre: the .ter name is the NW corner
    // of a 16×16 provider-tile block (see materialize::pack_tile_bounds).
    match crate::scenery::materialize::pack_tile_bounds(tile) {
        Ok((north, west, south, east)) => ((north + south) / 2.0, (west + east) / 2.0),
        Err(_) => (f64::MAX, f64::MAX),
    }
}

fn tile_center_lat(t: &PackTile) -> f64 {
    tile_center(t).0
}

fn tile_center_lon(t: &PackTile) -> f64 {
    tile_center(t).1
}

/// Urgency sort key for the work queue (bead-h4x): inside the sharp-read
/// ring (~20 km) X-Plane samples z18, so a z16 tile there is fallback-only
/// and sorts after z18 at equal distance. Everything else keeps plain
/// distance order within its tier.
fn tile_urgency(dist_km: f64, zoom: u32) -> (u8, f64) {
    let tier = if dist_km <= SHARP_READ_RING_KM && zoom >= 18 {
        0
    } else {
        1
    };
    (tier, dist_km)
}

/// X-Plane only reads z18 sharply inside this ring; beyond it z16 (upscaled
/// placeholder) is what shows. Matches the ring filter in WorkQueue::new.
const SHARP_READ_RING_KM: f64 = 20.0;

/// Look-ahead horizon for the path: ~90 s of flight, capped by the farthest
/// ring X-Plane reads anything sharp at.
const AHEAD_LOOK_KM: f64 = 80.0;

/// Knobs for the materialization worker.
#[derive(Debug, Clone, Copy)]
pub struct WorkerConfig {
    /// Candidates this far from the path ahead.
    pub ahead_km: f64,
    /// Readiness radius (gate opens when this zone is real).
    pub ready_km: f64,
    /// Recompute the queue when the aircraft moves this far.
    pub move_threshold_km: f64,
    /// Lateral corridor width around the ahead path (bead-1cu); 0 = old bbox.
    pub lateral_km: f64,
}

/// The aircraft's latest state, shared between the gate socket reader and
/// the materialization worker. None until the plugin's first AOPOS datagram.
pub type PositionStore = Arc<std::sync::Mutex<Option<PosPacket>>>;

/// Read (lat, lon) from the store, falling back to `fallback` (the primary
/// area) until the first datagram arrives.
pub fn stored_position(store: &PositionStore, fallback: Option<(f64, f64)>) -> Option<(f64, f64)> {
    match store.lock().ok().and_then(|s| *s) {
        Some(p) => Some((p.lat, p.lon)),
        None => fallback,
    }
}

/// Parse a gate query reply (`AOR1 <ready:0|1> <done> <total>`); None for
/// anything else. Client-side counterpart of `encode_reply`, used by the
/// GUI status poller (bead-wct).
pub fn parse_reply(bytes: &[u8]) -> Option<GateStatus> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut parts = text.split_ascii_whitespace();
    if parts.next()? != "AOR1" {
        return None;
    }
    let ready = parts.next()? == "1";
    let done = parts.next()?.parse().ok()?;
    let total = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(GateStatus { ready, done, total })
}

/// Gate query reply line: `AOR1 <ready:0|1> <done> <total>`.
pub fn encode_reply(status: GateStatus) -> Vec<u8> {
    format!(
        "AOR1 {} {} {}\n",
        if status.ready { 1 } else { 0 },
        status.done,
        status.total
    )
    .into_bytes()
}

/// Parse a gate health reply (`AOR2 <primary_id> <demoted:0|1>
/// <remaining_secs|-> <consec_fails> <rate_hits>`); None for anything else.
/// Client-side counterpart of `encode_health_reply`, used by the GUI status
/// poller (bead-1wm).
pub fn parse_health_reply(bytes: &[u8]) -> Option<ProviderHealth> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut parts = text.split_ascii_whitespace();
    if parts.next()? != "AOR2" {
        return None;
    }
    let primary_id = parts.next()?.to_string();
    let demoted = match parts.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let demote_remaining_secs = match parts.next()? {
        "-" => None,
        s => Some(s.parse().ok()?),
    };
    let consecutive_failures = parts.next()?.parse().ok()?;
    let rate_limit_hits = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ProviderHealth {
        primary_id,
        demoted,
        demote_remaining_secs,
        consecutive_failures,
        rate_limit_hits,
    })
}

/// Gate health reply line: `AOR2 <primary_id> <demoted:0|1>
/// <remaining_secs|-> <consec_fails> <rate_hits>` (bead-1wm).
pub fn encode_health_reply(health: &ProviderHealth) -> Vec<u8> {
    format!(
        "AOR2 {} {} {} {} {}\n",
        health.primary_id,
        if health.demoted { 1 } else { 0 },
        health
            .demote_remaining_secs
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string()),
        health.consecutive_failures,
        health.rate_limit_hits
    )
    .into_bytes()
}

/// Position datagram from the gate plugin: `AOPOS <lat> <lon> <gs> <track>\n`
/// (mirrors tools/xplane-plugin gate.rs encode_position). Returns the packet
/// or None for anything malformed.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct PosPacket {
    pub lat: f64,
    pub lon: f64,
    pub gs_mps: f32,
    pub track_deg: f32,
}

pub fn parse_position(bytes: &[u8]) -> Option<PosPacket> {
    let rest = bytes.strip_prefix(b"AOPOS ")?;
    let line = std::str::from_utf8(rest).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let mut parts = line.split_ascii_whitespace();
    let lat = parts.next()?.parse::<f64>().ok()?;
    let lon = parts.next()?.parse::<f64>().ok()?;
    let gs = parts.next()?.parse::<f32>().ok()?;
    let track = parts.next()?.parse::<f32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    if !(-5.0..=500.0).contains(&gs) || !(0.0..=360.0).contains(&track) {
        return None;
    }
    Some(PosPacket {
        lat,
        lon,
        gs_mps: gs,
        track_deg: track,
    })
}

/// The path the aircraft will fly: straight-line samples on `track_deg`
/// from (lat, lon), one per ~5 km, up to `look_ahead_km` (orthostudio-xp's
/// "path ahead": their planner bends it with turns and SimBrief — ours is a
/// straight segment, sufficient to outrun-at-cruise prioritization).
pub fn path_ahead(lat: f64, lon: f64, track_deg: f32, look_ahead_km: f64) -> Vec<(f64, f64)> {
    let n = (look_ahead_km / 5.0).ceil().max(1.0) as usize;
    let trk = f64::from(track_deg).to_radians();
    let (dlat, dlon) = (trk.cos(), trk.sin());
    (1..=n)
        .map(|i| {
            let km = i as f64 * 5.0;
            (
                lat + dlat * km / KM_PER_DEG_LAT,
                lon + dlon * km / (KM_PER_DEG_LAT * lat.to_radians().cos().max(0.01)),
            )
        })
        .collect()
}

/// Attach radius for following the filed route (bead-j95): use the route
/// polyline once the aircraft is within this distance of it.
const ROUTE_ATTACH_KM: f64 = 10.0;
/// Sample spacing along the route polyline (~5 km), matching path_ahead.
const ROUTE_SAMPLE_SPACING_NM: f64 = 2.7;
/// Look-ahead horizon in seconds — the same ~90 s the straight path uses
/// (`gs * 90`), so route-following and straight-line stay comparable.
const ROUTE_LOOKAHEAD_SEC: f32 = 90.0;

/// The path the aircraft will fly: the filed SimBrief route ahead (bending
/// with turns) when the aircraft is within `ROUTE_ATTACH_KM` of it, else the
/// straight-line `path_ahead`. Bounded at the ~90 s horizon so WorkQueue's
/// bbox enumeration stays small; recomputed as the aircraft moves, so the
/// fill advances along the whole route incrementally (bead-j95).
pub fn route_aware_path(
    plan: Option<&FlightPlan>,
    lat: f64,
    lon: f64,
    track_deg: f32,
    look_ahead_km: f64,
) -> Vec<(f64, f64)> {
    if let Some(plan) = plan
        && plan.is_on_route(lat, lon, ROUTE_ATTACH_KM / 1.852)
    {
        let path: Vec<(f64, f64)> = plan
            .get_prefetch_points(lat, lon, ROUTE_SAMPLE_SPACING_NM, ROUTE_LOOKAHEAD_SEC)
            .iter()
            .map(|p| (p.lat, p.lon))
            .collect();
        if path.len() >= 2 {
            return path;
        }
    }
    path_ahead(lat, lon, track_deg, look_ahead_km)
}

/// Distance in km from (lat, lon) to a path sample list (min over samples).
fn dist_to_path_km(lat: f64, lon: f64, path: &[(f64, f64)]) -> f64 {
    path.iter()
        .map(|(pa, po)| {
            let dlat = (pa - lat) * KM_PER_DEG_LAT;
            let dlon = (po - lon) * KM_PER_DEG_LAT * lat.to_radians().cos().max(0.01);
            (dlat * dlat + dlon * dlon).sqrt()
        })
        .fold(f64::INFINITY, f64::min)
}

/// Measured read rings (orthostudio-xp probe flights, x1.13): how far from
/// the aircraft X-Plane reads each resolution level, per zoom.
pub fn ring_km(zoom: u32, level_px: u32) -> f64 {
    // ZL16: 4096px under 13.6km, 2048 under 23.7, 1024 under 42.9, 512 under 81.4.
    // ZL18 = /4. Map our placeholder/real sizes: 4096->level0, 1024->level2.
    let base = match level_px {
        4096 => 13.6,
        2048 => 23.7,
        1024 => 42.9,
        _ => 81.4,
    };
    base * 2.0_f64.powi(16 - zoom as i32)
}

/// Serve gate readiness queries until `shutdown` fires. Non-query datagrams
/// (AOPOS position reports) go to `on_other`. Ignores garbage.
/// datagram that is not exactly the query packet.
pub async fn serve_queries<F, G, H>(
    socket: Arc<UdpSocket>,
    status: F,
    mut on_other: G,
    health: H,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<()>
where
    F: Fn() -> GateStatus,
    G: FnMut(&[u8]),
    H: Fn() -> Option<ProviderHealth>,
{
    let mut buf = [0u8; 64];
    let mut shutdown = shutdown;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                info!("Gate query server shutting down");
                return Ok(());
            }
            recv = socket.recv_from(&mut buf) => {
                let (n, peer) = match recv {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("gate socket recv error: {e}");
                        continue;
                    }
                };
                if &buf[..n] == GATE_HEALTH_QUERY_PACKET {
                    // Additive health query (bead-1wm): silence when the
                    // provider has no failover state to report.
                    if let Some(h) = health() {
                        let reply = encode_health_reply(&h);
                        if let Err(e) = socket.send_to(&reply, peer).await {
                            warn!("gate health reply to {peer} failed: {e}");
                        }
                    }
                    continue;
                }
                if &buf[..n] != GATE_QUERY_PACKET {
                    on_other(&buf[..n]);
                    continue;
                }
                let reply = encode_reply(status());
                if let Err(e) = socket.send_to(&reply, peer).await {
                    warn!("gate reply to {peer} failed: {e}");
                }
            }
        }
    }
}

/// Run the streamer worker: poll position, drive the materialization queue,
/// recompute when the aircraft moves materially. Runs until `shutdown`.
pub async fn run_worker<S>(
    source: Arc<S>,
    packs: PackSet,
    store: PositionStore,
    fallback: Option<(f64, f64)>,
    plan: Option<Arc<FlightPlan>>,
    config: WorkerConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
) where
    S: TileSource + Send + Sync + 'static,
{
    let WorkerConfig {
        ahead_km,
        ready_km,
        move_threshold_km,
        lateral_km,
    } = config;
    let mut shutdown = shutdown;
    let mut current: Option<WorkQueue> = None;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    // bead-u0k: jobs run as detached tasks and completions stream back into
    // the select — a join_all barrier let one slow chunk-heavy tile (297 s
    // live) freeze the loop: no new picks, no move recompute, gate status
    // stale until the slowest job of the batch finished.
    let mut inflight: tokio::task::JoinSet<(PathBuf, PackTile, Result<PathBuf, String>)> =
        tokio::task::JoinSet::new();
    // bead-o0z: tiles stay pending until their job completes, so picks must
    // skip in-flight keys — re-picking a running tile duplicated the whole
    // generation and the duplicate jobs baked fallback color via the
    // fetcher's "already being fetched" short-circuit.
    // Keys age out after INFLIGHT_KEY_TTL so a lost completion (JoinError)
    // can never block a tile — and the gate — forever.
    let mut inflight_keys: Vec<(PathBuf, PackTile, std::time::Instant)> = Vec::new();
    const INFLIGHT_KEY_TTL: std::time::Duration = std::time::Duration::from_secs(600);
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                info!("Streamer worker shutting down");
                inflight.shutdown().await;
                return;
            },
            res = inflight.join_next(), if !inflight.is_empty() => {
                match res {
                    Some(Ok((pack_root, tile, res))) => {
                        inflight_keys
                            .retain(|(ip, it, _)| !(ip == &pack_root && it == &tile));
                        match res {
                            Ok(p) => info!("streamer: materialized {}", p.display()),
                            Err(e) => warn!(
                                "streamer: tile {}_{}_BI{} failed: {e}",
                                tile.row, tile.col, tile.zoom
                            ),
                        }
                        if let Some(q) = current.as_mut() {
                            q.remove(&pack_root, &tile);
                        }
                    }
                    Some(Err(e)) => warn!("streamer: tile task failed: {e}"),
                    None => {}
                }
            },
            _ = tick.tick() => {
                let Some(center) = stored_position(&store, fallback) else {
                    debug!("no valid position yet");
                    continue;
                };
                // Track + speed for the path ahead: from the latest packet,
                // dead-reckoned at the move threshold when absent.
                let (track, gs) = store
                    .lock()
                    .ok()
                    .and_then(|s| *s)
                    .map(|p| (f64::from(p.track_deg), f64::from(p.gs_mps)))
                    .unwrap_or((0.0, 0.0));

                let need_recompute = match &current {
                    None => true,
                    Some(q) => {
                        let (clat, clon) = q.center();
                        let dlat = (clat - center.0).abs() * KM_PER_DEG_LAT;
                        let dlon = (clon - center.1).abs
                            () * KM_PER_DEG_LAT * center.0.to_radians().cos().max(0.01);
                        (dlat * dlat + dlon * dlon).sqrt() > move_threshold_km
                    }
                };
                if need_recompute {
                    info!(
                        "streamer: new area at ({:.4}, {:.4}), ahead {} km",
                        center.0, center.1, ahead_km
                    );
                    let look = (gs * 90.0).clamp(2.0, AHEAD_LOOK_KM);
                    let path =
                        route_aware_path(plan.as_deref(), center.0, center.1, track as f32, look);
                    current = Some(WorkQueue::new(
                        &packs,
                        center,
                        &path,
                        ready_km,
                        lateral_km,
                    ));
                }
                let Some(queue) = current.as_mut() else { continue };

                // bead-h4x: materialize a BATCH per tick, concurrently — the
                // 1-tile-per-second serial loop was outrun at speed and never
                // reached the ahead queue. Ready-zone tiles go first (the gate
                // blocks on them); the rate limiter inside the source paces
                // the actual HTTP. No coarse copy-up (bead-mj5): a tile keeps
                // its placeholder until a real fetch lands.
                const BATCH: usize = 8;
                inflight_keys.retain(|(_, _, at)| at.elapsed() < INFLIGHT_KEY_TTL);
                let room = BATCH.saturating_sub(inflight.len());
                if room == 0 {
                    continue;
                }
                let batch: Vec<(PathBuf, PackTile)> = queue
                    .next_batch(room)
                    .into_iter()
                    .filter(|(p, t)| {
                        !inflight_keys.iter().any(|(ip, it, at)| {
                            ip == p && it == t && at.elapsed() < INFLIGHT_KEY_TTL
                        })
                    })
                    .collect();
                if batch.is_empty() {
                    continue;
                }
                for (pack_root, tile) in &batch {
                    if tile_is_materialized(pack_root, tile) {
                        queue.remove(pack_root, tile);
                        continue;
                    }
                    let (pr, t) = (pack_root.clone(), *tile);
                    inflight_keys.push((pr.clone(), t, std::time::Instant::now()));
                    let src = source.clone();
                    inflight.spawn(async move {
                        let res = crate::scenery::materialize::materialize_tile(
                            &src, &pr, t.row, t.col, "BI", t.zoom,
                        )
                        .await
                        .map_err(|e| e.to_string());
                        (pr, t, res)
                    });
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Service entry point (bead-osh): the streamer daemon as a startable service,
// shared by the `autoortho stream` CLI and (later) the GUI services screen.
// ---------------------------------------------------------------------------

/// Everything `start_service` needs to run the streamer.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// Pack roots to materialize from (each may contain `terrain/`; roots
    /// without tiles are skipped).
    pub packs: Vec<PathBuf>,
    /// X-Plane RREF dataref endpoint.
    pub xplane: SocketAddr,
    /// UDP address the gate query server binds (port 0 = OS picks).
    pub gate_bind: SocketAddr,
    /// Tile provider name for real-imagery fetches (e.g. "ARC").
    pub provider: String,
    /// Primary area (e.g. departure airport) used until the first AOPOS
    /// datagram or RREF position arrives; None = wait for telemetry.
    pub fallback: Option<(f64, f64)>,
    /// Candidates this far from the path ahead.
    pub ahead_km: f64,
    /// Readiness radius (gate opens when this zone is real).
    pub ready_km: f64,
    /// Recompute the queue when the aircraft moves this far.
    pub move_threshold_km: f64,
    /// Lateral corridor width around the ahead path (bead-1cu); 0 = old bbox.
    pub ahead_lateral_km: f64,
    /// SimBrief user id; when non-empty the streamer fetches the filed route
    /// at startup and follows it (bead-j95). Empty = straight-track prefetch.
    pub simbrief_user_id: String,
    /// Shared DDS disk cache (bead-ntj). When set, generated tiles persist
    /// to `<cache_dir>/dds` and the healer + GUI route prefetch share the
    /// same entries. None = memory-only (pre-ntj behavior).
    pub dds_cache: Option<std::sync::Arc<parking_lot::Mutex<crate::pipeline::cache::DdsCache>>>,
    /// Tile chunk fetch rate (requests/second) for the streamer's provider
    /// (bead-0x4). None = RateLimitConfig default (5.0).
    pub tile_rate: Option<f64>,
}

/// A running stream service: gate query server + materialization worker +
/// RREF tracker. Signal shutdown through the watch receiver handed to
/// `start_service`, then `join()` to reap the tasks.
pub struct StreamService {
    /// Address the gate server actually bound (differs from the config when
    /// `gate_bind` used port 0).
    pub gate_addr: SocketAddr,
    /// Latest aircraft position from the plugin's AOPOS feed.
    pub pos_store: PositionStore,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    worker: tokio::task::JoinHandle<()>,
    tracker: tokio::task::JoinHandle<()>,
}

impl StreamService {
    /// Await the gate server and worker after shutdown was signalled, and
    /// drop the tracker (it polls on a 5 s timeout and would otherwise delay
    /// exit when X-Plane is down).
    pub async fn join(self) {
        let _ = self.server.await;
        let _ = self.worker.await;
        self.tracker.abort();
    }
}

/// Start the streamer service: loads the packs, spawns the RREF tracker,
/// the gate query server and the materialization worker. Fails fast on a
/// bad provider, unreadable packs or an unbindable gate address — nothing is
/// spawned on error.
///
/// `telemetry`: optional shared tracker (GUI/webui FlightDataStore). When
/// set, every AOPOS datagram from the plugin SDK feed is also written into
/// it, so position telemetry survives the RREF regression (bead-2gq).
pub async fn start_service(
    config: StreamConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
    telemetry: Option<Arc<dyn FlightDataTracker>>,
) -> Result<StreamService, String> {
    let StreamConfig {
        packs,
        xplane,
        gate_bind,
        provider,
        fallback,
        ahead_km,
        ready_km,
        move_threshold_km,
        ahead_lateral_km,
        simbrief_user_id,
        dds_cache,
        tile_rate,
    } = config;

    let pack_set = load_packs(&packs).map_err(|e| format!("load packs: {e}"))?;
    info!(
        "streamer: {} pack tile definitions, gate on {gate_bind}, X-Plane at {xplane}",
        pack_set.entries.len()
    );

    // Fail fast on a bad provider before anything is spawned.
    let source: Arc<TileResolution> = Arc::new(production_source(&provider, dds_cache, tile_rate)?);

    // SimBrief route (bead-j95): fetch the filed plan at startup so the
    // path-ahead follows the route instead of straight track. Best-effort —
    // a fetch failure logs and falls back to straight-track prefetch.
    let plan: Option<Arc<FlightPlan>> = if simbrief_user_id.trim().is_empty() {
        None
    } else {
        match fetch_flight_plan(&simbrief_user_id).await {
            Ok(p) => {
                info!(
                    "streamer: SimBrief route loaded ({} -> {}, {} fixes)",
                    p.origin,
                    p.destination,
                    p.fixes.len()
                );
                Some(Arc::new(p))
            }
            Err(e) => {
                warn!("streamer: SimBrief fetch failed ({e}); straight-track prefetch");
                None
            }
        }
    };

    // Shared telemetry: the tracker feeds it, the gate status reads it.
    let tracker: Arc<dyn FlightDataTracker> = Arc::new(DatarefTracker::new());
    let tracker_task = tokio::spawn(crate::xplane::udp_loop::run_tracker(
        tracker.clone(),
        xplane,
        shutdown.clone(),
    ));

    // Live aircraft position arrives as AOPOS datagrams from the gate plugin
    // (SDK position feed; RREF is broken on XP12.4.5-b1 — bead-2gq).
    let pos_store: PositionStore = Arc::new(std::sync::Mutex::new(None));

    let socket = Arc::new(
        UdpSocket::bind(gate_bind)
            .await
            .map_err(|e| format!("gate bind {gate_bind}: {e}"))?,
    );
    let gate_addr = socket
        .local_addr()
        .map_err(|e| format!("gate local_addr: {e}"))?;

    // Gate query server: readiness over the current packs + position
    // (plugin position wins, then RREF telemetry, then the primary area).
    let status_packs = pack_set.clone();
    let status_pos = pos_store.clone();
    let status_pos2 = pos_store.clone();
    let status_tracker = tracker.clone();
    let status_plan = plan.clone();
    let source_health = source.clone();
    let server = tokio::spawn(serve_queries(
        socket,
        move || {
            let packet = *status_pos.lock().unwrap();
            let center = packet.as_ref().map(|p| (p.lat, p.lon)).or_else(|| {
                let d = status_tracker.get_flight_data();
                (d.connected && d.data_valid)
                    .then_some((d.lat, d.lon))
                    .or(fallback)
            });
            match center {
                Some(c) => {
                    let (track, gs) = packet
                        .map(|p| (f64::from(p.track_deg), f64::from(p.gs_mps)))
                        .unwrap_or((0.0, 0.0));
                    let look = (gs * 90.0).clamp(2.0, AHEAD_LOOK_KM);
                    let path =
                        route_aware_path(status_plan.as_deref(), c.0, c.1, track as f32, look);
                    let q = WorkQueue::new(&status_packs, c, &path, ready_km, ahead_lateral_km);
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
            if let Some(pos) = parse_position(bytes) {
                info!(
                    "position update: ({:.4}, {:.4}) gs {:.0} m/s track {:.0}",
                    pos.lat, pos.lon, pos.gs_mps, pos.track_deg
                );
                *status_pos2.lock().unwrap() = Some(pos);
                // Bridge the SDK position feed into the shared GUI/webui
                // tracker (bead-2gq): RREF is dead on XP12.4.5-b1.
                if let Some(t) = telemetry.as_ref() {
                    t.note_plugin_position(pos.lat, pos.lon, pos.gs_mps, pos.track_deg);
                }
            }
        },
        move || source_health.provider_health(),
        shutdown.clone(),
    ));

    // Background tile healer (bead-ovk): re-generates incomplete disk-cached
    // tiles and refreshes the materialized pack files once a tile is complete.
    // Gentle trickle on the same watch shutdown as the worker/tracker. Not
    // stored in StreamService: it exits on shutdown and a mid-pass healer
    // must not delay join().
    crate::tiles::healer::spawn_healer(
        source.clone(),
        packs.clone(),
        shutdown.clone(),
        crate::tiles::healer::INITIAL_DELAY,
        crate::tiles::healer::PASS_INTERVAL,
    );

    // Materialization worker: position store (plugin feed) first, then the
    // primary area fallback until the first datagram arrives.
    let worker = tokio::spawn(run_worker(
        source,
        pack_set,
        pos_store.clone(),
        fallback,
        plan,
        WorkerConfig {
            ahead_km,
            ready_km,
            move_threshold_km, // recompute when the aircraft moves this far
            lateral_km: ahead_lateral_km,
        },
        shutdown,
    ));

    Ok(StreamService {
        gate_addr,
        pos_store,
        server,
        worker,
        tracker: tracker_task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenery::materialize::dds_file_name;
    use std::net::SocketAddr;
    use std::sync::Mutex;

    fn make_pack(root: &Path, ter_names: &[&str]) {
        let terrain = root.join("terrain");
        std::fs::create_dir_all(&terrain).unwrap();
        for n in ter_names {
            std::fs::write(terrain.join(n), "A\n800\nTERRAIN\n").unwrap();
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ao_strm_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Sydney tile from the live proof: 39325_60294 @ z16.
    fn sydney_tile() -> PackTile {
        PackTile {
            row: 39325,
            col: 60294,
            zoom: 16,
        }
    }

    #[test]
    fn position_box_centers_on_point() {
        let (s, w, n, e) = position_box(-33.86, 151.21, 10.0);
        assert!((-33.86) > s && (-33.86) < n);
        assert!(151.21 > w && 151.21 < e);
        // ~10km box edges: dlat ≈ 0.09°.
        assert!((n - s) > 0.15 && (n - s) < 0.22);
    }

    #[test]
    fn load_packs_skips_roots_without_tiles() {
        let a = temp_dir("packs_a");
        make_pack(&a, &["3_1_BI16.ter"]);
        let b = temp_dir("packs_b");
        std::fs::create_dir_all(&b).unwrap();
        let set = load_packs(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(set.entries.len(), 1);
        assert_eq!(set.entries[0].0, a);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn tile_urgency_demotes_coarse_inside_sharp_ring() {
        // bead-h4x: inside the ~20 km sharp-read ring X-Plane samples z18;
        // a z16 tile there is fallback-only and must sort AFTER z18 at the
        // same distance (live flight landed BI16 while z18 stayed green).
        let sharp_near = tile_urgency(10.0, 18);
        let coarse_near = tile_urgency(10.0, 16);
        let coarse_far = tile_urgency(50.0, 16);
        assert!(sharp_near < coarse_near, "z18 leads z16 at equal distance");
        assert!(sharp_near < coarse_far, "near ring beats far ring");
        // Far-ring z16 keeps plain distance order within its tier.
        assert!(tile_urgency(30.0, 16) < tile_urgency(60.0, 16));
    }

    #[test]
    fn aopos_parse_rejects_malformed() {
        // Malformed datagrams must not produce a position: extra fields,
        // out-of-range lat/lon/gs/track all reject.
        assert!(parse_position(b"AOPOS 1 2 3 4 5").is_none());
        assert!(parse_position(b"AOPOS 999 0 0 0").is_none());
        assert!(parse_position(b"AOPOS 0 0 999 0").is_none());
        assert!(parse_position(b"AOPOS 0 0 0 999").is_none());
        assert!(parse_position(b"AOPOS 1 2").is_none());
        let ok = parse_position(b"AOPOS -33.94 151.18 120 350").expect("valid");
        assert!((ok.lat - (-33.94)).abs() < 1e-6);
        assert!((ok.track_deg - 350.0).abs() < 1e-6);
    }

    #[test]
    fn next_batch_ready_zone_exclusive_until_clear() {
        // bead-h4x: the worker used to pop ONE ready-zone tile per tick and
        // never touched the ahead queue — imagery trailed the aircraft.
        // bead-jpv tightens it: while the ready zone is non-empty, ahead
        // tiles must NOT share the limiter with it (OrthoStreamXP
        // FetchPriority rule: work X-Plane is blocked on never queues behind
        // work it has not asked for yet). Ahead tiles resume once the ready
        // zone clears.
        let dir = temp_dir("batch");
        make_pack(&dir, &["39325_60294_BI16.ter", "39325_60358_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 39325,
            col: 60294,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);
        let path = path_ahead(center.0, center.1, 90.0, 50.0);
        let mut q = WorkQueue::new(&packs, center, &path, 8.0, 0.0);
        assert_eq!(q.total(), 2);

        // Ready zone non-empty: batch is the ready tile only, even at a
        // generous limit — the ahead tile waits.
        let batch = q.next_batch(8);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].1.col, 60294);

        // Ready zone clear: the ahead tile is served.
        q.remove(&batch[0].0, &batch[0].1);
        let batch = q.next_batch(8);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].1.col, 60358);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn work_queue_orders_nearest_first_and_reports_status() {
        let dir = temp_dir("queue");
        // Blocks are 16 tiles wide (NW-corner numbering): space them 16 apart
        // so their coverages don't overlap.
        make_pack(&dir, &["3_1_BI16.ter", "3_17_BI16.ter", "3_33_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::scenery::materialize::pack_tile_bounds(&PackTile {
            row: 3,
            col: 17,
            zoom: 16,
        })
        .unwrap();
        // (north, west, south, east) -> centre
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);

        let path = path_ahead(center.0, center.1, 90.0, 50.0);
        let q = WorkQueue::new(&packs, center, &path, 5.0, 0.0);
        assert_eq!(q.total(), 3);
        // Nearest tile is the middle one (3_17).
        let next = q.next_in_ready_zone().expect("something in ready zone");
        assert_eq!(
            next.1,
            PackTile {
                row: 3,
                col: 17,
                zoom: 16
            }
        );

        let st = q.status(|_, _| false);
        assert_eq!(
            st,
            GateStatus {
                ready: false,
                done: 0,
                total: 3
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_status_done_counts_filled_tiles_without_removal() {
        // bead-swv: the gate status closure builds a FRESH queue per AOQ1
        // query — the worker's removals never reach it. `done` must therefore
        // count tiles already filled on disk, not just queue removals,
        // or the Dashboard/Health tile count stays 0 forever.
        let dir = temp_dir("filled");
        make_pack(&dir, &["39325_60294_BI16.ter", "39325_60358_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 39325,
            col: 60294,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);
        let path = path_ahead(center.0, center.1, 90.0, 50.0);
        let q = WorkQueue::new(&packs, center, &path, 8.0, 0.0);
        // Worker wrote this tile's DDS; nothing was removed from the queue.
        let tile = PackTile {
            row: 39325,
            col: 60294,
            zoom: 16,
        };
        let st = q.status(|p, t| t == &tile && p == &dir);
        assert_eq!(st.done, 1, "filled tile must count even without removal");
        assert!(st.ready, "ready-zone tile filled; far tile must not block");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_status_ready_when_ready_zone_cleared() {
        let dir = temp_dir("ready");
        // Mid-latitude rows so km box math is sane: Sydney tile (39325, 60294)
        // and one 64 columns (~33 km) east (ZL16 tiles are ~0.5 km wide).
        // ready_km = 8 -> only the first tile is inside the readiness zone.
        make_pack(&dir, &["39325_60294_BI16.ter", "39325_60358_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 39325,
            col: 60294,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);

        let path = path_ahead(center.0, center.1, 90.0, 50.0);
        let mut q = WorkQueue::new(&packs, center, &path, 8.0, 0.0);
        assert_eq!(q.total(), 2, "both tiles within the ahead radius");
        // Nothing materialized yet: not ready.
        assert!(!q.status(|_, _| false).ready);
        // Materialize the ready-zone tile and remove it from the queue.
        let tile = PackTile {
            row: 39325,
            col: 60294,
            zoom: 16,
        };
        assert_eq!(
            tile_overlaps_box(
                &PackTile {
                    row: 39325,
                    col: 60358,
                    zoom: 16
                },
                &position_box(center.0, center.1, 8.0)
            ),
            false,
            "far tile must be outside the ready box or the test proves nothing"
        );
        q.remove(&dir, &tile);
        let st = q.status(|p, t| t == &tile && p == &dir);
        assert!(
            st.ready,
            "ready-zone tile done; far tile pending must not block"
        );
        assert_eq!(st.done, 1);
        assert_eq!(st.total, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reply_line_matches_gate_codec() {
        let bytes = encode_reply(GateStatus {
            ready: true,
            done: 10,
            total: 10,
        });
        assert_eq!(bytes, b"AOR1 1 10 10\n");
        let bytes = encode_reply(GateStatus {
            ready: false,
            done: 3,
            total: 10,
        });
        assert_eq!(bytes, b"AOR1 0 3 10\n");
    }

    #[test]
    fn parse_reply_roundtrips_encode_reply() {
        // The GUI status poller parses what the gate server encodes; the two
        // codecs must stay in sync or the dashboard silently shows nothing.
        let st = GateStatus {
            ready: true,
            done: 10,
            total: 10,
        };
        assert_eq!(parse_reply(&encode_reply(st)), Some(st));
        let st = GateStatus {
            ready: false,
            done: 3,
            total: 10,
        };
        assert_eq!(parse_reply(&encode_reply(st)), Some(st));
        assert_eq!(parse_reply(b"garbage"), None);
        assert_eq!(parse_reply(b"AOR2 1 1 1\n"), None);
        assert_eq!(parse_reply(b"AOR1 1 1\n"), None);
        assert_eq!(parse_reply(b"AOR1 1 1 1 extra\n"), None);
    }

    #[test]
    fn installed_pack_roots_finds_existing_region_dirs() {
        // Discovery must match the installer's extract target: only regions
        // whose z_ao_* dir actually exists are streamed (bead-h3w).
        let cache = std::env::temp_dir().join(format!("ao-pack-roots-{}", std::process::id()));
        let data = cache.join("scenery").join("z_autoortho");
        std::fs::create_dir_all(data.join("scenery").join("z_ao_na")).unwrap();
        std::fs::write(
            data.join("na_info.json"),
            r#"{"id":"na","name":"North America","ver":"1","ortho_prefix":"z_ao","overlay_prefix":"z_ao","ortho_dirs":["scenery"]}"#,
        )
        .unwrap();
        // Metadata without a pack dir: installed record but nothing to stream.
        std::fs::write(
            data.join("eu_info.json"),
            r#"{"id":"eu","name":"Europe","ver":"1","ortho_prefix":"z_ao","overlay_prefix":"z_ao","ortho_dirs":["scenery"]}"#,
        )
        .unwrap();

        let roots = installed_pack_roots(cache.to_str().unwrap());
        assert_eq!(roots, vec![data.join("scenery").join("z_ao_na")]);
        assert!(installed_pack_roots("/nonexistent-ao-pack-roots").is_empty());
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn query_server_answers_gate_queries_and_ignores_garbage() {
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let socket = Arc::new(UdpSocket::bind(bind).await.unwrap());
        let addr = socket.local_addr().unwrap();

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(serve_queries(
            socket,
            || GateStatus {
                ready: false,
                done: 1,
                total: 4,
            },
            |_| {},
            || None,
            shutdown_rx,
        ));

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        // Garbage first: no reply expected; then a real query.
        client.send_to(b"HELLO\n", addr).await.unwrap();
        let mut buf = [0u8; 64];
        // Would block forever on a buggy server; use a timeout.
        tokio::time::timeout(
            std::time::Duration::from_millis(200),
            client.recv_from(&mut buf),
        )
        .await
        .expect_err("garbage must not be answered");

        client.send_to(b"AOQ1\n", addr).await.unwrap();
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_millis(1000),
            client.recv_from(&mut buf),
        )
        .await
        .expect("query answered")
        .expect("recv ok");
        assert_eq!(&buf[..n], b"AOR1 0 1 4\n");

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(1000), server)
            .await
            .expect("server exits")
            .expect("server ok");
    }

    #[test]
    fn parse_position_roundtrips_and_rejects_garbage() {
        let bytes = b"AOPOS 36.084567 -115.153210 62.5 92.0\n";
        let p = parse_position(bytes).expect("valid");
        assert!((p.lat - 36.084_567).abs() < 1e-6);
        assert!((p.lon + 115.153_21).abs() < 1e-6);
        assert!((p.gs_mps - 62.5).abs() < 1e-3);
        assert!((p.track_deg - 92.0).abs() < 1e-3);
        assert_eq!(
            parse_position(b"AOQ1\n"),
            None,
            "gate query is not a position"
        );
        assert_eq!(
            parse_position(b"AOPOS 91.0 0.0 1 1\n"),
            None,
            "lat out of range"
        );
        assert_eq!(parse_position(b"AOPOS junk\n"), None);
        // Legacy 2-field packets no longer parse (plugin and daemon ship together).
        assert_eq!(parse_position(b"AOPOS 36.0 -115.0\n"), None);
    }

    #[tokio::test]
    async fn query_server_updates_position_store_from_aopos_datagrams() {
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let socket = Arc::new(UdpSocket::bind(bind).await.unwrap());
        let addr = socket.local_addr().unwrap();

        let store: PositionStore = Arc::new(std::sync::Mutex::new(None));
        let store2 = store.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(serve_queries(
            socket,
            || GateStatus {
                ready: false,
                done: 0,
                total: 0,
            },
            move |bytes| {
                if let Some(pos) = parse_position(bytes) {
                    *store2.lock().unwrap() = Some(pos);
                }
            },
            || None,
            shutdown_rx,
        ));

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client
            .send_to(b"AOPOS 36.084567 -115.153210 62.5 92.0\n", addr)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let pos = stored_position(&store, Some((0.0, 0.0))).expect("position stored");
        assert!((pos.0 - 36.084_567).abs() < 1e-6);
        assert!((pos.1 + 115.153_21).abs() < 1e-6);

        // stored_position falls back when the store is still empty.
        let empty: PositionStore = Arc::new(std::sync::Mutex::new(None));
        assert_eq!(stored_position(&empty, Some((1.5, 2.5))), Some((1.5, 2.5)));
        assert_eq!(stored_position(&empty, None), None);

        shutdown_tx.send(true).unwrap();
        let _ = server.await;
    }

    #[tokio::test]
    async fn worker_materializes_ready_zone_then_moves_on() {
        use crate::scenery::materialize::TileSource;

        let dir = temp_dir("worker");
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter", "3_9_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);

        struct FakeSrc;
        impl TileSource for FakeSrc {
            async fn resolve_tile(
                &self,
                _row: u32,
                _col: u32,
                _maptype: &str,
                _zoom: u32,
            ) -> Result<Vec<u8>, String> {
                // Real 128-byte DDS header so validate + size checks pass.
                let mut b = vec![0u8; 128];
                b[0..4].copy_from_slice(b"DDS ");
                b[12..16].copy_from_slice(&4096u32.to_le_bytes());
                b[16..20].copy_from_slice(&4096u32.to_le_bytes());
                b[84..88].copy_from_slice(b"DXT5");
                Ok(b)
            }
        }

        let store: PositionStore = Arc::new(std::sync::Mutex::new(Some(PosPacket {
            lat: center.0,
            lon: center.1,
            gs_mps: 0.0,
            track_deg: 90.0,
        })));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        let worker = tokio::spawn(run_worker(
            Arc::new(FakeSrc),
            packs,
            store,
            None, // no primary-area fallback needed
            None, // no SimBrief route (bead-j95)
            WorkerConfig {
                ahead_km: 50.0,
                ready_km: 8.0,          // ~ tile 3_1 and maybe 3_2
                move_threshold_km: 2.0, // fixed position: never moves
                lateral_km: 0.0,
            },
            shutdown_rx,
        ));

        // Wait until all three tiles materialize (ready zone first, then
        // the rest of the ahead queue) or time out.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let done = ["3_1_BI16.dds", "3_2_BI16.dds", "3_9_BI16.dds"]
                .iter()
                .all(|f| dir.join("textures").join(f).exists());
            if done || std::time::Instant::now() > deadline {
                assert!(done, "worker failed to materialize the area in time");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // Readiness from a fresh queue: everything materialized → ready.
        let packs2 = load_packs(&[dir.clone()]).unwrap();
        let path = path_ahead(center.0, center.1, 90.0, 50.0);
        let q = WorkQueue::new(&packs2, center, &path, 8.0, 0.0);
        let st = q.status(|p, t| tile_is_materialized(p, t));
        assert!(st.ready, "all tiles on disk: gate must open");
        assert_eq!(st.total, 3);
        // done counts this (fresh) queue's own processing, not disk state;
        // it starts at 0 and grows as the worker processes its queue.

        shutdown_tx.send(true).unwrap();
        let _ = worker.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workqueue_lateral_widens_side_coverage() {
        // bead-1cu: the candidate bbox only grows by margin_deg/2 laterally,
        // so declared blocks ~30-40 km west of the track never enter the
        // queue and stay placeholder beside the flight strip. ahead_lateral_km
        // widens the bbox east/west; 0 keeps today's behaviour.
        let dir = temp_dir("lateral");
        make_pack(
            &dir,
            &[
                "39232_60310_BI16.ter",
                "39232_60256_BI16.ter",
                "39232_60224_BI16.ter",
            ],
        );
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 39232,
            col: 60310,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);
        let path = path_ahead(center.0, center.1, 90.0, 50.0);

        let narrow = WorkQueue::new(&packs, center, &path, 3.0, 0.0);
        assert!(
            !narrow.pending.iter().any(|(_, t)| t.col == 60224),
            "block ~40 km west must stay out at lateral 0"
        );
        let wide = WorkQueue::new(&packs, center, &path, 3.0, 20.0);
        assert!(
            wide.pending.iter().any(|(_, t)| t.col == 60224),
            "lateral 20 km must pull the side block into the queue"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn worker_never_duplicates_inflight_tiles() {
        // bead-o0z (u0k regression): tiles stay pending until their job
        // completes, so tick N+1 re-picked still-running tiles — live logs
        // showed the same tile generated 3x in one millisecond and duplicate
        // jobs baking fallback color via the fetcher's "already being
        // fetched" short-circuit. Each tile must resolve exactly once.
        use crate::scenery::materialize::TileSource;
        use std::collections::HashMap;
        use std::sync::Mutex as StdMutex;

        let dir = temp_dir("worker_dup");
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);

        struct CountingSrc {
            calls: StdMutex<HashMap<u32, usize>>,
        }
        impl TileSource for CountingSrc {
            async fn resolve_tile(
                &self,
                _row: u32,
                col: u32,
                _maptype: &str,
                _zoom: u32,
            ) -> Result<Vec<u8>, String> {
                *self.calls.lock().unwrap().entry(col).or_insert(0) += 1;
                if col == 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
                let mut b = vec![0u8; 128];
                b[0..4].copy_from_slice(b"DDS ");
                b[12..16].copy_from_slice(&4096u32.to_le_bytes());
                b[16..20].copy_from_slice(&4096u32.to_le_bytes());
                b[84..88].copy_from_slice(b"DXT5");
                Ok(b)
            }
        }

        let store: PositionStore = Arc::new(std::sync::Mutex::new(Some(PosPacket {
            lat: center.0,
            lon: center.1,
            gs_mps: 0.0,
            track_deg: 90.0,
        })));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let src = Arc::new(CountingSrc {
            calls: StdMutex::new(HashMap::new()),
        });

        let worker = tokio::spawn(run_worker(
            Arc::clone(&src),
            packs,
            store,
            None,
            None,
            WorkerConfig {
                ahead_km: 50.0,
                ready_km: 8.0,
                move_threshold_km: 2.0,
                lateral_km: 0.0,
            },
            shutdown_rx,
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let done = ["3_1_BI16.dds", "3_2_BI16.dds"]
                .iter()
                .all(|f| dir.join("textures").join(f).exists());
            if done || std::time::Instant::now() > deadline {
                assert!(done, "tiles never materialized");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // let a few extra ticks run: duplicates would show up here
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        let calls = src.calls.lock().unwrap().clone();
        assert_eq!(
            calls.get(&1).copied().unwrap_or(0),
            1,
            "fast tile resolved more than once: {calls:?}"
        );
        assert_eq!(
            calls.get(&2).copied().unwrap_or(0),
            1,
            "slow tile resolved more than once: {calls:?}"
        );

        shutdown_tx.send(true).unwrap();
        let _ = worker.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn worker_materializes_fast_tile_before_slow_completes() {
        // bead-u0k: the per-tick join_all barrier let one slow chunk-heavy
        // tile (297 s live) stall the whole batch — ready-zone tiles were
        // only written once the slowest job finished. Completions must
        // stream: the fast tile's DDS has to exist while the slow tile is
        // still resolving.
        use crate::scenery::materialize::TileSource;

        let dir = temp_dir("worker_barrier");
        // Six filler tiles inside the ready box fill tick-1's 8-tile batch,
        // so the distant tile (row 103, ~50 km north) is NOT picked until
        // the move recompute — reached only if the worker loop stays
        // responsive while a slow job is in flight.
        make_pack(
            &dir,
            &[
                "3_1_BI16.ter",
                "3_2_BI16.ter",
                "5_1_BI16.ter",
                "6_1_BI16.ter",
                "7_1_BI16.ter",
                "8_1_BI16.ter",
                "9_1_BI16.ter",
                "10_1_BI16.ter",
                "103_1_BI16.ter",
            ],
        );
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 3,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);
        let b2 = crate::tiles::coords::TileCoord {
            row: 103,
            col: 1,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center2 = ((b2.0 + b2.2) / 2.0, (b2.1 + b2.3) / 2.0);

        struct SlowSrc;
        impl TileSource for SlowSrc {
            async fn resolve_tile(
                &self,
                _row: u32,
                col: u32,
                _maptype: &str,
                _zoom: u32,
            ) -> Result<Vec<u8>, String> {
                if col == 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
                let mut b = vec![0u8; 128];
                b[0..4].copy_from_slice(b"DDS ");
                b[12..16].copy_from_slice(&4096u32.to_le_bytes());
                b[16..20].copy_from_slice(&4096u32.to_le_bytes());
                b[84..88].copy_from_slice(b"DXT5");
                Ok(b)
            }
        }

        let store: PositionStore = Arc::new(std::sync::Mutex::new(Some(PosPacket {
            lat: center.0,
            lon: center.1,
            gs_mps: 0.0,
            track_deg: 90.0,
        })));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let store2 = Arc::clone(&store);

        let worker = tokio::spawn(run_worker(
            Arc::new(SlowSrc),
            packs,
            store,
            None,
            None,
            WorkerConfig {
                ahead_km: 50.0,
                ready_km: 8.0,
                move_threshold_km: 2.0,
                lateral_km: 0.0,
            },
            shutdown_rx,
        ));

        // Move the aircraft to area B at t=0.5 s while the slow tile (3 s)
        // is in flight. A responsive worker recomputes at the next tick and
        // materializes 103_1 ~1.1 s in; a worker blocked in join_all cannot
        // even look at the store until ~3 s.
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            *store2.lock().unwrap() = Some(PosPacket {
                lat: center2.0,
                lon: center2.1,
                gs_mps: 0.0,
                track_deg: 90.0,
            });
        });

        let start = std::time::Instant::now();
        let next = dir.join("textures").join("103_1_BI16.dds");
        let slow = dir.join("textures").join("3_2_BI16.dds");
        let mut next_seen: Option<std::time::Duration> = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if next_seen.is_none() && next.exists() {
                next_seen = Some(start.elapsed());
            }
            if slow.exists() && next_seen.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(slow.exists(), "slow tile never materialized");
        // join_all barrier: recompute waits for the 3 s job -> 4_1 at ~3 s.
        // Streamed completions: recompute at ~1 s -> 4_1 well under 2 s.
        assert!(
            next_seen.is_some() && next_seen.unwrap() < std::time::Duration::from_secs(2),
            "worker loop blocked by slow job (barrier): {next_seen:?}"
        );

        shutdown_tx.send(true).unwrap();
        let _ = worker.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tile_center_is_block_centre_not_corner_tile_centre() {
        // .ter numbering is the NW corner of a 16x16 block; its centre is
        // 8 provider tiles south-east of the corner. The pack's own
        // LOAD_CENTER for 157376_241152_BI18 is -33.95247 151.18286.
        let t = PackTile {
            row: 157376,
            col: 241152,
            zoom: 18,
        };
        let (lat, lon) = tile_center(&t);
        assert!((lat - (-33.95247)).abs() < 0.005, "lat {lat}");
        assert!((lon - 151.18286).abs() < 0.005, "lon {lon}");
    }

    #[test]
    fn sydney_reference_tile_in_own_box() {
        let t = sydney_tile();
        let coord = crate::tiles::coords::TileCoord {
            row: t.row,
            col: t.col,
            zoom: t.zoom,
        };
        let (n, w, s, e) = coord.bounds().unwrap();
        assert!(tile_overlaps_box(&t, &(s, w, n, e)));
    }

    #[tokio::test]
    async fn no_coarse_copy_up_when_source_fails() {
        // bead-mj5: a coarse parent's DDS must NEVER be copied onto a fine
        // tile's path. A BI16 .ter covers 64x64 z18 tiles; byte-copying it
        // onto a 16x16-block BI18 path stretches imagery 4x and misplaces
        // it (live bug: suburbia rendered over the YSSY runway). When the
        // source fails, the tile keeps its placeholder until a real fetch.
        use crate::scenery::materialize::{TileSource, pack_tile_bounds};

        let dir = temp_dir("nocopy");
        make_pack(&dir, &["102712_47232_BI18.ter", "25678_11808_BI16.ter"]);
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        // REAL BI16 parent on disk (the old copied_up source).
        let parent = PackTile {
            row: 25678,
            col: 11808,
            zoom: 16,
        };
        let ppath =
            dir.join("textures")
                .join(dds_file_name(parent.row, parent.col, "BI", parent.zoom));
        let mut real = vec![0u8; 128];
        real[0..4].copy_from_slice(b"DDS ");
        real[12..16].copy_from_slice(&4096u32.to_le_bytes());
        real[16..20].copy_from_slice(&4096u32.to_le_bytes());
        real[84..88].copy_from_slice(b"DXT5");
        std::fs::write(&ppath, &real).unwrap();
        // Placeholder child on disk.
        let child = PackTile {
            row: 102712,
            col: 47232,
            zoom: 18,
        };
        let cpath = dir
            .join("textures")
            .join(dds_file_name(child.row, child.col, "BI", child.zoom));
        let mut ph = real.clone();
        ph[12..16].copy_from_slice(&1024u32.to_le_bytes());
        ph[16..20].copy_from_slice(&1024u32.to_le_bytes());
        std::fs::write(&cpath, &ph).unwrap();

        struct FailingSrc;
        impl TileSource for FailingSrc {
            async fn resolve_tile(
                &self,
                _row: u32,
                _col: u32,
                _maptype: &str,
                _zoom: u32,
            ) -> Result<Vec<u8>, String> {
                Err("provider down".into())
            }
        }

        let (n, w, s, e) = pack_tile_bounds(&child).unwrap();
        let center = ((n + s) / 2.0, (w + e) / 2.0);
        let store: PositionStore = Arc::new(std::sync::Mutex::new(Some(PosPacket {
            lat: center.0,
            lon: center.1,
            gs_mps: 0.0,
            track_deg: 0.0,
        })));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let worker = tokio::spawn(run_worker(
            Arc::new(FailingSrc),
            packs,
            store,
            None,
            None,
            WorkerConfig {
                ahead_km: 3.0,
                ready_km: 1.0,
                move_threshold_km: 1.0,
                lateral_km: 0.0,
            },
            shutdown_rx,
        ));
        // Let the worker process the ready zone (fetch fails, nothing written).
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        shutdown_tx.send(true).unwrap();
        let _ = worker.await;

        let bytes = std::fs::read(&cpath).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            1024,
            "child must stay a placeholder — coarse parent bytes must never \
             be copied onto its path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The service must answer gate queries on its bound port and accept
    /// AOPOS position datagrams — the exact contract streamer.exe had
    /// before folding into the binary (bead-osh): query `AOQ1` ->
    /// `AOR1 <ready> <done> <total>`, not-ready without a position,
    /// ready once a position exists and nothing is pending.
    #[tokio::test]
    async fn test_start_service_gate_and_position_feed() {
        let dir = temp_dir("svc");
        std::fs::create_dir_all(&dir).unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let svc = start_service(
            StreamConfig {
                packs: vec![dir.clone()],                   // no terrain/ -> zero pack tiles
                xplane: "127.0.0.1:14900".parse().unwrap(), // nothing listening
                gate_bind: "127.0.0.1:0".parse().unwrap(),  // OS picks the port
                provider: "ARC".into(),
                fallback: None,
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

        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(svc.gate_addr).await.unwrap();
        let mut buf = [0u8; 64];

        // No position yet: the gate cannot open.
        client.send(GATE_QUERY_PACKET).await.unwrap();
        let n = tokio::time::timeout(tokio::time::Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("no gate reply")
            .unwrap();
        assert_eq!(&buf[..n], b"AOR1 0 0 0\n");

        // AOPOS datagram from the plugin updates the shared store.
        client.send(b"AOPOS -33.94 151.18 120 90\n").await.unwrap();
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(2);
        loop {
            let pos = *svc.pos_store.lock().unwrap();
            if pos.is_some() || tokio::time::Instant::now() > deadline {
                assert!(pos.is_some(), "AOPOS never reached pos_store");
                let p = pos.unwrap();
                assert_eq!((p.lat, p.lon), (-33.94, 151.18));
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
        }

        // Position present + zero pack tiles: nothing pending -> ready.
        client.send(GATE_QUERY_PACKET).await.unwrap();
        let n = tokio::time::timeout(tokio::time::Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("no second gate reply")
            .unwrap();
        assert_eq!(&buf[..n], b"AOR1 1 0 0\n");

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(tokio::time::Duration::from_secs(5), svc.join())
            .await
            .expect("service did not shut down");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The gate AOPOS feed must also drive a shared telemetry tracker
    /// (bead-2gq): GUI/webui read FlightDataStore, and RREF is dead on
    /// XP12.4.5-b1 — without the bridge they show stale/no position.
    #[tokio::test]
    async fn aopos_feed_bridges_to_telemetry_tracker() {
        struct CaptureTracker {
            got: Mutex<Option<(f64, f64, f32, f32)>>,
        }
        impl crate::xplane::traits::FlightDataTracker for CaptureTracker {
            fn update_from_response(&self, _values: &[(i32, f32)]) {}
            fn get_flight_data(&self) -> crate::xplane::dataref::FlightData {
                Default::default()
            }
            fn mark_disconnected(&self) {}
            fn clear_averages(&self) {}
            fn note_plugin_position(&self, lat: f64, lon: f64, gs: f32, track: f32) {
                *self.got.lock().unwrap() = Some((lat, lon, gs, track));
            }
        }

        let dir = temp_dir("bridge");
        std::fs::create_dir_all(&dir).unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let cap = Arc::new(CaptureTracker {
            got: Mutex::new(None),
        });
        let svc = start_service(
            StreamConfig {
                packs: vec![dir.clone()],
                xplane: "127.0.0.1:14902".parse().unwrap(), // nothing listening
                gate_bind: "127.0.0.1:0".parse().unwrap(),
                provider: "ARC".into(),
                fallback: None,
                ahead_km: 3.0,
                ready_km: 1.0,
                move_threshold_km: 1.0,
                ahead_lateral_km: 0.0,
                simbrief_user_id: "".into(),
                dds_cache: None,
                tile_rate: None,
            },
            shutdown_rx,
            Some(cap.clone()),
        )
        .await
        .unwrap();

        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(svc.gate_addr).await.unwrap();
        client
            .send(b"AOPOS 36.084567 -115.153210 62.5 92.0\n")
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(2);
        loop {
            if cap.got.lock().unwrap().is_some() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "telemetry bridge never fired"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
        }
        let got = *cap.got.lock().unwrap();
        let (lat, lon, gs, track) = got.expect("bridge fired");
        assert!((lat - 36.084567).abs() < 1e-6);
        assert!((lon + 115.153210).abs() < 1e-6);
        assert!((gs - 62.5).abs() < 1e-4);
        assert!((track - 92.0).abs() < 1e-4);

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(tokio::time::Duration::from_secs(5), svc.join())
            .await
            .expect("service did not shut down");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Health wire (bead-1wm): AOQ2 -> AOR2 roundtrip + parser strictness,
    /// and AOQ1 keeps working alongside.
    #[tokio::test]
    async fn gate_health_query_roundtrips_and_parses() {
        let h = ProviderHealth {
            primary_id: "ARC".into(),
            demoted: true,
            demote_remaining_secs: Some(372),
            consecutive_failures: 10,
            rate_limit_hits: 0,
        };
        let line = encode_health_reply(&h);
        assert_eq!(&line, b"AOR2 ARC 1 372 10 0\n");
        assert_eq!(parse_health_reply(&line), Some(h.clone()));
        assert_eq!(parse_health_reply(b"AOR1 1 0 0\n"), None);
        assert_eq!(parse_health_reply(b"AOR2 ARC x 5 1 0\n"), None);
        assert_eq!(parse_health_reply(b"AOR2 ARC 1 5 1 0 extra\n"), None);

        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = socket.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(serve_queries(
            socket,
            || GateStatus {
                ready: false,
                done: 0,
                total: 0,
            },
            |_| {},
            move || Some(h.clone()),
            shutdown_rx,
        ));

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(addr).await.unwrap();
        client.send(GATE_HEALTH_QUERY_PACKET).await.unwrap();
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(tokio::time::Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("no health reply")
            .unwrap();
        assert_eq!(&buf[..n], b"AOR2 ARC 1 372 10 0\n");

        client.send(GATE_QUERY_PACKET).await.unwrap();
        let n = tokio::time::timeout(tokio::time::Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("no gate reply")
            .unwrap();
        assert_eq!(&buf[..n], b"AOR1 0 0 0\n");

        shutdown_tx.send(true).unwrap();
        let _ = server.await;
    }

    // --- bead-j95: route-aware path ahead ---

    use crate::xplane::simbrief::{FlightFix, FlightPlan};

    fn fix(ident: &str, lat: f64, lon: f64, t_sec: f32) -> FlightFix {
        FlightFix {
            ident: ident.into(),
            name: ident.into(),
            fix_type: "wpt".into(),
            lat,
            lon,
            altitude_ft: 35000.0,
            ground_height_ft: 0.0,
            time_total_sec: t_sec,
            time_leg_sec: 0.0,
            ground_speed_kt: 300.0,
        }
    }

    fn plan_with(fixes: Vec<FlightFix>) -> FlightPlan {
        FlightPlan {
            origin: fixes.first().map(|f| f.ident.clone()).unwrap_or_default(),
            destination: fixes.last().map(|f| f.ident.clone()).unwrap_or_default(),
            origin_elevation_ft: 0.0,
            destination_elevation_ft: 0.0,
            cruise_altitude_ft: 35000.0,
            fixes,
        }
    }

    /// L-shaped route: east along lat 0 (A->B), then north (B->C). Corner at B.
    fn l_route() -> FlightPlan {
        plan_with(vec![
            fix("A", 0.0, 0.0, 0.0),
            fix("B", 0.0, 0.5, 100.0),
            fix("C", 0.5, 0.5, 200.0),
        ])
    }

    #[test]
    fn test_route_aware_path_no_plan_matches_straight() {
        let straight = path_ahead(10.0, 20.0, 90.0, 20.0);
        let path = route_aware_path(None, 10.0, 20.0, 90.0, 20.0);
        assert_eq!(path, straight);
    }

    #[test]
    fn test_route_aware_path_off_route_falls_back_to_straight() {
        // Aircraft ~22 km north of the route -> beyond the ~10 km attach zone.
        let plan = l_route();
        let straight = path_ahead(0.2, 0.3, 90.0, 20.0);
        let path = route_aware_path(Some(&plan), 0.2, 0.3, 90.0, 20.0);
        assert_eq!(path, straight, "off-route must fall back to straight track");
    }

    #[test]
    fn test_route_aware_path_on_route_bends_with_turn() {
        let plan = l_route();
        // Aircraft mid first leg (east), heading east. Route turns north at B.
        let route_path = route_aware_path(Some(&plan), 0.0, 0.3, 90.0, 20.0);
        let straight = path_ahead(0.0, 0.3, 90.0, 20.0);
        assert!(route_path.len() >= 2, "route path must have samples");
        // Straight track (east, track 90) stays at lat ~0; route bends north.
        let straight_max_lat = straight.iter().map(|p| p.0).fold(f64::MIN, f64::max);
        let route_max_lat = route_path.iter().map(|p| p.0).fold(f64::MIN, f64::max);
        assert!(
            route_max_lat > 0.01,
            "route path must follow the turn north (max lat {route_max_lat})"
        );
        assert!(
            straight_max_lat < 0.001,
            "straight track stays east (max lat {straight_max_lat})"
        );
        assert_ne!(route_path, straight, "route path must differ from straight");
    }

    #[test]
    fn test_route_aware_path_is_bounded_to_horizon() {
        // Long route: 10 fixes spanning ~500 km. Path must stay near the ~90 s
        // horizon, not enumerate the whole route (WorkQueue bbox explosion).
        let fixes: Vec<FlightFix> = (0..10)
            .map(|i| fix(&format!("W{i}"), 0.0, i as f64 * 0.5, i as f32 * 100.0))
            .collect();
        let plan = plan_with(fixes);
        let path = route_aware_path(Some(&plan), 0.0, 0.1, 90.0, 20.0);
        assert!(!path.is_empty());
        let max_km = path
            .iter()
            .map(|(la, lo)| {
                let dlat = la * KM_PER_DEG_LAT;
                let dlon = (lo - 0.1) * KM_PER_DEG_LAT;
                (dlat * dlat + dlon * dlon).sqrt()
            })
            .fold(0.0_f64, f64::max);
        assert!(
            max_km < 80.0,
            "path must stay bounded (~90 s horizon), got {max_km} km"
        );
    }
}
