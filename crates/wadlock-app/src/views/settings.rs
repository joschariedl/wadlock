//! Global settings: defaults shared by every profile, storage locations,
//! and an about card.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Align, Label, Layout, RichText, Sense, Ui, Vec2, vec2};
use wadlock_core::settings::validate_settings;

use crate::app::{WadlockApp, page_scroll};
use crate::options::{setting_row, settings_controls};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, Icon, callout, card_frame, h1, paint_icon, paint_logo, pretty_path,
};

impl WadlockApp {
    pub(crate) fn settings_view(&mut self, ui: &mut Ui) {
        page_scroll(ui, "settings-scroll", |ui| {
            h1(ui, "Global settings");
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "Defaults for every profile that inherits them, plus where Wadlock keeps your library on disk.",
                )
                .font(theme::body(13.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(16.0);

            let col_w = ui.available_width().min(940.0);
            let pad = ((ui.available_width() - col_w) / 2.0).max(0.0);
            ui.horizontal_top(|ui| {
                ui.add_space(pad);
                ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);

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
                        RichText::new(
                            "Workarounds for running UZDoom's SDL window on modern Linux desktops.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                    ui.add_space(10.0);
                    let fix_on = self.state.wayland_window_fix;
                    let display = wadlock_core::launch::detect_single_display_size();
                    let display_line = match display {
                        Some((w, h)) => format!(
                            "Detected single display: {w} × {h}. Fullscreen windows are also pinned to that display's top-left corner."
                        ),
                        None => "No single display could be detected (multi-monitor setup or no queryable display). Only an explicit Resolution sets the window size; no display position is pinned.".to_string(),
                    };
                    let help = format!(
                        "UZDoom normally creates its SDL window at 80% of the display. With fractional scaling on Wayland/XWayland that can leave the game cut off with black bars on the right and bottom. While this is on (the default), Wadlock passes win_w / win_h from the profile's Resolution, or from the single detected display in fullscreen, plus win_x = 0 and win_y = 0 in fullscreen. {display_line} Turn this off to let UZDoom choose its own window size and position."
                    );
                    let mut new_value = fix_on;
                    setting_row(
                        ui,
                        "Wayland / fractional-scaling window fix",
                        &help,
                        |ui| {
                            let resp = widgets::toggle(ui, fix_on);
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
                            "Wayland window fix disabled. UZDoom will choose its own window size and position."
                        });
                    }
                });
                ui.add_space(14.0);

                // ── Default game settings ─────────────────────────────────
                let mut settings = self.state.global_settings.clone();
                let mut changed = false;
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Default game settings")
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.add_space(1.0);
                    ui.label(
                        RichText::new(
                            "Used by every profile that has \"Use global settings as base\" switched on. A profile can override any single value, and values left on Default here fall back to UZDoom's own defaults.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                    ui.add_space(10.0);
                    changed = settings_controls(ui, &mut settings, None);
                });
                if changed {
                    self.state.global_settings = settings.clone();
                    self.dirty();
                }
                let errors = validate_settings(&settings);
                if !errors.is_empty() {
                    ui.add_space(12.0);
                    callout(
                        ui,
                        DANGER,
                        Icon::Warning,
                        "Fix these settings before launching",
                        &errors.join("\n"),
                    );
                }
                ui.add_space(14.0);

                // ── How overrides work ────────────────────────────────────
                let mut info_card = false;
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                        ui.painter().circle_filled(rect.center(), 18.0, alpha(ACCENT, 34));
                        paint_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                            Icon::Info,
                            ACCENT_HOVER,
                        );
                        let w = ui.available_width().max(120.0);
                        ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(w);
                            ui.label(
                                RichText::new("Settings are launch overrides, not ini edits")
                                    .font(theme::semibold(15.0))
                                    .color(TEXT),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                Label::new(
                                    RichText::new(
                                        "When a profile launches, Wadlock passes each active setting to UZDoom as a +cvar value argument. Your ini file is never rewritten by these controls, so UZDoom's own menu still saves whatever you change in-game into the config selected for that profile. The quick controls here and the full UZDoom Options browser share the same values; the browser can also edit every engine option plus WAD, game, mod and custom cvars. A profile with \"Use global settings as base\" off ignores the global defaults entirely; values left on Default use the engine's own defaults.",
                                    )
                                    .font(theme::body(13.0))
                                    .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                    });
                });
                let _ = &mut info_card;
                ui.add_space(14.0);

                // ── Storage & logs ────────────────────────────────────────
                let paths = self.paths.clone();
                let log_file = paths.log_file.clone();
                let mut open_target: Option<PathBuf> = None;
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Storage & logs")
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.add_space(1.0);
                    ui.label(
                        RichText::new(
                            "Wadlock follows the XDG base directories on Linux and keeps everything in plain files you can inspect or back up.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                    ui.add_space(10.0);

                    storage_row(
                        ui,
                        "Configuration",
                        "Library state, global and profile configs.",
                        &paths.config_dir,
                        &mut open_target,
                    );
                    storage_row(
                        ui,
                        "Data",
                        "Profiles, generated artwork, installed engines, WADs and logs.",
                        &paths.data_dir,
                        &mut open_target,
                    );
                    storage_row(
                        ui,
                        "Cache",
                        "Temporary downloads. Safe to clear when nothing is downloading.",
                        &paths.cache_dir,
                        &mut open_target,
                    );
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(rect, 0, alpha(BORDER, 160));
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
                                "Every launch appends its command line and UZDoom's own output here, including launches started from a desktop shortcut.",
                            )
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    if ui
                        .add(Btn::new("Open logs folder").small().height(30.0).icon(Icon::Folder))
                        .clicked()
                    {
                        open_target = Some(paths.logs_dir.clone());
                    }
                });
                if let Some(target) = open_target {
                    let _ = std::fs::create_dir_all(&target);
                    self.open_path_or_toast(&target);
                }
                ui.add_space(14.0);

                // ── About ─────────────────────────────────────────────────
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
                        paint_logo(ui.painter(), rect);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Wadlock")
                                    .font(theme::display_bold(25.0))
                                    .color(TEXT),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "version {}  ·  native Rust & egui  ·  MIT license",
                                    env!("CARGO_PKG_VERSION")
                                ))
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                            );
                        });
                    });
                    ui.add_space(10.0);
                    ui.add(
                        Label::new(
                            RichText::new(
                                "A local-first Doom library and launcher for UZDoom. No account, no telemetry and no web view: just a single native window that manages engines, IWADs, mods, artwork and desktop shortcuts.",
                            )
                            .font(theme::body(13.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    about_bullet(
                        ui,
                        "Downloads are verified. The UZDoom AppImage must match the SHA-256 digest in GitHub's release and every Freedoom WAD must match the hash published by the Freedoom project before it is used.",
                    );
                    about_bullet(
                        ui,
                        "No shell is involved at launch. Engine and game arguments are passed directly as an argument vector, and the .desktop entry only calls `wadlock --launch <profile-id>`.",
                    );
                    about_bullet(
                        ui,
                        "Typed typography: Barlow and Barlow Condensed, used under the SIL Open Font License 1.1. Other icons and artwork fallbacks are painted or generated locally.",
                    );
                    about_bullet(
                        ui,
                        "Branding: the padlock icon contains an adapted UZDoom emblem, © 2025 The UZDoom Team (designed by Carlos \"Cardboard Marty\" Sanchez), licensed under CC BY-SA 4.0 and recoloured with UZDoom's official palette. Wadlock is an independent project, not affiliated with or endorsed by the UZDoom Team.",
                    );
                });
                ui.add_space(10.0);
                });
            });
        });
    }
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

fn about_bullet(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        let icon_rect =
            egui::Rect::from_min_size(egui::pos2(rect.min.x, rect.min.y + 2.0), Vec2::splat(15.0));
        paint_icon(ui.painter(), icon_rect, Icon::Check, SUCCESS);
        let w = ui.available_width().max(80.0);
        ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(w);
            ui.add(
                Label::new(
                    RichText::new(text)
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
    });
    ui.add_space(5.0);
}
