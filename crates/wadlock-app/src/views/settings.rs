//! WADlock settings: application-level preferences (the Wayland window fix),
//! storage locations, portable WADlock-settings backup & restore, pointers to
//! the profile-level save-game and profile-bundle backups, and an about card.
//! UZDoom engine options live in the UZDoom Options browser, not here.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, ComboBox, CornerRadius, Label, Layout, RichText, Sense, Stroke, Ui, Vec2, vec2,
};

use wadlock_core::backup::{self, SettingsScope};

use crate::app::{WadlockApp, page_scroll};
use crate::options::{row_divider, setting_row};
use crate::theme::{self, *};
use crate::widgets::{self, Btn, Icon, card_frame, h1, paint_icon, paint_logo, pretty_path};

impl WadlockApp {
    pub(crate) fn settings_view(&mut self, ui: &mut Ui) {
        page_scroll(ui, "settings-scroll", |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    h1(ui, "WADlock settings");
                    ui.add_space(-2.0);
                    ui.label(
                        RichText::new(
                            "Preferences for WADlock itself, where it keeps your library on disk, settings backups, and information about the app. UZDoom engine and profile options live in UZDoom Options.",
                        )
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
    /// column stacks Compatibility and Storage & logs; the right column holds
    /// Backup & restore and About. Below 980 px it falls back to one column.
    fn settings_cards(&mut self, ui: &mut Ui) {
        if ui.available_width() < 980.0 {
            self.compatibility_card(ui);
            ui.add_space(14.0);
            self.storage_logs_card(ui);
            ui.add_space(14.0);
            self.backup_restore_card(ui);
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
                self.compatibility_card(ui);
                ui.add_space(14.0);
                self.storage_logs_card(ui);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.backup_restore_card(ui);
                ui.add_space(14.0);
                self.about_card(ui);
            });
        });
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
                "UZDoom normally creates its SDL window at 80% of the display. With fractional scaling on Wayland/XWayland that can leave the game cut off with black bars on the right and bottom. While this is on (the default), WADlock passes win_w / win_h from the profile's Resolution, or from the single detected display in fullscreen, plus win_x = 0 and win_y = 0 in fullscreen. {display_line} Turn this off to let UZDoom choose its own window size and position."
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
            let auto_check = self.state.engine.auto_update_check;
            let mut new_auto_check = auto_check;
            ui.add_space(4.0);
            setting_row(
                ui,
                "Check GitHub for UZDoom updates",
                "When on, opening Engine & IWADs checks the latest UZDoom release, reusing the result for six hours. Turn off to stay offline; the Check now / Retry buttons still work manually.",
                |ui| {
                    if widgets::toggle(ui, auto_check).clicked() {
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
                    "Automatic UZDoom update checks disabled. You can still check manually from Engine & IWADs."
                });
            }
        });
    }

    fn storage_logs_card(&mut self, ui: &mut Ui) {
        // ── Storage & logs ────────────────────────────────────────
        let paths = self.paths.clone();
        let log_file = paths.log_file.clone();
        let mut open_target: Option<PathBuf> = None;
        let auto_saves = self.state.auto_save_snapshots;
        let mut auto_saves_changed = false;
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
                    "WADlock follows the XDG base directories on Linux and keeps everything in plain files you can inspect or back up.",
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
            let mut selected_auto = auto_saves;
            setting_row(
                ui,
                "Save-game snapshots",
                "Keep up to 8 automatic ZIP snapshots per profile before loadout changes, restore replacements and manual restores. Manual save backup/restore and safety snapshots always work.",
                |ui| {
                    if widgets::toggle(ui, auto_saves).clicked() {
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
        });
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
    }

    fn about_card(&self, ui: &mut Ui) {
        // ── About ─────────────────────────────────────────────────
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
                paint_logo(ui.painter(), rect);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("WADlock")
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
                        "WADlock is a local-first library and launcher for UZDoom: engines, IWADs, mods, per-profile settings, artwork and desktop shortcuts in one native window — no account, no telemetry, no web view.",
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
                "Branding: the WADlock icon is an original pixel-built cyan W on a deep-teal tile, inspired by UZDoom's official cyan and deep-teal palette. WADlock is an independent project, not affiliated with or endorsed by the UZDoom Team.",
            );
            ui.add_space(10.0);
            let (divider, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(divider, 0, alpha(BORDER, 170));
            ui.add_space(8.0);
            ui.label(
                RichText::new("Created and maintained by Joscha Riedl")
                    .font(theme::semibold(12.5))
                    .color(TEXT_MUTED),
            );
        });
    }

    /// WADlock settings → **Backup & restore settings** (Split Actions layout): one shared
    /// scope dropdown (Global defaults or a profile) above side-by-side Backup
    /// and Restore tiles. Both actions use the same selected scope.
    fn backup_restore_card(&mut self, ui: &mut Ui) {
        let mut selected = self.ui.backup_scope.clone();
        if let SettingsScope::Profile(id) = &selected
            && self.state.profile(id).is_none()
        {
            selected = SettingsScope::Global;
            self.ui.backup_scope = SettingsScope::Global;
        }
        let profiles: Vec<(String, String)> = self
            .state
            .profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.title.clone()))
            .collect();
        let selected_label = backup::scope_label(&self.state, &selected);
        let caption = match &selected {
            SettingsScope::Global => "Inherited by every profile.".to_string(),
            SettingsScope::Profile(_) => "Applies to this profile only.".to_string(),
        };
        let mut chosen = selected.clone();
        let mut backup_clicked = false;
        let mut restore_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Backup & restore settings")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Saves or loads only the WADlock settings for Global defaults or one profile: UZDoom options, cvar/mod-option overrides and key bindings. It does not back up game IWADs, mods, saves, artwork, launch options, tags or desktop shortcuts.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new("SCOPE")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ComboBox::from_id_salt("settings-backup-scope")
                    .selected_text(
                        RichText::new(&selected_label)
                            .font(theme::medium(14.0))
                            .color(TEXT),
                    )
                    .width(350.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                matches!(selected, SettingsScope::Global),
                                RichText::new("Global defaults — inherited by every profile")
                                    .font(theme::body(14.0)),
                            )
                            .clicked()
                        {
                            chosen = SettingsScope::Global;
                        }
                        for (id, title) in &profiles {
                            let is_selected =
                                matches!(&selected, SettingsScope::Profile(s) if s == id);
                            if ui
                                .selectable_label(
                                    is_selected,
                                    RichText::new(format!("{title} — this profile only"))
                                        .font(theme::body(14.0)),
                                )
                                .clicked()
                            {
                                chosen = SettingsScope::Profile(id.clone());
                            }
                        }
                    });
                ui.add_space(8.0);
                ui.add(
                    Label::new(
                        RichText::new(&caption)
                            .font(theme::body(12.0))
                            .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
            });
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
                        "Portable JSON · settings only · restore asks for confirmation · never touches game IWADs, mods, saves, artwork or shortcuts.",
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
                    RichText::new("OTHER BACKUPS LIVE ON EACH PROFILE")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(6.0);
                backup_annotation_row(
                    ui,
                    "Save-game backup (ZIP):",
                    "Profile → Launch & desktop → Config & saves. Back up saves… writes only this profile's saves folder to a portable ZIP; Restore saves… or Restore latest snapshot restores it after confirmation, with automatic snapshots keeping up to 8 safety copies. Settings, game IWADs and mods are not included.",
                );
                ui.add_space(5.0);
                backup_annotation_row(
                    ui,
                    "Profile bundle (JSON):",
                    "Profile → Launch & desktop → Copy & profile bundle. Export bundle… saves this profile's UZDoom settings, launch options, tags and desktop-shortcut preference; Import bundle… applies them to another profile after confirmation. Saves, game IWADs, mod files and artwork are not included.",
                );
            });
        });
        if chosen != selected {
            self.ui.backup_scope = chosen.clone();
        }
        if backup_clicked {
            self.start_backup_settings_dialog(chosen.clone());
        }
        if restore_clicked {
            self.start_restore_settings_dialog(chosen);
        }
    }
}

fn backup_action_tile(ui: &mut Ui, width: f32, backup: bool, clicked: &mut bool) {
    let (title, desc, button_label, icon, icon_color, fill, border) = if backup {
        (
            "Save settings backup",
            "Write this scope’s UZDoom options, cvar/mod-option overrides and key bindings to a JSON file.",
            "Back up settings…",
            Icon::Backup,
            ACCENT,
            CARD_HOVER,
            alpha(ACCENT, 75),
        )
    } else {
        (
            "Restore settings backup",
            "Replace only this scope’s WADlock settings from a JSON backup after confirmation.",
            "Restore settings…",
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
            ui.add(
                Label::new(
                    RichText::new(format!("{title} {body}"))
                        .font(theme::body(11.8))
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
