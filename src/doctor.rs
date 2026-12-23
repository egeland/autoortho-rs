// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Preflight diagnostics: `autoortho doctor` (CLI) and the Developer-screen
//! "Run Doctor" button (bead-i4e).
//!
//! The app's failure modes are distributed across five components (config,
//! installed packs, gate plugin, streamer, X-Plane); without a check, they
//! surface only in-sim or in log files. Doctor runs the local, offline
//! checks in one pass and reports Pass/Warn/Fail per item.

use crate::config::AutoOrthoConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn label(&self) -> &'static str {
        match self {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorReport {
    pub checks: Vec<CheckResult>,
}

impl DoctorReport {
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Fail)
    }

    pub fn find(&self, name: &str) -> Option<&CheckResult> {
        self.checks.iter().find(|c| c.name == name)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let pass = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .count();
        let warn = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        let fail = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count();
        (pass, warn, fail)
    }
}

impl std::fmt::Display for DoctorReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for c in &self.checks {
            writeln!(f, "[{}] {} — {}", c.status.label(), c.name, c.detail)?;
        }
        let (pass, warn, fail) = self.counts();
        write!(f, "\n{pass} pass, {warn} warn, {fail} fail")
    }
}

/// Below this much free space the disk check warns (cache budget defaults
/// to 4 GiB; scenery packs add unbounded growth on top).
const MIN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Run all local checks. Offline except a localhost UDP ping to the gate.
pub fn run(config: &AutoOrthoConfig) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. X-Plane path
    checks.push(if config.xplane_path.is_empty() {
        result("X-Plane path", CheckStatus::Fail, "not set")
    } else if std::path::Path::new(&config.xplane_path).is_dir() {
        result("X-Plane path", CheckStatus::Pass, &config.xplane_path)
    } else {
        result(
            "X-Plane path",
            CheckStatus::Fail,
            &format!("directory does not exist: {}", config.xplane_path),
        )
    });

    // 2. Gate plugin (degraded-but-working when missing: X-Plane proceeds)
    checks.push(
        match crate::xplane::gate_plugin::status(&config.xplane_path) {
            crate::xplane::gate_plugin::PluginStatus::Installed { path, legacy } => result(
                "Gate plugin",
                CheckStatus::Pass,
                &format!(
                    "{}{}",
                    path.display(),
                    if legacy {
                        " (legacy ao_spike.xpl — consider renaming to ao_gate.xpl)"
                    } else {
                        ""
                    }
                ),
            ),
            crate::xplane::gate_plugin::PluginStatus::Missing => result(
                "Gate plugin",
                CheckStatus::Warn,
                "not installed — X-Plane will load before imagery is ready. \
             Install via the dashboard button or see INSTALLATION.md",
            ),
        },
    );

    // 3. Scenery packs
    let roots = crate::streamer::installed_pack_roots(&config.cache_dir);
    checks.push(if roots.is_empty() {
        result(
            "Scenery packs",
            CheckStatus::Warn,
            "no regions installed — download one on the Scenery screen",
        )
    } else {
        result(
            "Scenery packs",
            CheckStatus::Pass,
            &format!("{} pack root(s) installed", roots.len()),
        )
    });

    // 3b. scenery_packs.ini order (ADR scenery-packs-ini-ordering, bead-3p8)
    checks.push(pack_order_check(&config.xplane_path));

    // 4. Disk space on the cache volume
    checks.push(disk_space_check(&config.cache_dir));

    // 5. DDS cache health
    checks.push(dds_cache_check(config));

    // 6. Streamer gate (local UDP ping)
    checks.push(gate_check(&config.streaming.gate_bind));

    DoctorReport { checks }
}

fn result(name: &'static str, status: CheckStatus, detail: &str) -> CheckResult {
    CheckResult {
        name,
        status,
        detail: detail.to_string(),
    }
}

/// bead-3p8: ortho z_ packs must sit at the END of scenery_packs.ini; above
/// airport packs they suppress them (field-confirmed 2026-11-08).
fn pack_order_check(xplane_path: &str) -> CheckResult {
    if xplane_path.is_empty() {
        return result(
            "Scenery pack order",
            CheckStatus::Pass,
            "n/a — X-Plane path not set",
        );
    }
    let xdir = std::path::Path::new(xplane_path);
    match crate::scenery::packs_ini::read_packs_ini(xdir) {
        Err(crate::scenery::packs_ini::IniError::NotFound(_)) => result(
            "Scenery pack order",
            CheckStatus::Pass,
            "no scenery_packs.ini yet",
        ),
        Err(e) => result(
            "Scenery pack order",
            CheckStatus::Warn,
            &format!("cannot read scenery_packs.ini: {e}"),
        ),
        Ok(entries) => match crate::scenery::packs_ini::pack_order_violation(&entries) {
            None => result(
                "Scenery pack order",
                CheckStatus::Pass,
                "ortho packs at the end of scenery_packs.ini",
            ),
            Some(v) => result("Scenery pack order", CheckStatus::Warn, &v),
        },
    }
}

fn disk_space_check(cache_dir: &str) -> CheckResult {
    // The cache dir may not exist yet on a fresh install; check the closest
    // existing ancestor (same approach as the GUI prefetch space warning).
    let mut path = std::path::Path::new(cache_dir);
    let free = loop {
        match fs2::available_space(path) {
            Ok(free) => break free,
            Err(_) => match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => path = p,
                _ => {
                    return result(
                        "Disk space",
                        CheckStatus::Warn,
                        &format!("cannot determine free space for {cache_dir}"),
                    );
                }
            },
        }
    };
    let gib = free as f64 / (1024.0 * 1024.0 * 1024.0);
    if free < MIN_FREE_BYTES {
        result(
            "Disk space",
            CheckStatus::Warn,
            &format!("only {gib:.1} GiB free — tiles and scenery will fill the disk"),
        )
    } else {
        result(
            "Disk space",
            CheckStatus::Pass,
            &format!("{gib:.1} GiB free"),
        )
    }
}

fn dds_cache_check(config: &AutoOrthoConfig) -> CheckResult {
    if !config.cache.enable_dds_cache {
        return result("DDS cache", CheckStatus::Pass, "disabled in config");
    }
    let dir = std::path::Path::new(&config.cache_dir).join("dds");
    match crate::pipeline::cache::DdsCache::open(dir, config.cache.dds_cache_size_mb * 1024 * 1024)
    {
        Ok(cache) => {
            let usage = cache.usage_fraction();
            let detail = format!(
                "{} entries, {:.0}% of {} MiB budget",
                cache.entry_count(),
                usage * 100.0,
                config.cache.dds_cache_size_mb
            );
            if usage > 0.9 {
                result("DDS cache", CheckStatus::Warn, &detail)
            } else {
                result("DDS cache", CheckStatus::Pass, &detail)
            }
        }
        Err(e) => result(
            "DDS cache",
            CheckStatus::Warn,
            &format!("cache unavailable: {e}"),
        ),
    }
}

fn gate_check(gate_bind: &str) -> CheckResult {
    let addr: std::net::SocketAddr = match gate_bind.parse() {
        Ok(a) => a,
        Err(e) => {
            return result(
                "Streamer gate",
                CheckStatus::Fail,
                &format!("invalid gate_bind \"{gate_bind}\": {e}"),
            );
        }
    };

    let socket =
        match std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| {
            s.set_read_timeout(Some(std::time::Duration::from_millis(500)))?;
            s.set_write_timeout(Some(std::time::Duration::from_millis(500)))?;
            Ok(s)
        }) {
            Ok(s) => s,
            Err(e) => {
                return result(
                    "Streamer gate",
                    CheckStatus::Warn,
                    &format!("cannot create probe socket: {e}"),
                );
            }
        };

    match socket.send_to(b"AOQ1\n", addr) {
        Err(e) => result(
            "Streamer gate",
            CheckStatus::Warn,
            &format!("cannot reach {addr}: {e} — start the streamer before flying"),
        ),
        Ok(_) => {
            let mut buf = [0u8; 256];
            match socket.recv_from(&mut buf) {
                Ok((n, _from)) => {
                    let reply = String::from_utf8_lossy(&buf[..n]);
                    let reply = reply.trim();
                    if reply.starts_with("AOR1") {
                        result(
                            "Streamer gate",
                            CheckStatus::Pass,
                            &format!("streamer responding: {reply}"),
                        )
                    } else {
                        result(
                            "Streamer gate",
                            CheckStatus::Warn,
                            &format!("unexpected reply on {addr}: {reply}"),
                        )
                    }
                }
                Err(_) => result(
                    "Streamer gate",
                    CheckStatus::Warn,
                    &format!("no reply from {addr} — start the streamer before flying"),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_config(tmp: &TempDir) -> AutoOrthoConfig {
        let mut config = AutoOrthoConfig::default();
        config.xplane_path = tmp.path().join("X-Plane 12").to_string_lossy().into_owned();
        config.cache_dir = tmp.path().join("cache").to_string_lossy().into_owned();
        config
    }

    #[test]
    fn test_xplane_path_missing_fails() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        // xplane dir deliberately not created
        let report = run(&config);
        let check = report.find("X-Plane path").expect("check present");
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(report.has_failures());
    }

    #[test]
    fn test_xplane_path_present_passes() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        assert_eq!(
            report.find("X-Plane path").unwrap().status,
            CheckStatus::Pass
        );
    }

    #[test]
    fn test_missing_plugin_warns_not_fails() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        // No gate hold without the plugin, but X-Plane proceeds (fail-safe):
        // degraded, not broken.
        assert_eq!(
            report.find("Gate plugin").unwrap().status,
            CheckStatus::Warn
        );
    }

    #[test]
    fn test_installed_plugin_passes() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("X-Plane 12");
        let plugin_dir = xplane
            .join("Resources")
            .join("plugins")
            .join(crate::xplane::gate_plugin::platform_plugin_dir());
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join(crate::xplane::gate_plugin::PLUGIN_FILE),
            b"x",
        )
        .unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        assert_eq!(
            report.find("Gate plugin").unwrap().status,
            CheckStatus::Pass
        );
    }

    #[test]
    fn test_no_packs_warns() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        assert_eq!(
            report.find("Scenery packs").unwrap().status,
            CheckStatus::Warn
        );
    }

    #[test]
    fn test_installed_packs_pass() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        // Mirror the installer layout: <cache>/scenery/z_autoortho/<id>_info.json
        // + pack dir <cache>/scenery/z_autoortho/scenery/z_ao_<id>.
        let data = tmp.path().join("cache").join("scenery").join("z_autoortho");
        std::fs::create_dir_all(data.join("scenery").join("z_ao_test")).unwrap();
        std::fs::write(
            data.join("test_info.json"),
            r#"{"id":"test","name":"Test","ver":"1","ortho_prefix":"z_ao","overlay_prefix":"z_ao","ortho_dirs":["scenery"]}"#,
        )
        .unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        let check = report.find("Scenery packs").unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(
            check.detail.contains('1'),
            "detail counts packs: {}",
            check.detail
        );
    }

    #[test]
    fn test_dead_gate_port_warns_fast() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        let mut config = test_config(&tmp);
        // Port 1 on loopback: nothing listens, connect/refused or timeout —
        // either way must not hang and must not fail the report.
        config.streaming.gate_bind = "127.0.0.1:1".to_string();
        let report = run(&config);
        assert_eq!(
            report.find("Streamer gate").unwrap().status,
            CheckStatus::Warn
        );
        assert!(!report.has_failures());
    }

    #[test]
    fn test_invalid_gate_bind_fails() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("X-Plane 12")).unwrap();
        let mut config = test_config(&tmp);
        config.streaming.gate_bind = "not-a-port".to_string();
        let report = run(&config);
        assert_eq!(
            report.find("Streamer gate").unwrap().status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn test_display_and_counts() {
        let report = DoctorReport {
            checks: vec![
                CheckResult {
                    name: "a",
                    status: CheckStatus::Pass,
                    detail: "ok".into(),
                },
                CheckResult {
                    name: "b",
                    status: CheckStatus::Warn,
                    detail: "hmm".into(),
                },
            ],
        };
        let text = report.to_string();
        assert!(text.contains("[PASS] a — ok"));
        assert!(text.contains("[WARN] b — hmm"));
        assert!(text.contains("1 pass, 1 warn, 0 fail"));
        assert!(!report.has_failures());
    }

    #[test]
    fn test_run_always_emits_all_checks() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        let report = run(&config);
        for name in [
            "X-Plane path",
            "Gate plugin",
            "Scenery packs",
            "Scenery pack order",
            "Disk space",
            "DDS cache",
            "Streamer gate",
        ] {
            assert!(report.find(name).is_some(), "missing check: {name}");
        }
    }

    /// bead-3p8: mis-ordered scenery_packs.ini surfaces as a doctor warning
    /// naming both packs (CLI + GUI share doctor::run).
    #[test]
    fn test_pack_order_violation_warns() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("X-Plane 12");
        std::fs::create_dir_all(xplane.join("Custom Scenery")).unwrap();
        std::fs::write(
            xplane.join("Custom Scenery").join("scenery_packs.ini"),
            "I\n1000 Version\nSCENERY\n\nSCENERY_PACK Custom Scenery/z_ao_na/\nSCENERY_PACK Custom Scenery/zzz_airports/\n",
        )
        .unwrap();
        let mut config = test_config(&tmp);
        config.xplane_path = xplane.to_string_lossy().into_owned();

        let report = run(&config);
        let check = report.find("Scenery pack order").unwrap();
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("z_ao_na"));
        assert!(check.detail.contains("zzz_airports"));
    }

    #[test]
    fn test_pack_order_correct_passes() {
        let tmp = TempDir::new().unwrap();
        let xplane = tmp.path().join("X-Plane 12");
        std::fs::create_dir_all(xplane.join("Custom Scenery")).unwrap();
        std::fs::write(
            xplane.join("Custom Scenery").join("scenery_packs.ini"),
            "I\n1000 Version\nSCENERY\n\nSCENERY_PACK Custom Scenery/zzz_airports/\nSCENERY_PACK Custom Scenery/z_ao_na/\n",
        )
        .unwrap();
        let mut config = test_config(&tmp);
        config.xplane_path = xplane.to_string_lossy().into_owned();

        let report = run(&config);
        assert_eq!(
            report.find("Scenery pack order").unwrap().status,
            CheckStatus::Pass
        );
    }
}
