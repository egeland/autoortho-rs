# Research: Tile Provider Global Coverage for Source-Level Failover

**Date:** 2026-12-21
**Bead:** bead-p8y (source-level imagery failover)
**Question:** Which provider has genuine global coverage and is suitable as the automatic
failover target when the configured primary imagery source rate-limits or dies mid-flight?

## Method

1. **Primary sources:** Microsoft Learn (Bing tile access policy), Google Maps Platform
   Tile API policies + Terms 3.2.3, ArcGIS Hub / Esri docs (World Imagery coverage),
   OrthoStudio XP source (`radioharris/orthostudio-xp`, the project bead-p8y cites).
2. **Empirical probe** (2026-12-21, from this machine): fetched one tile per provider at
   six locations spanning high-res US, Sahara, Amazon, remote ocean, Mongolia steppe,
   and a zoom-ceiling check. 1.5 s between requests. Raw results below.

## Probe results

Location tiles (256×256): status / format / bytes.

| Provider | KLAS z18 | Sahara z16 | Amazon z16 | Ocean z14 | Mongolia z17 | KLAS z20 |
|----------|----------|------------|------------|-----------|--------------|----------|
| **BI** (Bing) | 200 JPEG 7.4K | 200 JPEG 8.7K | 200 JPEG 16.8K | 200 PNG 1.0K | 200 JPEG 8.1K | 200 JPEG 5.4K |
| **ARC** (Esri World Imagery) | 200 JPEG 7.9K | 200 JPEG 10.2K | 200 JPEG 13.7K | **200 JPEG 2.5K** | 200 JPEG 6.4K | 200 JPEG 9.1K |
| **FIREFLY** (Esri Firefly) | 200 (bytes = ARC) | 200 (= ARC) | 200 (= ARC) | **404** | 200 (= ARC) | 200 (= ARC) |
| **GO2** (Google) | 200 JPEG 8.5K | 200 JPEG 3.3K | 200 JPEG 16.0K | **404** | 200 JPEG 11.9K | 200 JPEG 9.9K |
| **YNDX** (Yandex) | 200 JPEG 13.3K | **404** | 200 JPEG 15.5K | **404** | 200 JPEG 8.9K | **404** |
| **EOX** (s2cloudless) | **403** | 403 | 403 | 403 | 403 | 403 |

Notes:
- FIREFLY returned **byte-identical** tiles to ARC at every location where both answered —
  same Esri backend, so Firefly is *not* an independent backup (correlated failure).
  It 404s over ocean: a recent-imagery subset, not global.
- Ocean z14 tile from BI is a 1 KB PNG placeholder (ocean, no imagery expected) — still a
  valid 200 response. ARC returned a real (uniform) JPEG.
- EOX 403 from this network for every request (endpoint locked down or geo/UA-gated);
  it is also a 10 m cloudless Sentinel-2 composite, not aerial imagery — wrong product class.

## Findings per provider

### ARC — Esri World Imagery ✅ the only demonstrated-global provider
- Coverage: Esri states "one meter or better satellite and aerial imagery for most of the
  world's landmass", 15 m/pixel worldwide (ArcGIS Hub dataset page; ArcGIS Data Appliance
  docs). Probe confirms: 200 + real image at **every** probe point including remote ocean.
- Access: public `server.arcgisonline.com/.../World_Imagery/MapServer/tile/{z}/{y}/{x}`,
  no auth, stable URL shape (already implemented in this repo).
- Terms: Esri does not publish rate limits for the anonymous endpoint; an Esri Community
  thread (2024-12) asking exactly about limits/key requirements got no official numbers.
  Esri steers production use to API keys (developer.arcgis.com); attribution required.
  At our scale (personal sim use, existing 5–10 rps limiter) this is fair-use territory,
  but it is undocumented — a risk to note, not a blocker.
- Known wart: high-zoom tiles in uncovered areas return **200 with a low-quality/placeholder
  image** ("Map Data Not Yet Available" responses still carry 200), so success ≠ good imagery.
  Our `validate_image_response` cannot distinguish this (out of scope for failover; it is a
  per-tile quality question).

### BI — Bing Maps ⚠️ works empirically, officially fragile
- Probe: 200 everywhere (best raw coverage alongside ARC).
- **Microsoft Learn, "Directly accessing the Bing Maps tiles"**: "the tile URLs for Bing Maps
  change regularly and as such directly accessing tiles from a hardcoded URL is **not
  allowed**"; "Bing Maps data cannot be integrated with competing mapping platforms as noted
  in the terms of use". Get Imagery Metadata API retired for Basic accounts (Enterprise until
  2028-06-30).
- The repo's endpoint (`ecn.t3.tiles.virtualearth.net/tiles/a{quadkey}.jpeg`) is the
  unofficial one. It works today; it can break without notice, and ToS does not bless it.
- OrthoStudio XP precedent (verified in source): `FALLBACK = "BI"` — Bing backs every source
  except Bing itself; "a texture keeps its photos in flight, in Bing's colours, and is built
  again from the source once it answers". So the bead-p8y citation is accurate — but that
  project accepts the same unofficial-endpoint risk.

### GO2 — Google Maps ❌ not eligible for automatic failover
- Probe: real imagery in populated areas; 404 over remote ocean.
- **Google Maps Platform Terms 3.2.3 / Map Tiles API policies**: "Don't ... bulk download map
  tiles"; caching/scraping restricted; non-visualization uses (which includes pre-building
  tiles for offline X-Plane use) explicitly disallowed. The repo already ships GO2 as a
  *user-selected* provider (existing gray area); wiring it in as an *automatic* failover
  target would increase unattended bulk volume. Do not.

### YNDX — Yandex ❌ not global
- Probe: 404 at Sahara, ocean, and z20. Coverage concentrated in Russia/CIS. Wrong tool.

### EOX ❌ endpoint blocked from our network + wrong product (10 m composite, not aerial).

### NAIP / USGS — US-only by design (no probe needed).

### APPLE — token service (apple_token.rs), fragile auth; not suitable as unattended backup.

## Conclusion / recommendation

1. **Esri World Imagery (ARC) is the only provider with demonstrated true global coverage**
   (probe: 200 + imagery at every location; Esri docs: 1 m+ most landmass, 15 m worldwide)
   **on a stable, official, keyless endpoint.** It is the evidence-backed universal backup.
2. **Bing (BI) is the bead/OrthoStudio-precedent backup** and works empirically, but its
   hardcoded endpoint is officially unsupported ("not allowed", URLs change regularly) and
   ToS-restricted. Acceptable as a *secondary* chain entry for personal use; it must not be
   the only backup, because it can break without notice.
3. **Failover chain, not a single backup**: primaries correlate (FIREFLY ≡ ARC backend;
   GO2/BI/YNDX/EOX each fail differently). A small ordered chain that skips the primary and
   recovers automatically (probe the primary periodically, restore when it answers) matches
   both the OrthoStudio model and the evidence.
4. **Never auto-failover *to* GO2** (ToS bulk-download prohibition).

### Suggested default chain (skip the active primary)

| Primary | Backup chain |
|---------|--------------|
| GO2 | BI → ARC |
| BI | ARC → (YNDX where relevant) |
| ARC | BI → YNDX |
| others (EOX/FIREFLY/YNDX/APPLE/NAIP/USGS) | BI → ARC |

Rationale: ARC second everywhere = evidence-backed global safety net; BI first when primary
isn't Bing = the OrthoStudio precedent, and Bing's infra is independent of Esri's.

### Open design questions (for implementation)

- Error budget: consecutive-failure count / 429 count that demotes a source, demote duration,
  restore-probe interval. (Proposal: 10 consecutive failures OR 3× 429 → demote 10 min,
  probe primary every 60 s, restore on first success.)
- Config surface: hardcoded default chain vs `[streaming]`/`[tile]` config list.
- Where the chain lives: fetcher.rs (per-request routing) vs a wrapping provider in
  provider.rs (`FailoverProvider: TileProvider`).