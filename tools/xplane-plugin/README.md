# ao_gate — AutoOrtho X-Plane gate plugin

Holds X-Plane flight load until AutoOrtho has real imagery on disk around
the aircraft, and feeds aircraft position to the streamer via the SDK
datarefs (telemetry survives the XP12.4.5-b1 RREF regression).

Graduated from the bead-svv feasibility spike per
`docs/adr/plugin-real-files-backend.md` (verdict: a Rust `cdylib` plugin
replaces the FUSE/Dokan serving path). The spike's probe machinery is
deleted; what remains is the gate host.

## What it does

1. **Gate hold**: at `XPLM_MSG_PLANE_LOADED` (msg 102) the plugin blocks
   inside the message handler — X-Plane's loading screen waits — polling
   the streamer daemon (`AOQ1` → `AOR1 <ready> <done> <total>`, UDP) until
   the ground zone is ready. Fail-safe: a dead daemon or spent budget
   releases immediately; X-Plane never hangs. Progress is shown via the
   loading panel while holding. Hold semantics (bead-dcy): the budget
   targets a STUCK daemon — while `done` strictly increases the hold
   extends (capped at 2x budget), so X-Plane never caches green
   placeholders while tiles are still landing.
2. **Position feed**: 1 Hz, reads the four aircraft position datarefs via
   the SDK (`XPLMGetDatad`/`XPLMGetDataf` — no RREF) and sends `AOPOS`
   datagrams to the streamer, which bridges them into the shared
   GUI/webui tracker (`docs/adr/aopos-telemetry-bridge.md`).

The gate state machine and UDP codec are pure logic in `src/gate.rs`
(unit-tested); `src/lib.rs` is a thin FFI host — all XPLM calls happen on
X-Plane's main thread (flight loop + receive-message callbacks only).

## Environment variables

| Var | Default | Effect |
|-----|---------|--------|
| `AO_GATE_ADDR` | `127.0.0.1:4390` | Streamer daemon gate address |
| `AO_GATE_DISABLE` | unset | `1` disables the gate (X-Plane proceeds immediately) |

## Build

- macOS/Linux: `cargo build --release -p xplane-plugin` (undefined XPLM
  symbols resolved at plugin load via `-Wl,-undefined,dynamic_lookup`).
- Windows (MSVC): same command; links the vendored `XPLM_64.lib` import stub
  from X-Plane SDK 4.30 (`SDK/Libraries/Win/XPLM_64.lib`). X-Plane's
  `XPLM.dll` satisfies the imports at load time.

Output: `target/release/ao_gate.dll` (Windows), `libao_gate.dylib` (macOS),
`libao_gate.so` (Linux).

## Install

X-Plane loads plugins named `*.xpl` from `Resources/plugins/<platform>/`.
Copy the build output, renamed:

```
X-Plane 12/
  Resources/plugins/
    win_x64/ao_gate.xpl    (cp target/release/ao_gate.dll)
    mac_x64/ao_gate.xpl    (cp target/release/libao_gate.dylib)
    linux_x64/ao_gate.xpl  (cp target/release/libao_gate.so)
```

The AutoOrtho GUI can do this for you: Dashboard → Gate plugin →
"Install plugin…". Legacy spike-era deploys named `ao_spike.xpl` are still
detected by the app but should be replaced.

## Verify

1. Start the streamer (`autoortho stream` or the GUI Streamer toggle).
2. Launch X-Plane and load a flight.
3. `Log.txt` should show `ao_gate:` lines: plugin loaded, gate armed,
   `message 102 ... gate holds load`, then `gate: released — ground
   imagery ready` once tiles around the aircraft are materialized.
4. With no streamer running, the same flight loads immediately (fail-safe)
   — no hang.

## Protocol

See `docs/adr/gate-wire-protocol.md` — versioned, additive-only. `AOQ1` /
`AOR1` is frozen; `AOQ2`/`AOR2` carries provider failover health; `AOPOS`
carries position. The plugin parses replies strictly: any garbage or
silence is treated as "no reply" (the fail-safe path), never a panic.

## Constraints

- Only the XPLM entry points actually used are bound; no SDK headers
  vendored beyond the Windows import stub.
- No packaging, no signing, no GUI. Release artifacts ship the renamed
  `.xpl` per platform (see `.github/workflows/release.yml`).