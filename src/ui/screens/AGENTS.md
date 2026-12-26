# UI Screens

## Purpose

Individual screen implementations for the iced desktop UI.

## Ownership

Each file implements one screen's `view()` and associated message handling:

- `welcome.rs` — First-run welcome wizard
- `setup.rs` — X-Plane path configuration
- `settings.rs` — Config editor (zoom rules, cache, provider, UI scale, Streaming look-ahead/readiness radii sliders — `ready_km` clamped to `ahead_km` by the handlers, bead-bo4)
- `dashboard.rs` — Live status display, tile stats, flight info; Services
  section has the Streamer row with its own Start/Stop toggle and live
  queue/position detail (streamer_detail_text helper, bead-wct); status
  detail text must be `Length::Fill` so long detail never starves the row
  buttons (bead-qm4, same pattern as bead-10e), the Gate
  plugin row (file-presence status + "Install plugin…" file picker →
  `xplane::gate_plugin::install`, bead-bdn), plus provider failover state
  from the gate AOQ2 health poll (bead-1wm). Route Prefetch stages a
  cost-estimate confirm dialog (REAL pack-tile count / GB / ETA) before
  starting unless `flight.prefetch_auto_start` (prefetch_confirm_dialog,
  bead-5pr); confirm runs the STAGED boxes in `prefetch.pending_boxes`
  (bead-p5y: route corridor + airport area share one mechanism —
  `prefetch_packs` materializes into packs, no DdsCache writes), plus a
  Disk row (free space / cache usage / scenery footprint via
  `disk_row_detail`, warn-only amber thresholds, bead-05b), a
  Flight-readiness checklist (`readiness_checklist` pure function:
  packs / plugin / services / streamer / gate-ready / position feed →
  Ready/Action/Waiting) with a "Prepare for flight" button that batches
  start-services + start-streamer (`handle_prepare_for_flight`, bead-iut),
  an airport-code input + "Prefetch airport area" button (bead-ih9,
  re-pointed at pack materialization by bead-p5y: `airports::lookup`
  offline ICAO table → one box around the airport, radius
  `flight.airport_prefetch_radius_km` → staged boxes → confirm),
  and a Health panel (`health_panel_rows` + `doctor_summary_lines` pure
  functions: X-Plane / provider failover / gate state + "Run health
  check" reusing doctor::run, bead-1no).
- `developer.rs` — Debug tools, test tile generation, **Preflight Doctor**
  section (bead-i4e): "Run Doctor" button → `doctor::run(&config)` into
  `state.doctor_report`, rendered as colored PASS/WARN/FAIL lines
- `scenery.rs` — Scenery pack management UI; "Suggest for route" button
  maps the SimBrief departure airport's DSF cell to the covering package
  via the catalog source repo's per-region tile lists
  (`discovery::suggest_package_for_cell`), with one-click single-package
  Download (bead-x91)
- `about.rs` — Version info, links

## Local Contracts

- Each screen exports a `view()` function returning `Element<'_, Message>`
- Screens use `AppState` from `../state.rs`
- Message variants defined in parent `mod.rs`

## Work Guidance

- Add new screens by creating a file here and adding to `mod.rs`
- Keep screen logic minimal — complex handlers go in `handlers.rs`
- Use `helpers.rs` for shared UI components

## Verification

- `cargo test --lib ui`
- Visual testing via `cargo run -- --gui`
