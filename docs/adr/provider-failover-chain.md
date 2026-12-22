# ADR: Evidence-Backed Provider Failover Chains

**Date:** 2026-12-22
**Status:** Accepted
**Relates:** `docs/provider-failover-research.md` (evidence), bead-p8y, bead-1wm

---

## Context

Imagery providers fail differently: Esri endpoints rate-limit under load, Bing's
hardcoded tile endpoint is officially unsupported ("tile URLs change regularly…
not allowed" — Microsoft Learn) and can break without notice, Yandex covers only
Russia/CIS, and FIREFLY is byte-identical to ARC (same Esri backend — correlated
failure, not an independent backup). When the configured primary dies or throttles
mid-flight, textures stall.

Empirical probe (2026-12-21, six probe points, `docs/provider-failover-research.md`):
**Esri World Imagery (ARC) is the only provider with demonstrated true global
coverage on a stable, official, keyless endpoint.** Bing (BI) works empirically
everywhere but is ToS-fragile. **Google (GO2) is ineligible as an automatic
failover target: Google Maps Platform Terms 3.2.3 / Map Tiles API policies ban
bulk tile downloads** — pre-building tiles for offline X-Plane use is exactly
that. OrthoStudio XP precedent (`FALLBACK = "BI"`) validates chain-based
failover for personal sim use.

## Decision

`FailoverProvider` (`src/tiles/provider.rs`) wraps the configured primary with an
ordered, evidence-backed backup chain that **skips the primary**:

| Primary | Backup chain |
|---------|--------------|
| GO2 | BI → ARC |
| BI | ARC → YNDX |
| ARC | BI → YNDX |
| others | BI → ARC |

- **GO2 is never in any chain** (ToS bulk-download prohibition). It remains
  user-selectable as a primary — existing gray area, unchanged.
- **Error budget**: 10 consecutive failures OR 3× HTTP 429 → demote the primary
  for 10 minutes; probe it every 60 s; restore on first success.
- **`NotFound` (coverage gap) routes to the chain for that tile without
  demoting** — a missing tile is not a failing source.
- Chain membership is `failover_chain_ids`; production wiring is
  `ProviderFactory::create_failover` (GUI fetcher, `production_source`, route
  prefetch, CLI/dev tile tests).
- YNDX is accepted as a last-resort entry despite regional limits: Sahara/ocean/
  high-zoom gaps are covered by ARC first in every chain; YNDX only fires when
  both BI and ARC fail.

## Consequences

- Textures keep flowing when the primary rate-limits or dies; imagery may change
  source mid-fill (OrthoStudio model: "a texture keeps its photos in flight…
  built again from the source once it answers").
- Budget numbers (10 / 3×429 / 10 min / 60 s) are contract: tests encode them;
  changing them is a deliberate decision, not a tweak.
- Health is observable: `FailoverProvider::health()` → `ProviderHealth`, served
  over the gate as `AOQ2`/`AOR2` and rendered in the GUI dashboard row
  (see `gate-wire-protocol.md`, bead-1wm). Per-operation GUI fetchers are
  short-lived and unobservable by design — tracked in bead-bpb if that changes.
- Risk accepted: ARC's anonymous endpoint publishes no rate limits (fair-use at
  5–10 rps, but undocumented); BI's endpoint can break without notice — hence
  ARC second in chains where BI leads, never BI as the sole backup.
