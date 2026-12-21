# ADR: Background Tile Healing and the Materialized-File Bridge

**Date:** 2026-12-21
**Status:** Accepted
**Relates:** `plugin-real-files-backend.md`, `partial-tile-imagery-retention.md`, bead-ovk

---

## Context

When the imagery provider soft-throttles (ArcGIS oscillates 2–9 tiles/min under
load), per-chunk fetches fail during tile generation. The assembler fills failed
chunks with the fallback color and the tile is disk-cached as-is. Because the
cache never re-visited incomplete tiles, those dark-green patches were permanent.
Observed during the 2026-11-08 real X-Plane load: **8.8% of chunks failed**
(15088/170752, worst tile 93/256 chunks bad).

A healer was built for this (PR #508, mount era): `DdsCacheMetadata` records
`fallback_indices` + an `attempts` counter, `heal_pass` re-generates incomplete
tiles (capped at `MAX_ATTEMPTS = 3`, 20 tiles/pass, 15-min cadence), and it was
live-verified on ao-pc (40/295 legacy tiles healed). But the healer was **orphaned**
when phase 5 removed `run_with_mount` — `spawn_healer` had zero production callers,
so healing ran nowhere in the current single-binary app.

A deeper gap: the healer regenerates the **disk cache**, but X-Plane now reads
**materialized files** (junctions into `Custom Scenery`). `tile_is_materialized`
counts any non-placeholder file with content as done, so a best-effort file with
baked-in fallback was never re-materialized. Cache-only healing could not reach
what the simulator sees.

Finally, the fetcher's chunk state machine trapped error-state chunks:
`Chunk::set_fetching` only transitioned from `Missing`, so once a chunk errored it
could not be re-fetched within its LRU lifetime. Production healing had only ever
worked via incidental LRU eviction dropping the error chunks — healing was
fragile and timing-dependent.

## Decision

1. **Re-wire the healer into the stream service.** `start_service` (the only
   continuous materializer) spawns `spawn_healer` alongside the worker and
   tracker. This covers both `autoortho stream` (CLI) and the GUI streaming
   toggle. The healer runs on the same `watch` shutdown contract as the worker
   and is fire-and-forget — it is not stored in `StreamService` and must not
   delay `join()`.

2. **Bridge healed tiles to the files.** `heal_pass` now takes the pack roots
   and, after a successful re-generation, calls `rematerialize_healed` to
   overwrite the tile's pack file. The bridge writes **only** when the tile is
   complete (`ResolvedTile.needs_healing == false`) and the target already holds
   real imagery (exists, not a placeholder). It never degrades a file with a
   worse attempt and never creates files — first-time materialization stays
   owned by the worker / `prepare`.

3. **Surface completeness.** `ResolvedTile` gains `needs_healing`, populated
   from `DdsCacheMetadata` on cache hits and from `AssemblyResult.failed_indices`
   on fresh generation. This drives the bridge's write decision.

4. **Fix the chunk state machine.** `Chunk::set_fetching` now also transitions
   from `Error`, so a failed chunk is re-fetchable without waiting for eviction.
   Healing no longer depends on cache pressure.

5. **Gate behavior unchanged.** Best-effort tiles still count as materialized,
   so the gate opens as before; healing is a background trickle. Rationale:
   - No flight stall — the gate never waits on provider health.
   - Partial imagery (some real chunks) is preferable to default terrain.
   - Matches the proven PR #508 behavior the user already flew.

   The attempt cap (3) means a perpetually failing tile is left alone rather
   than retried forever.

## Consequences

- **Green squares self-heal** after a throttle passes: background, capped,
  gentle (20 tiles/pass, 1 s between tiles, 15-min passes, +60 s startup delay).
- **No flight-UX change** — gate readiness semantics are identical to before.
- **Healing now reaches X-Plane** — complete tiles refresh the materialized
  files, not just the cache.
- **Permanently failing tiles** (attempts ≥ 3) remain best-effort. Documented
  limitation; a manual reset is possible by deleting the tile's `.ddm` metadata.
- **Shared state is safe** — the healer shares the worker's `TileResolution`
  (disk cache + fetcher chunk cache); both are internally locked and the healer's
  rate is gentle.
- **Tests** (full-seam): `needs_healing` flag (fresh/cache-hit/complete), the
  `rematerialize_healed` pure function (complete→overwrite, incomplete/
  placeholder/missing→skip), `Chunk` Error→Fetching re-fetch, an end-to-end
  heal→rematerialize test (`FlakyProvider` Err→Ok models throttle recovery), and
  `spawn_healer` watch-shutdown termination.