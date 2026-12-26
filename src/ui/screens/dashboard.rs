use crate::ui::Message;
use crate::ui::helpers::*;
use crate::ui::state::{AppState, ServiceStatus};
use iced::widget::{button, column, container, progress_bar, row, rule, space, text, text_input};
use iced::{Element, Fill, Length};

/// bead-5pr: cost-estimate confirm dialog shown before a route prefetch starts.
pub(crate) fn prefetch_confirm_dialog(
    est: &crate::ui::prefetch_state::CostEstimate,
    warning: Option<String>,
) -> Element<'_, Message> {
    let eta_min = (est.eta_seconds / 60.0).ceil() as u32;
    let mut col = column![
        text("Prefetch — confirm cost estimate").size(15),
        text(format!("Tiles: {}", est.tiles)).size(13),
        text(format!("Download: {:.2} GB", est.download_gb)).size(13),
        text(format!("Disk footprint: {:.2} GB", est.disk_gb)).size(13),
        text(format!("Estimated time: ~{} min", eta_min)).size(13),
    ];
    // bead-v76: surface a disk-space warning when the estimate would not fit.
    if let Some(w) = warning {
        col = col.push(
            text(w)
                .size(13)
                .color(iced::Color::from_rgb(0.85, 0.5, 0.1)),
        );
    }
    container(
        col.push(
            row![
                button(text("Confirm").size(14))
                    .padding([6, 16])
                    .style(button::success)
                    .on_press(Message::ConfirmPrefetchStart),
                button(text("Cancel").size(14))
                    .padding([6, 16])
                    .style(button::secondary)
                    .on_press(Message::CancelPrefetchStart),
            ]
            .spacing(8),
        )
        .spacing(6),
    )
    .padding(12)
    .style(container::rounded_box)
    .into()
}

/// Global prefetch progress / status line (bead-p5y). Rendered above the
/// screen in the app layout — the old in-section placement sat below the
/// fold and the prefetch looked dead after Confirm. Pure text + color so
/// it is testable without iced.
pub fn prefetch_status_text(state: &AppState) -> Option<(String, iced::Color)> {
    if state.prefetch.running {
        let text = if state.prefetch.total > 0 {
            // Observed-rate ETA (bead-p5y live feedback): tiles/sec so far
            // -> seconds for the remainder. None until the first tiles land.
            let eta = state.prefetch.started.and_then(|started| {
                let elapsed = started.elapsed().as_secs_f64();
                let done = state.prefetch.completed;
                if done == 0 || elapsed <= 0.0 {
                    None
                } else {
                    let rate = done as f64 / elapsed;
                    Some(((state.prefetch.total - done) as f64 / rate).ceil() as u64)
                }
            });
            match eta {
                Some(secs) if secs >= 60 => format!(
                    "{} Pre-caching tiles: {}/{} (~{} min left)",
                    ICON_MAP,
                    state.prefetch.completed,
                    state.prefetch.total,
                    secs.div_ceil(60)
                ),
                Some(secs) => format!(
                    "{} Pre-caching tiles: {}/{} (~{} s left)",
                    ICON_MAP, state.prefetch.completed, state.prefetch.total, secs
                ),
                None => format!(
                    "{} Pre-caching tiles: {}/{}",
                    ICON_MAP, state.prefetch.completed, state.prefetch.total
                ),
            }
        } else {
            format!("{} Pre-caching tiles…", ICON_MAP)
        };
        Some((text, iced::Color::from_rgb(0.2, 0.5, 0.9)))
    } else if let Some(ref status) = state.prefetch.status {
        // Prefix check, not substring: the SUCCESS message contains
        // "…0 failed" which used to trip contains("fail") and paint it
        // red. Only handler-prefixed "Error:" is red (bead-p5y live UX).
        let color = if status.starts_with("Error") {
            iced::Color::from_rgb(0.8, 0.1, 0.1)
        } else {
            iced::Color::from_rgb(0.0, 0.6, 0.0)
        };
        Some((format!("{} {}", ICON_MAP, status), color))
    } else {
        None
    }
}

/// Element wrapper for the global layout (ui/mod.rs).
pub fn prefetch_status_line(state: &AppState) -> Option<Element<'_, Message>> {
    let (label, color) = prefetch_status_text(state)?;
    // bead-p5y live feedback: fraction bar + Stop while running. The old
    // Stop button only rendered in the Flight Plan section with a route
    // summary — airport prefetch had no visible way to stop.
    let mut row = if state.prefetch.running && state.prefetch.total > 0 {
        let frac = state.prefetch.completed as f32 / state.prefetch.total as f32;
        row![
            text(label).size(13).color(color),
            container(progress_bar(0.0..=1.0, frac)).width(Length::Fixed(240.0)),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center)
    } else {
        row![text(label).size(13).color(color)]
    };
    if state.prefetch.running {
        row = row.push(
            button(text(format!("{} Stop", ICON_STOP)).size(12))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::StopPrefetch),
        );
    }
    Some(row.spacing(8).align_y(iced::Alignment::Center).into())
}

/// Main dashboard screen — real-time status and controls
pub fn view(state: &AppState) -> Element<'_, Message> {
    let title = text("Dashboard").size(28);

    // --- Start/Stop controls ---
    let controls: Element<'_, Message> = if state.any_service_running() {
        let mut btns = row![
            button(text(format!("{} Stop", ICON_STOP)).size(13))
                .padding([8, 16])
                .style(button::danger)
                .on_press(Message::StopServices),
        ]
        .spacing(8);

        if state.services.web_server.is_running() {
            btns = btns.push(
                button(text(format!("{} Web UI", ICON_GLOBE)).size(13))
                    .padding([8, 16])
                    .on_press(Message::OpenWebUI),
            );
            btns = btns.push(
                button(text(format!("{} Flight Map", ICON_MAP)).size(13))
                    .padding([8, 16])
                    .on_press(Message::OpenMapInBrowser),
            );
            btns = btns.push(
                button(text(format!("{} Map Editor", ICON_SETTINGS)).size(13))
                    .padding([8, 16])
                    .on_press(Message::OpenCustomMapEditor),
            );
        }

        btns.wrap().into()
    } else if state.scenery_dir_valid() {
        row![
            button(text(format!("{} Start AutoOrtho", ICON_PLAY)).size(16))
                .padding([12, 32])
                .style(button::success)
                .on_press(Message::StartServices),
        ]
        .into()
    } else {
        column![
            button(text(format!("{} Start AutoOrtho", ICON_PLAY)).size(16)).padding([12, 32]),
            text(format!(
                "{} X-Plane folder does not appear valid (no scenery_packs.ini found) — check Settings",
                ICON_WARNING
            ))
            .size(13)
            .color(iced::Color::from_rgb(0.9, 0.7, 0.0)),
        ]
        .spacing(8)
        .into()
    };

    // --- Service status section ---
    let web_status = status_indicator(
        "Web Server",
        state.services.web_server,
        &state.services.web_server_url,
    );
    let xp_status = status_indicator("X-Plane Tracker", state.services.xplane_tracker, &None);

    // Streaming service row (bead-wct): live queue state + position feed,
    // with its own toggle so streaming can run (or stop) independently.
    let streamer_detail = streamer_detail_text(state.services.streamer_live.as_ref());
    let streamer_status = status_indicator("Streamer", state.services.streamer, &streamer_detail);
    let streamer_btn = match state.services.streamer {
        ServiceStatus::Running => button(text(format!("{} Stop Streamer", ICON_STOP)).size(13))
            .padding([4, 12])
            .style(button::danger)
            .on_press(Message::StopStreamer),
        ServiceStatus::Starting => button(text("Starting...").size(13)).padding([4, 12]),
        _ => button(text(format!("{} Start Streamer", ICON_PLAY)).size(13))
            .padding([4, 12])
            .style(button::success)
            .on_press(Message::StartStreamer),
    };
    let streamer_row = row![streamer_status, streamer_btn]
        .spacing(12)
        .align_y(iced::Alignment::Center);

    // Gate plugin row (bead-bdn): file-presence check + one-click install.
    // A missing plugin is otherwise a silent failure — X-Plane loads before
    // imagery is materialized and the user sees missing textures.
    let plugin_status = crate::xplane::gate_plugin::status(&state.config.xplane_path);
    let plugin_color = if plugin_status.is_installed() {
        iced::Color::from_rgb(0.0, 0.6, 0.0)
    } else {
        iced::Color::from_rgb(0.8, 0.6, 0.0)
    };
    let plugin_btn = button(text("Install plugin…").size(13))
        .padding([4, 12])
        .on_press(Message::BrowseGatePlugin);
    let plugin_row = row![
        text("Gate plugin:").width(Length::Fixed(160.0)),
        text(plugin_status.detail()).color(plugin_color).size(13),
        plugin_btn,
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    // Disk footprint row (bead-05b): warn-only visibility into the unbounded
    // scenery side and cache pressure. No eviction — X-Plane reads
    // materialized files directly, deleting them risks missing textures.
    let disk_free = crate::ui::helpers::available_space(&state.config.cache_dir);
    let cache_used = state.dds_cache_size_bytes;
    let cache_max = state
        .config
        .cache
        .dds_cache_size_mb
        .saturating_mul(1024 * 1024);
    let (disk_detail, disk_warn) = disk_row_detail(
        disk_free,
        cache_used,
        cache_max,
        state.scenery.footprint_bytes,
    );
    let disk_color = if disk_warn {
        iced::Color::from_rgb(0.8, 0.6, 0.0)
    } else {
        iced::Color::from_rgb(0.0, 0.6, 0.0)
    };
    let disk_row = row![
        text("Disk:").width(Length::Fixed(160.0)),
        text(disk_detail).size(13).color(disk_color),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    let status_section = column![
        text("Services").size(18),
        rule::horizontal(1),
        web_status,
        xp_status,
        streamer_row,
        plugin_row,
        disk_row,
    ]
    .spacing(6);

    // --- Flight readiness checklist (bead-iut) ---
    let packs_ready = !state.scenery.installed_packs.is_empty();
    let plugin_ready = crate::xplane::gate_plugin::status(&state.config.xplane_path).is_installed();
    let services_ready = state.any_service_running();
    let streamer_ready = state.services.streamer == ServiceStatus::Running;
    let gate_ready = state
        .services
        .streamer_live
        .as_ref()
        .and_then(|l| l.latest.lock().as_ref().map(|g| g.ready));
    let position_ready = state.services.xplane_tracker == ServiceStatus::Running
        || state
            .services
            .streamer_live
            .as_ref()
            .map(|l| {
                l.pos
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().copied())
                    .is_some()
            })
            .unwrap_or(false);
    let readiness = readiness_checklist(
        packs_ready,
        plugin_ready,
        services_ready,
        streamer_ready,
        gate_ready,
        position_ready,
    );
    let all_ready = readiness.iter().all(|i| i.state == Readiness::Ready);
    let prep_btn = if all_ready {
        button(text("Ready to fly").size(14))
            .padding([8, 16])
            .style(button::text)
    } else {
        button(text("Prepare for flight").size(14))
            .padding([8, 16])
            .style(button::success)
            .on_press(Message::PrepareForFlight)
    };
    let mut readiness_section = column![
        text("Flight readiness").size(18),
        rule::horizontal(1),
        prep_btn,
        // bead-ih9: departure-airport prefetch — code in, imagery around
        // the airport pre-built before/at flight setup.
        row![
            text("Airport:").width(Length::Fixed(70.0)),
            text_input("YSSY", &state.prefetch.airport_code)
                .on_input(Message::SetPrefetchAirportCode)
                .padding([4, 8])
                .width(Length::Fixed(90.0)),
            button(text("Prefetch airport area").size(13))
                .padding([4, 12])
                .on_press(Message::PrefetchAirport),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
    ]
    .spacing(6);
    for item in &readiness {
        let (icon, color) = match item.state {
            Readiness::Ready => ("\u{2713}", iced::Color::from_rgb(0.0, 0.6, 0.0)),
            Readiness::Action => ("!", iced::Color::from_rgb(0.8, 0.6, 0.0)),
            Readiness::Waiting => ("\u{2026}", iced::Color::from_rgb(0.5, 0.5, 0.5)),
        };
        let line = match &item.note {
            Some(n) => format!("{icon} {} — {n}", item.label),
            None => format!("{icon} {}", item.label),
        };
        readiness_section = readiness_section.push(text(line).size(13).color(color));
    }

    // --- Health panel (bead-1no): unified live status + doctor summary ---
    let xp_connected = state.services.xplane_tracker == ServiceStatus::Running;
    let tracker_pos = state.tracker.as_ref().map(|t| {
        let d = t.get_flight_data();
        (d.connected, d.data_valid, d.lat, d.lon)
    });
    let streamer_pos = state.services.streamer_live.as_ref().and_then(|l| {
        l.pos
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| (p.lat, p.lon)))
    });
    let pos = health_position(tracker_pos, streamer_pos);
    let streamer_running = state.services.streamer == ServiceStatus::Running;
    let live = state.services.streamer_live.as_ref();
    // Guards must outlive the rows call; park them here.
    let health_guard = live.map(|l| l.health.lock());
    let latest_guard = live.map(|l| l.latest.lock());
    let health_rows = health_panel_rows(
        xp_connected,
        pos,
        streamer_running,
        health_guard.as_ref().and_then(|g| g.as_ref()),
        latest_guard.as_ref().and_then(|g| g.as_ref()),
    );

    let mut health_section = column![text("Health").size(18), rule::horizontal(1),].spacing(6);
    for (label, line, ok) in &health_rows {
        health_section = health_section.push(health_row(label, line, *ok));
    }
    health_section = health_section.push(
        button(text("Run health check").size(14))
            .padding([6, 16])
            .on_press(Message::RunDoctor),
    );

    if let Some(report) = &state.doctor_report {
        for (line, fail, warn) in doctor_summary_lines(report) {
            let color = if fail {
                iced::Color::from_rgb(0.8, 0.1, 0.1)
            } else if warn {
                iced::Color::from_rgb(0.8, 0.6, 0.0)
            } else {
                iced::Color::from_rgb(0.0, 0.6, 0.0)
            };
            health_section = health_section.push(text(line).size(13).color(color));
        }
    }

    // --- Flight Plan section ---
    let flight_plan_section = {
        let mut section = column![text("Flight Plan").size(18), rule::horizontal(1),].spacing(6);

        if state.config.flight.simbrief_user_id.is_empty() {
            section = section.push(
                text("Set SimBrief User ID in Settings to fetch flight plans.")
                    .size(13)
                    .color(iced::Color::from_rgb(0.5, 0.5, 0.5)),
            );
        } else if state.simbrief.fetching {
            section = section.push(button(text("Fetching...").size(14)).padding([8, 16]));
        } else {
            let mut btn_row = row![
                button(text(format!("{} Fetch Flight Plan", ICON_GLOBE)).size(14))
                    .padding([8, 16])
                    .style(button::success)
                    .on_press(Message::FetchSimbrief),
            ]
            .spacing(8);

            if state.simbrief.route_summary.is_some() {
                if state.prefetch.running {
                    btn_row = btn_row.push(
                        button(text(format!("{} Stop Prefetch", ICON_STOP)).size(14))
                            .padding([8, 16])
                            .style(button::danger)
                            .on_press(Message::StopPrefetch),
                    );
                } else {
                    btn_row = btn_row.push(
                        button(text(format!("{} Prefetch Route", ICON_MAP)).size(14))
                            .padding([8, 16])
                            .style(button::success)
                            .on_press(Message::PrefetchRoute),
                    );
                }
            }

            section = section.push(btn_row);

            // bead-iut: prefetch is optional while streaming — the streamer
            // materializes route tiles itself as you fly.
            section = section.push(
                text(
                    "Prefetch is optional while streaming: the streamer materializes tiles \
                     along your route itself as you fly.",
                )
                .size(12)
                .color(iced::Color::from_rgb(0.5, 0.5, 0.5)),
            );

            // bead-5pr/v76: the cost-estimate confirm dialog is rendered
            // GLOBALLY (ui/mod.rs layout, above the screen) so it is visible
            // no matter which button staged it (Prefetch Route, Prefetch
            // airport area — bead-ih9 users did not scroll to find it).

            // Prefetch progress / status renders GLOBALLY (ui/mod.rs
            // layout, above the screen) — see prefetch_status_line.
        }

        if let Some(ref summary) = state.simbrief.route_summary {
            let arrow = if state.simbrief.show_details {
                "\u{25BC}"
            } else {
                "\u{25B6}"
            };
            section = section.push(
                button(
                    text(format!("{} {} {}", ICON_MAP, summary, arrow))
                        .size(14)
                        .color(iced::Color::from_rgb(0.0, 0.6, 0.0)),
                )
                .padding([4, 8])
                .style(button::text)
                .on_press(Message::ToggleSimbriefDetails),
            );

            if state.simbrief.show_details && !state.simbrief.fixes.is_empty() {
                let mut fixes_col = column![].spacing(1);
                for (ident, fix_type, alt) in state.simbrief.fixes.iter() {
                    let label = if ident == "TOC" || ident == "TOD" {
                        format!("[{}]", ident)
                    } else {
                        ident.clone()
                    };
                    let is_special = ident == "TOC" || ident == "TOD" || fix_type == "apt";
                    let color = if is_special {
                        iced::Color::from_rgb(0.8, 0.8, 0.8)
                    } else {
                        iced::Color::from_rgb(0.5, 0.5, 0.5)
                    };
                    fixes_col = fixes_col.push(
                        row![
                            text(label)
                                .size(13)
                                .width(Length::Fixed(140.0))
                                .color(color),
                            text(format!("{:.0} ft", alt))
                                .size(13)
                                .width(Length::Fixed(100.0))
                                .color(color),
                        ]
                        .spacing(8),
                    );
                }
                section = section.push(fixes_col);
            }
        }

        if let Some(ref err) = state.simbrief.error {
            section = section.push(
                text(err.clone())
                    .size(13)
                    .color(iced::Color::from_rgb(0.8, 0.1, 0.1)),
            );
        }

        if let Some(ref warning) = state.simbrief.coverage_warning {
            section = section.push(
                text(warning.clone())
                    .size(13)
                    .color(iced::Color::from_rgb(0.9, 0.6, 0.1)),
            );
        }

        section
    };

    // --- Configuration summary ---
    let config_section = column![
        text("Configuration").size(18),
        rule::horizontal(1),
        config_row("Provider:", state.config.tile.provider.clone()),
        config_row(
            "Zoom Range:",
            format!(
                "{} – {}",
                state.config.tile.min_zoom, state.config.tile.max_zoom
            )
        ),
        config_row("X-Plane:", state.config.xplane_path.clone()),
        config_row("Cache Dir:", state.config.cache_dir.clone()),
        config_row(
            "Night Exclusion:",
            if state.config.night.enable_night_exclusion {
                "Enabled".into()
            } else {
                "Disabled".into()
            }
        ),
        config_row(
            "Season:",
            match state.config.season_cfg.season {
                crate::config::Season::Disabled => "Disabled".into(),
                crate::config::Season::Spring => "Spring".into(),
                crate::config::Season::Summer => "Summer".into(),
                crate::config::Season::Autumn => "Autumn".into(),
                crate::config::Season::Winter => "Winter".into(),
            }
        ),
    ]
    .spacing(6);

    // --- Error message ---
    let error_section = if let Some(ref err) = state.error_message {
        column![
            text(err.clone())
                .size(14)
                .color(iced::Color::from_rgb(0.8, 0.1, 0.1)),
        ]
    } else {
        column![]
    };

    let content = column![
        title,
        space::vertical().height(16),
        controls,
        space::vertical().height(20),
        status_section,
        space::vertical().height(20),
        readiness_section,
        space::vertical().height(20),
        health_section,
        space::vertical().height(20),
        flight_plan_section,
        space::vertical().height(20),
        config_section,
        space::vertical().height(12),
        error_section,
    ]
    .spacing(4)
    .padding(32)
    .max_width(700);

    // Scrollable like every other screen — content taller than the window
    // was silently cut off (bead-ih9: the staged prefetch estimate rendered
    // below the fold and looked like a dead button).
    iced::widget::scrollable(container(content).center_x(Fill))
        .height(Fill)
        .into()
}

fn health_row(label: &'static str, value: &str, ok: bool) -> Element<'static, Message> {
    row![
        text(label).width(Length::Fixed(100.0)),
        text(value.to_string()).size(13).color(if ok {
            iced::Color::from_rgb(0.0, 0.6, 0.0)
        } else {
            iced::Color::from_rgb(0.5, 0.5, 0.5)
        }),
    ]
    .spacing(8)
    .into()
}

fn status_indicator<'a>(
    label: &'a str,
    status: ServiceStatus,
    url: &Option<String>,
) -> Element<'a, Message> {
    let status_color = match status {
        ServiceStatus::Stopped => iced::Color::from_rgb(0.5, 0.5, 0.5),
        ServiceStatus::Starting => iced::Color::from_rgb(0.8, 0.6, 0.0),
        ServiceStatus::Running => iced::Color::from_rgb(0.0, 0.6, 0.0),
        ServiceStatus::Error => iced::Color::from_rgb(0.8, 0.1, 0.1),
    };

    let mut r = row![
        text(format!("{}:", label)).width(Length::Fixed(160.0)),
        text(status.label()).color(status_color),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    if let Some(u) = url {
        // bead-qm4: Fill, not natural width — the streamer detail text is
        // long and starved the Stop button in the same row to a sliver
        // (same pattern as bead-10e: flexible text absorbs narrow-width
        // pressure, buttons keep natural width). The row itself must Fill
        // too, or the outer row still compresses the natural-width nested
        // row and the button with it.
        r = r
            .push(text(format!("  ({})", u)).size(13).width(Length::Fill))
            .width(Length::Fill);
    }

    r.into()
}

fn config_row(label: &'static str, value: String) -> Element<'static, Message> {
    row![
        text(label).width(Length::Fixed(160.0)),
        text(value).size(14),
    ]
    .spacing(8)
    .into()
}

/// bead-1no: health-panel position — tracker (RREF, fed by the AOPOS
/// bridge) wins; falls back to the streamer's AOPOS position store.
pub(crate) fn health_position(
    tracker: Option<(bool, bool, f64, f64)>, // connected, data_valid, lat, lon
    streamer_pos: Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    tracker
        .and_then(|(connected, valid, lat, lon)| (connected && valid).then_some((lat, lon)))
        .or(streamer_pos)
}

/// bead-1no: pure formatting for the dashboard health rows — keeps the
/// view glue thin and the state->text logic tested. Each row is
/// (line, ok); `ok` drives the green/gray color. Rows are
/// (label, line, ok).
pub(crate) fn health_panel_rows(
    xp_connected: bool,
    pos: Option<(f64, f64)>,
    streamer_running: bool,
    provider: Option<&crate::tiles::provider::ProviderHealth>,
    gate: Option<&crate::streamer::GateStatus>,
) -> Vec<(&'static str, String, bool)> {
    let xp_line = match pos {
        Some((lat, lon)) => format!("Connected ({lat:.2}, {lon:.2})"),
        None if xp_connected => "Connected".to_string(),
        None => "Not connected — start a flight in X-Plane".to_string(),
    };

    let provider_row = if !streamer_running {
        ("— (streamer off)".to_string(), false)
    } else {
        match provider {
            Some(h) => {
                if h.demoted {
                    let mins = h.demote_remaining_secs.unwrap_or(0).div_ceil(60);
                    (
                        format!("failover — {} demoted, retry in {}m", h.primary_id, mins),
                        false,
                    )
                } else {
                    (format!("{} (primary)", h.primary_id), true)
                }
            }
            None => ("— (no failover state yet)".to_string(), false),
        }
    };

    let gate_row = if !streamer_running {
        ("—".to_string(), false)
    } else {
        match gate {
            Some(g) => {
                if g.ready {
                    (format!("Ready — {}/{} tiles", g.done, g.total), true)
                } else {
                    (format!("Materializing {}/{} tiles", g.done, g.total), false)
                }
            }
            None => ("— (no gate reply yet)".to_string(), false),
        }
    };

    vec![
        ("X-Plane:", xp_line, xp_connected),
        ("Provider:", provider_row.0, provider_row.1),
        ("Gate:", gate_row.0, gate_row.1),
    ]
}

/// bead-1no: doctor summary for the dashboard health panel — counts plus
/// every non-Pass check, so the GUI surfaces the same diagnostics as
/// `autoortho doctor` on the CLI. All-pass renders as a single line.
/// Returns (line, is_fail, is_warn) so the view can color without
/// re-parsing prefixes.
pub(crate) fn doctor_summary_lines(
    report: &crate::doctor::DoctorReport,
) -> Vec<(String, bool, bool)> {
    let (pass, warn, fail) = report.counts();
    if warn + fail == 0 {
        return vec![("all checks pass".to_string(), false, false)];
    }
    let mut lines = vec![(
        format!("{pass} pass, {warn} warn, {fail} fail"),
        false,
        false,
    )];
    for c in &report.checks {
        if c.status != crate::doctor::CheckStatus::Pass {
            lines.push((
                format!("[{}] {} — {}", c.status.label(), c.name, c.detail),
                c.status == crate::doctor::CheckStatus::Fail,
                c.status == crate::doctor::CheckStatus::Warn,
            ));
        }
    }
    lines
}

/// bead-iut: flight-readiness checklist item state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// Component is in place — green.
    Ready,
    /// User action needed (start it, install it) — amber.
    Action,
    /// Running/active but not yet satisfied (materializing, waiting for
    /// feed) — neutral.
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessItem {
    pub label: &'static str,
    pub state: Readiness,
    pub note: Option<String>,
}

/// bead-iut: map component states to the flight-readiness checklist.
/// Order is the intended setup order; "ready to fly" = all Ready.
pub(crate) fn readiness_checklist(
    packs_installed: bool,
    plugin_installed: bool,
    services_running: bool,
    streamer_running: bool,
    gate_ready: Option<bool>,
    position_feed: bool,
) -> Vec<ReadinessItem> {
    let ground = match gate_ready {
        Some(true) => ReadinessItem {
            label: "Ground ready (gate)",
            state: Readiness::Ready,
            note: None,
        },
        Some(false) => ReadinessItem {
            label: "Ground ready (gate)",
            state: Readiness::Waiting,
            note: Some("materializing ahead of aircraft".to_string()),
        },
        None if streamer_running => ReadinessItem {
            label: "Ground ready (gate)",
            state: Readiness::Waiting,
            note: Some("waiting for gate reply".to_string()),
        },
        None => ReadinessItem {
            label: "Ground ready (gate)",
            state: Readiness::Action,
            note: Some("start the streamer".to_string()),
        },
    };

    vec![
        ReadinessItem {
            label: "Scenery packs installed",
            state: if packs_installed {
                Readiness::Ready
            } else {
                Readiness::Action
            },
            note: (!packs_installed).then(|| "download a region on the Scenery screen".to_string()),
        },
        ReadinessItem {
            label: "Gate plugin installed",
            state: if plugin_installed {
                Readiness::Ready
            } else {
                Readiness::Action
            },
            note: (!plugin_installed).then(|| "use Install plugin… in Services".to_string()),
        },
        ReadinessItem {
            label: "Services running",
            state: if services_running {
                Readiness::Ready
            } else {
                Readiness::Action
            },
            note: (!services_running).then(|| "start services (tracker + web UI)".to_string()),
        },
        ReadinessItem {
            label: "Streamer running",
            state: if streamer_running {
                Readiness::Ready
            } else {
                Readiness::Action
            },
            note: (!streamer_running).then(|| "toggle Streamer on".to_string()),
        },
        ground,
        ReadinessItem {
            label: "Position feed",
            state: if position_feed {
                Readiness::Ready
            } else {
                Readiness::Waiting
            },
            note: (!position_feed).then(|| "waiting for plugin AOPOS / RREF".to_string()),
        },
    ]
}

/// Disk footprint row detail (bead-05b): free space, DDS cache usage,
/// scenery footprint. `warn` = amber (free < 5 GiB or cache > 90% of
/// budget). Warn-only policy: scenery growth is never auto-evicted —
/// X-Plane reads materialized files directly.
pub(crate) fn disk_row_detail(
    free: Option<u64>,
    cache_used: u64,
    cache_max: u64,
    footprint: Option<u64>,
) -> (String, bool) {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let gib = |b: u64| format!("{:.1}", b as f64 / GIB);
    let warn = free.is_some_and(|f| (f as f64) < 5.0 * GIB)
        || (cache_max > 0 && cache_used * 10 > cache_max * 9);
    let free_txt = free
        .map(|f| format!("{} GiB free", gib(f)))
        .unwrap_or_else(|| "free space unknown".to_string());
    let footprint_txt = footprint
        .map(|b| format!("{} GiB", gib(b)))
        .unwrap_or_else(|| "—".to_string());
    (
        format!(
            "{free_txt} · cache {}/{} GiB · scenery packs {}",
            gib(cache_used),
            gib(cache_max),
            footprint_txt
        ),
        warn,
    )
}

/// Detail text for the Streaming status row: queue state from the latest
/// gate snapshot plus the live position feed (bead-wct). None when the
/// streamer has no live state (stopped or not started).
pub(crate) fn streamer_detail_text(
    live: Option<&crate::ui::service_state::StreamerLive>,
) -> Option<String> {
    let live = live?;
    let mut parts = Vec::new();
    if let Some(gs) = &*live.latest.lock() {
        parts.push(format!("{}/{} tiles filled", gs.done, gs.total));
        if gs.ready {
            parts.push("ready".to_string());
        }
    }
    // Provider failover state (bead-1wm): which source is serving, and
    // whether the primary is demoted with a retry window left.
    if let Some(h) = &*live.health.lock() {
        if h.demoted {
            let mins = h.demote_remaining_secs.unwrap_or(0).div_ceil(60);
            parts.push(format!(
                "failover — {} demoted, retry in {}m",
                h.primary_id, mins
            ));
        } else {
            parts.push(format!("{} (primary)", h.primary_id));
        }
    }
    // PositionStore uses a std Mutex (poisonable); degrade gracefully rather
    // than panicking the render thread.
    let pos = live.pos.lock().ok().and_then(|g| g.as_ref().copied());
    match pos {
        Some(p) => parts.push(format!("{:.2}, {:.2}", p.lat, p.lon)),
        None => parts.push("waiting for position".to_string()),
    }
    Some(parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::{CheckResult, CheckStatus, DoctorReport};

    #[test]
    fn test_streamer_detail_text_none_when_not_started() {
        assert_eq!(streamer_detail_text(None), None);
    }

    /// bead-05b: warn-only disk row — amber on low free space or cache
    /// pressure, footprint placeholder before first walk.
    #[test]
    fn test_disk_row_detail_thresholds() {
        let gib = 1024u64.pow(3);
        // Healthy: plenty free, cache under 90%.
        let (txt, warn) = disk_row_detail(Some(50 * gib), gib, 4 * gib, Some(2 * gib));
        assert!(!warn);
        assert!(txt.contains("50.0 GiB free"));
        assert!(txt.contains("scenery packs 2.0 GiB"));

        // Low free space -> warn.
        assert!(disk_row_detail(Some(2 * gib), 0, 4 * gib, None).1);
        // Cache over 90% -> warn (exactly 90% is not over).
        assert!(disk_row_detail(Some(50 * gib), 91 * gib / 100, gib, None).1);
        assert!(!disk_row_detail(Some(50 * gib), 9 * gib / 10, gib, None).1);
        // Unknown free space alone doesn't warn; footprint placeholder shown.
        let (txt, warn) = disk_row_detail(None, 0, 4 * gib, None);
        assert!(!warn);
        assert!(txt.contains("free space unknown"));
        assert!(txt.contains('—'));
    }

    #[test]
    fn test_streamer_detail_text_shows_queue_and_position() {
        use crate::streamer::{GateStatus, PosPacket};
        use crate::ui::service_state::StreamerLive;
        let live = StreamerLive {
            gate_addr: "127.0.0.1:4390".parse().unwrap(),
            pos: std::sync::Arc::new(std::sync::Mutex::new(Some(PosPacket {
                lat: -33.94,
                lon: 151.18,
                gs_mps: 120.0,
                track_deg: 90.0,
            }))),
            latest: std::sync::Arc::new(parking_lot::Mutex::new(Some(GateStatus {
                ready: true,
                done: 12,
                total: 109,
            }))),
            health: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        };
        assert_eq!(
            streamer_detail_text(Some(&live)),
            Some("12/109 tiles filled · ready · -33.94, 151.18".to_string())
        );
    }

    #[test]
    fn test_streamer_detail_text_shows_provider_failover_state() {
        // bead-1wm: the row must show which provider serves and whether
        // failover engaged — the whole point of p8y observability.
        use crate::tiles::provider::ProviderHealth;
        use crate::ui::service_state::StreamerLive;
        let live = StreamerLive {
            gate_addr: "127.0.0.1:4390".parse().unwrap(),
            pos: std::sync::Arc::new(std::sync::Mutex::new(None)),
            latest: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            health: std::sync::Arc::new(parking_lot::Mutex::new(Some(ProviderHealth {
                primary_id: "ARC".into(),
                demoted: true,
                demote_remaining_secs: Some(372),
                consecutive_failures: 10,
                rate_limit_hits: 0,
            }))),
        };
        assert_eq!(
            streamer_detail_text(Some(&live)),
            Some("failover — ARC demoted, retry in 7m · waiting for position".to_string())
        );

        // Healthy primary: plain label, no demote text.
        let live2 = StreamerLive {
            gate_addr: "127.0.0.1:4390".parse().unwrap(),
            pos: std::sync::Arc::new(std::sync::Mutex::new(None)),
            latest: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            health: std::sync::Arc::new(parking_lot::Mutex::new(Some(ProviderHealth {
                primary_id: "BI".into(),
                demoted: false,
                demote_remaining_secs: None,
                consecutive_failures: 0,
                rate_limit_hits: 0,
            }))),
        };
        assert_eq!(
            streamer_detail_text(Some(&live2)),
            Some("BI (primary) · waiting for position".to_string())
        );
    }

    #[test]
    fn test_streamer_detail_text_waiting_for_position() {
        // Before the plugin's first AOPOS the row must say so rather than
        // show a bogus position or queue state.
        use crate::ui::service_state::StreamerLive;
        let live = StreamerLive {
            gate_addr: "127.0.0.1:4390".parse().unwrap(),
            pos: std::sync::Arc::new(std::sync::Mutex::new(None)),
            latest: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            health: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        };
        assert_eq!(
            streamer_detail_text(Some(&live)),
            Some("waiting for position".to_string())
        );
    }

    /// bead-1no: health-panel position resolution — tracker wins when
    /// valid; streamer AOPOS store is the fallback.
    #[test]
    fn test_health_position() {
        assert_eq!(
            health_position(Some((true, true, -33.94, 151.18)), Some((1.0, 2.0))),
            Some((-33.94, 151.18))
        );
        // Tracker present but data invalid -> fallback.
        assert_eq!(
            health_position(Some((true, false, 0.0, 0.0)), Some((1.0, 2.0))),
            Some((1.0, 2.0))
        );
        assert_eq!(health_position(None, Some((1.0, 2.0))), Some((1.0, 2.0)));
        assert_eq!(health_position(None, None), None);
    }

    /// bead-1no: health panel row formatting — the dashboard's live
    /// status lines (X-Plane / provider failover / gate) are pure state.
    #[test]
    fn test_health_panel_rows_streamer_off() {
        let rows = health_panel_rows(false, None, false, None, None);
        assert_eq!(
            rows[0],
            (
                "X-Plane:",
                "Not connected — start a flight in X-Plane".into(),
                false
            )
        );
        assert_eq!(rows[1].1, "— (streamer off)");
        assert_eq!(rows[2].1, "—");
    }

    #[test]
    fn test_health_panel_rows_connected_with_position() {
        let rows = health_panel_rows(true, Some((-33.94, 151.18)), false, None, None);
        assert!(rows[0].1.contains("-33.94"));
        assert!(rows[0].2, "connected rows are ok/green");
    }

    #[test]
    fn test_health_panel_rows_provider_states() {
        use crate::tiles::provider::ProviderHealth;
        let primary = ProviderHealth {
            primary_id: "ARC".into(),
            demoted: false,
            demote_remaining_secs: None,
            consecutive_failures: 0,
            rate_limit_hits: 0,
        };
        let rows = health_panel_rows(true, None, true, Some(&primary), None);
        assert_eq!(rows[1], ("Provider:", "ARC (primary)".into(), true));

        let demoted = ProviderHealth {
            demoted: true,
            demote_remaining_secs: Some(120),
            ..primary.clone()
        };
        let rows = health_panel_rows(true, None, true, Some(&demoted), None);
        assert!(rows[1].1.contains("failover"));
        assert!(rows[1].1.contains("retry in 2m"));
        assert!(!rows[1].2);

        // Streamer running, no health state yet.
        let rows = health_panel_rows(true, None, true, None, None);
        assert_eq!(rows[1].1, "— (no failover state yet)");
    }

    #[test]
    fn test_health_panel_rows_gate_states() {
        use crate::streamer::GateStatus;
        let ready = GateStatus {
            ready: true,
            done: 109,
            total: 109,
        };
        let rows = health_panel_rows(true, None, true, None, Some(&ready));
        assert_eq!(rows[2], ("Gate:", "Ready — 109/109 tiles".into(), true));

        let working = GateStatus {
            ready: false,
            done: 45,
            total: 109,
        };
        let rows = health_panel_rows(true, None, true, None, Some(&working));
        assert_eq!(rows[2].1, "Materializing 45/109 tiles");
        assert!(!rows[2].2);
    }

    /// bead-1no: the health panel's doctor summary — counts plus every
    /// non-Pass check, so the dashboard surfaces the same diagnostics as
    /// `autoortho doctor` on the CLI.
    #[test]
    fn test_doctor_summary_lines() {
        let mut report = DoctorReport::default();
        report.checks.push(CheckResult {
            name: "X-Plane path",
            status: CheckStatus::Pass,
            detail: "ok".into(),
        });
        report.checks.push(CheckResult {
            name: "Gate plugin",
            status: CheckStatus::Warn,
            detail: "not installed".into(),
        });
        report.checks.push(CheckResult {
            name: "Streamer gate",
            status: CheckStatus::Fail,
            detail: "invalid gate_bind".into(),
        });

        let lines = doctor_summary_lines(&report);
        assert!(
            lines[0].0.contains("1 pass, 1 warn, 1 fail"),
            "counts: {:?}",
            lines
        );
        assert!(lines.iter().any(|(l, ..)| l.contains("Gate plugin")));
        assert!(lines.iter().any(|(l, ..)| l.contains("Streamer gate")));
        assert!(
            !lines.iter().any(|(l, ..)| l.contains("X-Plane path")),
            "passes omitted"
        );
    }

    /// bead-1no: color flags per line — fail/warn drive dashboard colors.
    #[test]
    fn test_doctor_summary_lines_flags() {
        let mut report = DoctorReport::default();
        report.checks.push(CheckResult {
            name: "w",
            status: CheckStatus::Warn,
            detail: "hmm".into(),
        });
        report.checks.push(CheckResult {
            name: "f",
            status: CheckStatus::Fail,
            detail: "broken".into(),
        });
        let lines = doctor_summary_lines(&report);
        assert_eq!(lines.len(), 3);
        assert!(!lines[0].1 && !lines[0].2, "header uncolored");
        assert!(lines[1].2 && !lines[1].1, "warn line");
        assert!(lines[2].1 && !lines[2].2, "fail line");
    }

    /// bead-iut: the readiness checklist maps component states to
    /// Ready/Action/Waiting; "all ready" only when everything is Ready.
    #[test]
    fn test_readiness_checklist_all_ready() {
        let items = readiness_checklist(true, true, true, true, Some(true), true);
        assert_eq!(items.len(), 6);
        assert!(items.iter().all(|i| i.state == Readiness::Ready));
    }

    #[test]
    fn test_readiness_checklist_missing_components_need_action() {
        let items = readiness_checklist(false, false, false, false, None, false);
        assert!(items[0].state == Readiness::Action, "packs");
        assert!(items[1].state == Readiness::Action, "plugin");
        assert!(items[3].state == Readiness::Action, "streamer");
        // Ground ready with no streamer: action, not waiting.
        assert!(items[4].state == Readiness::Action, "ground ready");
    }

    #[test]
    fn test_readiness_gate_materializing_is_waiting() {
        // Streamer running but not yet ready: waiting, not an action item.
        let items = readiness_checklist(true, true, true, true, Some(false), true);
        let ground = items.iter().find(|i| i.label.contains("Ground")).unwrap();
        assert!(ground.state == Readiness::Waiting);
    }

    #[test]
    fn test_readiness_position_waiting_when_no_feed() {
        let items = readiness_checklist(true, true, true, true, Some(true), false);
        let pos = items.last().unwrap();
        assert!(pos.state == Readiness::Waiting);
    }

    #[test]
    fn dashboard_view_renders_with_running_streamer() {
        // bead-qm4 smoke: full Dashboard layout with a RUNNING streamer —
        // the Stop-button + long-detail-text row that got truncated.
        use crate::streamer::{GateStatus, PosPacket};
        use crate::ui::service_state::{ServiceStatus, StreamerLive};
        use crate::ui::state::AppState;
        let mut state = AppState::new();
        state.services.streamer = ServiceStatus::Running;
        state.services.streamer_live = Some(StreamerLive {
            gate_addr: "127.0.0.1:4390".parse().unwrap(),
            pos: std::sync::Arc::new(std::sync::Mutex::new(Some(PosPacket {
                lat: -33.94,
                lon: 151.18,
                gs_mps: 120.0,
                track_deg: 90.0,
            }))),
            latest: std::sync::Arc::new(parking_lot::Mutex::new(Some(GateStatus {
                ready: true,
                done: 12,
                total: 109,
            }))),
            health: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        });
        let _ = super::view(&state);
    }

    #[test]
    fn prefetch_status_line_shows_progress_and_status() {
        // bead-p5y: the progress line renders globally so a running
        // prefetch is visible without scrolling (live-test finding).
        use crate::ui::state::AppState;
        let mut state = AppState::new();
        assert!(super::prefetch_status_text(&state).is_none());

        state.prefetch.running = true;
        state.prefetch.completed = 4;
        state.prefetch.total = 16;
        // No ETA until the clock is set (first tiles pending).
        let (text, color) = super::prefetch_status_text(&state).expect("running line");
        assert!(text.contains("4/16"), "progress counts: {text}");
        assert!(!text.contains("left"), "no ETA before start: {text}");
        assert_eq!(
            color,
            iced::Color::from_rgb(0.2, 0.5, 0.9),
            "in progress is blue"
        );

        // With a start time and tiles done, the observed-rate ETA appears.
        state.prefetch.started = Some(std::time::Instant::now());
        let (text, _) = super::prefetch_status_text(&state).expect("running line");
        assert!(text.contains("left"), "ETA after start: {text}");

        state.prefetch.running = false;
        // A SUCCESS message containing "0 failed" must stay green — the
        // old substring check painted it red (bead-p5y live UX).
        state.prefetch.status =
            Some("Prefetched 16/16 tiles (16 already present, 0 failed)".to_string());
        let (text, color) = super::prefetch_status_text(&state).expect("status line");
        assert!(text.contains("16/16"), "completion status: {text}");
        assert_eq!(
            color,
            iced::Color::from_rgb(0.0, 0.6, 0.0),
            "success is green even when the message contains 'failed'"
        );

        state.prefetch.status = Some("Error: provider down".to_string());
        let (_, color) = super::prefetch_status_text(&state).expect("error line");
        assert_eq!(
            color,
            iced::Color::from_rgb(0.8, 0.1, 0.1),
            "errors are red"
        );
    }
}
