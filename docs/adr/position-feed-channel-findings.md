# ADR: Position Feed Channels — Plugin UDP, RREF, and X-Plane Web API (Findings Record)

**Date:** 2026-12-27
**Status:** Accepted (findings record; no channel rework decided yet)
**Relates:** `gate-wire-protocol.md`, `aopos-telemetry-bridge.md`, `plugin-real-files-backend.md`; beads x0f, dl6, 1dh, 2gq, 2qd

---

## Context

Aircraft position reaches autoortho-rs through one of three possible channels,
and the choice has resurfaced twice (bead-2gq's "RREF regression", bead-x0f's
web-API investigation). Recording all three channels' findings here so a future
rework of the plugin approach starts from evidence, not re-spike:

1. **Gate plugin SDK UDP (current primary).** `ao_gate.xpl` reads datarefs
   in-process (`XPLMGetDatad`/`XPLMGetDataf`) and sends `AOPOS <lat> <lon> <gs>
   <track>` datagrams to the streamer gate at 1 Hz.
2. **RREF UDP (fallback).** `src/xplane/codec.rs` + `udp_loop.rs` subscribe to
   X-Plane's Remote DataRef protocol for full telemetry (position + altitude,
   time, sun).
3. **X-Plane Web API (candidate replacement).** Built-in web server on
   XP 12.1.1+: REST + WebSocket dataref access on `:8086`.

## Findings

### 1. Plugin SDK UDP — works, costs packaging friction

- Verified working on ao-pc across the 2026-12-26/27 flights: 1 Hz feed, gate
  hold/release, streamer fill all depend on it.
- XP12 does **not** expose `sim/flightmodel/position/true_track` or
  `mag_track` to plugins (bead-2qd live log). Fallback chain
  `true_track → mag_track → psi` ships in the plugin; `psi` (true heading) is
  wrong in strong crosswind but far better than a permanent `0` (north).
- Costs: C plugin compile, per-platform staging in `release.yml`, install into
  X-Plane plugin dir, user-visible "Install plugin" UX, plugin-lock checks in
  deploy tooling.

### 2. RREF — two independent defects, both empirical (bead-dl6, bead-1dh)

Verified against X-Plane 12.4.5-r1 on ao-pc, 2026-12-23:

- **Wire format (bead-dl6).** `encode_request` sends `b"RREF"` (4 bytes,
  412-byte request); the verified format is `b"RREF\0"` (413 bytes).
  `decode_response` parses pairs from offset 4, but XP12 answers `b"RREF,"`
  (5 bytes) + pairs — parsing from offset 4 shifts every pair one byte
  (index contains the comma) → garbage indices → `FlightDataStore` matches
  none → tracker never updates. Together these fully explain bead-2gq's
  "RREF regression": it was our codec, not an upstream X-Plane bug.
- **Lifecycle (bead-1dh).** `connect_and_track` subscribes once per connect.
  If autoortho starts before X-Plane (or X-Plane restarts), the subscribe was
  never registered server-side → no data ever arrives → telemetry dead until
  process restart. Three graded requirements, all with working reference
  implementations in orthostudio-xp `tools/xp-udp-spike` (shipped Python
  reference `src/orthostudio/live/xpudp.py`):
  1. **Main:** re-send subscriptions on each 5 s timeout (or every N
     timeouts) until the first response arrives — fixes start-order death.
  2. **Optional:** port discovery — read `_rcv_port` from
     `<X-Plane>/Output/preferences/X-Plane.prf` ("Port we receive on
     (legacy)"), validate `0 < port < 65536`, fall back to 49000; removes a
     silent-failure class when users change X-Plane's network port
     (`scenery.py:xplane_port`, spike `discover_port`, ~20 lines).
  3. **Optional polish:** Windows `SIO_UDP_CONNRESET` — sending UDP to a dead
     port makes the next recv fail WSAECONNRESET (macOS/Linux never do);
     disable via WSAIoctl 0x9800000C. Low priority: the production reconnect
     loop already survives the error as connection-lost → 5 s reconnect.

### 3. X-Plane Web API — viable, with session-lifetime caveats (bead-x0f)

- REST `http://localhost:8086/api/v3/...` + WebSocket subscription; v3
  (12.4.0+) adds flight init/update (relevant to prefetch).
- **Dataref IDs are per-session** (not stable across sim restarts): name→ID
  resolution via the datarefs list endpoint is required each session, plus a
  resubscribe flow on aircraft change.
- Disabled entirely (403) when the sim's "Disable Incoming Traffic" setting is
  on — a hard dependency on user sim settings.
- Open questions never answered (bead closed as findings-record, not solved):
  WebSocket latency/jitter vs the gate handshake; REST polling load; whether
  the plugin can be dropped entirely for XP ≥ 12.1.1; impact surface on the
  streamer gate listener, doctor checks, and release packaging.

## Decision

**Record, don't rework.** Keep the plugin SDK UDP feed as primary. bead-x0f
and bead-dl6 close as findings-records. The RREF fixes (bead-dl6 wire format,
bead-1dh lifecycle — the latter also closed as a findings-record) stay
valuable **only while RREF remains a fallback channel**: reviving RREF on a
broken build requires **both** fixes (codec bytes alone still die on
start-order; lifecycle alone still parses garbage). Neither is a prerequisite
for anything shipping today. The web-API rework is deferred until plugin
packaging friction (install UX, per-platform staging) actually hurts users.

## Consequences

- bead-x0f, bead-dl6 and bead-1dh close with pointers to this ADR. All three
  become fully moot if a future rework adopts the Web API or drops RREF;
  while RREF stays a supported fallback, bead-dl6 + bead-1dh are its revival
  checklist (wire format first, then lifecycle).
- A future channel rework must decide: (a) primary channel per sim version and
  traffic setting; (b) fallback matrix (plugin ↔ RREF ↔ REST polling);
  (c) name→ID / resubscribe lifecycle for session-scoped channels;
  (d) whether the plugin survives as fallback-only or is dropped.
- Anyone debugging "no telemetry" should check codec wire format and subscribe
  lifecycle **before** blaming X-Plane — that misattribution already cost one
  bead (2gq).