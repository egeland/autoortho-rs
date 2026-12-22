# ADR: Gate Wire Protocol — Versioned, Additive-Only

**Date:** 2026-12-22
**Status:** Accepted
**Relates:** `single-binary-stream-service.md`, bead-wct, bead-1wm, bead-2gq

---

## Context

Three independently-deployed binaries share one UDP contract on the gate port
(`[streaming] gate_bind`, default 4390):

1. **Daemon** — `autoortho stream` or the GUI's in-process streamer
   (`src/streamer.rs` `serve_queries`).
2. **Gate plugin** — `tools/xplane-plugin` inside X-Plane; sends `AOQ1\n` polls,
   parses `AOR1` replies **strictly** (fixed field count; any garbage or silence
   is treated as "no reply" — the fail-safe path, never a panic).
3. **GUI status poller** — 1 Hz `poll_gate` (`src/ui/handlers/services.rs`).

Users update these at different times (plugin ships with X-Plane resources,
daemon/GUI ship from this repo). The plugin's `parse_reply` rejects anything
that doesn't match `AOR1 <ready:0|1> <done> <total>` exactly — so changing
`AOR1`'s shape breaks old plugins against new daemons and vice versa.

## Decision

The protocol is **versioned and additive-only**:

- `AOQ1\n` → `AOR1 <ready:0|1> <done> <total>\n` — **frozen**. Never add,
  remove, or reorder fields.
- `AOPOS <lat> <lon> <gs_mps> <track_deg>` — plugin → daemon position datagram;
  any other non-query datagram is ignored by the daemon.
- **New capabilities get new query/reply pairs**, never new `AOR1` fields:
  `AOQ2\n` → `AOR2 <primary_id> <demoted:0|1> <remaining_secs|-> <consec_fails>
  <rate_limit_hits>\n` (provider failover health, bead-1wm).
- A daemon that doesn't know a query simply stays silent; the poller times out
  (500 ms) and degrades gracefully (GUI hides the provider part of the row).

## Consequences

- Daemon, plugin, and GUI update independently without bricking each other.
- Adding `AOQ3`/`AOR3` (or any `AOQn`) is the only way to extend the wire;
  extend `AOR1` and you break the strict parser contract.
- Every new pair must ship on both sides with a test: codec roundtrip +
  parser strictness on the daemon (`src/streamer.rs`), fail-safe parse on the
  plugin (`tools/xplane-plugin/src/gate.rs`).
- The protocol lives in three places that must stay aligned: `src/streamer.rs`
  module docs + constants, plugin `gate.rs`, GUI poller. A change to one is a
  change to all three.
