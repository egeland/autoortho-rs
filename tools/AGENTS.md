# Tools

## Purpose

Prototype and helper crates outside the shipped binary. Also hosts dev/deploy
scripting for the shipped product (`deploy-pc.ps1`). PROTOTYPE crates are
spike-grade: keep scope small, mark clearly, delete or graduate via an ADR
phase — do not wire them into production code paths.

## Ownership

- `xplane-plugin/` — GATE PLUGIN (graduated from the bead-svv spike per
  `docs/adr/plugin-real-files-backend.md`; bead-w8g renamed lib
  `ao_spike` → `ao_gate` and deleted the probe machinery). `src/gate.rs` is
  the bead-pn3 gate state machine + UDP reply codec + aircraft-position
  reporting (SDK dataref read, `AOPOS` datagrams — RREF is broken on
  XP12.4.5-b1, bead-2gq). Host FFI wiring lives in `src/lib.rs` (flight
  loop + PLANE_LOADED hold). Releases ship `ao_gate-<platform>.xpl`.
  See its README.
- `xplane-simulator/` — Tile DDS generator for benchmarks/test environments.
- `deploy-pc.ps1` — Windows PC (ao-pc) build/test/deploy script for the app +
  gate plugin. Owns the deploy contract: plugin container layout
  (`Resources\plugins\ao_gate\win_x64\ao_gate.xpl`), X-Plane/app lock checks,
  MD5 verification, legacy artifact backup, PS 5.1 cargo-stderr trap.
  Not a crate — plain dev tooling; invoked per root AGENTS.md "Windows PC
  (ao-pc) Deploy".
- `refresh-airports.sh` — regenerates `data/airports_icao.csv` (bundled ICAO
  lookup, embedded via `include_str!` at compile time — never auto-refreshes)
  from OurAirports. Manual: run, review diff, commit. Filters junk/sentinel
  rows (XXXX, pole fakes).

## Local Contracts

- Tool crates are workspace members; dep on the root crate via
  `autoortho = { path = "../.." }`.
- The pack materializer graduated into `src/scenery/materialize.rs`
  (bead-ayx phase 2); see `scenery/AGENTS.md`. Tool crates must never depend
  on `src/fuse` mount code — phase 5 deletes it.

## Verification

- Per crate: `cargo test -p <crate>`
- Workspace: `cargo fmt`, `cargo clippy --workspace --all-features -- -D warnings`

## Child DOX Index

(none — leaf modules)
