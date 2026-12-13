# Benchmarks

Measurements backing performance claims made in the README, ADRs, and issue
discussions. If you cite a number in docs, link a file here.

## Template

```markdown
# <topic>

**Claim:** <what this measurement demonstrates>

**Measurement:** <numbers, date, machine, build>

**Reproduce:** <how to repeat it>
```

## Files

| File | Claim |
|------|-------|
| `windows-e2e-mount.md` | Full pipeline serves X-Plane through the Dokan mount end-to-end |
| `arcgis-soft-throttling.md` | Provider-side throttling dominates bulk fetch rate, not our limiter |
