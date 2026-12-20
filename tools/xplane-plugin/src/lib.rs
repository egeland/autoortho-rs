//! PROTOTYPE X-Plane plugin (bead-svv spike, graduating per
//! docs/adr/plugin-real-files-backend.md): the spike answered its question
//! (cdylib loads, PLANE_LOADED received, file writes + XPLMReloadScenery
//! work); it now seeds the phase-3 gate plugin.
//!
//! `src/gate.rs` is the bead-pn3 gate state machine + UDP codec (pure logic);
//! the probe machinery below stays as the loaded-plugin harness until the
//! gate host FFI layer replaces it.
//!
//! Install/protocol: see README.md.

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub mod gate;
use gate::{GateAction, GateConfig, GateHost};

// ---------------------------------------------------------------------------
// Pure logic (unit-tested): probe state machine + C string copy.
// ---------------------------------------------------------------------------

/// One action per flight-loop tick, executed on X-Plane's main thread.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Write the probe file into the spike scenery dir.
    WriteProbe(PathBuf),
    /// Ask X-Plane to reload scenery (picks up newly written files).
    Reload,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Stage {
    /// Waiting for `XPLM_MSG_PLANE_LOADED`.
    Idle,
    /// Plane loaded, probe file requested.
    ProbeRequested,
    /// Probe file written, reload requested next tick.
    ProbeWritten,
    /// Reload issued. Spike is spent until X-Plane restarts.
    ReloadDone,
}

/// Probe state machine. All X-Plane-visible side effects are returned as
/// [`Action`]s so transitions can be tested without a host.
pub struct Spike {
    stage: Stage,
    /// Directory the plugin may write into (`AO_SPIKE_SCENERY`); `None` disables.
    scenery_dir: Option<PathBuf>,
}

impl Spike {
    pub fn new(scenery_dir: Option<PathBuf>) -> Self {
        Self {
            stage: Stage::Idle,
            scenery_dir,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// X-Plane finished loading the user's aircraft (msg 102, param 0).
    pub fn on_plane_loaded(&mut self) {
        if self.scenery_dir.is_some() && self.stage == Stage::Idle {
            self.stage = Stage::ProbeRequested;
        }
    }

    /// Advance one flight-loop tick (every frame when interval is -1.0).
    pub fn tick(&mut self) -> Action {
        match self.stage {
            Stage::ProbeRequested => match self.scenery_dir.clone() {
                Some(dir) => {
                    self.stage = Stage::ProbeWritten;
                    Action::WriteProbe(dir.join("ao_spike_probe.txt"))
                }
                None => Action::None,
            },
            Stage::ProbeWritten => {
                self.stage = Stage::ReloadDone;
                Action::Reload
            }
            Stage::Idle | Stage::ReloadDone => Action::None,
        }
    }
}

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
        pub fn XPLMReloadScenery();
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
    let line = CString::new(format!("ao_spike: {msg}\n")).ok();
    if let Some(line) = line {
        unsafe { ffi::XPLMDebugString(line.as_ptr()) };
    }
}

// ---------------------------------------------------------------------------
// Plugin state + X-Plane plugin API entry points.
// ---------------------------------------------------------------------------

static SPIKE: Mutex<Option<Spike>> = Mutex::new(None);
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

fn spike() -> MutexGuard<'static, Option<Spike>> {
    match SPIKE.lock() {
        Ok(g) => g,
        // A prior panic while holding the lock is unrecoverable for a probe;
        // log-free poison handling: replace state rather than unwind into
        // X-Plane (X-Plane aborts the process on plugin panics).
        Err(p) => {
            let mut g = p.into_inner();
            *g = None;
            g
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
            if lat_dr != 0 && lon_dr != 0 && gs_dr != 0 && trk_dr != 0 {
                let lat = unsafe { ffi::XPLMGetDatad(lat_dr as *mut c_void) };
                let lon = unsafe { ffi::XPLMGetDatad(lon_dr as *mut c_void) };
                if lat != 0.0 && lon != 0.0 {
                    let gs = unsafe { ffi::XPLMGetDataf(gs_dr as *mut c_void) };
                    let trk = unsafe { ffi::XPLMGetDataf(trk_dr as *mut c_void) };
                    host.send_position(lat, lon, gs, trk);
                }
            }
        }
    }
    let action = spike().as_mut().map(Spike::tick).unwrap_or(Action::None);
    match action {
        Action::None => {}
        Action::WriteProbe(path) => {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let path = path.with_extension(format!("{ts}.txt"));
            match std::fs::write(&path, format!("ao_spike probe written {ts}\n")) {
                Ok(()) => log(&format!("probe file written: {}", path.display())),
                Err(e) => log(&format!("probe write FAILED: {e}")),
            }
        }
        Action::Reload => {
            let t0 = std::time::Instant::now();
            unsafe { ffi::XPLMReloadScenery() };
            log(&format!(
                "XPLMReloadScenery returned in {:?}; watch Log.txt for the reload + \
                 check that the probe scenery pack appears",
                t0.elapsed()
            ));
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
        write_cstr(out_name, 256, "AO Spike")
            && write_cstr(out_sig, 256, "autoortho.spike")
            && write_cstr(
                out_desc,
                256,
                "PROTOTYPE spike (bead-svv): FUSE-replacement probe",
            )
    };
    if !ok {
        return 0;
    }
    log("PROTOTYPE spike plugin loaded (bead-svv) - set AO_SPIKE_SCENERY to enable the probe");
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
                    ("sim/flightmodel/position/track", &DR_TRACK),
                ];
                let mut all_found = true;
                for (name, slot) in names {
                    let cname = CString::new(name).ok();
                    let dr = cname
                        .map(|c| unsafe { ffi::XPLMFindDataRef(c.as_ptr()) } as usize)
                        .unwrap_or(0);
                    *slot.lock().unwrap() = dr;
                    if dr == 0 {
                        all_found = false;
                        log(&format!("position dataref NOT found: {name}"));
                    }
                }
                if all_found {
                    log("position feed armed (SDK datarefs found)");
                    *POS_REPORTER.lock().unwrap() = Some(gate::PosReporter::new(1000));
                } else {
                    log("position feed inactive (missing datarefs)");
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
    *spike() = None;
    *gate() = None;
    log("PROTOTYPE spike plugin stopped");
}

/// # Safety
/// Called by X-Plane when the plugin is enabled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginEnable() -> c_int {
    let dir = std::env::var_os("AO_SPIKE_SCENERY").map(PathBuf::from);
    match &dir {
        Some(d) => log(&format!("probe enabled, scenery dir: {}", d.display())),
        None => log("AO_SPIKE_SCENERY not set - probe disabled, plugin is passive"),
    }
    *spike() = Some(Spike::new(dir));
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
    log("PROTOTYPE spike plugin disabled");
}

/// # Safety
/// Called by X-Plane on its main thread for plugin messages.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn XPluginReceiveMessage(from: c_int, msg: c_int, param: *mut c_void) {
    if msg == ffi::XPLM_MSG_PLANE_LOADED && param.is_null() {
        log(&format!(
            "message 102 (XPLM_MSG_PLANE_LOADED) from {from}: spike armed, gate holds load"
        ));
        spike().as_mut().map(Spike::on_plane_loaded);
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
// Tests: state machine + C string copy (the two testable seams).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn disabled_spike_never_acts() {
        let mut s = Spike::new(None);
        s.on_plane_loaded();
        for _ in 0..3 {
            assert_eq!(s.tick(), Action::None);
        }
        assert_eq!(s.stage(), Stage::Idle);
    }

    #[test]
    fn no_action_before_plane_loaded() {
        let mut s = Spike::new(Some(PathBuf::from("/tmp/spike")));
        assert_eq!(s.tick(), Action::None);
        assert_eq!(s.stage(), Stage::Idle);
    }

    #[test]
    fn plane_loaded_runs_write_then_reload_then_stops() {
        let mut s = Spike::new(Some(PathBuf::from("/tmp/spike")));
        s.on_plane_loaded();
        assert_eq!(
            s.tick(),
            Action::WriteProbe(PathBuf::from("/tmp/spike/ao_spike_probe.txt"))
        );
        assert_eq!(s.stage(), Stage::ProbeWritten);
        assert_eq!(s.tick(), Action::Reload);
        assert_eq!(s.stage(), Stage::ReloadDone);
        // Spent: further ticks and further plane-loaded messages do nothing.
        for _ in 0..3 {
            assert_eq!(s.tick(), Action::None);
        }
        s.on_plane_loaded();
        assert_eq!(s.tick(), Action::None);
    }

    #[test]
    fn probe_path_lives_in_scenery_dir() {
        let mut s = Spike::new(Some(PathBuf::from("/xp/Custom Scenery/AO_Spike_Probe")));
        s.on_plane_loaded();
        match s.tick() {
            Action::WriteProbe(p) => {
                assert!(p.starts_with("/xp/Custom Scenery/AO_Spike_Probe"));
                assert!(
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("ao_spike_probe")
                );
            }
            other => panic!("expected WriteProbe, got {other:?}"),
        }
    }

    #[test]
    fn write_cstr_copies_and_terminates() {
        let mut buf = [0 as c_char; 16];
        assert!(unsafe { write_cstr(buf.as_mut_ptr(), buf.len(), "AO Spike") });
        unsafe {
            let c = CStr::from_ptr(buf.as_ptr());
            assert_eq!(c.to_str().unwrap(), "AO Spike");
        }
    }

    #[test]
    fn write_cstr_truncates_to_fit() {
        let mut buf = [0 as c_char; 4];
        assert!(unsafe { write_cstr(buf.as_mut_ptr(), buf.len(), "autoortho.spike") });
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
