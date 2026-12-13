//! PROTOTYPE (bead-pn3, phase 3 prep) — gate state machine: holds X-Plane's
//! flight load until the streamer daemon reports ground ready, failing safe
//! (release on daemon silence) per docs/adr/plugin-real-files-backend.md.
//!
//! Pure logic: no FFI, no sockets, no clock reads. The host (flight-loop FFI
//! layer, later) supplies timestamps in ms and executes [`GateAction`]s;
//! `tick`/`on_*` drive transitions. UDP wire format pinned by the codec below
//! so plugin and daemon cannot drift apart.

/// One action per event, executed by the host on X-Plane's main thread.
#[derive(Debug, PartialEq, Eq)]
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
}

impl Gate {
    pub fn new(config: GateConfig) -> Self {
        Self {
            state: GateState::Idle,
            config,
            query_deadline_ms: 0,
            poll_at_ms: 0,
            hold_until_ms: 0,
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
    fn hold_budget_expires_even_with_chatty_daemon() {
        let cfg = GateConfig {
            poll_ms: 100,
            query_timeout_ms: 100,
            hold_timeout_ms: 1_000,
        };
        let mut g = Gate::new(cfg);
        g.on_plane_loaded(0);
        // Daemon keeps saying "not ready" every 200ms.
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
        assert_eq!(now, 1_000, "release must coincide with hold budget");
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
