# ADR: Bridge Plugin AOPOS Positions Into the Shared Telemetry Tracker

**Date:** 2026-12-22
**Status:** Accepted
**Relates:** `single-binary-stream-service.md`, `gate-wire-protocol.md`, bead-2gq

---

## Context

X-Plane 12.4.5-b1 regressed RREF dataref serving: `DatarefTracker`'s UDP RREF
loop no longer receives position updates, leaving the GUI dashboard, web UI, and
route prefetch with stale or dead telemetry. The gate plugin already carried an
SDK-side workaround — `XPLMGetDatad` reads the position datarefs in-process and
emits `AOPOS` datagrams to the streamer — but that feed only reached the
streamer's own position store. Everything else (GUI tracker row, web UI map,
prefetch position source) still depended on RREF.

Three options were on the table: (1) close the bead as obsolete, (2) bridge the
AOPOS positions into the shared tracker, (3) fix RREF handling. Option 3 was
out — the regression is upstream in X-Plane; option 1 left the GUI broken on
affected builds.

## Decision

**Bridge, don't fork the source of truth.** The streamer gate forwards every
AOPOS datagram into the shared `FlightDataTracker`:

- `FlightDataTracker::note_plugin_position(lat, lon, ground_speed_mps, track_deg)`
  — trait method, **default no-op** (test stubs and other implementors untouched).
- `FlightDataStore` overrides it: sets lat/lon/ground speed/heading,
  `connected = true`, `data_valid = is_position_valid()`, `last_update`.
  **Non-position fields (altitude, time, sun) are preserved** — AOPOS carries
  only position, and zeroing altitude would degrade telemetry on builds where
  RREF still works.
- `streamer::start_service` takes an optional `telemetry: Option<Arc<dyn
  FlightDataTracker>>`; the GUI passes its tracker, the CLI (`autoortho stream`)
  passes `None`.

## Consequences

- GUI/web telemetry survives the RREF regression on affected builds; on healthy
  builds the bridge only overwrites position fields, so full RREF telemetry is
  unchanged.
- Known caveats (documented, not bugs to fix blindly):
  - Averagers are not fed by the bridge — no production `get_averages` consumer
    exists (`shortcut:` comment in `note_plugin_position`).
  - The GUI "X-Plane tracker" row may blip Stopped during RREF reconnect cycles
    on broken builds (the RREF loop's `mark_disconnected` vs AOPOS
    `connected = true`).
  - Streamer started before services → no bridge until the streamer restarts.
- RREF support stays in place; if X-Plane fixes the regression upstream, the
  bridge remains harmless (same values via two paths).
