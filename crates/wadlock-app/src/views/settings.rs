//! WADlock Settings: application-level preferences (compatibility/update
//! checks, including the Linux Wayland window fix),
//! storage locations, portable Global-defaults backup & restore, pointers to
//! the profile-level Backup/Restore tab (save games and profile bundles), and
//! an about card. UZDoom engine options live in the UZDoom Options browser.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{
    self, Align, CornerRadius, Frame, Label, Layout, RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
    vec2,
};

use wadlock_core::model::{AppImageSandbox, SdlVideoDriver, UpdateChannel};
use wadlock_core::updates;

use crate::app::{ModalState, WadlockApp, page_scroll_opts};
use crate::options::{row_divider, setting_row};
use crate::theme::{self, *};
use crate::widgets::{self, Btn, Icon, card_frame, h1, paint_icon, paint_logo, pretty_path};

const WADSMOOSH_PROJECT_URL: &str = "https://jp.itch.io/wadsmoosh";

impl WadlockApp {
    pub(crate) fn settings_view(&mut self, ui: &mut Ui) {
        let reset = std::mem::take(&mut self.ui.reset_scroll);
        page_scroll_opts(ui, "settings-scroll", reset, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    h1(ui, "WADlock Settings");
                    ui.add_space(-2.0);
                    ui.label(
                        RichText::new(if cfg!(windows) {
                            "Set up your monitor and update checks, manage storage and backups, and view app info. Engine and profile options live in UZDoom Options."
                        } else {
                            "Set up your monitor and Linux compatibility workarounds, manage storage and backups, and view app info. Engine and profile options live in UZDoom Options."
                        })
                        .font(theme::body(13.5))
                        .color(TEXT_FAINT),
                    );
                });
            });
            ui.add_space(14.0);
            self.settings_cards(ui);
        });
    }

    /// Two-column masonry matching the Engine & IWADs upper section: the left
    /// column holds the everyday settings (Display, Compatibility, Integrations
    /// and Storage & logs); the right column groups backups and app info (Full
    /// library backup, Global defaults backup, Updates and About). Updates sits
    /// near the bottom because release notes can be long. Below 980 px it falls
    /// back to one column in that same reading order.
    fn settings_cards(&mut self, ui: &mut Ui) {
        if ui.available_width() < 980.0 {
            self.display_card(ui);
            ui.add_space(14.0);
            self.compatibility_card(ui);
            ui.add_space(14.0);
            self.integrations_card(ui);
            ui.add_space(14.0);
            self.storage_logs_card(ui);
            ui.add_space(14.0);
            self.library_backup_card(ui);
            ui.add_space(14.0);
            self.backup_restore_card(ui);
            ui.add_space(14.0);
            self.updates_card(ui);
            ui.add_space(14.0);
            self.about_card(ui);
            return;
        }
        let gap = 16.0;
        let col_w = ((ui.available_width() - gap) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.display_card(ui);
                ui.add_space(14.0);
                self.compatibility_card(ui);
                ui.add_space(14.0);
                self.integrations_card(ui);
                ui.add_space(14.0);
                self.storage_logs_card(ui);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.library_backup_card(ui);
                ui.add_space(14.0);
                self.backup_restore_card(ui);
                ui.add_space(14.0);
                self.updates_card(ui);
                ui.add_space(14.0);
                self.about_card(ui);
            });
        });
    }

    fn updates_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let current_version = env!("CARGO_PKG_VERSION");
        let update = self.available_wadlock_update().cloned();
        let cache = self.state.wadlock_update_cache.clone();
        let error = self.wadlock_update_error.clone();
        let checking = self.wadlock_update_checking;
        let install_kind = self.install_kind.clone();
        let install_package = install_kind.package();
        let installed = self.update_installed.clone();
        let install_error = self.update_install_error.clone();
        let installing = self.update_install_in_progress();
        let install_asset_ready = match (&update, install_package) {
            (Some(update), Some(package)) => updates::select_update_asset(update, package).is_ok(),
            _ => false,
        };
        let auto_check = self.state.ui.wadlock_update_check;
        let channel = self.state.ui.wadlock_update_channel;
        let mut new_auto = auto_check;
        let mut new_channel = channel;
        let mut check_now = false;
        let mut install_clicked = false;
        let mut open_url: Option<String> = None;
        let scroll_to_updates = std::mem::take(&mut self.ui.scroll_to_updates);
        let mut attention = None;
        if let Some(started) = self.ui.updates_attention_started {
            let elapsed = started.elapsed().as_secs_f32();
            if elapsed >= 1.4 {
                self.ui.updates_attention_started = None;
            } else {
                attention = Some(1.0 - elapsed / 1.4);
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }

        let response = card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Updates")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Check for a newer WADlock release and choose which update channel to follow. Checks contact GitHub only — updates are never installed automatically.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);

            Frame::new()
                .fill(INPUT)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Current version: WADlock {current_version}"))
                            .font(theme::body(12.5))
                            .color(TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!("Install type: {}", install_kind.label()))
                            .font(theme::body(11.5))
                            .color(TEXT_FAINT),
                    )
                    .on_hover_text(install_kind.explanation());
                    let (status_color, status) = if checking {
                        (INFO, "Checking GitHub for a newer WADlock release…".to_string())
                    } else if let Some(installed) = &installed {
                        (
                            SUCCESS,
                            format!(
                                "WADlock {installed} is installed — reopen WADlock to use it."
                            ),
                        )
                    } else if let Some(update) = &update {
                        (
                            ACCENT,
                            if update.prerelease {
                                format!("Update available: WADlock {} (prerelease)", update.version)
                            } else {
                                format!("Update available: WADlock {}", update.version)
                            },
                        )
                    } else if let Some(err) = &error {
                        (WARNING, format!("Couldn't check for updates. {err}"))
                    } else if cache.last_checked.is_some() {
                        if channel == UpdateChannel::Stable && current_version.contains('-') {
                            (
                                TEXT_MUTED,
                                "No newer stable release yet. Switch to Beta for beta and release-candidate builds."
                                    .to_string(),
                            )
                        } else {
                            (SUCCESS, "WADlock is up to date.".to_string())
                        }
                    } else {
                        (TEXT_FAINT, "Not checked yet.".to_string())
                    };
                    ui.add_space(3.0);
                    ui.add(
                        Label::new(
                            RichText::new(status)
                                .font(theme::semibold(13.0))
                                .color(status_color),
                        )
                        .wrap(),
                    );
                    if let Some(last) = cache.last_checked
                        && !checking
                    {
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(format!(
                                "Last checked {}.",
                                wadlock_core::util::relative_time(Some(last))
                            ))
                            .font(theme::body(11.5))
                            .color(TEXT_FAINT),
                        );
                    }
                    if let Some(err) = &install_error {
                        ui.add_space(4.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!("Last update install failed: {err}"))
                                    .font(theme::body(12.0))
                                    .color(WARNING),
                            )
                            .wrap(),
                        );
                    }
                    if let Some(update) = &update {
                        let excerpt = updates::notes_excerpt(&update.notes, 6, 420);
                        if !excerpt.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("What's new in WADlock {}", update.version))
                                    .font(theme::semibold(11.5))
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                Label::new(
                                    RichText::new(excerpt)
                                        .font(theme::body(12.0))
                                        .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        }
                    }
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let check_label = if checking { "Checking…" } else { "Check now" };
                        if ui
                            .add_enabled(
                                !checking && !installing,
                                Btn::new(check_label)
                                    .icon(Icon::Refresh)
                                    .small()
                                    .height(30.0),
                            )
                            .clicked()
                        {
                            check_now = true;
                        }
                        let show_install =
                            update.is_some() && install_asset_ready && installed.is_none();
                        if show_install
                            && let Some(package) = install_package
                            && ui
                                .add_enabled(
                                    !installing,
                                    Btn::primary(if installing {
                                        "Installing…"
                                    } else {
                                        package.install_action_label()
                                    })
                                    .icon(Icon::Download)
                                    .small()
                                    .height(30.0),
                                )
                                .clicked()
                        {
                            install_clicked = true;
                        }
                        if let Some(update) = &update {
                            let open_response = if show_install {
                                ui.add(
                                    Btn::new("Open release page")
                                        .icon(Icon::Link)
                                        .small()
                                        .height(30.0),
                                )
                            } else {
                                ui.add(
                                    Btn::primary("Open release page")
                                        .icon(Icon::Link)
                                        .small()
                                        .height(30.0),
                                )
                            };
                            if open_response.clicked() {
                                open_url = Some(update.html_url.clone());
                            }
                        }
                    });
                    if install_error.is_none() && installed.is_none() && update.is_some() {
                        let note = match install_package {
                            None => Some(install_kind.explanation().to_string()),
                            Some(package) if !install_asset_ready => Some(format!(
                                "The cached release details don't include the {} package yet. Click Check now to refresh them.",
                                package.label()
                            )),
                            Some(_) => None,
                        };
                        if let Some(note) = note {
                            ui.add_space(6.0);
                            ui.add(
                                Label::new(
                                    RichText::new(note)
                                        .font(theme::body(11.5))
                                        .color(TEXT_FAINT),
                                )
                                .wrap(),
                            );
                        }
                    }
                });

            ui.add_space(10.0);
            setting_row(
                ui,
                "Update channel",
                "Stable receives final releases only. Beta also includes beta and release-candidate builds.",
                |ui| {
                    widgets::Select::new(
                        egui::Id::unique("wadlock-update-channel"),
                        new_channel.label(),
                    )
                    .font(theme::medium(13.0))
                    .width(150.0)
                    .menu_width(180.0)
                    .show(ui, |ui| {
                        for option in [UpdateChannel::Stable, UpdateChannel::Beta] {
                            if widgets::combo_option(ui, option.label(), new_channel == option)
                                .clicked()
                                && new_channel != option
                            {
                                new_channel = option;
                            }
                        }
                    });
                },
            );
            row_divider(ui);
            setting_row(
                ui,
                "Check for WADlock updates automatically",
                "Checks GitHub for a newer WADlock release when WADlock starts, and reuses that result for six hours. Turn this off to skip automatic checks; Check now still works.",
                |ui| {
                    if widgets::toggle_labeled(ui, new_auto, "Check for WADlock updates automatically")
                        .clicked()
                    {
                        new_auto = !new_auto;
                    }
                    ui.label(
                        RichText::new(if new_auto { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if new_auto { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
        });
        if scroll_to_updates {
            let mut target = response.response.rect;
            target.min.y -= 16.0;
            ui.scroll_to_rect(target, Some(Align::TOP));
        }
        if let Some(t) = attention {
            let stroke_alpha = (40.0 + 200.0 * t).round().clamp(0.0, 255.0) as u8;
            ui.painter().rect_stroke(
                response.response.rect,
                CornerRadius::same(widgets::R_LG),
                Stroke::new(1.5, alpha(ACCENT, stroke_alpha)),
                StrokeKind::Inside,
            );
        }

        if install_clicked && let (Some(update), Some(package)) = (&update, install_package) {
            self.ui.modal = Some(ModalState::InstallUpdate {
                version: update.version.clone(),
                package,
            });
        }
        if new_channel != channel {
            self.set_wadlock_update_channel(new_channel, &ctx);
            self.toast_info(format!("Update channel set to {}.", new_channel.label()));
        }
        if new_auto != auto_check {
            self.set_wadlock_update_auto(new_auto, &ctx);
            self.toast_info(if new_auto {
                "Automatic WADlock update checks enabled."
            } else {
                "Automatic WADlock update checks disabled. You can still check manually."
            });
        }
        if check_now {
            self.request_wadlock_update_check(&ctx);
        }
        if let Some(url) = open_url {
            self.open_url_or_toast(&url);
        }
    }

    fn display_card(&mut self, ui: &mut Ui) {
        let displays = wadlock_core::launch::detect_displays();
        let current = self.state.global_settings.video_adapter.unwrap_or(0);
        let mut chosen = None;
        let mut refresh_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Display")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::ghost("Refresh displays")
                                .icon(Icon::Refresh)
                                .small()
                                .height(30.0),
                        )
                        .on_hover_text("Re-detect monitors now (for example after docking or undocking)")
                        .clicked()
                    {
                        refresh_clicked = true;
                    }
                });
            });
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Choose which monitor UZDoom opens on. WADlock saves this in Global defaults and uses it on the next launch. You can also change it in UZDoom Options under Video mode.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            if displays.len() > 1 {
                ui.label(
                    RichText::new(format!(
                        "Detected {} monitors",
                        displays.len()
                    ))
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
            } else if displays.len() == 1 {
                ui.label(
                    RichText::new("Detected 1 monitor")
                        .font(theme::semibold(11.0))
                        .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
            }
            chosen = crate::views::display::monitor_choice_list(ui, &displays, current);
        });
        if refresh_clicked {
            let refreshed = wadlock_core::launch::refresh_displays();
            self.toast_info(match refreshed.len() {
                0 => "No monitors were reported by the system. Check your desktop display tools."
                    .to_string(),
                1 => "Display list refreshed: 1 monitor detected.".to_string(),
                count => format!("Display list refreshed: {count} monitors detected."),
            });
            return;
        }
        if let Some(adapter) = chosen {
            let label = displays
                .iter()
                .find(|display| display.adapter == adapter)
                .map(crate::views::display::display_label)
                .unwrap_or_else(|| "the selected monitor".to_string());
            self.state.global_settings.video_adapter = Some(adapter);
            self.dirty();
            self.toast_info(format!("UZDoom will open on {label} on the next launch."));
        }
    }

    fn compatibility_card(&mut self, ui: &mut Ui) {
        // ── Compatibility: Wayland window fix ────────────────────
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Compatibility")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(if cfg!(windows) {
                    "UZDoom update checks and compatibility options."
                } else {
                    "UZDoom update checks and Linux window workarounds."
                })
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            if !cfg!(windows) {
            let fix_on = self.state.wayland_window_fix;
            let displays = wadlock_core::launch::detect_displays();
            let selected_adapter = self.state.global_settings.video_adapter.unwrap_or(0);
            let selected = displays
                .iter()
                .find(|display| display.adapter == selected_adapter);
            let display = wadlock_core::launch::detect_display();
            let display_line = match (selected, display) {
                (Some(selected), _) if displays.len() <= 1 => format!(
                    "Detected display: {} × {}.",
                    selected.width, selected.height
                ),
                (Some(selected), _) => format!(
                    "Detected {} displays. Fullscreen windows open on {} ({} × {} at {}, {}).",
                    displays.len(),
                    if selected.name.is_empty() {
                        "Display"
                    } else {
                        selected.name.as_str()
                    },
                    selected.width,
                    selected.height,
                    selected.x,
                    selected.y,
                ),
                (None, Some(display)) if display.count <= 1 => format!(
                    "Detected display: {} × {}.",
                    display.width, display.height
                ),
                (None, Some(display)) => format!(
                    "Detected {} displays. Fullscreen windows open on the {} ({} × {} at {}, {}).",
                    display.count,
                    display.selection.label(),
                    display.width,
                    display.height,
                    display.x,
                    display.y,
                ),
                (None, None) => "No display detected, so only an explicit Resolution sets the window size. No window position is pinned.".to_string(),
            };
            let help = format!(
                "With fractional scaling on Wayland/XWayland, UZDoom can open clipped with black bars on the right and bottom.\nWhen this is on (default), WADlock sizes the window from the profile's Resolution or the detected display in fullscreen, then pins it to that display's top-left corner. {display_line}\nTurn off to let UZDoom size and position its own window."
            );
            let mut new_value = fix_on;
            setting_row(
                ui,
                "Wayland / fractional-scaling window fix",
                &help,
                |ui| {
                    let resp = widgets::toggle_labeled(
                        ui,
                        fix_on,
                        "Wayland / fractional-scaling window fix",
                    );
                    if resp.clicked() {
                        new_value = !fix_on;
                    }
                    ui.label(
                        RichText::new(if fix_on { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if fix_on { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
            if new_value != fix_on {
                self.state.wayland_window_fix = new_value;
                self.dirty();
                self.toast_info(if new_value {
                    "Wayland window fix enabled for future launches."
                } else {
                    "Wayland window fix disabled. UZDoom will size and position its own window."
                });
            }
            }
            if cfg!(target_os = "linux") {
                let current_driver = self.state.sdl_video_driver;
                let mut new_driver = current_driver;
                ui.add_space(4.0);
                setting_row(
                    ui,
                    "UZDoom SDL video backend",
                    "Choose the video backend UZDoom uses on Linux. Auto lets SDL decide (usually Wayland). Wayland and X11 / XWayland force SDL_VIDEODRIVER to wayland or x11. Applies on the next launch and leaves WADlock's own window unchanged.",
                    |ui| {
                        widgets::Select::new(
                            egui::Id::unique("sdl-video-driver"),
                            current_driver.label(),
                        )
                        .font(theme::medium(13.0))
                        .width(196.0)
                        .menu_width(220.0)
                        .show(ui, |ui| {
                            for driver in SdlVideoDriver::ALL {
                                let selected = new_driver == driver;
                                if widgets::combo_option(ui, driver.label(), selected).clicked()
                                    && !selected
                                {
                                    new_driver = driver;
                                }
                            }
                        });
                    },
                );
                if new_driver != current_driver {
                    self.state.sdl_video_driver = new_driver;
                    self.dirty();
                    self.toast_info(match new_driver {
                        SdlVideoDriver::Auto => {
                            "UZDoom video backend set to Auto for future launches."
                        }
                        SdlVideoDriver::Wayland => {
                            "UZDoom video backend set to Wayland for future launches."
                        }
                        SdlVideoDriver::X11 => {
                            "UZDoom video backend set to X11 / XWayland for future launches."
                        }
                    });
                }
                let current_sandbox = self.state.appimage_sandbox;
                let mut new_sandbox = current_sandbox;
                let bwrap_available = wadlock_core::engine::find_in_path("bwrap").is_some();
                ui.add_space(4.0);
                setting_row(
                    ui,
                    "AppImage sandbox (Bubblewrap)",
                    &format!(
                        "Runs an AppImage engine inside Bubblewrap. System libraries, the selected game IWAD and enabled mods are read-only; only each profile's folder is writable, and network access stays on for multiplayer. Flatpak is already sandboxed. {} Applies on the next launch.",
                        if bwrap_available {
                            "Bubblewrap (bwrap) was found."
                        } else {
                            "Bubblewrap (bwrap) wasn't found — install it to use this option."
                        }
                    ),
                    |ui| {
                        widgets::Select::new(
                            egui::Id::unique("appimage-sandbox"),
                            new_sandbox.label(),
                        )
                        .font(theme::medium(13.0))
                        .width(196.0)
                        .menu_width(230.0)
                        .show(ui, |ui| {
                            for option in AppImageSandbox::ALL {
                                let selected = new_sandbox == option;
                                if widgets::combo_option(ui, option.label(), selected).clicked()
                                    && !selected
                                {
                                    new_sandbox = option;
                                }
                            }
                        });
                    },
                );
                if new_sandbox != current_sandbox {
                    self.state.appimage_sandbox = new_sandbox;
                    self.dirty();
                    self.toast_info(match new_sandbox {
                        AppImageSandbox::Off => {
                            "AppImage sandbox disabled for future launches."
                        }
                        AppImageSandbox::Bubblewrap => {
                            "AppImage launches will use Bubblewrap when it is available."
                        }
                    });
                }
            }
            let auto_check = self.state.engine.auto_update_check;
            let mut new_auto_check = auto_check;
            ui.add_space(4.0);
            setting_row(
                ui,
                "Check GitHub for UZDoom updates",
                "WADlock checks GitHub for the latest UZDoom release when you open Engine & IWADs, and reuses that result for six hours. Turn this off to skip the automatic check; Check now and Retry still work.",
                |ui| {
                    if widgets::toggle_labeled(ui, auto_check, "Check GitHub for UZDoom updates").clicked() {
                        new_auto_check = !auto_check;
                    }
                    ui.label(
                        RichText::new(if auto_check { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if auto_check { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
            if new_auto_check != auto_check {
                self.state.engine.auto_update_check = new_auto_check;
                self.dirty();
                self.toast_info(if new_auto_check {
                    "Automatic UZDoom update checks enabled."
                } else {
                    "Automatic UZDoom update checks disabled. You can still check manually in Engine & IWADs."
                });
            }
        });
    }

    fn integrations_card(&mut self, ui: &mut Ui) {
        let current = self.state.ui.discord_presence;
        let mut new_value = current;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Integrations")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "Optional local connections to apps on this PC. Everything here is off by default.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            setting_row(
                ui,
                "Discord Rich Presence",
                "Shows the profile you are playing in the Discord desktop app while WADlock is running. Uses Discord's local app connection only — no account link and no web requests. Discord must be running on the same PC.",
                |ui| {
                    if widgets::toggle_labeled(ui, new_value, "Discord Rich Presence").clicked() {
                        new_value = !new_value;
                    }
                    ui.label(
                        RichText::new(if new_value { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if new_value { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
        });
        if new_value != current {
            self.set_discord_presence_enabled(new_value);
            self.toast_info(if new_value {
                "Discord Rich Presence enabled while WADlock is running."
            } else {
                "Discord Rich Presence disabled."
            });
        }
    }

    fn storage_logs_card(&mut self, ui: &mut Ui) {
        // ── Storage & logs ────────────────────────────────────────
        let paths = self.paths.clone();
        let log_file = paths.log_file.clone();
        let mut open_target: Option<PathBuf> = None;
        let auto_saves = self.state.auto_save_snapshots;
        let mut auto_saves_changed = false;
        let auto_refresh = self.state.auto_refresh_library;
        let mut new_auto_refresh = auto_refresh;
        let mut delete_all_data_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Storage & logs")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(if cfg!(windows) {
                    "WADlock stores its settings under %APPDATA%\\wadlock and its library under %LOCALAPPDATA%\\wadlock as plain files you can inspect or back up."
                } else {
                    "WADlock stores everything under the Linux XDG base directories as plain files you can inspect or back up."
                })
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);

            storage_row(
                ui,
                "Configuration",
                "Library state and configuration files.",
                &paths.config_dir,
                &mut open_target,
            );
            storage_row(
                ui,
                "Data",
                "Profiles, artwork, installed engines, game IWADs and logs.",
                &paths.data_dir,
                &mut open_target,
            );
            storage_row(
                ui,
                "Cache",
                "Temporary caches and partial downloads. Safe to clear when nothing is downloading.",
                &paths.cache_dir,
                &mut open_target,
            );
            let mut selected_auto = auto_saves;
            setting_row(
                ui,
                "Automatic save-game snapshots",
                "Keeps up to 8 automatic ZIP snapshots per profile: before loadout changes, and before a save backup or snapshot is restored. Manual backups still work when off, and every restore takes a safety snapshot first.",
                |ui| {
                    if widgets::toggle_labeled(ui, auto_saves, "Automatic save-game snapshots").clicked() {
                        selected_auto = !auto_saves;
                    }
                    ui.label(
                        RichText::new(if auto_saves { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if auto_saves { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
            auto_saves_changed = selected_auto != auto_saves;
            row_divider(ui);
            setting_row(
                ui,
                "Auto-refresh changed files",
                "Rechecks changed mod and map files once they stop changing, updating their saved details and map slots. Useful for active mod folders, though large archives can use extra disk and CPU. Leave off to refresh manually with Refresh changed.",
                |ui| {
                    if widgets::toggle_labeled(ui, auto_refresh, "Auto-refresh changed files")
                        .clicked()
                    {
                        new_auto_refresh = !auto_refresh;
                    }
                    ui.label(
                        RichText::new(if auto_refresh { "On" } else { "Off" })
                            .font(theme::medium(13.0))
                            .color(if auto_refresh { SUCCESS } else { TEXT_FAINT }),
                    );
                },
            );
            row_divider(ui);
            ui.add_space(8.0);
            ui.label(
                RichText::new("WADLOCK LOG")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(pretty_path(&log_file))
                        .font(theme::mono(12.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(3.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "WADlock writes each launch's command line and UZDoom's output here, including launches from shortcuts.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            if ui
                .add(
                    Btn::new("Open logs folder")
                        .small()
                        .height(30.0)
                        .icon(Icon::Folder),
                )
                .clicked()
            {
                open_target = Some(paths.logs_dir.clone());
            }
            row_divider(ui);
            ui.add_space(8.0);
            ui.label(
                RichText::new("DELETE ALL WADLOCK DATA")
                    .font(theme::semibold(10.5))
                    .color(DANGER),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Permanently deletes WADlock's settings, profiles, save games and snapshots, artwork, logs, caches, downloaded engines and game IWADs, and WADlock profile shortcuts. Mod, map and game files you added from elsewhere stay untouched.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            if ui
                .add(
                    Btn::danger("Delete all WADlock data\u{2026}")
                        .small()
                        .height(30.0)
                        .icon(Icon::Trash),
                )
                .on_hover_text("Permanently delete all WADlock profiles, saves, settings, downloads, caches and profile shortcuts")
                .clicked()
            {
                delete_all_data_clicked = true;
            }
        });
        if delete_all_data_clicked {
            self.ui.modal = Some(ModalState::DeleteAllData { confirmed: false });
        }
        if let Some(target) = open_target {
            let _ = std::fs::create_dir_all(&target);
            self.open_path_or_toast(&target);
        }
        if auto_saves_changed {
            self.state.auto_save_snapshots = !auto_saves;
            self.dirty();
            self.toast_info(if self.state.auto_save_snapshots {
                "Automatic save-game snapshots enabled."
            } else {
                "Automatic save-game snapshots disabled. Manual backups, restores and pre-restore safety snapshots still work."
            });
        }
        if new_auto_refresh != auto_refresh {
            self.state.auto_refresh_library = new_auto_refresh;
            if !new_auto_refresh {
                self.cancel_auto_refresh();
            }
            self.dirty();
            self.toast_info(if new_auto_refresh {
                "Auto-refresh enabled for changed library files."
            } else {
                "Auto-refresh disabled. Use Refresh changed to update files manually."
            });
        }
    }

    fn about_card(&mut self, ui: &mut Ui) {
        let mut copy_clicked = false;
        let mut save_clicked = false;
        let mut open_wadsmoosh = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("About").font(theme::display(21.0)).color(TEXT));
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "WADlock is a local-first library and launcher for UZDoom: engines, game IWADs, mods, per-profile settings, artwork and shortcuts in one native window — no account, telemetry or web view.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            widgets::inset_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
                    paint_logo(ui.painter(), rect);
                    ui.vertical(|ui| {
                        ui.add_space(1.0);
                        ui.label(
                            RichText::new("WADlock")
                                .font(theme::display_bold(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(-1.0);
                        ui.label(
                            RichText::new(format!(
                                "version {}  ·  native Rust & egui  ·  MIT license",
                                env!("CARGO_PKG_VERSION")
                            ))
                            .font(theme::body(12.0))
                            .color(TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new("Created and maintained by Joscha Riedl")
                                .font(theme::semibold(11.8))
                                .color(TEXT_FAINT),
                        );
                    });
                });
            });
            ui.add_space(10.0);
            widgets::inset_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("PROJECT & TRUST")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(6.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                    paint_icon(ui.painter(), rect, Icon::Link, ACCENT_HOVER);
                    let width = ui.available_width().max(120.0);
                    ui.allocate_ui_with_layout(
                        vec2(width, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            ui.label(
                                RichText::new("Playlist campaigns")
                                    .font(theme::semibold(12.2))
                                    .color(HIGHLIGHT),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(
                                    RichText::new(
                                        "Native Rust wrapping inspired by WadSmoosh by JP LeBreton (MIT). -",
                                    )
                                    .font(theme::body(11.5))
                                    .color(TEXT_MUTED),
                                );
                                let link = ui.add(
                                    Label::new(
                                        RichText::new("WadSmoosh project ↗")
                                            .font(theme::semibold(11.5))
                                            .color(ACCENT_HOVER)
                                            .underline(),
                                    )
                                    .sense(Sense::click()),
                                );
                                if link.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if link
                                    .on_hover_text(
                                        "Open the WadSmoosh project page by JP LeBreton",
                                    )
                                    .clicked()
                                {
                                    open_wadsmoosh = true;
                                }
                            });
                        },
                    );
                });
                ui.add_space(7.0);
                about_fact_row(
                    ui,
                    "Verified downloads",
                    if cfg!(windows) {
                        "The official Windows UZDoom build is verified against GitHub's published SHA-256 digest; Freedoom IWADs are verified against the Freedoom project's published hashes."
                    } else {
                        "The UZDoom AppImage is verified against GitHub's published SHA-256 digest; Freedoom IWADs are verified against the Freedoom project's published hashes."
                    },
                );
                ui.add_space(7.0);
                about_fact_row(
                    ui,
                    "No shell at launch",
                    if cfg!(windows) {
                        "WADlock passes engine and game arguments directly to the program, never through a shell. Shortcuts only run wadlock.exe --launch <profile-id>."
                    } else {
                        "WADlock passes engine and game arguments directly to the program, never through a shell. Desktop entries only run wadlock --launch <profile-id>."
                    },
                );
                ui.add_space(7.0);
                about_fact_row(
                    ui,
                    "Typography",
                    "Barlow and Barlow Condensed (SIL OFL 1.1). Other icons and fallback artwork are painted or generated locally.",
                );
                ui.add_space(7.0);
                about_fact_row(
                    ui,
                    "Branding",
                    "The WADlock icon is original pixel art — a cyan W on a deep-teal tile inspired by UZDoom's palette. WADlock is an independent project, not affiliated with or endorsed by the UZDoom Team.",
                );
            });
            row_divider(ui);
            ui.add_space(2.0);
            ui.label(
                RichText::new("DIAGNOSTICS")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Includes the app version, platform, engine and path status, library counts, recent profiles and the end of WADlock's log. Your home folder is shown as ~; review profile titles and paths before sharing.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if ui
                    .add(
                        Btn::new("Copy diagnostics")
                            .icon(Icon::Info)
                            .small()
                            .height(30.0),
                    )
                    .on_hover_text("Copy the diagnostics report to the clipboard")
                    .clicked()
                {
                    copy_clicked = true;
                }
                if ui
                    .add(
                        Btn::new("Save diagnostics…")
                            .icon(Icon::Download)
                            .small()
                            .height(30.0),
                    )
                    .on_hover_text("Save the diagnostics report as a .txt file")
                    .clicked()
                {
                    save_clicked = true;
                }
            });
        });
        if copy_clicked {
            self.copy_diagnostics();
        }
        if save_clicked {
            self.start_export_diagnostics_dialog();
        }
        if open_wadsmoosh {
            self.open_url_or_toast(WADSMOOSH_PROJECT_URL);
        }
    }

    /// WADlock Settings → **Backup & restore Global defaults** (Split Actions
    /// layout): backs up and restores only Global defaults. Per-profile save
    /// games and configuration live on the profile's Backup/Restore tab.
    fn backup_restore_card(&mut self, ui: &mut Ui) {
        let mut backup_clicked = false;
        let mut restore_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Backup & restore Global defaults")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "The UZDoom options, overrides and key bindings shared by profiles that inherit Global defaults. Profiles, game IWADs, mods, saves, artwork, launch options, tags and shortcuts aren't included.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            let gap = 14.0;
            let avail = ui.available_width();
            let tile_w = ((avail - gap) / 2.0).max(220.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                backup_action_tile(ui, tile_w, true, &mut backup_clicked);
                backup_action_tile(ui, tile_w, false, &mut restore_clicked);
            });
            ui.add_space(10.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Portable JSON · Global defaults only · restore asks first · profiles and files stay untouched.",
                    )
                    .font(theme::body(11.8))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            widgets::inset_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("OTHER BACKUPS LIVE IN EACH PROFILE'S BACKUP/RESTORE TAB")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(6.0);
                backup_annotation_row(
                    ui,
                    "Save-game backup (ZIP)",
                    "Profile → Backup/Restore → Save-game backup. Backs up only this profile's saves folder; settings, game IWADs, mods and artwork stay untouched.",
                );
                ui.add_space(7.0);
                backup_annotation_row(
                    ui,
                    "Profile bundle (JSON)",
                    "Profile → Backup/Restore → Profile bundle. Saves this profile's setup and ordered loadout list (game IWAD and mods, with file hashes) as JSON; actual files, saves and artwork aren't included.",
                );
            });
        });
        if backup_clicked {
            self.start_backup_settings_dialog();
        }
        if restore_clicked {
            self.start_restore_settings_dialog();
        }
    }

    /// WADlock Settings → **Full library backup**: export/import one portable
    /// archive of everything except the actual game, mod and engine files.
    fn library_backup_card(&mut self, ui: &mut Ui) {
        let mut export_clicked = false;
        let mut import_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Full library backup")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "A portable ZIP for moving WADlock to another computer or restoring everything at once: Global defaults, profiles, loadout lists, map playlists, saves, automatic snapshots and artwork.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            let gap = 14.0;
            let avail = ui.available_width();
            let tile_w = ((avail - gap) / 2.0).max(220.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                library_backup_tile(ui, tile_w, true, &mut export_clicked);
                library_backup_tile(ui, tile_w, false, &mut import_clicked);
            });
            ui.add_space(10.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "ZIP archive · includes profile data, saves, snapshots and artwork · excludes game IWADs, mods, engines and downloads · import replaces the current library after confirmation and saves a safety copy first.",
                    )
                    .font(theme::body(11.8))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
        });
        if export_clicked {
            self.start_export_library_dialog();
        }
        if import_clicked {
            self.start_import_library_dialog();
        }
    }
}

fn library_backup_tile(ui: &mut Ui, width: f32, export: bool, clicked: &mut bool) {
    let (title, desc, button_label, icon, icon_color, fill, border) = if export {
        (
            "Export full library archive",
            "Writes a ZIP with your Global defaults, profiles, saves, snapshots and artwork — without the actual game IWAD, mod or engine files.",
            "Export full library…",
            Icon::Backup,
            ACCENT,
            CARD_HOVER,
            alpha(ACCENT, 75),
        )
    } else {
        (
            "Import full library archive",
            "Replaces the current library from an archive after confirmation. Game IWAD, mod and engine files stay on disk.",
            "Import full library…",
            Icon::Restore,
            TEXT,
            INPUT,
            BORDER,
        )
    };
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_width((width - 32.0).max(120.0));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                    ui.painter().circle_filled(
                        rect.center(),
                        20.0,
                        alpha(icon_color, if export { 32 } else { 22 }),
                    );
                    paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                        icon,
                        icon_color,
                    );
                    ui.vertical(|ui| {
                        ui.label(RichText::new(title).font(theme::semibold(16.0)).color(TEXT));
                        ui.add_space(1.0);
                        ui.add(
                            Label::new(
                                RichText::new(desc)
                                    .font(theme::body(12.0))
                                    .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(14.0);
                let button = if export {
                    Btn::primary(button_label)
                } else {
                    Btn::new(button_label)
                }
                .icon(icon);
                if ui.add(button.height(38.0).fill_width()).clicked() {
                    *clicked = true;
                }
            });
    });
}

fn backup_action_tile(ui: &mut Ui, width: f32, backup: bool, clicked: &mut bool) {
    let (title, desc, button_label, icon, icon_color, fill, border) = if backup {
        (
            "Save Global defaults backup",
            "Writes Global defaults to JSON: UZDoom options, overrides and key bindings inherited by profiles.",
            "Back up Global defaults…",
            Icon::Backup,
            ACCENT,
            CARD_HOVER,
            alpha(ACCENT, 75),
        )
    } else {
        (
            "Restore Global defaults backup",
            "Replaces Global defaults from a JSON backup after confirmation. Profiles keep their own options and files.",
            "Restore Global defaults…",
            Icon::Restore,
            TEXT,
            INPUT,
            BORDER,
        )
    };
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_width((width - 32.0).max(120.0));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                    ui.painter().circle_filled(
                        rect.center(),
                        20.0,
                        alpha(icon_color, if backup { 32 } else { 22 }),
                    );
                    paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                        icon,
                        icon_color,
                    );
                    ui.vertical(|ui| {
                        ui.label(RichText::new(title).font(theme::semibold(16.0)).color(TEXT));
                        ui.add_space(1.0);
                        ui.add(
                            Label::new(
                                RichText::new(desc)
                                    .font(theme::body(12.0))
                                    .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(14.0);
                let button = if backup {
                    Btn::primary(button_label)
                } else {
                    Btn::new(button_label)
                }
                .icon(icon);
                if ui.add(button.height(38.0).fill_width()).clicked() {
                    *clicked = true;
                }
            });
    });
}

fn backup_annotation_row(ui: &mut Ui, title: &str, body: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
        paint_icon(ui.painter(), rect, Icon::Info, INFO);
        let width = ui.available_width().max(120.0);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.label(
                RichText::new(title)
                    .font(theme::semibold(12.2))
                    .color(HIGHLIGHT),
            );
            ui.add(
                Label::new(
                    RichText::new(body)
                        .font(theme::body(12.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
    });
}

fn storage_row(
    ui: &mut Ui,
    title: &str,
    description: &str,
    path: &Path,
    open: &mut Option<PathBuf>,
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let btn_w = 88.0;
        let text_w = (ui.available_width() - btn_w - 10.0).max(180.0);
        ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(text_w);
            ui.label(RichText::new(title).font(theme::semibold(14.5)).color(TEXT));
            ui.label(
                RichText::new(description)
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add(
                Label::new(
                    RichText::new(pretty_path(path))
                        .font(theme::mono(12.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
        ui.allocate_ui_with_layout(vec2(btn_w, 0.0), Layout::top_down(Align::Max), |ui| {
            ui.set_width(btn_w);
            if ui
                .add(
                    Btn::new("Open")
                        .small()
                        .height(30.0)
                        .width(btn_w)
                        .icon(Icon::Folder),
                )
                .clicked()
            {
                *open = Some(path.to_path_buf());
            }
        });
    });
    ui.add_space(8.0);
}

fn about_fact_row(ui: &mut Ui, title: &str, body: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
        paint_icon(ui.painter(), rect, Icon::Check, SUCCESS);
        let width = ui.available_width().max(120.0);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.label(
                RichText::new(title)
                    .font(theme::semibold(12.2))
                    .color(HIGHLIGHT),
            );
            ui.add(
                Label::new(
                    RichText::new(body)
                        .font(theme::body(12.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
    });
}
