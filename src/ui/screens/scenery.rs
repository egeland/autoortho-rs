use crate::ui::Message;
use crate::ui::helpers;
use crate::ui::state::AppState;
use iced::widget::{button, column, container, progress_bar, row, rule, scrollable, space, text};
use iced::{Element, Fill, Length};

/// Scenery pack management screen
pub fn view(state: &AppState) -> Element<'_, Message> {
    let title = text("Scenery Packs").size(28);

    // --- Refresh + status ---
    let refresh_row = {
        let btn = if state.scenery.refreshing {
            button(text(format!("{} Refreshing...", helpers::ICON_REFRESH)).size(13))
                .padding([8, 14])
        } else {
            button(text(format!("{} Refresh", helpers::ICON_REFRESH)).size(13))
                .padding([8, 14])
                .on_press(Message::RefreshAvailableRegions)
        };

        let status: Element<'_, Message> = match &state.scenery.status {
            Some(s) => {
                let color = if s.starts_with("Error") {
                    iced::Color::from_rgb(0.8, 0.1, 0.1)
                } else if s.contains("ancel") {
                    iced::Color::from_rgb(0.7, 0.5, 0.0)
                } else {
                    iced::Color::from_rgb(0.5, 0.5, 0.5)
                };
                text(s.clone()).size(13).color(color).into()
            }
            None => text("").into(),
        };

        row![btn, status]
            .spacing(12)
            .align_y(iced::Alignment::Center)
    };

    // --- Route suggestion (bead-x91) ---
    let mut suggest_section = column![].spacing(4);
    let suggest_btn = if state.scenery.suggesting {
        button(text("Checking coverage...").size(13)).padding([6, 14])
    } else {
        button(text("Suggest for route").size(13))
            .padding([6, 14])
            .on_press(Message::SuggestRegion)
    };
    suggest_section = suggest_section.push(suggest_btn);

    if let Some(s) = &state.scenery.suggestion {
        let mb = s.size_bytes as f64 / 1_048_576.0;
        suggest_section = suggest_section.push(
            row![
                text(format!(
                    "Recommended for your route: {} (~{mb:.0} MB, region {})",
                    s.package, s.region_id
                ))
                .size(13)
                .color(iced::Color::from_rgb(0.0, 0.6, 0.0)),
                button(text("Download").size(13))
                    .padding([4, 12])
                    .style(button::success)
                    .on_press(Message::DownloadRegion {
                        region: s.region_id.clone(),
                        packages: vec![s.package.clone()],
                    }),
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
        );
    }
    if let Some(err) = &state.scenery.suggestion_error {
        suggest_section = suggest_section.push(
            text(err.clone())
                .size(13)
                .color(iced::Color::from_rgb(0.8, 0.6, 0.0)),
        );
    }

    // --- Region list ---
    let region_list = if state.scenery.available_regions.is_empty() && !state.scenery.refreshing {
        column![text("Click Refresh to check for available scenery packs.").size(14)]
    } else {
        let mut col = column![].spacing(2);

        // Table header
        col = col.push(
            row![
                text("Region").size(12).width(Length::FillPortion(4)),
                text("Size").size(12).width(Length::FillPortion(2)),
                text("").size(12).width(Length::FillPortion(4)),
            ]
            .spacing(8)
            .padding([4, 0]),
        );
        col = col.push(rule::horizontal(1));

        for region in &state.scenery.available_regions {
            col = col.push(region_row(state, region));
        }

        col
    };

    let content = column![
        title,
        space::vertical().height(10),
        refresh_row,
        space::vertical().height(6),
        suggest_section,
        space::vertical().height(10),
        region_list,
        space::vertical().height(20),
    ]
    .spacing(2)
    .padding(24)
    .max_width(850);

    scrollable(container(content).center_x(Fill))
        .height(Fill)
        .into()
}

/// Packages chosen for a region via the filter input: whitespace/comma
/// separated names. Empty = every package in the region.
fn selected_packages(state: &AppState, region_id: &str) -> Vec<String> {
    match &state.scenery.package_filter {
        Some((id, text)) if id.as_str() == region_id => text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.ends_with(".zip") {
                    s.to_string()
                } else {
                    format!("{s}.zip")
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn package_filter_input<'a>(
    state: &'a AppState,
    region: &'a crate::ui::state::SceneryRegionInfo,
) -> iced::widget::text_input::TextInput<'a, Message> {
    let (rid, value) = match &state.scenery.package_filter {
        Some((id, text)) if id.as_str() == region.id => (id.clone(), text.clone()),
        _ => (region.id.clone(), String::new()),
    };
    iced::widget::text_input("all packages — or filter e.g. z_na_08", &value)
        .size(11)
        .width(Length::Fill)
        .on_input(move |t| Message::PackageFilterChanged(rid.clone(), t))
}

fn region_row<'a>(
    state: &'a AppState,
    region: &'a crate::ui::state::SceneryRegionInfo,
) -> Element<'a, Message> {
    let size_gb = region.total_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let size_str = if size_gb >= 1.0 {
        format!("{:.1} GB", size_gb)
    } else {
        format!("{:.0} MB", region.total_size_bytes as f64 / 1_048_576.0)
    };

    let installed_ver = state
        .scenery
        .installed_packs
        .iter()
        .find(|p| p.id == region.id)
        .map(|p| p.version.clone());
    let installed = installed_ver.is_some();
    let update_available = installed_ver.as_ref().is_some_and(|v| v != &region.version);
    let downloading = state.scenery.downloading.get(&region.id);

    // Name column
    let name_col: Element<'a, Message> = column![
        text(&region.name).size(15),
        text(format!(
            "v{} · {} files",
            region.version, region.package_count
        ))
        .size(12),
        // Package filter: install only the named packages (blank = all).
        package_filter_input(state, region),
    ]
    .spacing(2)
    .width(Length::FillPortion(4))
    .into();

    // Size column
    let size_col: Element<'a, Message> =
        text(size_str).size(14).width(Length::FillPortion(2)).into();

    // Actions column — primary + secondary buttons in one row
    let action_col: Element<'a, Message> = if let Some(dl) = downloading {
        // Show extraction progress if active, otherwise download progress
        if dl.is_extracting() {
            let extract_pct = dl.extract_progress_percent();
            let info = format!(
                "Extracting pack {}/{} · {}/{} files",
                dl.pack_current(),
                dl.pack_total(),
                dl.extract_files_completed(),
                dl.extract_files_total(),
            );
            column![
                row![
                    progress_bar(0.0..=100.0, extract_pct),
                    text(format!("{:.0}%", extract_pct))
                        .size(12)
                        .width(Length::Fixed(36.0)),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
                text(info).size(11),
            ]
            .spacing(2)
            .width(Length::FillPortion(4))
            .into()
        } else {
            let pct = dl.progress_percent();
            let info = format!(
                "{:.0}/{:.0} MB · {}/{} files",
                dl.downloaded_mb(),
                dl.total_mb(),
                dl.files_completed(),
                dl.files_total,
            );
            column![
                row![
                    progress_bar(0.0..=100.0, pct),
                    text(format!("{:.0}%", pct))
                        .size(12)
                        .width(Length::Fixed(36.0)),
                    button(text(format!("{} Cancel", helpers::ICON_TIMES)).size(12))
                        .padding([4, 10])
                        .on_press(Message::CancelDownload(region.id.clone())),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
                text(info).size(11),
            ]
            .spacing(2)
            .width(Length::FillPortion(4))
            .into()
        }
    } else if installed && !update_available {
        let covering_this = state.scenery.covering.as_deref() == Some(region.id.as_str());
        let cover_btn: Element<'a, Message> = if covering_this {
            text("Covering pack (10-20 min)...").size(11).into()
        } else {
            button(text(format!("{} Cover pack", helpers::ICON_CHECK)).size(11))
                .padding([4, 10])
                .on_press(Message::CoverPack(region.id.clone()))
                .into()
        };
        row![
            button(
                text(format!(
                    "{} Installed v{}",
                    helpers::ICON_CHECK,
                    installed_ver.as_deref().unwrap_or("?")
                ))
                .size(13)
            )
            .padding([5, 14])
            .style(button::success),
            cover_btn,
            button(text(format!("{} Uninstall", helpers::ICON_TRASH)).size(11))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::UninstallRegion(region.id.clone())),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center)
        // bead-10e: Shrink, not FillPortion — a starved portion compressed
        // the buttons to unreadable slivers ("U"); name/size columns absorb
        // narrow-width pressure instead.
        .width(Length::Shrink)
        .into()
    } else if update_available {
        row![
            button(
                text(format!(
                    "{} Update → v{}",
                    helpers::ICON_DOWNLOAD,
                    region.version
                ))
                .size(12)
            )
            .padding([5, 12])
            .on_press(Message::DownloadRegion {
                region: region.id.clone(),
                packages: selected_packages(state, &region.id),
            }),
            text(format!("have v{}", installed_ver.as_deref().unwrap_or("?"))).size(11),
            button(text(format!("{} Uninstall", helpers::ICON_TRASH)).size(11))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::UninstallRegion(region.id.clone())),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center)
        .width(Length::Shrink) // bead-10e
        .into()
    } else {
        let dl_label = if region.has_partial_download {
            format!("{} Resume", helpers::ICON_PLAY)
        } else {
            format!("{} Download", helpers::ICON_CLOUD_DL)
        };
        let mut actions = row![button(text(dl_label).size(13)).padding([5, 14]).on_press(
            Message::DownloadRegion {
                region: region.id.clone(),
                packages: selected_packages(state, &region.id),
            }
        ),]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        if region.has_partial_download {
            actions = actions.push(
                button(text(format!("{} Clean", helpers::ICON_TRASH)).size(11))
                    .padding([4, 10])
                    .style(button::danger)
                    .on_press(Message::CleanRegionDownloads(region.id.clone())),
            );
        }

        actions.width(Length::Shrink).into() // bead-10e
    };

    container(
        row![name_col, size_col, action_col]
            .spacing(8)
            .align_y(iced::Alignment::Center),
    )
    .padding([8, 0])
    .into()
}
