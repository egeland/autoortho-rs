# Scenery Module

## Purpose

Scenery pack discovery, download, installation, and management. Handles SimHeaven integration.

## Ownership

- `mod.rs` — Module re-exports
- `discovery.rs` — Find installed scenery packs on disk
- `download.rs` — HTTP downloads with resume support, SHA256 verification,
  progress tracking, superseded-zip cleanup (`clean_superseded_zips`)
- `extract.rs` — ZIP extraction with progress reporting, path traversal protection
- `installer.rs` — Pack metadata (`PackInfo`), save/load/list, re-exports from download/extract
- `orchestrator.rs` — Business logic: region discovery, download+install workflow, progress tracking
- `materialize.rs` — Pre-flight DDS materialization (plugin-gated backend,
  phase 2+ of `docs/adr/plugin-real-files-backend.md`): enumerates pack tiles
  from `terrain/*.ter` names, resolves through the production
  `TileResolution` pipeline, writes real DDS atomically into `textures/`.
  Path contract locked to `tiles::dds_path::DdsPathParser`; DDS bytes validated
  by `validate_dds`. CLI: `autoortho
  prepare`. Phase-3 streamer service (`autoortho stream`) reuses this module.
  GEOMETRY CONTRACT (bead-846): a `.ter R_C_BI<Z>` is the NW CORNER of a
  16×16 block of provider tiles at zoom Z (`PACK_BLOCK = 16`,
  `pack_tile_bounds()`); `tile_overlaps_box` and streamer `tile_center` use
  the full block extent — never single-tile bounds (16× too small, ~1 km off).
- `packs_ini.rs` — Parse `packs.ini` configuration
- `paths.rs` — `mount_dir()`, scenery path resolution
- `simheaven.rs` — SimHeaven X-World integration

## Local Contracts

- `mount_dir()` — legacy `z_autoortho` path under Custom Scenery; kept only for
  startup migration of pre-real-files installs (see `paths.rs` docs)
- Packs distributed via GitHub releases from `autoortho-scenery` repo
- `packs.ini` defines installed pack metadata
- Disk-growth policy (bead-05b, user decision): **warn-only, never evict**.
  Materialized tiles are read directly by X-Plane — deleting them mid-flight
  risks missing-texture alerts. Visibility instead: dashboard Disk row
  (`installer::pack_footprint_bytes`, 60 s throttle) + pre-download space
  warning (`download_space_warning`, 2x headroom) + `autoortho doctor` checks.
- Pack-order enforcement (bead-3p8, ADR scenery-packs-ini-ordering):
  `packs_ini::pack_order_violation` detects ortho `z_` entries above enabled
  non-ortho entries; surfaced as a doctor warning (`doctor::pack_order_check`,
  CLI + GUI). `ensure_pack_entry` appends at the end — keep that behavior;
  the check catches manual reordering afterwards.
- Route suggestion (bead-x91): DSF cell naming = boundary nearer zero
  (`trunc()` toward zero): KLAS → `+36-115.dsf`, Sydney → `-33+151.dsf`.
  Catalog source repo (`kubilus1/autoortho-scenery`, master) carries
  `<region>_tile_list`; zip N holds lines N*125..(N+1)*125
  (`TILE_LIST_CHUNK_SIZE`, Makefile.tiles SPLITSIZE convention). Live
  mapping verified by the opt-in test `test_live_suggest_klas`
  (`cargo test -- --ignored`). UI: Scenery screen "Suggest for route".
- DSF files define tile coverage; DDS textures generated on-the-fly
- `installer.rs` re-exports `download` and `extract` for backward compatibility
- Ortho (z_) pack entries MUST sit at the END of `scenery_packs.ini` (below
  `*GLOBAL_AIRPORTS*` and landmark/airport packs). An ortho DSF above them
  suppresses airport/landmark rendering for cells it covers (confirmed
  2026-11-08, bead-2aa; contract: `docs/adr/scenery-packs-ini-ordering.md`).
  `ensure_pack_entry` appends at the end - preserve
  that behavior
- Commenting a pack out in `scenery_packs.ini` does NOT disable it while its
  directory exists: X-Plane drops the comment and re-adds the entry on rescan

## Work Guidance

- `download.rs` — HTTP logic, resume via Range header, SHA256 verification
- Superseded-zip rule (bead-jj4, user decision): the newest region zip is
  never deleted; older `z_<id>_`/`y_<id>_` zips (+ `.sha256` sidecars) are
  deleted only after a newer zip of the same region extracted successfully
  (mtime < newest extracted, not itself extracted this run). Hooked in
  `orchestrator::download_and_install_packages` after the extract loop.
- `extract.rs` — ZIP extraction, uses `extract_unwrapped_root_dir` for single-root archives
- `installer.rs` — `PackInfo` metadata, `save_pack_info()`, `load_pack_info()`, `list_installed_packs()`
- `orchestrator.rs` — `download_and_install_region()` coordinates the full workflow
- `materialize.rs` — `prepare_region()` is resume-safe (skips existing
  non-empty DDS), continues past per-tile failures, reports progress via
  callback. `prefetch_packs()` (bead-p5y) is the multi-pack/multi-box
  variant: deduplicated box-union selection with cooperative cancel —
  the ONE mechanism behind GUI route + airport prefetch (no DdsCache
  writes; pack files are canonical). `production_source(provider,
  dds_cache)` builds the shared pipeline source; passing a `DdsCache`
  (bead-ntj) persists generated tiles to `<cache_dir>/dds` so the healer
  finds incomplete tiles. `None` = memory-only.
  DSF/ter-only packs: DDS bytes come from the network pipeline; there are no
  source images in packs.
- `discovery.rs` scans X-Plane directories for scenery packs
- `paths.rs` provides cross-platform path resolution
- `simheaven.rs` is optional integration

## Verification

- `cargo test --lib scenery`
- `download.rs` tests: has_partial_downloads, clean_downloads,
  clean_superseded_zips (newest-kept matrix, filetime mtimes)
- `extract.rs` tests: extract_zip, extract_with_progress, traversal protection
- `installer.rs` tests: save/load pack info, list installed, uninstall, migrate
- `orchestrator.rs` tests: DownloadProgress tracking
- `materialize.rs` tests: path-contract roundtrip via DdsPathParser, atomic
  write residue, enumeration junk-skipping, region overlap, resume/skip,
  failure tolerance: `cargo test --lib scenery::materialize`

## Child DOX Index

None — flat module.
