# ao_spike — PROTOTYPE X-Plane plugin (spike → gate plugin seed)

> **PROTOTYPE.** Started as the bead-svv spike (can a Rust X-Plane plugin
> replace the FUSE/Dokan serving path? — verdict: yes, see
> `docs/adr/plugin-real-files-backend.md`, bead-svv closed). Per that ADR the
> crate graduates into the phase-3 gate plugin instead of being deleted.
> `src/gate.rs` is the bead-pn3 gate state machine + UDP reply codec
> (pure logic, unit-tested); the probe machinery below remains as the
> loaded-plugin harness until the gate host FFI layer replaces it.

## What the spike proved

1. **Load**: a Rust `cdylib` renamed to `.xpl` loads in X-Plane 12 and logs
   into `Log.txt` (`ao_spike: ...` lines, via `XPLMDebugString`).
2. **Events**: it receives `XPLM_MSG_PLANE_LOADED` (msg 102, param 0) after
   the user's aircraft loads, before scenery reads.
3. **Write + reload**: one flight-loop tick later it writes
   `ao_spike_probe_<unix_ts>.txt` into the directory named by
   `AO_SPIKE_SCENERY`; the next tick calls `XPLMReloadScenery` and logs how
   long the call took.

The probe is passive unless `AO_SPIKE_SCENERY` is set — no writes, no reloads.

## Layout

```
X-Plane 12/
  Resources/plugins/ao_spike/
    mac_x64/ao_spike.xpl   (cp target/release/libao_spike.dylib)
    win_x64/ao_spike.xpl   (cp target/release/ao_spike.dll)
```

## Build

- macOS/Linux: `cargo build --release -p xplane-plugin` (undefined XPLM
  symbols resolved at plugin load via `-Wl,-undefined,dynamic_lookup`).
- Windows (MSVC): same command; links the vendored `XPLM_64.lib` import stub
  from X-Plane SDK 4.30 (`SDK/Libraries/Win/XPLM_64.lib`). X-Plane's
  `XPLM.dll` satisfies the imports at load time.

## Test protocol

1. Create a scratch scenery dir, e.g.
   `X-Plane 12/Custom Scenery/AO_Spike_Probe/`.
2. Launch X-Plane with the env var set:
   - macOS: `AO_SPIKE_SCENERY="$HOME/X-Plane 12/Custom Scenery/AO_Spike_Probe" open -a "X-Plane"` —
     note `open -a` strips env; instead launch the binary directly:
     `AO_SPIKE_SCENERY="..." "/path/to/X-Plane.app/Contents/MacOS/X-Plane"`.
   - Windows: `$env:AO_SPIKE_SCENERY = "D:\...\Custom Scenery\AO_Spike_Probe"; & "D:\...\X-Plane.exe"`
3. Load a flight (any aircraft, any airport).
4. Record from `Log.txt`:
   - `ao_spike: PROTOTYPE spike plugin loaded`
   - `ao_spike: message 102 ... spike armed`
   - `ao_spike: probe file written: <path>` (check the file exists)
   - `ao_spike: XPLMReloadScenery returned in <T>` plus X-Plane's own
     scenery-reload lines following it
   - any crash / plugin-disabled line
5. Record the reload duration — the design doc compares it against FUSE
   per-tile read cost.

## Constraints (deliberate, for a spike)

- All XPLM calls happen on X-Plane's main thread (flight loop + receive
  message callbacks only).
- Only five XPLM entry points are bound; no SDK headers vendored beyond the
  Windows import stub.
- The probe runs once per plugin enable (state machine hits `ReloadDone` and
  stops); restart X-Plane to re-run.
- No packaging, no signing, no GUI.
