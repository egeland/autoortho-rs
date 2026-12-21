# ADR: Single-Binary Streamer Service (`autoortho stream`)

**Date:** 2026-12-21
**Status:** Accepted — implemented (bead-osh), verified on ao-pc Windows
**Supersedes (in part):** `plugin-real-files-backend.md` — the phase-4 "streamer
daemon" delivery model (a separate `streamer.exe` binary) is replaced by a
service inside the `autoortho` binary. The plugin-gated real-files serving
decision itself stands.

---

## Context

The phase-3/4 streamer shipped as a separate daemon binary
(`src/bin/streamer.rs`, ~166 lines of arg parsing over two library functions:
`streamer::serve_queries` and `streamer::run_worker`). That delivery model
creates friction:

- **Two binaries to build, deploy, version and exclude from AV** — the UX goal
  is one `autoortho.exe`.
- **The GUI cannot manage streaming** as a service the way it manages webui +
  tracker (`ui::start_all_services` pattern); the services-screen streaming
  toggle (bead-wct) needs a startable service, not a process to spawn.
- **Pack-path contract drift**: the orchestrator extracts region zips to
  `<data>/scenery/z_ao_<id>`, but `link_region_into_xplane` callers and
  `handle_cover_pack` expected `<data>/z_ao_<id>` (no `scenery/` level) —
  junctions and cover-pack would have failed on every fresh install. The
  ao-pc survey confirmed no `z_ao_*` dirs existed where the linkers looked.
- **Position source reality**: RREF is broken on XP12.4.5-b1 (bead-2gq,
  open); aircraft position arrives via the gate plugin's AOPOS datagrams,
  with RREF telemetry and a CLI primary-area fallback behind it.

## Decision

1. **Library service**: `streamer::start_service(StreamConfig, shutdown_rx)`
   spawns the RREF tracker, the gate query server and the materialization
   worker, and returns a joinable `StreamService` (`gate_addr`, `pos_store`,
   `join()`). Fail-fast on bad provider, unreadable packs or an unbindable
   gate address — nothing spawns on error. Position precedence inside the
   service: plugin AOPOS > RREF telemetry > primary-area fallback.
2. **CLI**: `autoortho stream` subcommand wraps the same service
   (`--pack` repeatable, `--xplane`, `--gate-bind`, `--provider`,
   `--lat/--lon`, `--ahead-km`, `--ready-km`). With no `--pack`, discovery
   uses every installed region: `list_installed_packs(data_dir)` →
   `<data>/scenery/z_ao_<id>`.
3. **One binary**: `src/bin/streamer.rs` deleted; cargo-dist ships only
   `autoortho.exe`. The previously deployed `streamer.exe` is retired.
4. **Pack-path contract**: `<data>` = `scenery_data_dir(cache_dir)` =
   `<cache>/scenery/z_autoortho`, the directory holding `<id>_info.json`.
   Pack roots are `<data>/scenery/z_ao_<id>` — the orchestrator's extract
   target is canonical. `link_region_into_xplane` takes the data root and
   joins `scenery/` internally (one place to get right); cover-pack and
   stream discovery derive roots the same way.

## Consequences

- One binary to build, deploy, sign and AV-exclude; `streamer.exe` references
  disappear from build artifacts (docs prose updated to `autoortho stream`).
- The GUI can adopt the service directly (bead-wct) without process
  management; the service contract (watch-channel shutdown, joinable handle)
  matches `start_all_services` conventions.
- Fresh installs link and cover correctly; the extract-vs-link mismatch class
  is gone by construction (linker owns the `scenery/` join).
- Headless streaming no longer needs a second executable on the flight PC —
  the gate plugin keeps talking to UDP 4390 regardless.

## Evidence (2026-12-21)

- **ao-pc Windows, live headless gate test on 4390**: `AOQ1` → `AOR1 0 0 0`
  (no position); `AOPOS -33.94 151.18 120 90` → `position update` log +
  109-tile queue around the position; real arcgis materialization
  (`157376_241152_BI18.dds`, `39344_60288_BI16.dds` into the pack's
  `textures/`); gate flipped to `AOR1 1 0 109` once the ready zone was real —
  streamer.exe semantics preserved. `autoortho streamer` is no longer a
  recognized subcommand; release build produces no `streamer.exe`.
- **Suites**: mac 697 tests green (fmt + clippy `-D warnings` clean);
  Windows 672 lib + 25 integration, 0 failed. `streamer.rs` line coverage
  93.7%.
- **Still pending** (tracked in beads, not this ADR): full X-Plane flight
  verification with the gate plugin holding flight load (bead-ayx /
  bead-pn3 UX test), and mid-hold daemon-kill fail-safe verification
  (plugin-real-files-backend phase 3 exit criterion).