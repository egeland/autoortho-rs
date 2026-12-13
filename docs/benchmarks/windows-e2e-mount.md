# Windows E2E: X-Plane served through Dokan mount

**Claim:** The full pipeline (network fetch → JPEG decode → compose → DDS)
serves a real X-Plane 12 flight through the Windows Dokan mount.

**Measurement:** 2026-11-07, bead-br5. Windows X-Plane PC ("ao-pc", i7-10700,
Dokan 2.3.1), fresh release build of main `0f1a702`, headless mount mode.
Flight YSSY → YMML at zoom 16, empty caches:

- 179/189 tiles served and DDS-validated through the mount
- ~4 s per tile uncached
- DDS disk cache grew past 1.4 GB during the run
  (`%LOCALAPPDATA%\autoortho\dds`)
- 10/189 reads failed with "Insufficient system resources" (error 1450)
  under memory pressure — root-caused to Dokan's 15 s default timeout, fixed
  by the 600 s timeout (`docs/adr/dokan-mount-timeout.md`)

**Reproduce:** Build release on Windows, run headless mount mode
(`autoortho --xplane <dir>` variant used on ao-pc), fly a route in X-Plane
12, read mount stats from the web UI (`/api/stats`) and the log. Note: the
`AOISWORKING` marker read is separately broken on Windows (bead-15z) — use
real tile reads as the success signal, not the marker file.
