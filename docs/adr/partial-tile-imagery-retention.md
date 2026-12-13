# ADR: Retain Partial Tile Imagery; Heal in Background

**Date:** 2026-12-13 (decision first verified in the field 2026-11-08, bead-3r4)
**Status:** Accepted

---

## Context

A tile is a grid of chunks fetched from the imagery provider. Providers
soft-throttle sustained fetching (arcgis oscillated 2–9 tiles/min during a
real X-Plane load, with no 429s), so chunks of a tile can fail
non-deterministically. If incomplete imagery were discarded, the mount read
would fail and X-Plane would get nothing for that tile — and the next pass
would re-fetch everything.

## Decision

Tiles with failed chunks are still generated and served:

1. Failed chunks are filled with the fallback color and recorded in
   `AssemblyResult::failed_indices`; the tile metadata marks the tile
   `needs_healing()`.
2. The tile is disk-cached as-is and served immediately — X-Plane gets a
   mostly-correct tile instead of a hole.
3. The healer (`src/tiles/healer.rs`) re-generates marked tiles gently in
   the background: 20 tiles per pass, 15-minute pass interval, max 3
   attempts per tile, 1 s between tiles, first pass delayed 60 s so it
   never competes with X-Plane's initial tile flood.

## Consequences

- No empty ground under provider throttling; sharpness recovers on later
  looks (X-Plane re-reads tiles as the aircraft returns).
- The cache never permanently "sticks" broken: bounded healing attempts,
  after which a perpetually failing tile is left alone.
- Slight extra background load; bounded by the healer constants.

## Alternative Rejected

Blocking tile generation until all chunks succeed: the mount read can then
exceed any mount timeout (see `dokan-mount-timeout.md`), so X-Plane either
waits minutes or gets an error — worse than a patchy tile.
