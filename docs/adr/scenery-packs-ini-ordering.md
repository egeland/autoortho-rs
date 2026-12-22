# ADR: Ortho Pack Entries Go at the End of scenery_packs.ini

**Date:** 2026-12-22 (contract first confirmed in the field 2026-11-08, bead-2aa)
**Status:** Accepted
**Relates:** `plugin-real-files-backend.md`, `src/scenery/AGENTS.md`

---

## Context

X-Plane renders scenery in `scenery_packs.ini` order, first entry on top. An
ortho DSF placed **above** airport/landmark packs suppresses their rendering in
every cell it covers — confirmed in the field 2026-11-08: airports vanished
under installed ortho tiles. This is X-Plane's mesh/DSF blending behavior, not
an AutoOrtho bug, and it is not configurable.

Second wrinkle: **commenting out a pack entry does not disable it.** X-Plane
drops the comment and re-adds the entry on rescan while the pack directory
exists. There is no "soft disable" via the ini file.

## Decision

- Ortho (`z_`) pack entries MUST sit at the **end** of `scenery_packs.ini`,
  below `*GLOBAL_AIRPORTS*` and all airport/landmark packs.
- `ensure_pack_entry` appends at the end — **preserve that behavior.** Never
  insert at top, never reorder existing entries, never "tidy" the file.
- Uninstall removes the entry entirely; commenting out is not an option (it
  doesn't work — see Context).

## Consequences

- Airport and landmark rendering survives ortho installation; users see real
  airports on top of satellite imagery.
- A user who manually moves an ortho entry above airport packs will break
  airport rendering — the symptom (airports disappear under ortho) is the
  diagnostic; the fix is moving the ortho entries back to the end.
- Code and tests must not assume alphabetical order or top-insertion for ortho
  entries; `ensure_pack_entry`'s append-at-end is the contract.
- Related GUI safety: the Scenery screen's install/link flow uses the same
  `ensure_pack_entry`, so GUI installs obey the contract automatically.
