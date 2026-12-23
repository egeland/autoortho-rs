# X-Plane Module

## Purpose

X-Plane integration: flight data tracking, SimBrief flight plan parsing, UDP communication.

## Ownership

- `dataref.rs` — `FlightDataStore` (thread-safe snapshot + averaging), `FlightData` builder, `FlightAverages`
- `udp_loop.rs` — `run_tracker()`, `connect_and_track()`, `datarefs` constants, reconnection loop
- `udp.rs` — UDP socket utilities
- `simbrief.rs` — `FlightPlan`, `FlightFix`, SimBrief XML parsing
- `mod.rs` — `RrefCodec`, re-exports
- `averagers.rs` — `FlightDataAverager`, `HeadingAverager`
- `traits.rs` — `FlightDataTracker`, `FlightPlanSource` traits
- `codec.rs` — `RrefCodec`, RREF packet encode/decode
- `simbrief_adapter.rs` — `SimBriefAdapter`
- `gate_plugin.rs` — gate plugin install/verify (bead-bdn): `status()`
  filesystem scan, `install()` copy into `Resources/plugins/<platform>/`,
  `platform_plugin_dir()`

## Local Contracts

- `FlightDataTracker` trait is the shared interface — implemented by `FlightDataStore`
- `note_plugin_position()` trait method (default no-op, overridden by `FlightDataStore`):
  the streamer gate server bridges plugin SDK AOPOS positions into the shared
  GUI/webui tracker so telemetry survives the RREF regression (bead-2gq,
  XP12.4.5-b1; decision record: `docs/adr/aopos-telemetry-bridge.md`).
  `start_service` takes it as an optional `telemetry` param;
  GUI passes its tracker, CLI passes `None`.
- `FlightDataStore` holds 5 averagers internally, updated on every `update()` call
- `run_tracker()` in `udp_loop.rs` calls `tracker.update(lat, lon, alt_agl_m, ...)` with named fields
- `FlightData` uses builder pattern: `FlightData::new().lat(45.0).lon(90.0)...`
- `RrefCodec::encode_request()` / `decode_response()` — RREF protocol
- Gate plugin contract (bead-bdn): deployed file is `ao_gate.xpl` inside
  `Resources/plugins/{win_x64,mac_x64,linux_x64}/`; legacy `ao_spike.xpl`
  is detection-only (pre-graduation deploys). `gate_plugin::status()` is
  pure-filesystem and reused by `autoortho doctor` (bead-i4e) and the
  dashboard row; install overwrites, never deletes other plugins

## Work Guidance

- `FlightDataStore` is the central position source — used by prefetch and web UI
- Consumers use `Arc<dyn FlightDataTracker>` — no concrete type dependency
- SimBrief parsing uses XML (quick-xml crate)
- UDP packets are fixed-size binary (little-endian)
- `udp_loop.rs` handles reconnection on connection loss
- Headless mode (`autoortho stream`) starts telemetry via `run_tracker()`;
  GUI mode starts it via `start_all_services` — both feed
  the same shared `FlightDataTracker`

## Verification

- `cargo test --lib xplane`
- Gate plugin: `cargo test --lib xplane::gate_plugin` (status/install/
  platform-dir matrix, tempdir-based, no X-Plane needed)
- Unit tests for RREF encode/decode, FlightDataStore update/averaging, builder pattern

## Child DOX Index

None — flat module.
