# arcgis soft-throttling of sustained bulk fetches

**Claim:** The arcgis imagery endpoint soft-throttles sustained bulk fetches
without returning 429s; the effective fetch rate is provider-side, not set
by our rate limiter.

**Measurement:** 2026-11-08, bead-3r4. Same machine and build as
`windows-e2e-mount.md`. Real X-Plane 12 flight load at YSSY through the
Dokan mount, empty caches:

- Initial "Reading new scenery files" phase took ~2 h 15 min, bounded by
  arcgis throughput oscillating between 2 and 9 tiles/min
- No 429 responses in the log at any point
- Our own limiter (20 rps) never saturated
- Totals for the session: 2,928 mount reads, 307 tiles generated, cache
  902 files / 3.99 GB

**Implication:** Time estimates for bulk operations must assume
provider-side throttling (single-digit tiles/min worst case), not our
configured rate — see bead-5pr (cost estimates before bulk operations).

**Reproduce:** Point a bulk fetch at arcgis with our limiter configured
high; log per-tile fetch timestamps over ≥30 min and compare achieved rate
against the limiter.
