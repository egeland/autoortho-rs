# ADR: Replace FUSE/Dokan With Plugin-Gated Real-Files Serving

**Date:** 2026-12-13
**Status:** Accepted — phases 2-3 implemented (materializer + gate plugin + streamer); phase 5 removal complete: `src/fuse/`, Dokan/unifuse/macFUSE deps and the `fuse` feature are deleted. Final flight verification pending on ao-pc. **Superseded in part:** the phase-4 "streamer daemon" delivery model (a separate `streamer.exe` binary) is replaced by a service inside the `autoortho` binary (`autoortho stream`) — see `docs/adr/single-binary-stream-service.md`.
**Evidence:** `docs/benchmarks/xplane-plugin-spike.md`, bead-svv spike (PR #517)

---

## Context

The FUSE/Dokan serving path carries a recurring class of kernel-driver bugs
and install friction: Dokan timeouts (error 1450, fixed at 600s), junction
restart recovery, 'Insufficient system resources' under memory pressure,
Dokan install/admin requirements, and macFUSE on macOS. The mount exists to
serve tiles on demand — X-Plane blocks on file reads, which doubles as our
flight-load gate.

A feasibility spike (bead-svv, `tools/xplane-plugin`) proved in Rust:
- a cdylib `.xpl` loads in X-Plane 12 (Windows MSVC verified on ao-pc),
- receives `XPLM_MSG_PLANE_LOADED` (102) before scenery reads,
- writes real files into `Custom Scenery` and runs `XPLMReloadScenery`.
- Measured full-reload cost: **24.2 s blocking** — in-flight reload is not
  viable; tiles must exist as real files *before* X-Plane reads them.

OrthoStudio XP (reference: `native/xplane_plugin/live_gate.c`,
`src/orthostudio/live/`) ships this architecture in Python+C: streamer
writes ortho textures into real pack paths pre-flight; a small plugin holds
flight load until the streamer reports ground ready. Their measured flight
start: 56 s vs 297 s for python-AutoOrtho-on-FUSE, same machine.

## Decision

**Replace the FUSE/Dokan serving layer with plugin-gated real-files
serving, completely.** The tile pipeline (fetch, DDS generation, caching,
fallbacks, healer — `src/pipeline/`, `src/tiles/`, `src/services/`) is
unchanged; only delivery changes: instead of virtual files served through a
kernel driver, the daemon **materializes DDS files at their real paths
inside installed scenery packs** before X-Plane reads them.

### Architecture

| FUSE role today | Replacement |
|---|---|
| On-demand tile reads | Pre-flight materializer (position-driven prefetch writes real DDS via existing tile pipeline) |
| Implicit load gate (blocking reads) | Explicit gate plugin: holds flight load until pack is ready (UDP to daemon, OrthoStudio live_gate pattern), fails safe — no daemon → X-Plane proceeds |
| Path virtualization (`src/fuse/mod.rs` DDS parser) | Reverse mapping: tile (row, col, maptype, zoom) → real file `<pack>/textures/<row>_<col>_<maptype><zoom>.dds` |
| Fallback tile on fetch failure | Materializer writes fallback DDS to the real path — X-Plane never reads a missing file |
| Partial-tile retention + healer | Unchanged; healer writes real files instead of cache entries |
| `AOISWORKING` marker / `.poison` shutdown | Plugin↔daemon handshake replaces both |

### Phases and exit criteria

1. **Phase 2 — cold-start spike** (next): with no mount present, write real
   DDS for an area into an installed pack, launch X-Plane, verify imagery.
   Exit: X-Plane serves the flight from real files only, tile path mapping
   verified against an installed AutoOrtho pack layout.
2. **Phase 3 — gate plugin**: hold flight load until daemon ready; progress
   surface (Win32 first); fail-safe on daemon loss. Exit: flight never
   starts over unready ground; kill daemon mid-hold → X-Plane proceeds.
3. **Phase 4 — streamer daemon**: position tracker (existing UDP RREF loop)
   + prefetch + materializer + healer behind existing `services` traits.
   Exit: E2E on ao-pc equals bead-br5 tile-completeness numbers without any
   mount.
4. **Phase 5 — retire the mount**: delete `src/fuse/` (mount, Dokan, unifuse,
   macFUSE deps), mount UI screens, mount config (Dokan timeout, junction
   recovery), poison-pill shutdown; plugin install becomes a copy step.
   Exit: `cargo build` has no FUSE feature; e2e docs updated.

### Risks

- Pack layout variants (SimHeaven, differing pack naming) — materializer
  must discover packs like X-Plane does, not assume one layout.
- Late `_lit` textures: X-Plane never re-reads held textures (OrthoStudio
  verified); materializer must finish before gate release.
- Gate hold UX per-platform (Win32/Cocoa/X11) — start with Win32 (the
  Dokan-pain platform); hold-skip escape hatch mandatory.
- Plugin file on macOS may trip Gatekeeper quarantine for downloaded
  binaries; document or sign in Phase 5.
- Long-haul: in-flight new-area loads need the daemon to keep writing; no
  reload — X-Plane picks up only not-yet-held textures (acceptable: matches
  FUSE behavior for uncached regions).

## Consequences

- Kernel-driver bug class (Dokan/macFUSE) disappears entirely; admin
  installs disappear.
- First-flight cold start becomes visible and bounded (gate shows progress)
  instead of hidden inside blocking reads.
- `src/fuse/` (~2.5k lines + Dokan/unifuse/macFUSE deps) becomes deletable;
  the `fuse` feature flag retires in Phase 5.
- `tools/xplane-plugin` spike crate graduates into the Phase 3 gate plugin,
  then stays as the in-sim component.

## Phase 2 Evidence (2026-12-13, bead-ayx)

- **Path contract vs real packs (ao-pc survey)**: python-AutoOrtho region
  packs (`z_ao_na` etc.) carry `terrain/<row>_<col>_BI<zoom>.ter` files whose
  `BASE_TEX_NOWRAP` line references `../textures/<row>_<col>_BI<zoom>.dds` —
  byte-identical to the materializer's output format
  (`scenery::materialize::dds_file_name`, roundtrip-locked to
  `tiles::dds_path::DdsPathParser`). `ZL*.png` files in real packs are
  python-AutoOrtho streaming sources; X-Plane reads the DDS. Aerosoft-style
  packs (`Orthophoto/*.pol`) are out of scope.
- **Live pipeline proof (macOS, real network)**: lat -33.86 lon 151.21
  zoom 16 → `39325_60294_BI16.dds`, 22,369,776 bytes, 4096×4096 DXT5
  validated via header check, written through production `TileResolution`
  (arcgis) + atomic rename. Uncached single tile took 149 s (arcgis
  soft-throttle + 256-chunk assembly; ~4 s/tile observed warm on ao-pc,
  bead-br5).
- **Graduation**: materializer core now lives in `src/scenery/materialize.rs`
  (path fns, atomic write, `TileSource` trait, `production_source`,
  `pack_tiles`/`parse_ter_name` enumeration, `prepare_region` with
  resume + per-tile failure tolerance). CLI: `autoortho prepare --pack
  <root> --lat --lon [--radius_km] [--provider]`. The
  `tools/pack-materializer` prototype crate was deleted; its tests moved
  with the code.
