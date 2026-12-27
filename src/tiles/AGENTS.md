# Tiles Module

## Purpose

Tile engine: coordinate math, chunk management, tile assembly, prefetching, provider abstraction, network fetching, fallback handling.

## Ownership

- `coords.rs` — Lat/lng ↔ tile coordinate conversion
- `chunk.rs` — Tile chunk types and chunk-level operations
- `assembler.rs` — Assemble DDS from fetched image chunks
- `tile.rs` — Tile types, tile-level operations
- `zoom.rs` — `ZoomRule` type, zoom-level calculations
- `provider.rs` — `ProviderFactory`, tile provider abstraction, `FailoverProvider` (source-level failover)
- `fetcher.rs` — `TileFetcher`, HTTP tile fetching; transient chunk errors
  (`NetworkError`/`RateLimited`) retry up to 3 attempts with linear 250 ms
  backoff (bead-1cm); `NotFound`/`InvalidCoordinates` single-attempt
  (coverage gap → assembler fallback color is correct)
- `prefetch.rs` — `SpatialPrefetcher`, route-based prefetch logic
- `route_prefetch.rs` — `RoutePrefetchEngine`, SimBrief integration loop
- `fallback.rs` — `FallbackConfig`, `FallbackLevel`, fallback DDS generation
- `rate_limiter.rs` — Per-provider rate limiting
- `apple_token.rs` — Apple Maps token handling
- `tile_cache.rs` — tile cache: memory LRU + optional `DdsCache` disk backend + upserving
- `tile_generator.rs` — Tile generation pipeline. Chunk fetch is bounded-concurrent (`fetch_chunks_concurrent`, 8 in flight, bead-0x4); results must stay in INDEX order (`buffered`, never `buffer_unordered` — completion order would paste imagery into the wrong tile quadrant).
- `tile_resolution.rs` — Tile resolution orchestrator
- `healer.rs` — background re-generation of incomplete disk-cached tiles + re-materialization of healed files into installed packs
- `assembly_pipeline.rs` — `AssemblyPipeline` service trait wrapper

## Local Contracts

- `ZoomRule` is re-exported from `config.rs` for backward compat
- `FallbackConfig` / `FallbackLevel` re-exported from `config.rs`
- Prefetch uses `SpatialPrefetcher` with optional `RoutePrefetchConfig`
- `RoutePrefetchEngine` owns the SimBrief integration loop (was in main.rs)
- `TileFetcher` requires runtime handle (tokio)
- `AssemblyResult.failed_indices` lists chunks filled with fallback color;
  `DdsCacheMetadata.fallback_indices` persists them, `attempts` counts healing
  passes (serde-default for pre-existing .ddm files)
- Incomplete tiles are identified by `DdsCacheMetadata::needs_healing()`;
  `TileResolution::regenerate()` re-generates bypassing cache and bumps
  `attempts`; healer caps at `MAX_ATTEMPTS` (3)
- `ResolvedTile.needs_healing` surfaces incompleteness (cache hit → metadata,
  fresh generate → `failed_indices`); drives the healer's file bridge
- `heal_pass(resolution, pack_roots, …)` re-materializes healed COMPLETE tiles
  into existing real pack files via `rematerialize_healed` (writes only complete
  + non-placeholder existing files; never degrades, never creates — first-time
  materialization stays owned by the worker/prepare)
- `spawn_healer` runs on the `watch` shutdown contract (like `run_tracker` /
  the worker) and is wired into `streamer::start_service` (fire-and-forget;
  must not delay `StreamService::join`). See
  `docs/adr/background-tile-healing.md`
- `Chunk::set_fetching` transitions from `Missing` OR `Error` — an error-state
  chunk is re-fetchable, so healing does not depend on LRU eviction
- Disk cache keys: canonical `row_col_MAP_zoom` (`DdsCache::tile_key`, used by
  TileResolution, prefetch, fallback writes — bead-ntj). Legacy
  `col_row_MAP_zzoom` entries are read-compat only (FallbackSystem lower-zoom
  scan, `healer::parse_tile_key`); never write them
- `FailoverProvider` wraps the configured primary with an evidence-backed backup
  chain (`failover_chain_ids`): non-Bing/Esri → BI→ARC, BI → ARC→YNDX,
  ARC → BI→YNDX; never includes GO2 (ToS bans bulk tile download). Error budget
  (default 10 consecutive failures or 3× 429) demotes the primary for 10 min;
  it is probed every 60 s and restored on first success. `NotFound` (coverage
  gap) routes to the chain for that tile without demoting. Production wiring is
  `ProviderFactory::create_failover` (GUI fetcher, `production_source`, route
  prefetch, CLI/dev tile tests). Decision record:
  `docs/adr/provider-failover-chain.md`; evidence: `docs/provider-failover-research.md`
- Provider fetches are bounded (bead-u8u): `fetch_image` wraps the HTTP call in
  `tokio::time::timeout` (`FETCH_TIMEOUT` = 15 s; the shared reqwest clients also
  set `.timeout()`). A black-holing provider (e.g. Google throttling bulk
  download) yields `NetworkError("fetch timeout…")` instead of hanging, so
  FailoverProvider counts it as a failure and one dead provider can no longer
  stall the streamer worker forever. Maps to `NetworkError` (not a new variant)
  to reuse the existing failover classification
- Failover health is observable (bead-1wm): `FailoverProvider::health()` returns
  a `ProviderHealth` snapshot (primary id, demoted + remaining window, budget
  counters); the `TileProvider::provider_health()` trait default is None, so
  pass-throughs (`TileFetcher` → `TileGenerator` → `TileResolution`) are Some
  only for failover-wrapped providers. The streamer gate serves it as an
  additive query `AOQ2` → `AOR2 <primary_id> <demoted:0|1> <remaining_secs|->
  <consec> <hits>` (AOQ1/AOR1 untouched — the gate plugin parses those
  strictly; protocol contract: `docs/adr/gate-wire-protocol.md`); the GUI
  dashboard Streaming row renders it via the 1 Hz poller.
- The streamer path-ahead (`route_aware_path`, src/streamer.rs) follows the filed
  SimBrief route when `StreamConfig.simbrief_user_id` is set and the aircraft is
  within ~10 km of it (bends with turns via `FlightPlan::get_prefetch_points`),
  else straight `path_ahead`. Bounded at the ~90 s horizon so WorkQueue bbox
  enumeration stays small; the plan is fetched once at `start_service`
  (best-effort — failure logs and falls back to straight track). bead-j95

## Work Guidance

- `provider.rs` is the entry point for adding new tile sources
- `prefetch.rs` depends on `xplane::FlightDataStore` (via `FlightDataTracker` trait) for position
- `route_prefetch.rs` encapsulates SimBrief flight plan prefetch logic
- Rate limiter is per-provider, not global
- Provider failover chain + coverage/ToS evidence: `docs/provider-failover-research.md`

## Verification

- `cargo test --lib tiles`
- `route_prefetch.rs` tests: engine creation, SimBrief integration
- `healer.rs` tests: key parsing (both formats), heal pass behavior (heal +
  attempt cap), `rematerialize_healed` file bridge (complete→overwrite,
  incomplete/placeholder/missing→skip), end-to-end heal→rematerialize
  (`FlakyProvider` Err→Ok), `spawn_healer` watch-shutdown termination
- `chunk.rs` tests: state machine incl. Error→Fetching re-fetch
- `provider.rs` failover tests: chain ids (skip primary, never GO2), demote on
  consecutive failures and on 429, NotFound routed to chain without demoting,
  probe→restore, chain-exhausted error, healthy primary untouched chain; fetch
  timeout on a hanging server returns `Err` within bound (bead-u8u)
- `route_aware_path` tests (streamer.rs): no-plan == straight, off-route falls
  back, on-route bends with the turn, bounded to the ~90 s horizon

## Child DOX Index

None — flat module.
