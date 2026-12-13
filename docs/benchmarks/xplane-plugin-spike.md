# X-Plane plugin spike — load/write/reload cost

**Claim**: a Rust X-Plane plugin can replace the FUSE/Dokan serving path's
in-sim side (load detection, file writing, scenery reload) — bead-svv
feasibility spike, PROTOTYPE crate `tools/xplane-plugin/` (PR #517).

**Question**: what does `XPLMReloadScenery` cost at runtime, and does the
plugin mechanism (load, `XPLM_MSG_PLANE_LOADED`, file write, reload) hold?

## Measurement

- **Machine**: ao-pc (i7-10700, RTX, Windows 11, X-Plane 12.4.x Steam install)
- **Date**: 2026-12-13
- **Build**: `tools/xplane-plugin` release cdylib, 141 KB `ao_spike.dll` →
  `win_x64/ao_spike.xpl`, MSVC, links vendored `XPLM_64.lib` (SDK 4.30)
- **Protocol**: launch via `ao_spike_launch.bat` (sets `AO_SPIKE_SCENERY` to
  `Custom Scenery\AO_Spike_Probe`), load a flight sitting on a runway, read
  `Log.txt`

## Results (Log.txt, 2026-12-13)

```
ao_spike: PROTOTYPE spike plugin loaded (bead-svv)
Loaded: D:\Steam/.../Resources/plugins/ao_spike/win_x64/ao_spike.xpl (autoortho.spike)
ao_spike: probe enabled, scenery dir: D:\Steam\...\Custom Scenery\AO_Spike_Probe
 25 Custom Scenery/AO_Spike_Probe/            <- X-Plane's pack scan sees new packs
ao_spike: message 116 / 106 / 113 from 0
ao_spike: message 102 (XPLM_MSG_PLANE_LOADED) from 0: spike armed
ao_spike: message 112 x2 / 108 / 104 / 115 / 103 from 0
ao_spike: probe file written: ...\AO_Spike_Probe\ao_spike_probe.1797146928.txt
ao_spike: XPLMReloadScenery returned in 24.2218392s
```

| Check | Result |
|---|---|
| Rust cdylib loads as `.xpl` | ✓ |
| `XPLM_MSG_PLANE_LOADED` (102, param 0) received | ✓ |
| Probe file written into `Custom Scenery` | ✓ (verified on disk) |
| `XPLMReloadScenery` completed, X-Plane alive after | ✓ (pid 20104) |
| X-Plane pack scan picks up the new pack dir | ✓ (pack #25 in startup scan) |
| Crash / plugin-disabled lines | none |

**Reload cost: 24.2 s blocking** (full scenery reload with default + ortho
packs, mid-session). X-Plane's own `I/SCN: Preload time:` lines confirm the
reload ran (~3.5 s preload of the touched packs; the rest of the 24 s is
unload/teardown across all packs).

## Interpretation

- Plugin mechanism is sound: Rust + 5 hand-written bindings suffice; no SDK
  headers needed on macOS/Linux (`-Wl,-undefined,dynamic_lookup`), only the
  Windows import stub.
- Message timing (matches OrthoStudio's live_gate.c notes): 102 arrives
  before scenery reads; flight-loop callbacks only run once the sim loop is
  live (after scenery load) — probe write/reload logged after 115/103.
- **A 24 s full-reload is not viable for in-flight tile updates.** The
  plugin backend (if adopted) must write tile files *before* flight load
  (no reload needed) and reserve reload for rare events (position jumps) —
  consistent with OrthoStudio's finding that XPLMReloadScenery does not
  re-read already-held textures anyway (only new files benefit).

## Reproduce

1. `cargo build --release -p xplane-plugin` (on the Windows box)
2. Copy `target/release/ao_spike.dll` →
   `X-Plane 12/Resources/plugins/ao_spike/win_x64/ao_spike.xpl`
3. Run `X-Plane 12/ao_spike_launch.bat`, load a flight
4. `Select-String ao_spike X-Plane 12/Log.txt`
