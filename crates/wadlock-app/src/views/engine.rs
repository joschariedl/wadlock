//! Engine & game IWAD management: UZDoom engine sources (Flatpak, official
//! AppImage, system binary), Freedoom downloads and IWAD imports.

use std::path::PathBuf;

use eframe::egui::{
    self, Align, CornerRadius, Label, Layout, Margin, RichText, Sense, Stroke, Ui, Vec2, vec2,
};
use wadlock_core::download::FreedoomWad;
use wadlock_core::library;
use wadlock_core::model::{EngineKind, Iwad, IwadSource};
use wadlock_core::util;

use crate::app::{ModalState, RelinkTarget, View, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, R_LG, card_frame, h1, paint_bottom_scrim, paint_cover,
    paint_icon, pill, pretty_path, status_badge, status_dot,
};

impl WadlockApp {
    pub(crate) fn engine_view(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.maybe_check_release(&ctx);
        self.maybe_refresh_freedoom_catalog(&ctx);

        page_scroll(ui, "engine-scroll", |ui| {
            self.engine_header(ui);
            ui.add_space(14.0);
            self.engine_cards(ui, &ctx);
            ui.add_space(26.0);
            self.game_wads_section(ui, &ctx);
            ui.add_space(16.0);
            self.other_games_card(ui);
        });
    }

    fn engine_header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                h1(ui, "Engine & IWADs");
                ui.add_space(-2.0);
                ui.label(
                    RichText::new(
                        "Choose how WADlock runs UZDoom and manage the game IWADs your profiles start from.",
                    )
                    .font(theme::body(13.5))
                    .color(TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Btn::new("Re-detect").icon(Icon::Refresh).height(36.0))
                    .on_hover_text("Look for installed engines again")
                    .clicked()
                {
                    self.refresh_engine();
                    self.toast_info("Engine status refreshed.");
                }
            });
        });
    }

    /// Two-column masonry for the engine controls: the left column stacks
    /// the active engine, strategy and system cards; the right column holds
    /// the two verified-download source cards. Below 980 px it falls back to
    /// a single stacked column.
    fn engine_cards(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if ui.available_width() < 980.0 {
            self.active_engine_card(ui);
            ui.add_space(14.0);
            self.strategy_card(ui);
            ui.add_space(14.0);
            if cfg!(windows) {
                self.windows_card(ui, ctx);
            } else {
                self.engine_sources(ui, ctx);
            }
            ui.add_space(14.0);
            self.system_card(ui);
            return;
        }
        let gap = 16.0;
        let col_w = ((ui.available_width() - gap) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.active_engine_card(ui);
                ui.add_space(14.0);
                self.strategy_card(ui);
                ui.add_space(14.0);
                self.system_card(ui);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                if cfg!(windows) {
                    self.windows_card(ui, ctx);
                } else {
                    self.flatpak_card(ui, ctx);
                    ui.add_space(14.0);
                    self.appimage_card(ui, ctx);
                }
            });
        });
    }

    fn active_engine_card(&mut self, ui: &mut Ui) {
        let probing = self.engine_probing;
        let ready = self.engine.ready() && !probing;
        let color = if probing {
            TEXT_MUTED
        } else if ready {
            SUCCESS
        } else {
            WARNING
        };
        let strategy = self.state.engine.kind.label();
        let resolved = self.engine.resolved.clone();
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(
                1.3,
                if ready {
                    alpha(SUCCESS, 70)
                } else if probing {
                    alpha(BORDER_STRONG, 140)
                } else {
                    alpha(WARNING, 70)
                },
            ))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 21.0, alpha(color, 40));
                    paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(21.0)),
                        if probing {
                            Icon::Engine
                        } else if ready {
                            Icon::Check
                        } else {
                            Icon::Warning
                        },
                        color,
                    );
                    ui.add_space(4.0);
                    let text_w = (ui.available_width() - 82.0).max(140.0);
                    let spacing = ui.spacing().item_spacing.y;
                    let detail_font = theme::body(12.5);
                    let measure = |title: &str, title_font: egui::FontId, detail: &str| -> f32 {
                        let kicker = ui.painter().layout(
                            "ACTIVE ENGINE".to_owned(),
                            theme::semibold(10.5),
                            TEXT_FAINT,
                            text_w,
                        );
                        let title_galley = ui.painter().layout(
                            title.to_owned(),
                            title_font,
                            TEXT,
                            text_w,
                        );
                        let detail_galley = ui.painter().layout(
                            detail.to_owned(),
                            detail_font.clone(),
                            TEXT_MUTED,
                            text_w,
                        );
                        kicker.size().y
                            + spacing
                            + title_galley.size().y
                            + spacing
                            + detail_galley.size().y
                    };
                    let (title_text, title_font, detail_text, detail_color) = match &resolved {
                        Ok(eng) => (
                            eng.description.clone(),
                            theme::semibold(16.0),
                            format!(
                                "Strategy: {strategy}  ·  Profiles launched from WADlock use this engine."
                            ),
                            TEXT_FAINT,
                        ),
                        Err(err) => (
                            if probing {
                                "Checking installed engines…".to_owned()
                            } else {
                                "No usable UZDoom engine yet".to_owned()
                            },
                            theme::semibold(17.0),
                            if probing {
                                if cfg!(windows) {
                                    "Looking for the official Windows build and system UZDoom…"
                                        .to_owned()
                                } else {
                                    "Looking for Flatpak, AppImage and system UZDoom…".to_owned()
                                }
                            } else {
                                err.clone()
                            },
                            TEXT_MUTED,
                        ),
                    };
                    // Reserve the tallest possible body across configured engines,
                    // error messages and probing states so the active-engine card
                    // never changes height or shifts the masonry below it.
                    let strategy_detail = format!(
                        "Strategy: {strategy}  ·  Profiles launched from WADlock use this engine."
                    );
                    let mut resolved_title_samples = vec![format!(
                        "UZDoom AppImage {}",
                        self.paths
                            .engines_dir
                            .join("UZDoom-5.0.5-x86_64.AppImage")
                            .display()
                    )];
                    if let Ok(eng) = &resolved {
                        resolved_title_samples.push(eng.description.clone());
                    }
                    let resolved_height = resolved_title_samples
                        .iter()
                        .map(|title| measure(title, theme::semibold(16.0), &strategy_detail))
                        .fold(0.0, f32::max);
                    let mut error_details = vec![if cfg!(windows) {
                        "No uzdoom.exe was found in PATH. Locate it below or download the official Windows build.".to_owned()
                    } else {
                        "No system UZDoom executable was found in PATH. Locate it below or use Flatpak or the official AppImage.".to_owned()
                    }];
                    if probing {
                        error_details.push(if cfg!(windows) {
                            "Looking for the official Windows build and system UZDoom…"
                                .to_owned()
                        } else {
                            "Looking for Flatpak, AppImage and system UZDoom…".to_owned()
                        });
                    }
                    if let Err(err) = &resolved {
                        error_details.push(err.clone());
                    }
                    let error_height = error_details
                        .iter()
                        .map(|detail| {
                            measure(
                                "No usable UZDoom engine yet",
                                theme::semibold(17.0),
                                detail,
                            )
                        })
                        .fold(0.0, f32::max);
                    let probing_height = measure(
                        "Checking installed engines…",
                        theme::semibold(17.0),
                        if cfg!(windows) {
                            "Looking for the official Windows build and system UZDoom…"
                        } else {
                            "Looking for Flatpak, AppImage and system UZDoom…"
                        },
                    );
                    let text_block_h = resolved_height.max(error_height).max(probing_height);
                    let (text_rect, _) =
                        ui.allocate_exact_size(vec2(text_w, text_block_h), Sense::hover());
                    let painter = ui.painter();
                    let mut y = text_rect.min.y;
                    let kicker = painter.layout(
                        "ACTIVE ENGINE".to_owned(),
                        theme::semibold(10.5),
                        TEXT_FAINT,
                        text_w,
                    );
                    let kicker_h = kicker.size().y;
                    painter.galley(
                        egui::pos2(text_rect.min.x, y),
                        kicker,
                        TEXT_FAINT,
                    );
                    y += kicker_h + spacing;
                    let title_galley = painter.layout(
                        title_text,
                        title_font,
                        TEXT,
                        text_w,
                    );
                    let title_h = title_galley.size().y;
                    painter.galley(egui::pos2(text_rect.min.x, y), title_galley, TEXT);
                    y += title_h + spacing;
                    let detail_galley = painter.layout(
                        detail_text,
                        detail_font,
                        detail_color,
                        text_w,
                    );
                    painter.galley(
                        egui::pos2(text_rect.min.x, y),
                        detail_galley,
                        detail_color,
                    );
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        status_badge(
                            ui,
                            if probing {
                                "Checking"
                            } else if ready {
                                "Ready"
                            } else {
                                "Not set up"
                            },
                            color,
                        );
                    });
                });
            });
    }

    fn strategy_card(&mut self, ui: &mut Ui) {
        let current = self.state.engine.kind;
        let windows = cfg!(windows);
        let kinds: &[EngineKind] = if windows {
            &[EngineKind::Auto, EngineKind::WindowsZip, EngineKind::System]
        } else {
            &[
                EngineKind::Auto,
                EngineKind::Flatpak,
                EngineKind::AppImage,
                EngineKind::System,
            ]
        };
        let description = if windows {
            "Auto tries engines in this order: System UZDoom, then the official Windows build. Choose a button below to pin a specific engine."
        } else {
            "Auto tries engines in this order: System, then AppImage, then Flatpak. Choose a button below to pin a specific engine."
        };
        let button_width = if windows { 142.0 } else { 118.0 };
        let mut chosen: Option<EngineKind> = None;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Engine strategy")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(description)
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for &kind in kinds {
                    let selected = current == kind;
                    if ui
                        .add(
                            Btn::new(kind.label())
                                .height(34.0)
                                .width(button_width)
                                .kind(if selected {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Secondary
                                }),
                        )
                        .clicked()
                        && !selected
                    {
                        chosen = Some(kind);
                    }
                }
            });
            ui.add_space(8.0);
            let note = match current {
                EngineKind::Auto if windows => "tries System → official Windows build",
                EngineKind::Auto => "tries System → AppImage → Flatpak",
                EngineKind::Flatpak => "always uses the Flatpak from Flathub",
                EngineKind::AppImage => "always uses WADlock's official AppImage",
                EngineKind::WindowsZip => "always uses WADlock's official Windows build",
                EngineKind::System if windows => "always uses the uzdoom.exe you chose",
                EngineKind::System => "always uses the UZDoom executable you chose",
            };
            ui.add(
                Label::new(
                    RichText::new(note)
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                )
                .wrap(),
            );
        });
        if let Some(kind) = chosen {
            self.state.engine.kind = kind;
            self.refresh_engine();
            if self.engine.ready() {
                self.refresh_desktop_notice();
            }
            self.dirty();
            self.save_now();
        }
    }

    /// Update .desktop entries if any profiles have them, so a changed engine
    /// choice never leaves a stale notice. (Entries invoke WADlock, which
    /// resolves the engine at launch; this is only a cheap consistency check.)
    fn refresh_desktop_notice(&mut self) {}

    fn engine_sources(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let avail = ui.available_width();
            let col_w = ((avail - 16.0) / 2.0).floor().max(300.0);
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.flatpak_card(ui, ctx);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.appimage_card(ui, ctx);
            });
        });
    }

    fn flatpak_card(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let available = self.engine.flatpak_bin;
        let installed = self.engine.flatpak_version.clone();
        let user_installed = self.engine.flatpak_user_installed;
        let selected = self.state.engine.kind == EngineKind::Flatpak;
        let id = self.state.engine.flatpak_id.clone();
        let busy = self.job_active();
        let mut install = false;
        let mut update = false;
        let mut select = false;
        let mut reset_access = false;
        let mut uninstall = false;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter().rect_filled(rect, CornerRadius::same(10), alpha(ACCENT, 26));
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                    Icon::Engine,
                    ACCENT_HOVER,
                );
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("UZDoom Flatpak")
                            .font(theme::semibold(17.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!("{id}  ·  Flathub"))
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if selected && installed.is_some() {
                        status_badge(ui, "Selected", ACCENT_HOVER);
                    }
                });
            });
            ui.add_space(10.0);
            if let Some(version) = &installed {
                status_badge(ui, &format!("Installed  ·  {version}"), SUCCESS);
            } else if available {
                ui.label(
                    RichText::new("Not installed yet — Flathub will install it for your user.")
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new(
                        "Flatpak isn't installed on this system. Install Flatpak first, or use the official AppImage.",
                    )
                    .font(theme::body(13.0))
                    .color(WARNING),
                );
            }
            ui.add_space(8.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Installs for your user from Flathub — no root password needed. At launch, UZDoom can read only the game files it needs and write only to this profile's config and saves. WADlock refreshes its own sandbox entries on every launch and keeps any overrides you added by hand. The Flathub remote is added if missing.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if installed.is_some() {
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::new("Update").icon(Icon::Refresh).height(34.0),
                        )
                        .on_hover_text("Check Flathub for a newer UZDoom build")
                        .clicked()
                    {
                        update = true;
                    }
                    if !selected
                        && ui
                            .add_enabled(
                                !busy,
                                Btn::primary("Use Flatpak").icon(Icon::Check).height(34.0),
                            )
                            .clicked()
                    {
                        select = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::new("Reset sandbox access")
                                .icon(Icon::Refresh)
                                .height(34.0),
                        )
                        .on_hover_text(
                            "Clear all sandbox access rules for UZDoom; the next launch grants only the paths it needs",
                        )
                        .clicked()
                    {
                        reset_access = true;
                    }
                    if ui
                        .add_enabled(
                            user_installed && !busy,
                            Btn::danger("Uninstall").icon(Icon::Trash).height(34.0),
                        )
                        .on_hover_text(
                            "Uninstall the per-user UZDoom Flatpak and free its disk space",
                        )
                        .on_disabled_hover_text(if !user_installed {
                            "This Flatpak is installed system-wide. Remove it with your system package manager (for example: flatpak uninstall org.zdoom.UZDoom)."
                        } else {
                            "A task is running. Wait for it to finish first."
                        })
                        .clicked()
                    {
                        uninstall = true;
                    }
                } else if ui
                    .add_enabled(
                        available && !busy,
                        Btn::primary("Install from Flathub")
                            .icon(Icon::Download)
                            .height(34.0),
                    )
                    .clicked()
                {
                    install = true;
                }
            });
        });

        if install {
            self.start_flatpak_install(ctx);
        }
        if update {
            self.start_flatpak_update(ctx);
        }
        if select {
            self.state.engine.kind = EngineKind::Flatpak;
            self.refresh_engine();
            self.dirty();
            self.save_now();
            self.toast_success("UZDoom Flatpak is now the selected engine.");
        }
        if reset_access {
            self.ui.modal = Some(ModalState::ResetFlatpakOverrides {
                id: self.state.engine.flatpak_id.clone(),
            });
        }
        if uninstall {
            self.ui.modal = Some(ModalState::UninstallFlatpak { id });
        }
    }

    fn appimage_card(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let installed = self.state.engine.appimage_version.clone();
        let appimage_path = self.state.engine.appimage_path.clone();
        let appimage_ok = self.engine.appimage_ok;
        let selected = self.state.engine.kind == EngineKind::AppImage;
        let busy = self.job_active();
        let latest = self
            .release
            .as_ref()
            .map(|r| r.version())
            .or_else(|| self.state.engine.latest_uzdoom_version.clone());
        let release_error = self.release_error.clone();
        let checking = !self.release_checked && busy;
        let mut download = false;
        let mut select = false;
        let mut retry = false;
        let mut uninstall = false;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter().rect_filled(rect, CornerRadius::same(10), alpha(HIGHLIGHT, 26));
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                    Icon::Download,
                    HIGHLIGHT,
                );
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Official AppImage")
                            .font(theme::semibold(17.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new("Linux x86_64  ·  from UZDoom on GitHub")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if selected && appimage_ok {
                        status_badge(ui, "Selected", ACCENT_HOVER);
                    }
                });
            });
            ui.add_space(10.0);
            if appimage_ok {
                status_badge(
                    ui,
                    &format!(
                        "Installed  ·  {}",
                        installed.clone().unwrap_or_else(|| "ready".into())
                    ),
                    SUCCESS,
                );
            } else {
                ui.label(
                    RichText::new("Not downloaded yet — WADlock will store it in its data folder.")
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                );
            }
            ui.add_space(8.0);

            // Latest release line ──────────────────────────────────────────
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if let Some(latest) = &latest {
                    ui.label(
                        RichText::new(format!("Latest GitHub release: v{latest}"))
                            .font(theme::medium(12.5))
                            .color(if appimage_ok && installed.as_deref() == Some(latest.as_str()) {
                                SUCCESS
                            } else {
                                TEXT_MUTED
                            }),
                    );
                    if appimage_ok && installed.as_deref() != Some(latest.as_str()) {
                        ui.label(
                            RichText::new("· update available")
                                .font(theme::medium(12.5))
                                .color(HIGHLIGHT),
                        );
                    }
                    if !busy && ui.add(Btn::ghost("Check now").small().height(24.0)).clicked() {
                        retry = true;
                    }
                } else if let Some(err) = &release_error {
                    ui.label(
                        RichText::new(format!(
                            "Couldn't check GitHub: {}",
                            util::truncate_chars(err, 84)
                        ))
                        .font(theme::body(12.5))
                        .color(WARNING),
                    );
                    if !busy && ui.add(Btn::ghost("Retry").small().height(26.0)).clicked() {
                        retry = true;
                    }
                } else if checking {
                    ui.label(
                        RichText::new("Checking GitHub for the latest release…")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                } else {
                    ui.label(
                        RichText::new("The latest release will be checked when GitHub is reachable.")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                    if !busy && ui.add(Btn::ghost("Check now").small().height(24.0)).clicked() {
                        retry = true;
                    }
                }
            });
            ui.add_space(6.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Downloads UZDoom's official AppImage from GitHub, verifies its SHA-256 digest, makes it executable and selects it. It is portable and independent of Flatpak.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if appimage_ok {
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::new("Reinstall or update AppImage")
                                .icon(Icon::Download)
                                .height(34.0),
                        )
                        .clicked()
                    {
                        download = true;
                    }
                    if !selected
                        && ui
                            .add_enabled(
                                !busy,
                                Btn::primary("Use AppImage").icon(Icon::Check).height(34.0),
                            )
                            .clicked()
                    {
                        select = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::danger("Uninstall").icon(Icon::Trash).height(34.0),
                        )
                        .on_hover_text(
                            "Delete WADlock's downloaded UZDoom AppImage from its engines folder",
                        )
                        .on_disabled_hover_text("A task is running. Wait for it to finish first.")
                        .clicked()
                    {
                        uninstall = true;
                    }
                } else if ui
                    .add_enabled(
                        !busy,
                        Btn::primary("Download AppImage")
                            .icon(Icon::Download)
                            .height(34.0),
                    )
                    .clicked()
                {
                    download = true;
                }
            });
        });

        if download {
            self.start_appimage_download(ctx);
        }
        if select {
            self.state.engine.kind = EngineKind::AppImage;
            self.refresh_engine();
            self.dirty();
            self.save_now();
            self.toast_success("Official AppImage is now the selected engine.");
        }
        if retry {
            self.start_release_check(ctx);
        }
        if uninstall && let Some(path) = appimage_path {
            self.ui.modal = Some(ModalState::UninstallAppImage {
                path,
                version: installed,
            });
        }
    }

    fn windows_card(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let installed = self.state.engine.windows_version.clone();
        let windows_path = self.state.engine.windows_path.clone();
        let windows_ok = self.engine.windows_ok;
        let selected = self.state.engine.kind == EngineKind::WindowsZip;
        let busy = self.job_active();
        let latest = self
            .release
            .as_ref()
            .map(|r| r.version())
            .or_else(|| self.state.engine.latest_uzdoom_version.clone());
        let release_error = self.release_error.clone();
        let checking = !self.release_checked && busy;
        let mut download = false;
        let mut select = false;
        let mut retry = false;
        let mut uninstall = false;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(10), alpha(HIGHLIGHT, 26));
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                    Icon::Download,
                    HIGHLIGHT,
                );
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Official Windows build")
                            .font(theme::semibold(17.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new("Windows x86_64  ·  from UZDoom on GitHub")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if selected && windows_ok {
                        status_badge(ui, "Selected", ACCENT_HOVER);
                    }
                });
            });
            ui.add_space(10.0);
            if windows_ok {
                status_badge(
                    ui,
                    &format!(
                        "Installed  ·  v{}",
                        installed.clone().unwrap_or_else(|| "ready".into())
                    ),
                    SUCCESS,
                );
            } else {
                ui.label(
                    RichText::new("Not downloaded yet — WADlock will store it in its data folder.")
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                );
            }
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if let Some(latest) = &latest {
                    ui.label(
                        RichText::new(format!("Latest GitHub release: v{latest}"))
                            .font(theme::medium(12.5))
                            .color(if windows_ok && installed.as_deref() == Some(latest.as_str()) {
                                SUCCESS
                            } else {
                                TEXT_MUTED
                            }),
                    );
                    if windows_ok && installed.as_deref() != Some(latest.as_str()) {
                        ui.label(
                            RichText::new("· update available")
                                .font(theme::medium(12.5))
                                .color(HIGHLIGHT),
                        );
                    }
                    if !busy && ui.add(Btn::ghost("Check now").small().height(24.0)).clicked() {
                        retry = true;
                    }
                } else if let Some(err) = &release_error {
                    ui.label(
                        RichText::new(format!(
                            "Couldn't check GitHub: {}",
                            util::truncate_chars(err, 84)
                        ))
                        .font(theme::body(12.5))
                        .color(WARNING),
                    );
                    if !busy && ui.add(Btn::ghost("Retry").small().height(26.0)).clicked() {
                        retry = true;
                    }
                } else if checking {
                    ui.label(
                        RichText::new("Checking GitHub for the latest release…")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "The latest release will be checked when GitHub is reachable.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                    if !busy && ui.add(Btn::ghost("Check now").small().height(24.0)).clicked() {
                        retry = true;
                    }
                }
            });
            ui.add_space(6.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Downloads UZDoom's official Windows x86_64 build from GitHub, verifies its SHA-256 digest, extracts it safely into WADlock's engines folder and selects it.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if windows_ok {
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::new("Reinstall or update Windows build")
                                .icon(Icon::Download)
                                .height(34.0),
                        )
                        .clicked()
                    {
                        download = true;
                    }
                    if !selected
                        && ui
                            .add_enabled(
                                !busy,
                                Btn::primary("Use Windows build").icon(Icon::Check).height(34.0),
                            )
                            .clicked()
                    {
                        select = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            Btn::danger("Uninstall").icon(Icon::Trash).height(34.0),
                        )
                        .on_hover_text(
                            "Delete WADlock's extracted official Windows UZDoom build from its engines folder",
                        )
                        .on_disabled_hover_text("A task is running. Wait for it to finish first.")
                        .clicked()
                    {
                        uninstall = true;
                    }
                } else if ui
                    .add_enabled(
                        !busy,
                        Btn::primary("Download Windows build")
                            .icon(Icon::Download)
                            .height(34.0),
                    )
                    .clicked()
                {
                    download = true;
                }
            });
        });

        if download {
            self.start_windows_download(ctx);
        }
        if select {
            self.state.engine.kind = EngineKind::WindowsZip;
            self.refresh_engine();
            self.dirty();
            self.save_now();
            self.toast_success("Official Windows build is now the selected engine.");
        }
        if retry {
            self.start_release_check(ctx);
        }
        if uninstall && let Some(path) = windows_path {
            self.ui.modal = Some(ModalState::UninstallWindowsBuild {
                path,
                version: installed,
            });
        }
    }

    fn system_card(&mut self, ui: &mut Ui) {
        let found = self.engine.system_engine.clone();
        let override_path = self.state.engine.system_path.clone();
        let selected = self.state.engine.kind == EngineKind::System;
        let mut choose = false;
        let mut select = false;
        let mut clear = false;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter().rect_filled(rect, CornerRadius::same(10), alpha(INFO, 26));
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(19.0)),
                    Icon::Desktop,
                    INFO,
                );
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("System UZDoom")
                            .font(theme::semibold(17.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(if cfg!(windows) {
                            "Use an existing uzdoom.exe on this machine"
                        } else {
                            "Use an existing UZDoom executable on this machine"
                        })
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if selected && found.is_some() {
                        status_badge(ui, "Selected", ACCENT_HOVER);
                    }
                });
            });
            ui.add_space(10.0);
            match &found {
                Some(path) => {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        status_dot(ui.painter(), r.center(), SUCCESS);
                        ui.label(
                            RichText::new("Found UZDoom:")
                                .font(theme::medium(13.5))
                                .color(TEXT),
                        );
                    });
                    ui.add(
                        Label::new(
                            RichText::new(util::truncate_chars(&pretty_path(path), 96))
                                .font(theme::mono(12.0))
                                .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                }
                None => {
                    ui.label(
                        RichText::new(if cfg!(windows) {
                            "No uzdoom.exe found in PATH. If it lives elsewhere, locate it manually."
                        } else {
                            "No UZDoom executable found in PATH. If it lives elsewhere, locate it manually."
                        })
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                    );
                }
            }
            if let Some(over) = &override_path {
                ui.add_space(3.0);
                ui.add(
                    Label::new(
                        RichText::new(format!(
                            "Custom location: {}",
                            util::truncate_chars(&pretty_path(over), 90)
                        ))
                        .font(theme::body(12.0))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if found.is_some()
                    && !selected
                    && ui
                        .add(Btn::primary("Use system UZDoom").icon(Icon::Check).height(34.0))
                        .clicked()
                {
                    select = true;
                }
                if ui
                    .add(Btn::new("Locate executable…").icon(Icon::Folder).height(34.0))
                    .clicked()
                {
                    choose = true;
                }
                if override_path.is_some()
                    && ui
                        .add(Btn::ghost("Clear custom location").small().height(30.0))
                        .clicked()
                {
                    clear = true;
                }
            });
        });

        if choose {
            self.choose_system_engine();
        }
        if select {
            self.state.engine.kind = EngineKind::System;
            self.refresh_engine();
            self.dirty();
            self.save_now();
            self.toast_success("System UZDoom is now the selected engine.");
        }
        if clear {
            self.state.engine.system_path = None;
            self.refresh_engine();
            self.dirty();
            self.save_now();
            self.toast_info("Custom system location cleared.");
        }
    }

    pub(crate) fn choose_system_engine(&mut self) {
        self.start_dialog(|| {
            let mut dialog = rfd::FileDialog::new().set_title("Select the UZDoom executable");
            if cfg!(windows) {
                dialog = dialog.add_filter("UZDoom executable (*.exe)", &["exe"]);
            }
            let file = dialog.pick_file();
            move |app: &mut WadlockApp| {
                if let Some(file) = file {
                    app.apply_system_engine_choice(file);
                }
            }
        });
    }

    fn apply_system_engine_choice(&mut self, file: PathBuf) {
        if !file.is_file() {
            self.toast_error("That path isn't a file.");
            return;
        }
        if !util::is_executable(&file) {
            let hint = if cfg!(windows) {
                "Pick the UZDoom executable (uzdoom.exe) itself.".to_string()
            } else {
                format!(
                    "Make it executable first (for example: chmod +x \"{}\") or pick the UZDoom executable itself.",
                    file.display()
                )
            };
            self.alert(
                "That file isn't executable",
                format!("{}\n\n{hint}", file.display()),
            );
            return;
        }
        self.state.engine.system_path = Some(file);
        self.state.engine.kind = EngineKind::System;
        self.refresh_engine();
        self.dirty();
        self.save_now();
        self.toast_success("System UZDoom is now the selected engine.");
    }

    // ── Game IWADs ──────────────────────────────────────────────────────────

    fn game_wads_section(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Game IWADs")
                        .font(theme::display(28.0))
                        .color(TEXT),
                );
                ui.add_space(-1.0);
                ui.label(
                    RichText::new(
                        "A game IWAD is the core file each profile starts from. Download Freedoom for free, or import games you own — including standalone .ipk3/.iwad games like Blade of Agony or Hedon.",
                    )
                    .font(theme::body(13.5))
                    .color(TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Btn::primary("Import IWADs…")
                            .icon(Icon::Folder)
                            .height(36.0),
                    )
                    .on_hover_text(
                        "Register game IWADs or standalone .ipk3/.iwad games from anywhere on this computer",
                    )
                    .clicked()
                {
                    self.import_iwads_dialog(false);
                }
                let busy = self.job_active();
                if ui
                    .add_enabled(
                        !busy,
                        Btn::new("Refresh catalogue")
                            .icon(Icon::Refresh)
                            .height(36.0),
                    )
                    .on_hover_text("Fetch the live Freedoom download list")
                    .clicked()
                {
                    self.start_freedoom_catalog_refresh(ctx);
                }
            });
        });
        ui.add_space(12.0);

        self.registered_iwads_card(ui);
        ui.add_space(16.0);

        // Freedoom catalogue ──────────────────────────────────────────────
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Freedoom — free game IWADs")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new("open source  ·  verified downloads  ·  no account")
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
        });
        ui.add_space(2.0);
        ui.label(
            RichText::new(
                "Freedoom is a complete, free Doom-compatible game. Pick Phase 2 for most Doom 2 mods, Phase 1 for Doom 1 / Ultimate Doom episodes, or FreeDM for deathmatch. WADlock verifies each download with SHA-256 and saves only the game IWAD to its IWAD folder.",
            )
            .font(theme::body(12.5))
            .color(TEXT_FAINT),
        );
        if let Some(err) = &self.freedoom_error {
            ui.add_space(6.0);
            ui.add(
                Label::new(
                    RichText::new(format!(
                        "Couldn't refresh the Freedoom catalogue — showing the built-in list ({})",
                        util::truncate_chars(err, 100)
                    ))
                    .font(theme::body(12.0))
                    .color(WARNING),
                )
                .wrap(),
            );
        }
        ui.add_space(10.0);

        let catalog = self.freedoom.clone();
        for wad in catalog {
            self.freedoom_card(ui, ctx, &wad);
        }
    }

    fn registered_iwads_card(&mut self, ui: &mut Ui) {
        let iwads: Vec<Iwad> = self.state.iwads.clone();
        if iwads.is_empty() {
            widgets::inset_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    paint_icon(ui.painter(), rect, Icon::Info, TEXT_FAINT);
                    ui.add(
                        Label::new(
                            RichText::new(
                                "No game IWADs yet. Download Freedoom below, import your own doom2.wad, heretic.wad or hexen.wad, or add a standalone .ipk3/.iwad game.",
                            )
                            .font(theme::body(13.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
            });
            return;
        }

        if iwads.len() > 1 {
            ui.label(
                RichText::new(format!("{} game IWADs in your library", iwads.len()))
                    .font(theme::semibold(13.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(6.0);
        }

        let wads_dir = std::fs::canonicalize(&self.paths.wads_dir)
            .unwrap_or_else(|_| self.paths.wads_dir.clone());
        let mut relink_iwad: Option<(String, PathBuf)> = None;

        for iwad in iwads {
            let ctx = ui.ctx().clone();
            let banner_tex = self
                .images
                .banner(&ctx, iwad.banner.as_deref(), &iwad.id, 1.0);
            let downloaded = iwad.source == IwadSource::Freedoom
                && iwad
                    .path
                    .parent()
                    .map(|p| {
                        std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) == wads_dir
                    })
                    .unwrap_or(false);
            let missing = !iwad.path.is_file();

            let mut regenerate = false;
            let mut open_folder = false;
            let mut ask_remove = false;

            let card = egui::Frame::new()
                .fill(CARD)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Fixed 110 px inner height keeps the bubble height
                    // unchanged (132 px with the 10 px frame padding) while
                    // the 8:5 artwork uses the profile-card treatment:
                    // cover-filled edge to edge with 16 px corners, the baked
                    // scrim and bottom gradient, and no extra outline/frame
                    // around the thumbnail. The text column is vertically
                    // centred like the action buttons.
                    const ROW_H: f32 = IWAD_CARD_ROW_H;
                    let row_w = ui.available_width();
                    ui.allocate_ui_with_layout(
                        vec2(row_w, ROW_H),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(row_w);
                            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                            let thumb_w = ROW_H * 8.0 / 5.0;
                            let (thumb, _) =
                                ui.allocate_exact_size(vec2(thumb_w, ROW_H), Sense::hover());
                            paint_cover(ui, thumb, &banner_tex, R_LG);
                            paint_bottom_scrim(
                                &ui.painter_at(thumb.expand(1.0)),
                                thumb,
                                R_LG,
                                0.38,
                                130,
                            );
                            ui.add_space(IWAD_CARD_COL_GAP);
                            let text_w = iwad_card_text_width(row_w, missing);
                            let name_font = theme::semibold(16.0);
                            let meta_font = theme::body(12.5);
                            let path_font = theme::mono(11.0);
                            let (name_h, meta_h, path_h) = ui.ctx().fonts_mut(|fonts| {
                                (
                                    fonts.row_height(&name_font).max(if missing {
                                        21.0
                                    } else {
                                        0.0
                                    }),
                                    fonts.row_height(&meta_font),
                                    fonts.row_height(&path_font),
                                )
                            });
                            let text_gap = 6.0;
                            let text_h = name_h + text_gap + meta_h + text_gap + path_h;
                            ui.allocate_ui_with_layout(
                                vec2(text_w, text_h),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(text_w);
                                    ui.spacing_mut().item_spacing.y = text_gap;
                                    ui.allocate_ui_with_layout(
                                        vec2(text_w, name_h),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                            ui.add(
                                                Label::new(
                                                    RichText::new(&iwad.name)
                                                        .font(name_font)
                                                        .color(if missing {
                                                            TEXT_MUTED
                                                        } else {
                                                            TEXT
                                                        }),
                                                )
                                                .truncate(),
                                            );
                                            if missing {
                                                pill(ui, "Missing", DANGER, alpha(DANGER, 28));
                                            }
                                        },
                                    );
                                    let mut meta = format!(
                                        "{}  ·  {}",
                                        if iwad.standalone {
                                            "Standalone game"
                                        } else {
                                            iwad.game.label()
                                        },
                                        iwad.source.label()
                                    );
                                    if let Some(version) = &iwad.version {
                                        meta.push_str(&format!(" {version}"));
                                    }
                                    meta.push_str(&format!("  ·  {}", util::human_size(iwad.size)));
                                    ui.add(
                                        Label::new(
                                            RichText::new(meta).font(meta_font).color(TEXT_FAINT),
                                        )
                                        .truncate(),
                                    );
                                    ui.add(
                                        Label::new(
                                            RichText::new(util::truncate_chars(
                                                &pretty_path(&iwad.path),
                                                ((text_w - 8.0) / 6.8).max(24.0) as usize,
                                            ))
                                            .font(path_font)
                                            .color(alpha(TEXT_FAINT, 205)),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                            ui.add_space(IWAD_CARD_TEXT_ACTION_GAP);
                            let actions_w = iwad_card_actions_width(missing);
                            ui.allocate_ui_with_layout(
                                vec2(actions_w, ROW_H),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.set_width(actions_w);
                                    ui.spacing_mut().item_spacing.x = IWAD_CARD_ACTION_GAP;
                                    if ui
                                        .add(
                                            IconBtn::ghost(Icon::Trash)
                                                .size(IWAD_CARD_ACTION_BTN)
                                                .label("Remove game IWAD"),
                                        )
                                        .on_hover_text(if downloaded {
                                            "Delete the downloaded game IWAD from disk and unregister it"
                                        } else {
                                            "Remove from WADlock (the file stays on disk)"
                                        })
                                        .clicked()
                                    {
                                        ask_remove = true;
                                    }
                                    if ui
                                        .add(
                                            IconBtn::ghost(Icon::Folder)
                                                .size(IWAD_CARD_ACTION_BTN)
                                                .label("Open containing folder"),
                                        )
                                        .on_hover_text("Open containing folder")
                                        .clicked()
                                    {
                                        open_folder = true;
                                    }
                                    if missing
                                        && ui
                                            .add(
                                                IconBtn::ghost(Icon::Link)
                                                    .size(IWAD_CARD_ACTION_BTN)
                                                    .label("Relink missing game IWAD"),
                                            )
                                            .on_hover_text("Locate the moved or renamed game IWAD…")
                                            .clicked()
                                    {
                                        relink_iwad = Some((iwad.id.clone(), iwad.path.clone()));
                                    }
                                    if ui
                                        .add(
                                            IconBtn::ghost(Icon::Refresh)
                                                .size(IWAD_CARD_ACTION_BTN)
                                                .label("Regenerate artwork from this game"),
                                        )
                                        .on_hover_text("Re-extract artwork from this game's files")
                                        .clicked()
                                    {
                                        regenerate = true;
                                    }
                                },
                            );
                        },
                    );
                });
            ui.add_space(8.0);

            if missing {
                self.mark_relink_drop_target(
                    ui,
                    card.response.rect,
                    RelinkTarget::Iwad {
                        iwad_id: iwad.id.clone(),
                        old_path: iwad.path.clone(),
                    },
                );
            }
            if regenerate {
                self.regenerate_iwad_artwork(&iwad.id);
            }
            if open_folder && let Some(parent) = iwad.path.parent() {
                let parent = parent.to_path_buf();
                self.open_path_or_toast(&parent);
            }
            if ask_remove {
                self.ui.modal = Some(if downloaded {
                    ModalState::RemoveFreedoomFile {
                        id: iwad.id.clone(),
                        name: iwad.name.clone(),
                        path: iwad.path.clone(),
                    }
                } else {
                    ModalState::RemoveIwad {
                        id: iwad.id.clone(),
                        name: iwad.name.clone(),
                    }
                });
            }
        }
        if let Some((id, path)) = relink_iwad {
            self.start_relink_iwad_dialog(id, path);
        }
    }

    fn regenerate_iwad_artwork(&mut self, iwad_id: &str) {
        match library::regenerate_iwad_art(&mut self.state, &self.paths, iwad_id) {
            Ok(()) => {
                self.images.refresh_iwad(iwad_id);
                if let Some(iwad) = self.state.iwad(iwad_id).cloned() {
                    let mut refreshed_profiles = Vec::new();
                    for profile in self.state.profiles.iter_mut() {
                        if profile.iwad_id.as_deref() == Some(iwad_id)
                            && (profile.artwork_auto
                                || profile.icon_auto
                                || profile.background_auto)
                        {
                            library::refresh_auto_art(profile, &iwad, &self.paths);
                            refreshed_profiles.push(profile.id.clone());
                        }
                    }
                    for profile_id in refreshed_profiles {
                        self.images.refresh_profile(&profile_id);
                    }
                }
                self.dirty();
                self.save_now();
                self.toast_success("Artwork regenerated from the game files.");
            }
            Err(err) => self.toast_error(format!("Couldn't regenerate artwork: {err:#}")),
        }
    }

    fn freedoom_card(&mut self, ui: &mut Ui, ctx: &egui::Context, wad: &FreedoomWad) {
        let installed_id = self.installed_freedoom_id(wad);
        let busy = self.job_active();
        let mut install = false;
        let mut create_profile = false;

        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let text_w = (ui.available_width() - 164.0).max(200.0);
                    ui.allocate_ui_with_layout(
                        vec2(text_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(text_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 5.0);
                                ui.label(
                                    RichText::new(&wad.name)
                                        .font(theme::semibold(17.0))
                                        .color(TEXT),
                                );
                                pill(
                                    ui,
                                    &format!("v{}", wad.version),
                                    HIGHLIGHT,
                                    alpha(HIGHLIGHT, 24),
                                );
                            });
                            ui.add_space(3.0);
                            ui.add(
                                Label::new(
                                    RichText::new(&wad.description)
                                        .font(theme::body(13.5))
                                        .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("{}  ·  {}", wad.game(), wad.size_hint()))
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{}  ·  SHA-256 {}",
                                    wad.filename,
                                    util::truncate_chars(&wad.sha256, 20)
                                ))
                                .font(theme::mono(11.0))
                                .color(alpha(TEXT_FAINT, 205)),
                            );
                        },
                    );
                    ui.add_space(6.0);
                    ui.allocate_ui_with_layout(
                        vec2(150.0, 0.0),
                        Layout::top_down(Align::Max),
                        |ui| {
                            ui.set_width(150.0);
                            if installed_id.is_some() {
                                status_badge(ui, "Installed", SUCCESS);
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        Btn::primary("New profile")
                                            .icon(Icon::Plus)
                                            .height(34.0)
                                            .width(150.0),
                                    )
                                    .on_hover_text("Create a profile using this game IWAD")
                                    .clicked()
                                {
                                    create_profile = true;
                                }
                            } else if ui
                                .add_enabled(
                                    !busy,
                                    Btn::primary("Install")
                                        .icon(Icon::Download)
                                        .height(34.0)
                                        .width(150.0),
                                )
                                .on_hover_text("Download, verify and add this game IWAD")
                                .clicked()
                            {
                                install = true;
                            }
                        },
                    );
                });
            });
        ui.add_space(10.0);

        if install {
            self.start_freedoom_install(ctx, wad.clone());
        }
        if create_profile && let Some(id) = installed_id {
            self.prepare_profile_draft(Some(&id), None, None);
            self.go(View::Create);
        }
    }

    pub(crate) fn installed_freedoom_id(&self, wad: &FreedoomWad) -> Option<String> {
        self.state
            .iwads
            .iter()
            .find(|w| {
                w.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&wad.filename))
                    || w.name == wad.name
            })
            .map(|w| w.id.clone())
    }

    fn other_games_card(&mut self, ui: &mut Ui) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Other Doom-engine games")
                    .font(theme::display(25.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "WADlock never downloads games from third-party sites. Here are more ways to play beyond Freedoom — for free or with games you already own.",
                )
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            bullet(
                ui,
                Icon::Check,
                "Own the game already? Import doom.wad, doom2.wad, TNT.WAD, PLUTONIA.WAD, heretic.wad, hexen.wad, strife1.wad or chex.wad from a GOG, Steam or CD install. You can also import standalone .ipk3/.iwad games with an IWADINFO lump, like Blade of Agony or Hedon. Import IWADs only registers files already on this computer.",
            );
            bullet(
                ui,
                Icon::Info,
                "Freedoom Phase 1, Phase 2 and FreeDM above cover Doom 1, Doom 2 and deathmatch for free.",
            );
            bullet(
                ui,
                Icon::Info,
                "Blasphemer is a free, Heretic-compatible game IWAD maintained by its own community on GitHub. Download it there, then import it here like any other game IWAD.",
            );
            bullet(
                ui,
                Icon::Info,
                "Some store installs keep their WADs in a base folder — point Import IWADs at the WAD files themselves.",
            );
        });
    }
}

const IWAD_CARD_ROW_H: f32 = 110.0;
const IWAD_CARD_ACTION_BTN: f32 = 32.0;
const IWAD_CARD_ACTION_GAP: f32 = 6.0;
const IWAD_CARD_COL_GAP: f32 = 12.0;
const IWAD_CARD_TEXT_ACTION_GAP: f32 = 8.0;

fn iwad_card_actions_width(missing: bool) -> f32 {
    let count = if missing { 4.0 } else { 3.0 };
    count * IWAD_CARD_ACTION_BTN + (count - 1.0) * IWAD_CARD_ACTION_GAP
}

fn iwad_card_text_width(row_w: f32, missing: bool) -> f32 {
    let thumb_w = IWAD_CARD_ROW_H * 8.0 / 5.0;
    (row_w
        - thumb_w
        - IWAD_CARD_COL_GAP
        - IWAD_CARD_TEXT_ACTION_GAP
        - iwad_card_actions_width(missing))
    .max(120.0)
}

// Local helper (kept here to avoid re-importing the widgets module alias).
fn bullet(ui: &mut Ui, icon: Icon, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        let icon_rect =
            egui::Rect::from_min_size(egui::pos2(rect.min.x, rect.min.y + 2.0), Vec2::splat(15.0));
        paint_icon(ui.painter(), icon_rect, icon, ACCENT_HOVER);
        let w = ui.available_width().max(60.0);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iwad_card_layout_stays_inside_row_with_relink_button() {
        for row_w in [720.0_f32, 900.0, 1400.0] {
            for missing in [false, true] {
                let thumb_w = IWAD_CARD_ROW_H * 8.0 / 5.0;
                let text_w = iwad_card_text_width(row_w, missing);
                let used = thumb_w
                    + IWAD_CARD_COL_GAP
                    + text_w
                    + IWAD_CARD_TEXT_ACTION_GAP
                    + iwad_card_actions_width(missing);
                assert!(
                    used <= row_w + 0.01,
                    "row {row_w}, missing={missing}, used={used}"
                );
                assert!(!missing || used == row_w);
            }
        }
        assert!(iwad_card_actions_width(true) > iwad_card_actions_width(false));
    }
}
