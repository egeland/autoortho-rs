# Tools

## Purpose

Prototype and helper crates outside the shipped binary. PROTOTYPE crates are
spike-grade: keep scope small, mark clearly, delete or graduate via an ADR
phase — do not wire them into production code paths.

## Ownership

- `pack-materializer/` — PROTOTYPE (bead-ayx, phase 2 of
  `docs/adr/plugin-real-files-backend.md`): materializes real DDS tiles into
  installed scenery packs to replace the FUSE mount. Tile→path mapping locked
  to `src/fuse/mod.rs` `DdsPathParser` by roundtrip tests AND validated
  against real python-AutoOrtho packs on ao-pc (see its README). `TileSource`
  trait wraps the production `TileResolution` pipeline; live network proof in
  its README.
- `xplane-plugin/` — PROTOTYPE: bead-svv spike (PR #517, closed) graduating
  into the phase-3 gate plugin. `src/gate.rs` is the bead-pn3 gate state
  machine + UDP reply codec (pure logic, unit-tested; host FFI layer comes
  with bead-pn3). See its README.
- `xplane-simulator/` — Tile DDS generator for benchmarks/test environments.

## Local Contracts

- Tool crates are workspace members; dep on the root crate via
  `autoortho = { path = "../.." }`.
- `pack-materializer` must never depend on `src/fuse` mount code — only on
  `DdsPathParser` (the path contract) and `tiles`/`services` (the pipeline).
  Phase 5 deletes `src/fuse`; this crate must survive it.

## Verification

- Per crate: `cargo test -p <crate>`
- Workspace: `cargo fmt`, `cargo clippy --workspace --all-features -- -D warnings`

## Child DOX Index

(none — leaf modules)
