# Tools

## Purpose

Prototype and helper crates outside the shipped binary. PROTOTYPE crates are
spike-grade: keep scope small, mark clearly, delete or graduate via an ADR
phase — do not wire them into production code paths.

## Ownership

- `xplane-plugin/` — PROTOTYPE: bead-svv spike (PR #517, closed) graduating
  into the phase-3 gate plugin. `src/gate.rs` is the bead-pn3 gate state
  machine + UDP reply codec + aircraft-position reporting (SDK dataref read,
  `AOPOS` datagrams — RREF is broken on XP12.4.5-b1, bead-2gq). Host FFI
  wiring lives in `src/lib.rs` (flight loop). See its README.
- `xplane-simulator/` — Tile DDS generator for benchmarks/test environments.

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
