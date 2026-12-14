# ADR: Dokan Mount Timeout of 600 s

**Date:** 2026-12-13 (decision first verified in the field 2026-11-08, beads br5/3r4)
**Status:** Accepted — **Superseded: the FUSE/Dokan mount was removed (phase 5 of plugin-real-files-backend.md).**

---

## Context

X-Plane reads DDS textures through the mount; a read blocks while the tile
generates (network fetch + JPEG decode + compose + BC3 compress — seconds per
uncached tile, minutes under provider throttling). Dokan's default operation
timeout is 15 s. On the Windows X-Plane PC, reads under load aborted with
Win32 error 1450 ("Insufficient system resources"): Dokan kills the operation
when the reply exceeds the timeout, and may unmount the device. In the first
end-to-end X-Plane flight, 10 of 189 tile reads failed this way under memory
pressure.

## Decision

Windows Dokan `MountOptions.timeout` is set to 600 s — well above worst-case
tile generation time. This is a standing contract recorded in
`src/fuse/AGENTS.md`; do not lower it without re-deriving this analysis.

## Consequences

- Reads survive slow generation; X-Plane waits instead of erroring.
- A genuinely stuck read can tie up a worker for up to 10 minutes. Accepted:
  failed reads lose the tile entirely, a slow read only delays it.
- A killed process leaves its mount behind until `cleanup_mount()`; restart
  recovery is handled separately (see `mount-junction-recovery.md`).

## Revisit If

- Tile generation can exceed 600 s (e.g. extreme provider throttling) — then
  add a generation deadline strictly below the mount timeout instead of
  raising the timeout further.
