//! PROTOTYPE (bead-pn3, phase 3 prep) — gate state machine: holds X-Plane's
//! flight load until the streamer daemon reports ground ready, failing safe
//! (release on daemon silence) per docs/adr/plugin-real-files-backend.md.
//!
//! Pure logic: no FFI, no sockets, no clock reads. The host (flight-loop FFI
//! layer, later) supplies timestamps in ms and executes [`GateAction`]s;
//! `tick`/`on_*` drive transitions. UDP wire format pinned by the codec below
//! so plugin and daemon cannot drift apart.
//!
//! Hold semantics (bead-dcy): the fail-safe budget targets a STUCK daemon.
//! While `done` strictly increases the hold extends (capped at 2x budget),
//! so X-Plane never caches green placeholders while tiles are still landing.

/// One action per event, executed by the host on X-Plane's main thread.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum GateAction {
    None,
    /// Send a readiness query to the daemon (host does the UDP send).
    SendQuery,
    /// Update the loading panel: tiles done / total.
    ShowProgress {
        done: u32,
        total: u32,
    },
    /// Let X-Plane finish loading (ground ready OR fail-safe budget spent).
    Release,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum GateState {
    /// Before `XPLM_MSG_PLANE_LOADED`.
    Idle,
    /// Query sent, waiting for daemon reply within `poll_ms`.
    Querying,
    /// Daemon said not-ready; re-polling until the hold budget is spent.
    Holding,
    /// Terminal: X-Plane released. Further events are ignored.
    Released,
}

/// Wire codec reply: daemon → plugin.
#[derive(Debug, PartialEq, Eq)]
pub struct GateReply {
    pub ready: bool,
    pub done: u32,
    pub total: u32,
}

/// Fixed request magic+version. Replies: `AOR1 <ready:0|1> <done> <total>\n`.
pub const QUERY_PACKET: &[u8; 5] = b"AOQ1\n";
pub const REPLY_PREFIX: &[u8] = b"AOR1 ";

/// Parse one daemon reply line. Returns None on any malformed input —
/// the plugin must treat garbage as silence (fail-safe path), not panic.
pub fn parse_reply(bytes: &[u8]) -> Option<GateReply> {
    let rest = bytes.strip_prefix(REPLY_PREFIX)?;
    let line = std::str::from_utf8(rest).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let mut parts = line.split_ascii_whitespace();
    let ready = match parts.next()?.parse::<u8>().ok()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let done = parts.next()?.parse::<u32>().ok()?;
    let total = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || done > total {
        return None;
    }
    Some(GateReply { ready, done, total })
}

/// Hold configuration, in milliseconds.
#[derive(Debug, Clone, Copy)]
pub struct GateConfig {
    /// Between queries while holding.
    pub poll_ms: u64,
    /// Query reply budget before fail-safe release.
    pub query_timeout_ms: u64,
    /// Total hold budget before fail-safe release.
    pub hold_timeout_ms: u64,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            poll_ms: 1000,
            query_timeout_ms: 5000,
            hold_timeout_ms: 300_000,
        }
    }
}

/// bead-dcy: hard ceiling on progress-extended holds (ms after plane-load).
const HOLD_CAP_FACTOR: u64 = 2;

/// Gate state machine. All X-Plane-visible side effects are [`GateAction`]s.
pub struct Gate {
    state: GateState,
    config: GateConfig,
    /// While Querying: reply silence past this releases (fail-safe).
    query_deadline_ms: u64,
    /// While Holding: re-poll when now >= this.
    poll_at_ms: u64,
    /// Absolute ms when the whole hold must end (fail-safe).
    hold_until_ms: u64,
    /// bead-dcy: progress extends the hold, but never past this absolute
    /// cap — a daemon crawling at 1 tile/s must not hang the load screen
    /// forever. Set at plane-load: start + 2x hold budget.
    hold_cap_ms: u64,
    /// Last seen `done` count (bead-dcy): a strictly-increasing count means
    /// tiles are landing — the hold extends (capped).
    last_done: u32,
}

impl Gate {
    pub fn new(config: GateConfig) -> Self {
        Self {
            state: GateState::Idle,
            config,
            query_deadline_ms: 0,
            poll_at_ms: 0,
            hold_until_ms: 0,
            hold_cap_ms: 0,
            last_done: 0,
        }
    }

    pub fn state(&self) -> GateState {
        self.state
    }

    /// `XPLM_MSG_PLANE_LOADED` arrived: start holding.
    pub fn on_plane_loaded(&mut self, now_ms: u64) -> GateAction {
        if self.state != GateState::Idle {
            return GateAction::None;
        }
        self.hold_until_ms = now_ms + self.config.hold_timeout_ms;
        self.hold_cap_ms = now_ms + self.config.hold_timeout_ms * HOLD_CAP_FACTOR;
        self.state = GateState::Querying;
        self.query_deadline_ms = now_ms + self.config.query_timeout_ms;
        GateAction::SendQuery
    }

    /// Daemon replied (or the host got silence — pass nothing here; silence
    /// is handled by `tick` deadlines).
    pub fn on_reply(&mut self, now_ms: u64, reply: GateReply) -> GateAction {
        if self.state != GateState::Querying {
            return GateAction::None;
        }
        if reply.ready {
            self.state = GateState::Released;
            return GateAction::Release;
        }
        // bead-dcy: the fail-safe budget is for a STUCK daemon, not a slow
        // one. While `done` strictly increases tiles are landing — extend the
        // hold (capped at HOLD_CAP_FACTOR x budget) so X-Plane does not cache
        // green placeholders mid-fill. A constant or falling `done` (queue
        // rebuild, stall) extends nothing.
        if reply.done > self.last_done {
            self.last_done = reply.done;
            self.hold_until_ms = (now_ms + self.config.hold_timeout_ms).min(self.hold_cap_ms);
        }
        self.state = GateState::Holding;
        self.poll_at_ms = now_ms + self.config.poll_ms;
        GateAction::ShowProgress {
            done: reply.done,
            total: reply.total,
        }
    }

    /// Flight-loop tick: drive deadlines.
    pub fn tick(&mut self, now_ms: u64) -> GateAction {
        match self.state {
            GateState::Idle | GateState::Released => GateAction::None,
            GateState::Querying => {
                if now_ms >= self.query_deadline_ms {
                    // Daemon silent: fail-safe release. X-Plane proceeds.
                    self.state = GateState::Released;
                    GateAction::Release
                } else {
                    GateAction::None
                }
            }
            GateState::Holding => {
                if now_ms >= self.hold_until_ms {
                    // Hold budget spent: fail-safe release.
                    self.state = GateState::Released;
                    GateAction::Release
                } else if now_ms >= self.poll_at_ms {
                    self.state = GateState::Querying;
                    self.query_deadline_ms = now_ms + self.config.query_timeout_ms;
                    GateAction::SendQuery
                } else {
                    GateAction::None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_gate_ignores_ticks() {
        let mut g = Gate::new(GateConfig::default());
        assert_eq!(g.state(), GateState::Idle);
        assert_eq!(g.tick(0), GateAction::None);
        assert_eq!(g.tick(10_000), GateAction::None);
    }

    #[test]
    fn plane_loaded_sends_query_and_starts_hold() {
        let mut g = Gate::new(GateConfig::default());
        assert_eq!(g.on_plane_loaded(1_000), GateAction::SendQuery);
        assert_eq!(g.state(), GateState::Querying);
    }

    #[test]
    fn querying_within_deadline_does_nothing() {
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(1_000);
        assert_eq!(g.tick(1_000 + 4_999), GateAction::None);
        assert_eq!(g.state(), GateState::Querying);
    }

    #[test]
    fn unanswered_query_releases_fail_safe() {
        // Daemon dead => X-Plane must proceed. Fail-safe is Release.
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(1_000);
        assert_eq!(g.tick(1_000 + 5_000), GateAction::Release);
        assert_eq!(g.state(), GateState::Released);
    }

    #[test]
    fn ready_reply_releases_immediately() {
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(1_000);
        let a = g.on_reply(
            1_500,
            GateReply {
                ready: true,
                done: 10,
                total: 10,
            },
        );
        assert_eq!(a, GateAction::Release);
        assert_eq!(g.state(), GateState::Released);
    }

    #[test]
    fn not_ready_reply_shows_progress_and_holds() {
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(1_000);
        let a = g.on_reply(
            1_500,
            GateReply {
                ready: false,
                done: 3,
                total: 10,
            },
        );
        assert_eq!(a, GateAction::ShowProgress { done: 3, total: 10 });
        assert_eq!(g.state(), GateState::Holding);
        assert_eq!(g.tick(1_500 + 999), GateAction::None);
    }

    #[test]
    fn holding_re_polls_after_poll_interval() {
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(1_000);
        g.on_reply(
            1_500,
            GateReply {
                ready: false,
                done: 3,
                total: 10,
            },
        );
        assert_eq!(g.tick(1_500 + 1_000), GateAction::SendQuery);
        assert_eq!(g.state(), GateState::Querying);
    }

    #[test]
    fn progress_extends_hold_stall_does_not() {
        // bead-dcy: fail-safe budget is for a STUCK daemon. A daemon whose
        // `done` count advances is making real progress — the hold must
        // extend so X-Plane doesn't cache green placeholders mid-fill.
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 100,
            hold_timeout_ms: 1_000,
        };
        let mut g = Gate::new(cfg);
        g.on_plane_loaded(0);

        // Progress every 500ms: done 1..2, each extending the deadline.
        // Without the fix the gate would release at t=1000.
        let act = g.on_reply(
            500,
            GateReply {
                ready: false,
                done: 1,
                total: 10,
            },
        );
        assert!(matches!(act, GateAction::ShowProgress { .. }));
        // Poll re-sends fire between deadlines; what matters is no Release
        // before the (extended) 1500.
        assert!(
            !matches!(g.tick(1_200), GateAction::Release),
            "extended past 1000"
        );
        g.on_reply(
            1_000,
            GateReply {
                ready: false,
                done: 2,
                total: 10,
            },
        );
        assert!(
            !matches!(g.tick(1_900), GateAction::Release),
            "still holding at 1900"
        );

        // Stall: done stops advancing. Cap is 2x budget = 2000 -> released.
        g.on_reply(
            1_500,
            GateReply {
                ready: false,
                done: 2,
                total: 10,
            },
        );
        assert!(matches!(g.tick(2_100), GateAction::Release), "cap releases");
    }

    #[test]
    fn hold_budget_expires_even_with_chatty_daemon() {
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 100,
            hold_timeout_ms: 1_000,
        };
        let mut g = Gate::new(cfg);
        g.on_plane_loaded(0);
        // Daemon keeps saying "not ready" with a CONSTANT done=1 every 200ms.
        // bead-dcy: the first reply (0->1) extends the hold once (to 1200);
        // a constant count extends nothing further — the budget still expires
        // shortly after (plus poll granularity).
        let mut now = 0;
        loop {
            now += 200;
            g.on_reply(
                now,
                GateReply {
                    ready: false,
                    done: 1,
                    total: 99,
                },
            );
            if let GateAction::Release = g.tick(now + 100) {
                break;
            }
            assert!(now < 10_000, "never released after hold budget");
        }
        assert!(
            (1_200..=1_400).contains(&(now + 100)),
            "release just past the one extension: {now}"
        );
    }

    #[test]
    fn released_gate_ignores_late_events() {
        let mut g = Gate::new(GateConfig::default());
        g.on_plane_loaded(0);
        g.on_reply(
            100,
            GateReply {
                ready: true,
                done: 5,
                total: 5,
            },
        );
        assert_eq!(
            g.on_reply(
                200,
                GateReply {
                    ready: false,
                    done: 0,
                    total: 5
                }
            ),
            GateAction::None
        );
        assert_eq!(g.tick(999_999), GateAction::None);
        assert_eq!(
            g.on_plane_loaded(999_999),
            GateAction::None,
            "second PLANE_LOADED must not re-arm"
        );
    }

    #[test]
    fn query_packet_shape() {
        assert_eq!(QUERY_PACKET, b"AOQ1\n");
    }

    #[test]
    fn parse_reply_accepts_valid_line() {
        let r = parse_reply(b"AOR1 0 3 10\n").expect("valid reply");
        assert_eq!(
            r,
            GateReply {
                ready: false,
                done: 3,
                total: 10
            }
        );
        let r = parse_reply(b"AOR1 1 10 10\n").expect("valid ready reply");
        assert!(r.ready);
    }

    #[test]
    fn parse_reply_rejects_garbage() {
        assert_eq!(parse_reply(b"HTTP/1.1 200 OK\n"), None);
        assert_eq!(parse_reply(b"AOR1\n"), None);
        assert_eq!(parse_reply(b"AOR1 x 3 10\n"), None);
        assert_eq!(parse_reply(b"AOR1 0 3\n"), None);
        assert_eq!(parse_reply(b""), None);
        assert_eq!(
            parse_reply(b"AOR1 2 3 10\n"),
            None,
            "ready flag is 0|1 only"
        );
    }
}

// ---------------------------------------------------------------------------
// GateHost: the host-side glue — owns the UDP socket, executes SendQuery,
// drains daemon replies, and drives the state machine with wall-clock ms.
// Pure Rust (std::net), unit-tested on localhost without X-Plane.
// ---------------------------------------------------------------------------

use std::net::{SocketAddr, UdpSocket};

pub struct GateHost {
    gate: Gate,
    socket: UdpSocket,
    daemon: SocketAddr,
    /// Throttle for progress logging decisions made by the caller.
    last_progress_ms: Option<u64>,
}

impl GateHost {
    /// Bind an ephemeral local port targeting the streamer daemon.
    pub fn new(daemon: SocketAddr, config: GateConfig) -> std::io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            gate: Gate::new(config),
            socket,
            daemon,
            last_progress_ms: None,
        })
    }

    pub fn state(&self) -> GateState {
        self.gate.state()
    }

    fn send_query(&mut self) {
        if let Err(e) = self.socket.send_to(QUERY_PACKET, self.daemon) {
            // Transient send errors are equivalent to silence: the state
            // machine's fail-safe handles them via the query deadline.
            eprintln!("ao_gate: gate query send failed: {e}");
        }
    }

    /// `XPLM_MSG_PLANE_LOADED`: arm the gate and send the first query.
    pub fn on_plane_loaded(&mut self) -> GateAction {
        self.arm_at(now_ms())
    }

    /// Like [`on_plane_loaded`](Self::on_plane_loaded) with an injectable clock (tests).
    pub fn arm_at(&mut self, now_ms: u64) -> GateAction {
        let action = self.gate.on_plane_loaded(now_ms);
        if action == GateAction::SendQuery {
            self.send_query();
        }
        action
    }

    /// Drain any pending daemon replies (non-blocking), then drive deadlines.
    /// Returns the most significant action to surface this tick.
    pub fn tick(&mut self) -> GateAction {
        self.tick_at(now_ms())
    }

    /// Like [`tick`](Self::tick) with an injectable clock (tests).
    pub fn tick_at(&mut self, now_ms: u64) -> GateAction {
        let mut surfaced = GateAction::None;
        // Drain replies first: a reply arriving before the deadline wins.
        let mut buf = [0u8; 64];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, _peer)) => {
                    if let Some(reply) = parse_reply(&buf[..n]) {
                        let action = self.gate.on_reply(now_ms, reply);
                        if rank(action) > rank(surfaced) {
                            surfaced = action;
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        let action = self.gate.tick(now_ms);
        if action == GateAction::SendQuery {
            self.send_query();
        }
        if rank(action) > rank(surfaced) {
            surfaced = action;
        }
        surfaced
    }

    /// Blocking hold: called from the PLANE_LOADED handler so X-Plane's
    /// loading screen genuinely waits (flight-loop frames do NOT tick during
    /// the load — the async tick path alone cannot hold it). Sends a query
    /// every `poll_ms`, returns as soon as the daemon reports ready or
    /// `hold_timeout_ms` is spent (fail-safe). Progress surfaces via `on_log`
    /// at most once per 2 s.
    pub fn block_until_released(&mut self, mut on_log: impl FnMut(&str)) -> GateAction {
        use std::time::{Duration, Instant};
        // Self-arming: the PLANE_LOADED handler calls this directly.
        if self.gate.state() == GateState::Idle
            && self.gate.on_plane_loaded(now_ms()) == GateAction::SendQuery
        {
            self.send_query();
        }
        let start = Instant::now();
        let hold = Duration::from_millis(self.gate.config.hold_timeout_ms);
        let poll = Duration::from_millis(self.gate.config.poll_ms);
        let mut last_log = Instant::now() - Duration::from_secs(2);
        let mut last_send = Instant::now() - poll;
        let mut buf = [0u8; 64];
        loop {
            // Drain any pending replies (non-blocking).
            loop {
                match self.socket.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        if let Some(reply) = parse_reply(&buf[..n]) {
                            match self.gate.on_reply(now_ms(), reply) {
                                GateAction::Release => {
                                    on_log("gate: released — ground imagery ready");
                                    return GateAction::Release;
                                }
                                GateAction::ShowProgress { done, total }
                                    if last_log.elapsed() >= Duration::from_secs(2) =>
                                {
                                    on_log(&format!("gate: holding — tiles {done}/{total}"));
                                    last_log = Instant::now();
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            if start.elapsed() >= hold {
                on_log("gate: hold budget spent — releasing fail-safe");
                // Force the terminal fail-safe state so later events no-op.
                self.gate.tick(u64::MAX);
                return GateAction::Release;
            }
            if last_send.elapsed() >= poll {
                self.send_query();
                last_send = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Should the caller log a ShowProgress action now? (First call logs,
    /// then at most one line per 2 s.)
    pub fn should_log_progress(&mut self, now_ms: u64) -> bool {
        let due = match self.last_progress_ms {
            None => true,
            Some(t) => now_ms.saturating_sub(t) >= 2000,
        };
        if due {
            self.last_progress_ms = Some(now_ms);
        }
        due
    }
}

fn rank(a: GateAction) -> u8 {
    match a {
        GateAction::None => 0,
        GateAction::ShowProgress { .. } => 1,
        GateAction::SendQuery => 2,
        GateAction::Release => 3,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use std::time::Duration;

    /// Poll `f` until it yields Some or `ms` elapse (UDP datagrams on
    /// localhost are async; tests must not assume instant delivery).
    fn wait_for<T>(mut f: impl FnMut() -> Option<T>, ms: u64) -> T {
        let deadline = std::time::Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(v) = f() {
                return v;
            }
            if std::time::Instant::now() > deadline {
                panic!("condition not met within {ms}ms");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Fake daemon: bound socket we can recv on and reply from.
    struct FakeDaemon {
        socket: UdpSocket,
        peer: Option<SocketAddr>,
    }

    impl FakeDaemon {
        fn new() -> std::io::Result<Self> {
            let socket = UdpSocket::bind("127.0.0.1:0")?;
            socket.set_nonblocking(true)?;
            Ok(Self { socket, peer: None })
        }

        fn addr(&self) -> SocketAddr {
            self.socket.local_addr().unwrap()
        }

        fn recv_query(&mut self) -> Option<Vec<u8>> {
            let mut buf = [0u8; 64];
            match self.socket.recv_from(&mut buf) {
                Ok((n, peer)) => {
                    self.peer = Some(peer);
                    Some(buf[..n].to_vec())
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
                Err(_) => None,
            }
        }

        fn reply(&self, line: &[u8]) {
            if let Some(peer) = self.peer {
                let _ = self.socket.send_to(line, peer);
            }
        }
    }

    #[test]
    fn host_sends_query_and_releases_on_ready() {
        let mut daemon = FakeDaemon::new().expect("daemon bind");
        let mut host = GateHost::new(daemon.addr(), GateConfig::default()).expect("host bind");

        assert_eq!(host.arm_at(0), GateAction::SendQuery);
        let query = wait_for(|| daemon.recv_query(), 1000);
        assert_eq!(query.as_slice(), &QUERY_PACKET[..]);

        daemon.reply(b"AOR1 1 10 10\n");
        let action = wait_for(
            || match host.tick() {
                GateAction::None => None,
                a => Some(a),
            },
            1000,
        );
        assert_eq!(action, GateAction::Release);
        assert_eq!(host.state(), GateState::Released);
    }

    #[test]
    fn host_holds_and_repolls_until_hold_budget() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let daemon = FakeDaemon::new().expect("daemon bind");
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 100,
            hold_timeout_ms: 1_000,
        };
        let mut host = GateHost::new(daemon.addr(), cfg).expect("host");
        let daemon_addr = daemon.addr();

        // Auto-responder thread: every query gets an immediate not-ready
        // reply, so the host only releases when the hold budget expires.
        let stop = Arc::new(AtomicBool::new(false));
        let resp_sock = daemon.socket.try_clone().expect("clone");
        let stop2 = stop.clone();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while !stop2.load(Ordering::Relaxed) {
                match resp_sock.recv_from(&mut buf) {
                    Ok((n, peer)) if &buf[..n] == &QUERY_PACKET[..] => {
                        let _ = resp_sock.send_to(b"AOR1 0 1 99\n", peer);
                    }
                    Ok(_) => {}
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        host.arm_at(0);
        let mut now = 0u64;
        let mut progress_seen = 0;
        let released = loop {
            // 10 ms steps: the responder replies in ~1-2 ms real time, so
            // each deadline check happens long after the reply landed.
            // Sleep for real: virtual-time-only loops finish in microseconds
            // and outrun the UDP round trip.
            std::thread::sleep(Duration::from_millis(2));
            now += 10;
            match host.tick_at(now) {
                GateAction::ShowProgress { done, total } => {
                    assert_eq!((done, total), (1, 99));
                    progress_seen += 1;
                }
                GateAction::Release => break now,
                GateAction::None | GateAction::SendQuery => {}
                other => panic!("unexpected action {other:?} at t={now}"),
            }
            assert!(now < 5_000, "never released");
        };
        stop.store(true, Ordering::Relaxed);
        let _ = responder.join();
        // bead-dcy: the first not-ready reply (done 0->1) extends the hold
        // once by ~one budget; constant done=1 after that extends nothing.
        assert!(
            (1_000..=1_060).contains(&released),
            "release just past the single 0->1 extension: {released}"
        );
        assert!(
            progress_seen > 0,
            "progress was surfaced ({progress_seen} ticks)"
        );
        assert_eq!(host.state(), GateState::Released);
        assert_ne!(daemon_addr.port(), 0);
    }

    #[test]
    fn host_fails_safe_when_daemon_silent() {
        // Bound but never replies.
        let daemon = FakeDaemon::new().expect("daemon bind");
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 200,
            hold_timeout_ms: 60_000,
        };
        let mut host = GateHost::new(daemon.addr(), cfg).expect("host");
        host.arm_at(0);
        assert_eq!(host.tick_at(100), GateAction::None);
        assert_eq!(host.tick_at(199), GateAction::None);
        assert_eq!(host.tick_at(200), GateAction::Release, "silence releases");
        assert_eq!(host.state(), GateState::Released);
    }

    #[test]
    fn host_throttles_progress_logging() {
        let daemon = FakeDaemon::new().expect("daemon bind");
        let mut host = GateHost::new(daemon.addr(), GateConfig::default()).expect("host");
        assert!(
            host.should_log_progress(0),
            "first progress logs immediately"
        );
        assert!(!host.should_log_progress(1000), "within 2s window");
        assert!(host.should_log_progress(2000));
    }

    #[test]
    fn blocking_hold_releases_when_ready() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let daemon = FakeDaemon::new().expect("daemon bind");
        let cfg = GateConfig {
            poll_ms: 50,
            query_timeout_ms: 50,
            hold_timeout_ms: 60_000,
        };
        let mut host = GateHost::new(daemon.addr(), cfg).expect("host");

        // Auto-responder: ready immediately.
        let stop = Arc::new(AtomicBool::new(false));
        let resp = daemon.socket.try_clone().expect("clone");
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while !stop2.load(Ordering::Relaxed) {
                match resp.recv_from(&mut buf) {
                    Ok((n, peer)) if &buf[..n] == &QUERY_PACKET[..] => {
                        let _ = resp.send_to(b"AOR1 1 7 7\n", peer);
                    }
                    Ok(_) => {}
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut logs = Vec::new();
        let sw = std::time::Instant::now();
        let action = host.block_until_released(|l| logs.push(l.to_string()));
        stop.store(true, Ordering::Relaxed);
        let _ = t.join();
        assert_eq!(action, GateAction::Release);
        assert!(
            sw.elapsed() < std::time::Duration::from_secs(2),
            "ready daemon releases fast"
        );
        // An instant-ready daemon never surfaces "holding" (no progress);
        // the release line must always be logged.
        assert!(
            logs.iter().any(|l| l.contains("released")),
            "logs: {logs:?}"
        );
        assert_eq!(host.state(), GateState::Released);
    }

    #[test]
    fn blocking_hold_fails_safe_on_silence() {
        let daemon = FakeDaemon::new().expect("daemon bind"); // bound, never replies
        let cfg = GateConfig {
            poll_ms: 50,
            query_timeout_ms: 50,
            hold_timeout_ms: 400,
        };
        let mut host = GateHost::new(daemon.addr(), cfg).expect("host");

        let mut logs = Vec::new();
        let sw = std::time::Instant::now();
        let action = host.block_until_released(|l| logs.push(l.to_string()));
        assert_eq!(action, GateAction::Release);
        assert!(
            sw.elapsed() >= std::time::Duration::from_millis(400),
            "must hold for the full budget"
        );
        assert!(
            sw.elapsed() < std::time::Duration::from_secs(2),
            "no longer than the budget"
        );
        assert!(logs.iter().any(|l| l.contains("fail-safe")));
        assert_eq!(host.state(), GateState::Released);
    }

    #[test]
    fn host_send_position_delivers_aopos_datagram() {
        let mut daemon = FakeDaemon::new().expect("daemon bind");
        let mut host = GateHost::new(daemon.addr(), GateConfig::default()).expect("host bind");
        host.send_position(36.084_567, -115.153_21, 62.5, 92.0);
        let got = wait_for(|| daemon.recv_query(), 1000);
        assert_eq!(got.as_slice(), b"AOPOS 36.084567 -115.153210 62.5 92.0\n");
    }

    #[test]
    fn garbage_replies_are_treated_as_silence() {
        let mut daemon = FakeDaemon::new().expect("daemon bind");
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 300,
            hold_timeout_ms: 60_000,
        };
        let mut host = GateHost::new(daemon.addr(), cfg).expect("host");
        host.arm_at(0);
        wait_for(|| daemon.recv_query(), 1000);
        daemon.reply(b"HTTP/1.1 200 OK\n");
        // Garbage ignored; silence deadline eventually releases.
        assert_eq!(host.tick_at(100), GateAction::None);
        assert_eq!(host.tick_at(400), GateAction::Release);
    }
}

// ---------------------------------------------------------------------------
// Position reporting: the plugin reads the aircraft position via the XPLM SDK
// and sends it to the streamer daemon over the same UDP channel as the gate
// queries (RREF is broken on XP12.4.5-b1 — bead-2gq — so the SDK path is the
// reliable position source).
// ---------------------------------------------------------------------------

/// Throttle + formatting for position datagrams. Pure logic; the host does
/// the SDK reads and the socket send.
pub struct PosReporter {
    last_sent_ms: Option<u64>,
    period_ms: u64,
}

impl PosReporter {
    pub fn new(period_ms: u64) -> Self {
        Self {
            last_sent_ms: None,
            period_ms,
        }
    }

    /// Should a position datagram be sent now? (First call sends.)
    pub fn due(&mut self, now_ms: u64) -> bool {
        let due = match self.last_sent_ms {
            None => true,
            Some(t) => now_ms.saturating_sub(t) >= self.period_ms,
        };
        if due {
            self.last_sent_ms = Some(now_ms);
        }
        due
    }
}

/// Wire format sent to the daemon: `AOPOS <lat> <lon> <gs_mps> <track_deg>\n`
/// (6-decimal degrees; gs in m/s, track in degrees true). The daemon derives
/// the path ahead from speed+track (orthostudio-xp's rings model).
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct PosPacket {
    pub lat: f64,
    pub lon: f64,
    pub gs_mps: f32,
    pub track_deg: f32,
}

pub fn encode_position(lat: f64, lon: f64, gs_mps: f32, track_deg: f32) -> Vec<u8> {
    format!("AOPOS {lat:.6} {lon:.6} {gs_mps:.1} {track_deg:.1}\n").into_bytes()
}

/// Parse a position datagram (daemon side). Mirrors [`encode_position`].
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

#[cfg(test)]
mod pos_tests {
    use super::*;

    #[test]
    fn pos_reporter_throttles_to_period() {
        let mut r = PosReporter::new(1000);
        assert!(r.due(0), "first call sends");
        assert!(!r.due(999));
        assert!(r.due(1000));
        assert!(!r.due(1500));
        assert!(r.due(2000));
    }

    #[test]
    fn position_wire_format_roundtrips() {
        let bytes = encode_position(36.084_567, -115.153_21, 62.5, 92.0);
        assert_eq!(bytes, b"AOPOS 36.084567 -115.153210 62.5 92.0\n");
        let p = parse_position(&bytes).expect("parse ok");
        assert!((p.lat - 36.084_567).abs() < 1e-6);
        assert!((p.lon + 115.153_21).abs() < 1e-6);
        assert!((p.gs_mps - 62.5).abs() < 1e-3);
        assert!((p.track_deg - 92.0).abs() < 1e-3);
    }

    #[test]
    fn parse_position_rejects_garbage_and_out_of_range() {
        assert_eq!(parse_position(b"AOQ1\n"), None);
        assert_eq!(parse_position(b"AOPOS x y 1 1\n"), None);
        assert_eq!(parse_position(b"AOPOS 91.0 0.0 1 1\n"), None);
        assert_eq!(parse_position(b"AOPOS 0.0 -181.0 1 1\n"), None);
        assert_eq!(parse_position(b"AOPOS 36.0\n"), None, "missing fields");
        assert_eq!(
            parse_position(b"AOPOS 36.0 -115.0 1 1 5\n"),
            None,
            "extra field"
        );
        assert_eq!(
            parse_position(b"AOPOS 36.0 -115.0 -10 90\n"),
            None,
            "gs out of range"
        );
    }
}

impl GateHost {
    /// Send an aircraft-position datagram to the daemon (SDK position feed;
    /// RREF is broken on XP12.4.5-b1 — bead-2gq — so the plugin reports
    /// position over the gate channel instead).
    pub fn send_position(&mut self, lat: f64, lon: f64, gs_mps: f32, track_deg: f32) {
        let _ = self
            .socket
            .send_to(&encode_position(lat, lon, gs_mps, track_deg), self.daemon);
    }
}
