//! AutoOrtho X-Plane gate plugin (graduated from the bead-svv spike per
//! docs/adr/plugin-real-files-backend.md).
//!
//! Holds X-Plane flight load at `XPLM_MSG_PLANE_LOADED` until the streamer
//! daemon reports ground imagery ready (or the fail-safe budget is spent —
//! a dead daemon releases immediately, X-Plane never hangs). Also feeds
//! aircraft position to the streamer via the SDK datarefs at 1 Hz, so
//! telemetry survives the XP12.4.5-b1 RREF regression (bead-2gq).
//!
//! `src/gate.rs` is the gate state machine + UDP codec (pure logic, the
//! tested seam); this file is the thin FFI host. Install/protocol: see
//! README.md.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub mod gate;
use gate::{GateAction, GateConfig, GateHost};

// ---------------------------------------------------------------------------
// Pure logic helper (unit-tested): C string copy.
// ---------------------------------------------------------------------------

/// Copy `s` into a fixed C buffer, NUL-terminating; truncates to fit.
/// Returns false when the buffer is too small to hold even 1 char + NUL.
///
/// # Safety
/// `buf` must be writable for `cap` bytes.
pub unsafe fn write_cstr(buf: *mut c_char, cap: usize, s: &str) -> bool {
    if cap == 0 || buf.is_null() {
        return false;
    }
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buf, n);
        *buf.add(n) = 0;
    }
    true
}

// ---------------------------------------------------------------------------
// FFI: hand-written bindings for the handful of XPLM entry points we use.
// Signatures follow the X-Plane SDK 4.x headers (see live_gate.c for the
// reference usage of the same calls).
// ---------------------------------------------------------------------------

mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    pub const XPLM_MSG_PLANE_LOADED: c_int = 102;

    pub type FlightLoopFn = extern "C" fn(f32, f32, c_int, *mut c_void) -> f32;

    unsafe extern "C" {
        pub fn XPLMDebugString(inString: *const c_char);
        pub fn XPLMRegisterFlightLoopCallback(
            inFlightLoop: FlightLoopFn,
            inInterval: f32,
            inRefcon: *mut c_void,
        );
        pub fn XPLMUnregisterFlightLoopCallback(inFlightLoop: FlightLoopFn, inRefcon: *mut c_void);
        pub fn XPLMFindDataRef(inDataRefName: *const c_char) -> *mut c_void;
        pub fn XPLMGetDatad(inDataRef: *mut c_void) -> f64;
        pub fn XPLMGetDataf(inDataRef: *mut c_void) -> f32;
    }
}

/// Log a line into X-Plane's Log.txt (main thread only).
fn log(msg: &str) {
    let line = CString::new(format!("ao_gate: {msg}\n")).ok();
    if let Some(line) = line {
        unsafe { ffi::XPLMDebugString(line.as_ptr()) };
    }
}

// ---------------------------------------------------------------------------
// Plugin state + X-Plane plugin API entry points.
// ---------------------------------------------------------------------------

static GATE: Mutex<Option<GateHost>> = Mutex::new(None);
static POS_REPORTER: Mutex<Option<gate::PosReporter>> = Mutex::new(None);
static DR_LAT: Mutex<usize> = Mutex::new(0);
static DR_LON: Mutex<usize> = Mutex::new(0);
static DR_GS: Mutex<usize> = Mutex::new(0);
static DR_TRACK: Mutex<usize> = Mutex::new(0);

/// Default streamer daemon address; overridden via `AO_GATE_ADDR`.
const DEFAULT_GATE_ADDR: &str = "127.0.0.1:4390";

fn gate() -> MutexGuard<'static, Option<GateHost>> {
    match GATE.lock() {
        Ok(g) => g,
        // A prior panic while holding the lock must not unwind into
        // X-Plane: drop the host (fail-safe releases on next flight).
        Err(p) => p.into_inner(),
    }
}

/// Log a gate action (throttled for progress).
fn log_gate_action(action: GateAction, now_ms: u64) {
    match action {
        GateAction::None => {}
        GateAction::SendQuery => log("gate: readiness query sent"),
        GateAction::ShowProgress { done, total } => {
            let log_it = match gate().as_mut() {
                Some(h) => h.should_log_progress(now_ms),
                None => false,
            };
            if log_it {
                log(&format!("gate: holding flight load — tiles {done}/{total}"));
            }
        }
        GateAction::Release => {
            log("gate: released — ground imagery ready (or fail-safe budget spent)")
        }
    }
}

extern "C" fn flight_loop(
    _elapsed_since_last: f32,
    _elapsed_since_loop: f32,
    _counter: c_int,
    _refcon: *mut c_void,
) -> f32 {
    // Gate: drain replies + drive deadlines every frame.
    if let Some(host) = gate().as_mut() {
        let action = host.tick();
        log_gate_action(action, now_ms());
        // Aircraft position -> daemon at 1 Hz (SDK read, no RREF — bead-2gq).
        let send_pos = match POS_REPORTER.lock() {
            Ok(mut r) => match r.as_mut() {
                Some(reporter) => reporter.due(now_ms()),
                None => false,
            },
            Err(_) => false,
        };
        if send_pos {
            let lat_dr = DR_LAT.lock().map(|g| *g).unwrap_or(0);
            let lon_dr = DR_LON.lock().map(|g| *g).unwrap_or(0);
            let gs_dr = DR_GS.lock().map(|g| *g).unwrap_or(0);
            let trk_dr = DR_TRACK.lock().map(|g| *g).unwrap_or(0);
            // Only latitude+longitude are required — those drive prefetch.
            // groundspeed/track are optional: 0 when their dataref is missing
            // (the streamer dead-reckons the path ahead). The old all-or-nothing
            // check silenced the ENTIRE feed when one dataref name was wrong
            // (bare "track" — bead-oap), so AOPOS never flowed and the streamer
            // stayed blind.
            if lat_dr != 0 && lon_dr != 0 {
                let lat = unsafe { ffi::XPLMGetDatad(lat_dr as *mut c_void) };
                let lon = unsafe { ffi::XPLMGetDatad(lon_dr as *mut c_void) };
                if lat != 0.0 && lon != 0.0 {
                    let gs = if gs_dr != 0 {
                        unsafe { ffi::XPLMGetDataf(gs_dr as *mut c_void) }
                    } else {
                        0.0
                    };
                    let trk = if trk_dr != 0 {
                        unsafe { ffi::XPLMGetDataf(trk_dr as *mut c_void) }
                    } else {
                        0.0
                    };
                    host.send_position(lat, lon, gs, trk);
                }
            }
        }
    }
    -1.0 // keep the same interval
}

/// # Safety
/// Called by X-Plane once, before any other plugin entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginStart(
    out_name: *mut c_char,
    out_sig: *mut c_char,
    out_desc: *mut c_char,
) -> c_int {
    let ok = unsafe {
        write_cstr(out_name, 256, "AO Gate")
            && write_cstr(out_sig, 256, "autoortho.gate")
            && write_cstr(
                out_desc,
                256,
                "AutoOrtho gate: holds flight load until ground imagery is ready",
            )
    };
    if !ok {
        return 0;
    }
    log("gate plugin loaded");
    1
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Arm the gate host if enabled (AO_GATE_DISABLE=1 turns it off).
fn start_gate() {
    if std::env::var("AO_GATE_DISABLE")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        log("gate disabled via AO_GATE_DISABLE");
        return;
    }
    let addr = std::env::var("AO_GATE_ADDR").unwrap_or_else(|_| DEFAULT_GATE_ADDR.to_string());
    match addr.parse::<std::net::SocketAddr>() {
        Ok(a) => match GateHost::new(a, GateConfig::default()) {
            Ok(host) => {
                log(&format!("gate armed: streamer daemon at {a}"));
                *gate() = Some(host);
                // SDK position feed: locate the aircraft position datarefs.
                let names = [
                    ("sim/flightmodel/position/latitude", &DR_LAT),
                    ("sim/flightmodel/position/longitude", &DR_LON),
                    ("sim/flightmodel/position/groundspeed", &DR_GS),
                    // NOT a bare "track": X-Plane has no
                    // sim/flightmodel/position/track — the real datarefs are
                    // true_track / mag_track. The wrong name resolved to 0 and
                    // (with the old all-or-nothing check) killed the whole feed
                    // (bead-oap). XP12 on ao-pc exposes NEITHER true_track nor
                    // mag_track to plugins (bead-2qd live log), so psi (true
                    // heading) is the last-resort fallback — wrong in a crosswind,
                    // far better than a permanent 0 (north).
                    ("sim/flightmodel/position/true_track", &DR_TRACK),
                ];
                for (name, slot) in names {
                    let cname = CString::new(name).ok();
                    let dr = cname
                        .map(|c| unsafe { ffi::XPLMFindDataRef(c.as_ptr()) } as usize)
                        .unwrap_or(0);
                    *slot.lock().unwrap() = dr;
                    if dr == 0 {
                        log(&format!("position dataref NOT found: {name}"));
                    }
                }
                // Track fallback chain (bead-2qd): first resolvable wins.
                if *DR_TRACK.lock().unwrap() == 0 {
                    for name in [
                        "sim/flightmodel/position/mag_track",
                        "sim/flightmodel/position/psi",
                    ] {
                        let cname = CString::new(name).ok();
                        let dr = cname
                            .map(|c| unsafe { ffi::XPLMFindDataRef(c.as_ptr()) } as usize)
                            .unwrap_or(0);
                        if dr != 0 {
                            *DR_TRACK.lock().unwrap() = dr;
                            log(&format!("track dataref fallback: {name}"));
                            break;
                        }
                    }
                }
                // Arm on latitude+longitude alone — those drive prefetch.
                // Missing groundspeed/track degrade to 0 (streamer dead-reckons)
                // instead of silencing the entire position feed.
                let position_ok = *DR_LAT.lock().unwrap() != 0 && *DR_LON.lock().unwrap() != 0;
                if position_ok {
                    log("position feed armed (lat/lon datarefs found)");
                    *POS_REPORTER.lock().unwrap() = Some(gate::PosReporter::new(1000));
                } else {
                    log("position feed inactive (latitude/longitude datarefs missing)");
                }
            }
            Err(e) => log(&format!("gate socket bind FAILED ({e}) — gate inactive")),
        },
        Err(e) => log(&format!(
            "AO_GATE_ADDR '{addr}' invalid ({e}) — gate inactive"
        )),
    }
}

/// # Safety
/// Called by X-Plane once, last.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginStop() {
    unsafe { ffi::XPLMUnregisterFlightLoopCallback(flight_loop, std::ptr::null_mut()) };
    *gate() = None;
    log("gate plugin stopped");
}

/// # Safety
/// Called by X-Plane when the plugin is enabled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginEnable() -> c_int {
    start_gate();
    unsafe { ffi::XPLMRegisterFlightLoopCallback(flight_loop, -1.0, std::ptr::null_mut()) };
    1
}

/// # Safety
/// Called by X-Plane when the plugin is disabled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginDisable() {
    unsafe { ffi::XPLMUnregisterFlightLoopCallback(flight_loop, std::ptr::null_mut()) };
    *gate() = None;
    log("gate plugin disabled");
}

/// # Safety
/// Called by X-Plane on its main thread for plugin messages.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginReceiveMessage(from: c_int, msg: c_int, param: *mut c_void) {
    if msg == ffi::XPLM_MSG_PLANE_LOADED && param.is_null() {
        log(&format!(
            "message 102 (XPLM_MSG_PLANE_LOADED) from {from}: gate holds load"
        ));
        // Block inside the message handler: X-Plane's loading screen waits
        // until the daemon reports ground ready (or fail-safe budget spent).
        // Flight-loop frames do not tick during the load, so the async tick
        // path alone cannot hold it.
        if let Some(host) = gate().as_mut() {
            let action = host.block_until_released(log);
            log_gate_action(action, now_ms());
        }
    } else {
        log(&format!("message {msg} from {from}"));
    }
}

// ---------------------------------------------------------------------------
// Tests: C string copy (the testable seam in this file; gate logic lives
// in gate.rs with its own suite).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn write_cstr_copies_and_terminates() {
        let mut buf = [0 as c_char; 16];
        assert!(unsafe { write_cstr(buf.as_mut_ptr(), buf.len(), "AO Gate") });
        unsafe {
            let c = CStr::from_ptr(buf.as_ptr());
            assert_eq!(c.to_str().unwrap(), "AO Gate");
        }
    }

    #[test]
    fn write_cstr_truncates_to_fit() {
        let mut buf = [0 as c_char; 4];
        assert!(unsafe { write_cstr(buf.as_mut_ptr(), buf.len(), "autoortho.gate") });
        unsafe {
            let c = CStr::from_ptr(buf.as_ptr());
            assert_eq!(c.to_str().unwrap(), "aut");
        }
    }

    #[test]
    fn write_cstr_rejects_tiny_buffers() {
        let mut buf = [0 as c_char; 1];
        assert!(!unsafe { write_cstr(buf.as_mut_ptr(), 0, "x") });
    }
}
