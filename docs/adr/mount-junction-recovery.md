# ADR: Mount-Point Junction Recovery Before Windows Mounts

**Date:** 2026-12-13 (decision first verified in the field 2026-11-08, bead-3r4)
**Status:** Accepted — **Superseded: the FUSE/Dokan mount was removed (phase 5 of plugin-real-files-backend.md).**

---

## Context

A previous instance that was killed (crash, detached SSH session) leaves its
Dokan mount-point junction behind. The junction dangles, so
`create_dir_all(mountpoint)` fails with `AlreadyExists` and the app cannot
mount again. Hit during restart recovery on the Windows X-Plane PC while
verifying the first real X-Plane 12 load.

## Decision

Every Windows mount calls `prepare_mount_dir()`
(`src/fuse/platform.rs:213`) before mounting:

1. Best-effort `cleanup_mount()` to release a mount that is still live
   (e.g. a previous instance).
2. If the mount point is a reparse point (the leftover junction), remove the
   junction itself — never the target directory — via
   `std::fs::remove_dir`.
3. `create_dir_all` the now-clean path.

Unix mounts only `create_dir_all`; no junctions there.

## Consequences

- Restart after a kill works with no manual cleanup.
- Removal targets only the reparse point; data in the target directory is
  untouched.
- If Dokan still holds the device, `cleanup_mount()` failure is tolerated
  (`let _`) and the mount attempt reports the real error.

## Revisit If

- Dokan changes junction semantics, or we add a second mount point per
  process.
