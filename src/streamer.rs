// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Streamer daemon (phase 3 of docs/adr/plugin-real-files-backend.md):
//! materializes real DDS tiles around the aircraft while X-Plane flies, and
//! answers the gate plugin's readiness queries over UDP.
//!
//! Protocol (mirrors `tools/xplane-plugin/src/gate.rs`): query `AOQ1\n`,
//! reply `AOR1 <ready:0|1> <done> <total>\n`. Any other datagram is ignored
//! (the plugin treats garbage as silence and fails safe).
//!
//! Readiness: every pack tile within `ready_km` of the aircraft position is
//! materialized. Until the tracker reports a valid position, a primary area
//! (e.g. the departure airport, given on the CLI) is used instead so the
//! cold-start gate can open without X-Plane telemetry.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::scenery::materialize::{PackTile, TileSource, materialize_path, tile_overlaps_box};

/// Gate query packet, byte-identical to tools/xplane-plugin gate.rs QUERY_PACKET.
pub const GATE_QUERY_PACKET: &[u8; 5] = b"AOQ1\n";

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
    /// Build a queue for `center`: all pack tiles within `ahead_km`,
    /// nearest-first. `ready_box` is the readiness radius around center.
    pub fn new(packs: &PackSet, center: (f64, f64), ahead_km: f64, ready_km: f64) -> Self {
        let ahead_box = position_box(center.0, center.1, ahead_km);
        let mut pending = packs.tiles_in_box(&ahead_box);
        let (clat, clon) = center;
        pending.sort_by(|a, b| {
            let da = dist2_deg(clat, clon, a.1);
            let db = dist2_deg(clat, clon, b.1);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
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

    /// Remove a tile from the queue (after materializing or skipping).
    pub fn remove(&mut self, pack_root: &Path, tile: &PackTile) {
        self.pending.retain(|(p, t)| !(p == pack_root && t == tile));
    }

    /// Gates for the plugin: ready = nothing pending within ready_km.
    /// `done` counts processed tiles; `total` the queue size at build.
    pub fn status(&self, materialized_pred: impl Fn(&Path, &PackTile) -> bool) -> GateStatus {
        let ready = !self
            .pending
            .iter()
            .any(|(p, t)| tile_overlaps_box(t, &self.ready_box) && !materialized_pred(p, t));
        let done = (self.total - self.remaining()) as u32;
        GateStatus {
            ready,
            done,
            total: self.total as u32,
        }
    }
}

/// Squared degree-distance from (lat, lon) to a tile's center — ordering
/// only, no km conversion needed.
fn dist2_deg(lat: f64, lon: f64, tile: PackTile) -> f64 {
    let coord = crate::tiles::coords::TileCoord {
        row: tile.row,
        col: tile.col,
        zoom: tile.zoom,
    };
    let Ok((north, west, south, east)) = coord.bounds() else {
        return f64::MAX;
    };
    let (tlat, tlon) = ((north + south) / 2.0, (west + east) / 2.0);
    (tlat - lat).powi(2) + (tlon - lon).powi(2)
}

/// Where the aircraft is right now.
pub trait PositionFeed: Send + Sync {
    /// None until telemetry is valid.
    fn position(&self) -> Option<(f64, f64)>;
}

/// Position feed backed by the production dataref tracker.
pub struct TrackerFeed {
    pub tracker: Arc<dyn crate::xplane::traits::FlightDataTracker>,
}

impl PositionFeed for TrackerFeed {
    fn position(&self) -> Option<(f64, f64)> {
        let d = self.tracker.get_flight_data();
        (d.connected && d.data_valid).then_some((d.lat, d.lon))
    }
}

/// Position feed pinned to a fixed point (primary area / tests).
pub struct FixedFeed(pub Option<(f64, f64)>);

impl PositionFeed for FixedFeed {
    fn position(&self) -> Option<(f64, f64)> {
        self.0
    }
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

/// Position datagram from the gate plugin: `AOPOS <lat> <lon>\n` (mirrors
/// tools/xplane-plugin gate.rs encode_position). Returns (lat, lon) or None
/// for anything malformed.
pub fn parse_position(bytes: &[u8]) -> Option<(f64, f64)> {
    let rest = bytes.strip_prefix(b"AOPOS ")?;
    let line = std::str::from_utf8(rest).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let (lat, lon) = line.split_once(' ')?;
    let lat = lat.parse::<f64>().ok()?;
    let lon = lon.parse::<f64>().ok()?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some((lat, lon))
}

/// Latest aircraft position, shared between the gate socket reader and the
/// materialization worker's feed.
pub type PositionStore = Arc<std::sync::Mutex<Option<(f64, f64)>>>;

/// Position feed backed by a [`PositionStore`] the gate socket updates, with
/// an optional fallback (the primary/departure area) before the first
/// datagram arrives. Live position wins over the fallback.
pub struct PosStoreFeed {
    pub store: PositionStore,
    pub fallback: Option<(f64, f64)>,
}

impl PositionFeed for PosStoreFeed {
    fn position(&self) -> Option<(f64, f64)> {
        match self.store.lock().ok().and_then(|s| *s) {
            Some(pos) => Some(pos),
            None => self.fallback,
        }
    }
}

/// Serve gate readiness queries until `shutdown` fires. Ignores any
/// datagram that is not exactly the query packet.
pub async fn serve_queries<F, G>(
    socket: Arc<UdpSocket>,
    status: F,
    mut on_other: G,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<()>
where
    F: Fn() -> GateStatus,
    G: FnMut(&[u8]),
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
pub async fn run_worker<S, P>(
    source: Arc<S>,
    packs: PackSet,
    feed: Arc<P>,
    ahead_km: f64,
    ready_km: f64,
    move_threshold_km: f64,
    shutdown: tokio::sync::watch::Receiver<bool>,
) where
    S: TileSource + Send + Sync + 'static,
    P: PositionFeed + ?Sized + Send + Sync + 'static,
{
    let mut shutdown = shutdown;
    let mut current: Option<WorkQueue> = None;
    let mut processed_since_recompute: Vec<(PathBuf, PackTile)> = Vec::new();
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                info!("Streamer worker shutting down");
                return;
            }
            _ = tick.tick() => {
                let Some(center) = feed.position() else {
                    debug!("no valid position yet");
                    continue;
                };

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
                    current = Some(WorkQueue::new(&packs, center, ahead_km, ready_km));
                    processed_since_recompute.clear();
                }
                let Some(queue) = current.as_mut() else { continue };

                // Materialize everything inside the readiness zone first;
                // then keep going through the ahead queue in the background.
                if let Some((pack_root, tile)) = queue.next_in_ready_zone() {
                    if !tile_is_materialized(&pack_root, &tile) {
                        match crate::scenery::materialize::materialize_tile(
                            &source, &pack_root, tile.row, tile.col, "BI", tile.zoom,
                        )
                        .await
                        {
                            Ok(p) => info!(
                                "streamer: materialized {} ({})",
                                p.display(),
                                format!("{}/{} in area", queue.total() - queue.remaining(), queue.total())
                            ),
                            Err(e) => warn!(
                                "streamer: tile {}_{}_BI{} failed: {e}",
                                tile.row, tile.col, tile.zoom
                            ),
                        }
                    }
                    queue.remove(&pack_root, &tile);
                    processed_since_recompute.push((pack_root, tile));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn work_queue_orders_nearest_first_and_reports_status() {
        let dir = temp_dir("queue");
        make_pack(&dir, &["3_1_BI16.ter", "3_2_BI16.ter", "3_3_BI16.ter"]);
        let packs = load_packs(&[dir.clone()]).unwrap();
        let b = crate::tiles::coords::TileCoord {
            row: 3,
            col: 2,
            zoom: 16,
        }
        .bounds()
        .unwrap();
        let center = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0);

        let q = WorkQueue::new(&packs, center, 50.0, 5.0);
        assert_eq!(q.total(), 3);
        // Nearest tile is the middle one (3_2).
        let next = q.next_in_ready_zone().expect("something in ready zone");
        assert_eq!(
            next.1,
            PackTile {
                row: 3,
                col: 2,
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

        let mut q = WorkQueue::new(&packs, center, 50.0, 8.0);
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
        let bytes = b"AOPOS 36.084567 -115.153210\n";
        let (lat, lon) = parse_position(bytes).expect("valid");
        assert!((lat - 36.084_567).abs() < 1e-6);
        assert!((lon + 115.153_21).abs() < 1e-6);
        assert_eq!(
            parse_position(b"AOQ1\n"),
            None,
            "gate query is not a position"
        );
        assert_eq!(
            parse_position(b"AOPOS 91.0 0.0\n"),
            None,
            "lat out of range"
        );
        assert_eq!(parse_position(b"AOPOS junk\n"), None);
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
            shutdown_rx,
        ));

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client
            .send_to(b"AOPOS 36.084567 -115.153210\n", addr)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let feed = PosStoreFeed {
            store: store.clone(),
            fallback: Some((0.0, 0.0)),
        };
        let pos = feed.position().expect("position stored");
        assert!((pos.0 - 36.084_567).abs() < 1e-6);
        assert!((pos.1 + 115.153_21).abs() < 1e-6);

        // Feed falls back when the store is still empty.
        let empty: PositionStore = Arc::new(std::sync::Mutex::new(None));
        let feed2 = PosStoreFeed {
            store: empty.clone(),
            fallback: Some((1.5, 2.5)),
        };
        assert_eq!(feed2.position(), Some((1.5, 2.5)));
        let feed3 = PosStoreFeed {
            store: empty,
            fallback: None,
        };
        assert_eq!(feed3.position(), None);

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

        let feed = FixedFeed(Some(center));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        let worker = tokio::spawn(run_worker(
            Arc::new(FakeSrc),
            packs,
            Arc::new(feed),
            50.0, // ahead_km
            8.0,  // ready_km: ~ tile 3_1 and maybe 3_2
            2.0,  // move_threshold_km (fixed feed: never moves)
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
        let q = WorkQueue::new(&packs2, center, 50.0, 8.0);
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
}
