//! First-run onboarding: a focused, four-step setup wizard that installs an
//! engine, adds a game IWAD and creates the first profile.

use eframe::egui::{
    self, Align, Align2, CentralPanel, CornerRadius, Frame, Label, Layout, Margin, Panel, RichText,
    ScrollArea, Sense, Stroke, Ui, Vec2, pos2, vec2,
};
use wadlock_core::model::EngineKind;
use wadlock_core::util;

use crate::app::{OnboardingStep, WadlockApp};
use crate::theme::{self, *};
use crate::views::create::FormOutcome;
use crate::widgets::{
    Btn, Icon, card_frame, paint_icon, paint_logo, pill, pretty_path, status_badge, status_dot,
};

impl WadlockApp {
    pub(crate) fn onboarding_view(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();

        Panel::top("onboarding-top")
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 11)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    paint_logo(ui.painter(), rect);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("WADlock")
                            .font(theme::display_bold(24.0))
                            .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("first-time setup")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(Btn::ghost("Skip setup").small().height(30.0))
                            .on_hover_text(
                                "Go straight to the library. Engine and game IWADs can be added later.",
                            )
                            .clicked()
                        {
                            self.skip_onboarding();
                        }
                    });
                });
            });

        CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                theme::accent_scroll_area(
                    ui,
                    ScrollArea::vertical()
                        .id_salt("onboarding-scroll")
                        .auto_shrink([false, false]),
                    |ui| {
                        let avail = ui.available_width();
                        let w = avail.min(850.0);
                        let pad = ((avail - w) / 2.0).max(0.0);
                        let step = self.ui.onboarding.step;
                        ui.horizontal_top(|ui| {
                            ui.add_space(pad);
                            ui.allocate_ui_with_layout(
                                vec2(w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(w);
                                    ui.add_space(14.0);
                                    self.onboarding_stepper(ui);
                                    ui.add_space(9.0);
                                    match step {
                                        OnboardingStep::Welcome => self.onboarding_welcome(ui),
                                        OnboardingStep::Engine => self.onboarding_engine(ui, &ctx),
                                        OnboardingStep::Display => self.onboarding_display(ui),
                                        OnboardingStep::GameWad => {
                                            self.onboarding_game_wad(ui, &ctx)
                                        }
                                        OnboardingStep::Profile => self.onboarding_profile(ui),
                                    }
                                    ui.add_space(34.0);
                                },
                            );
                        });
                    },
                );
            });
    }

    fn onboarding_stepper(&self, ui: &mut Ui) {
        let steps = [
            (OnboardingStep::Welcome, "Welcome"),
            (OnboardingStep::Engine, "Engine"),
            (OnboardingStep::Display, "Display"),
            (OnboardingStep::GameWad, "Game IWAD"),
            (OnboardingStep::Profile, "Profile"),
        ];
        let current_idx = match self.ui.onboarding.step {
            OnboardingStep::Welcome => 0,
            OnboardingStep::Engine => 1,
            OnboardingStep::Display => 2,
            OnboardingStep::GameWad => 3,
            OnboardingStep::Profile => 4,
        };
        let width = ui.available_width().min(720.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        let start_x = rect.center().x - width / 2.0;
        let cell = width / steps.len() as f32;
        let painter = ui.painter();
        let cy = rect.min.y + 11.0;

        painter.line_segment(
            [
                pos2(start_x + cell * 0.5 + 18.0, cy),
                pos2(start_x + width - cell * 0.5 - 18.0, cy),
            ],
            Stroke::new(2.0, alpha(BORDER, 200)),
        );
        for i in 0..current_idx {
            let cx = start_x + cell * (i as f32 + 0.5);
            let next_cx = start_x + cell * (i as f32 + 1.5);
            painter.line_segment(
                [pos2(cx + 18.0, cy), pos2(next_cx - 18.0, cy)],
                Stroke::new(2.0, alpha(SUCCESS, 170)),
            );
        }

        for (i, (_, label)) in steps.iter().enumerate() {
            let cx = start_x + cell * (i as f32 + 0.5);
            let center = pos2(cx, cy);
            if i < current_idx {
                painter.circle_filled(center, 13.0, alpha(SUCCESS, 46));
                paint_icon(
                    painter,
                    egui::Rect::from_center_size(center, Vec2::splat(13.0)),
                    Icon::Check,
                    SUCCESS,
                );
            } else if i == current_idx {
                painter.circle_filled(center, 14.0, ACCENT);
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    (i + 1).to_string(),
                    theme::semibold(13.0),
                    ON_ACCENT,
                );
            } else {
                painter.circle_filled(center, 13.0, ELEVATED);
                painter.circle_stroke(center, 13.0, Stroke::new(1.0, BORDER));
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    (i + 1).to_string(),
                    theme::semibold(13.0),
                    TEXT_FAINT,
                );
            }
            painter.text(
                pos2(cx, cy + 20.0),
                Align2::CENTER_TOP,
                *label,
                if i == current_idx {
                    theme::semibold(13.5)
                } else {
                    theme::medium(13.0)
                },
                if i == current_idx {
                    TEXT
                } else if i < current_idx {
                    TEXT_MUTED
                } else {
                    TEXT_FAINT
                },
            );
        }
    }

    // ── Step 1: Welcome ────────────────────────────────────────────────────

    fn onboarding_welcome(&mut self, ui: &mut Ui) {
        let mut start = false;
        let mut skip = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
                paint_logo(ui.painter(), logo_rect);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Your Doom library,")
                        .font(theme::display_bold(40.0))
                        .color(TEXT),
                );
                ui.label(
                    RichText::new("locked and loaded.")
                        .font(theme::display_bold(40.0))
                        .color(ACCENT_HOVER),
                );
                ui.add_space(8.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "WADlock turns UZDoom games, mods and settings into tidy, self-contained profiles, then launches them with one click from here or a shortcut.",
                        )
                        .font(theme::body(14.5))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(14.0);
            });

            // Feature rows, centered as a block.
            let block_w = ui.available_width().min(600.0);
            ui.horizontal(|ui| {
                let pad = ((ui.available_width() - block_w) / 2.0).max(0.0);
                ui.add_space(pad);
                ui.vertical(|ui| {
                    ui.set_width(block_w);
                    feature_row(
                        ui,
                        Icon::Lock,
                        "Profiles keep saves, settings and keybinds separate",
                        "Each profile gets its own saves folder, settings and key bindings, plus optional shortcuts. Share Global defaults when you want them.",
                    );
                    feature_row(
                        ui,
                        Icon::Picture,
                        "Automatic banners and icons from your WADs",
                        "WADlock reads TITLEPIC and M_DOOM straight from your files and turns them into a clean 8:5 banner and launcher icon.",
                    );
                    feature_row(
                        ui,
                        Icon::Desktop,
                        "One-click shortcuts to the game",
                        "Create a validated shortcut that launches this exact loadout — mods, settings and saves included.",
                    );
                    feature_row(
                        ui,
                        Icon::Check,
                        "Free engine and game, or bring your own",
                        if cfg!(windows) {
                            "WADlock can download the official UZDoom Windows build and Freedoom, both verified. Already own Doom, Heretic or Hexen? Import those files instead."
                        } else {
                            "WADlock can install the UZDoom Flatpak or official AppImage and download Freedoom, both verified. Already own Doom, Heretic or Hexen? Import those files instead."
                        },
                    );
                });
            });
            ui.vertical_centered(|ui| {
                ui.add_space(2.0);
                if ui
                    .add(
                        Btn::primary("Get started")
                            .icon(Icon::ArrowRight)
                            .large()
                            .height(44.0)
                            .width(200.0),
                    )
                    .clicked()
                {
                    start = true;
                }
                ui.add_space(2.0);
                if ui
                    .add(Btn::ghost("Skip setup for now").height(36.0).width(200.0))
                    .clicked()
                {
                    skip = true;
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let text = "Local-first  ·  no account  ·  downloads verified with SHA-256";
                    let galley = ui
                        .painter()
                        .layout_no_wrap(text.to_owned(), theme::medium(12.0), TEXT_FAINT);
                    let total = galley.size().x + 22.0;
                    ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    paint_icon(ui.painter(), r, Icon::Lock, TEXT_FAINT);
                    ui.label(
                        RichText::new(text)
                            .font(theme::medium(12.0))
                            .color(TEXT_FAINT),
                    );
                });
                ui.add_space(16.0);
            });
        });
        if start {
            self.refresh_engine();
            self.ui.onboarding.step = OnboardingStep::Engine;
        }
        if skip {
            self.skip_onboarding();
        }
    }

    // ── Step 2: Engine ─────────────────────────────────────────────────────

    fn onboarding_engine(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        self.maybe_check_release(ctx);
        ui.label(
            RichText::new("Choose your UZDoom engine")
                .font(theme::display_bold(30.0))
                .color(TEXT),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(
                "Pick how you want to run UZDoom. You can switch engines or install another at any time in Engine & IWADs.",
            )
            .font(theme::body(14.0))
            .color(TEXT_FAINT),
        );
        ui.add_space(10.0);

        // Current status strip.
        let probing = self.engine_probing;
        let ready = self.engine.ready() && !probing;
        let resolved = self.engine.resolved.clone();
        let color = if ready { SUCCESS } else { TEXT_FAINT };
        Frame::new()
            .fill(alpha(color, 18))
            .stroke(Stroke::new(1.0, alpha(color, 70)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(14, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 16.0, alpha(color, 40));
                    paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
                        if ready { Icon::Check } else { Icon::Engine },
                        if ready { SUCCESS } else { TEXT_MUTED },
                    );
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if probing {
                                "Checking installed engines…"
                            } else if ready {
                                "UZDoom is ready to play"
                            } else {
                                "No engine selected yet"
                            })
                            .font(theme::semibold(15.5))
                            .color(TEXT),
                        );
                        match &resolved {
                            Ok(eng) => {
                                ui.label(
                                    RichText::new(&eng.description)
                                        .font(theme::body(12.5))
                                        .color(TEXT_MUTED),
                                );
                            }
                            Err(_) => {
                                ui.label(
                                    RichText::new(if probing {
                                        if cfg!(windows) {
                                            "Looking for the official Windows build and system UZDoom…"
                                        } else {
                                            "Looking for Flatpak, AppImage and system UZDoom…"
                                        }
                                    } else {
                                        "Pick an option below. Installing can take a few minutes on a slow connection."
                                    })
                                    .font(theme::body(12.5))
                                    .color(TEXT_MUTED),
                                );
                            }
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        status_badge(
                            ui,
                            if probing {
                                "Checking"
                            } else if ready {
                                "Ready"
                            } else {
                                "Not set up"
                            },
                            if ready { SUCCESS } else { TEXT_FAINT },
                        );
                    });
                });
            });
        ui.add_space(10.0);

        let busy = self.job_active();
        let current_kind = self.state.engine.kind;

        if !cfg!(windows) {
            // Flatpak option ───────────────────────────────────────────────────
            {
                let flatpak_bin = self.engine.flatpak_bin;
                let installed = self.engine.flatpak_version.clone();
                let selected = current_kind == EngineKind::Flatpak;
                let badge = if selected && installed.is_some() {
                    Some(("Selected".to_owned(), ACCENT_HOVER))
                } else if installed.is_some() {
                    Some((
                        format!("Installed  ·  {}", installed.clone().unwrap_or_default()),
                        SUCCESS,
                    ))
                } else {
                    None
                };
                let mut install = false;
                let mut use_it = false;
                option_card(
                    ui,
                    Icon::Engine,
                    "UZDoom Flatpak",
                    "Recommended on Steam Deck and immutable systems",
                    badge,
                    |ui| {
                        if installed.is_some() {
                            ui.label(
                            RichText::new(
                                "Already installed for your user. UZDoom can read the game files it needs, and write only to the profile config and saves.",
                            )
                            .font(theme::body(13.0))
                            .color(TEXT_MUTED),
                        );
                            ui.add_space(10.0);
                            if !selected
                                && ui
                                    .add_enabled(
                                        !busy,
                                        Btn::primary("Use Flatpak").icon(Icon::Check).height(32.0),
                                    )
                                    .clicked()
                            {
                                use_it = true;
                            }
                        } else {
                            ui.add(
                            Label::new(
                                RichText::new(if flatpak_bin {
                                    "Installs UZDoom per-user from Flathub — no root password needed. Adds the Flathub remote if missing and needs an internet connection."
                                } else {
                                    "Flatpak is not installed on this system, so this option is unavailable. Install Flatpak first, or use the official AppImage below."
                                })
                                .font(theme::body(13.0))
                                .color(if flatpak_bin { TEXT_MUTED } else { WARNING }),
                            )
                            .wrap(),
                        );
                            ui.add_space(10.0);
                            if ui
                                .add_enabled(
                                    flatpak_bin && !busy,
                                    Btn::primary("Install from Flathub")
                                        .icon(Icon::Download)
                                        .height(32.0),
                                )
                                .clicked()
                            {
                                install = true;
                            }
                        }
                    },
                );
                if install {
                    self.start_flatpak_install(ctx);
                }
                if use_it {
                    self.state.engine.kind = EngineKind::Flatpak;
                    self.refresh_engine();
                    self.dirty();
                    self.save_now();
                    if self.engine.ready() {
                        self.ui.onboarding.step = OnboardingStep::Display;
                    }
                }
            }
            ui.add_space(7.0);

            // AppImage option ──────────────────────────────────────────────────
            {
                let appimage_ok = self.engine.appimage_ok;
                let installed = self.state.engine.appimage_version.clone();
                let selected = current_kind == EngineKind::AppImage;
                let badge = if selected && appimage_ok {
                    Some(("Selected".to_owned(), ACCENT_HOVER))
                } else if appimage_ok {
                    Some((
                        format!(
                            "Installed  ·  {}",
                            installed.clone().unwrap_or_else(|| "ready".into())
                        ),
                        SUCCESS,
                    ))
                } else {
                    None
                };
                let mut download = false;
                let mut use_it = false;
                option_card(
                    ui,
                    Icon::Download,
                    "Official AppImage",
                    "Portable, self-contained, nothing to install",
                    badge,
                    |ui| {
                        if appimage_ok {
                            ui.label(
                            RichText::new(
                                "The verified AppImage is already stored in WADlock's data folder. Reinstall or update it later from Engine & IWADs.",
                            )
                            .font(theme::body(13.0))
                            .color(TEXT_MUTED),
                        );
                            ui.add_space(10.0);
                            if !selected
                                && ui
                                    .add_enabled(
                                        !busy,
                                        Btn::primary("Use AppImage").icon(Icon::Check).height(32.0),
                                    )
                                    .clicked()
                            {
                                use_it = true;
                            }
                        } else {
                            ui.add(
                            Label::new(
                                RichText::new(
                                    "Downloads the latest Linux x86_64 release from UZDoom on GitHub, verifies its published SHA-256 digest, marks it executable and stores it in WADlock's data folder.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                            ui.add_space(10.0);
                            if ui
                                .add_enabled(
                                    !busy,
                                    Btn::primary("Download AppImage")
                                        .icon(Icon::Download)
                                        .height(32.0),
                                )
                                .clicked()
                            {
                                download = true;
                            }
                        }
                    },
                );
                if download {
                    self.start_appimage_download(ctx);
                }
                if use_it {
                    self.state.engine.kind = EngineKind::AppImage;
                    self.refresh_engine();
                    self.dirty();
                    self.save_now();
                    if self.engine.ready() {
                        self.ui.onboarding.step = OnboardingStep::Display;
                    }
                }
            }
            ui.add_space(7.0);
        }
        if cfg!(windows) {
            let windows_ok = self.engine.windows_ok;
            let installed = self.state.engine.windows_version.clone();
            let selected = current_kind == EngineKind::WindowsZip;
            let badge = if selected && windows_ok {
                Some(("Selected".to_owned(), ACCENT_HOVER))
            } else if windows_ok {
                Some((
                    format!(
                        "Installed  ·  v{}",
                        installed.clone().unwrap_or_else(|| "ready".into())
                    ),
                    SUCCESS,
                ))
            } else {
                None
            };
            let mut download = false;
            let mut use_it = false;
            option_card(
                ui,
                Icon::Download,
                "Official Windows build",
                "Verified download from UZDoom on GitHub",
                badge,
                |ui| {
                    if windows_ok {
                        ui.label(
                            RichText::new(
                                "The verified official Windows build is already stored in WADlock's data folder. Reinstall or update it later from Engine & IWADs.",
                            )
                            .font(theme::body(13.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(10.0);
                        if !selected
                            && ui
                                .add_enabled(
                                    !busy,
                                    Btn::primary("Use Windows build")
                                        .icon(Icon::Check)
                                        .height(32.0),
                                )
                                .clicked()
                        {
                            use_it = true;
                        }
                    } else {
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "Downloads the latest Windows x86_64 release from UZDoom on GitHub, verifies its published SHA-256 digest, extracts it safely into WADlock's data folder and selects it.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        if ui
                            .add_enabled(
                                !busy,
                                Btn::primary("Download Windows build")
                                    .icon(Icon::Download)
                                    .height(32.0),
                            )
                            .clicked()
                        {
                            download = true;
                        }
                    }
                },
            );
            if download {
                self.start_windows_download(ctx);
            }
            if use_it {
                self.state.engine.kind = EngineKind::WindowsZip;
                self.refresh_engine();
                self.dirty();
                self.save_now();
                if self.engine.ready() {
                    self.ui.onboarding.step = OnboardingStep::Display;
                }
            }
            ui.add_space(7.0);
        }
        // System option ─────────────────────────────────────────────────────
        {
            let found = self.engine.system_engine.clone();
            let selected = current_kind == EngineKind::System;
            let badge = if selected && found.is_some() {
                Some(("Selected".to_owned(), ACCENT_HOVER))
            } else {
                None
            };
            let mut locate = false;
            let mut use_it = false;
            option_card(
                ui,
                Icon::Desktop,
                "Existing installation",
                if cfg!(windows) {
                    "Point at a uzdoom.exe already on this computer"
                } else {
                    "Point at a UZDoom binary already on this computer"
                },
                badge,
                |ui| {
                    match &found {
                        Some(path) => {
                            ui.horizontal(|ui| {
                                let (r, _) =
                                    ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                status_dot(ui.painter(), r.center(), SUCCESS);
                                ui.add(
                                    Label::new(
                                        RichText::new(util::truncate_chars(&pretty_path(path), 84))
                                            .font(theme::mono(12.0))
                                            .color(TEXT_MUTED),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                        None => {
                            ui.label(
                                RichText::new(if cfg!(windows) {
                                    "No uzdoom.exe was found in PATH. If you keep one elsewhere, locate it yourself."
                                } else {
                                    "No uzdoom executable was found in PATH. If you keep one elsewhere, locate it yourself."
                                })
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            );
                        }
                    }
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        if found.is_some()
                            && !selected
                            && ui
                                .add(
                                    Btn::primary("Use detected UZDoom")
                                        .icon(Icon::Check)
                                        .height(32.0),
                                )
                                .clicked()
                        {
                            use_it = true;
                        }
                        if ui
                            .add(
                                Btn::new("Locate executable…")
                                    .icon(Icon::Folder)
                                    .height(32.0),
                            )
                            .clicked()
                        {
                            locate = true;
                        }
                    });
                },
            );
            if locate {
                self.choose_system_engine();
                if self.engine.ready() {
                    self.ui.onboarding.step = OnboardingStep::Display;
                }
            }
            if use_it {
                self.state.engine.kind = EngineKind::System;
                self.refresh_engine();
                self.dirty();
                self.save_now();
                if self.engine.ready() {
                    self.ui.onboarding.step = OnboardingStep::Display;
                }
            }
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui
                .add(Btn::new("Back").icon(Icon::ArrowLeft).height(36.0).width(110.0))
                .clicked()
            {
                self.ui.onboarding.step = OnboardingStep::Welcome;
            }
            ui.add_space(8.0);
            ui.add(
                Label::new(
                    RichText::new(if ready {
                        "UZDoom is set up. Next you'll pick a game."
                    } else if busy {
                        "A task is running — watch the progress card in the corner. You can skip ahead; setup will finish in the background."
                    } else {
                        "You can skip ahead and set up an engine later from Engine & IWADs."
                    })
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Btn::primary("Continue")
                            .icon(Icon::ArrowRight)
                            .height(38.0)
                            .width(140.0),
                    )
                    .clicked()
                {
                    self.ui.onboarding.step = OnboardingStep::Display;
                }
            });
        });
    }

    // ── Step 3: Display / monitor ───────────────────────────────────────────

    fn onboarding_display(&mut self, ui: &mut Ui) {
        ui.label(
            RichText::new("Choose your monitor")
                .font(theme::display_bold(30.0))
                .color(TEXT),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(
                "Pick which monitor UZDoom should open on. WADlock detects available displays and remembers this choice for every launch. You can change it later in WADlock Settings.",
            )
            .font(theme::body(14.0))
            .color(TEXT_FAINT),
        );
        ui.add_space(14.0);

        let displays = wadlock_core::launch::detect_displays();
        let current = self.state.global_settings.video_adapter.unwrap_or(0);
        let mut chosen = None;
        let mut refresh_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Play on monitor")
                        .font(theme::semibold(16.5))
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
                        .on_hover_text("Re-detect monitors now")
                        .clicked()
                    {
                        refresh_clicked = true;
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new(if displays.is_empty() {
                    "No monitors were reported by the system. You can pick one later in WADlock Settings."
                } else if displays.len() == 1 {
                    "1 monitor detected"
                } else {
                    "Detected monitors"
                })
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            chosen = crate::views::display::monitor_choice_list(ui, &displays, current);
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Fullscreen games open on this monitor. Windowed games can still be moved between monitors by dragging their title bar.",
                )
                .font(theme::body(12.0))
                .color(TEXT_FAINT),
            );
        });
        if refresh_clicked {
            let _ = wadlock_core::launch::refresh_displays();
            ui.ctx().request_repaint();
        }
        if let Some(adapter) = chosen {
            self.state.global_settings.video_adapter = Some(adapter);
            self.dirty();
            self.save_now();
        }

        ui.add_space(12.0);
        let mut back = false;
        let mut next = false;
        ui.horizontal(|ui| {
            if ui
                .add(
                    Btn::new("Back")
                        .icon(Icon::ArrowLeft)
                        .height(36.0)
                        .width(110.0),
                )
                .clicked()
            {
                back = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Btn::primary("Continue")
                            .icon(Icon::ArrowRight)
                            .height(38.0)
                            .width(140.0),
                    )
                    .clicked()
                {
                    next = true;
                }
            });
        });
        if back {
            self.ui.onboarding.step = OnboardingStep::Engine;
        }
        if next {
            self.ui.onboarding.step = OnboardingStep::GameWad;
        }
    }

    // ── Step 4: Game IWAD ───────────────────────────────────────────────────

    fn onboarding_game_wad(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.label(
            RichText::new("Add a game to play")
                .font(theme::display_bold(30.0))
                .color(TEXT),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(
                "A game IWAD is the core game file of every profile. Freedoom is free, open source and works with most Doom mods. Download it below, or bring a game you already own.",
            )
            .font(theme::body(14.0))
            .color(TEXT_FAINT),
        );
        ui.add_space(14.0);

        // Anything already registered? Offer to continue with it.
        if !self.state.iwads.is_empty() {
            let first = self.state.iwads[0].clone();
            let mut use_existing = false;
            Frame::new()
                .fill(alpha(SUCCESS, 18))
                .stroke(Stroke::new(1.0, alpha(SUCCESS, 70)))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} game IWAD{} already in your library",
                                    self.state.iwads.len(),
                                    if self.state.iwads.len() == 1 { "" } else { "s" }
                                ))
                                .font(theme::semibold(15.5))
                                .color(TEXT),
                            );
                            let names: Vec<String> = self
                                .state
                                .iwads
                                .iter()
                                .take(4)
                                .map(|w| w.name.clone())
                                .collect();
                            ui.label(
                                RichText::new(names.join("  ·  "))
                                    .font(theme::body(12.5))
                                    .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    Btn::primary(format!(
                                        "Continue with {}",
                                        util::truncate_chars(&first.name, 22)
                                    ))
                                    .icon(Icon::ArrowRight)
                                    .height(36.0),
                                )
                                .clicked()
                            {
                                use_existing = true;
                            }
                        });
                    });
                });
            ui.add_space(12.0);
            if use_existing {
                self.prepare_profile_draft(
                    Some(&first.id),
                    Some(first.name.clone()),
                    Some(format!("{} running on UZDoom.", first.name)),
                );
                self.ui.onboarding.step = OnboardingStep::Profile;
                return;
            }
        }

        let busy = self.job_active();
        let catalog = self.freedoom.clone();
        for wad in catalog {
            let installed_id = self.installed_freedoom_id(&wad);
            let mut install = false;
            let mut use_this = false;
            let recommended = wad.filename == "freedoom2.wad";

            Frame::new()
                .fill(CARD)
                .stroke(Stroke::new(
                    1.0,
                    if recommended {
                        alpha(ACCENT, 110)
                    } else {
                        BORDER
                    },
                ))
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
                                    ui.spacing_mut().item_spacing = vec2(7.0, 5.0);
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
                                    if recommended {
                                        pill(ui, "Recommended", ACCENT_HOVER, alpha(ACCENT, 36));
                                    }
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
                                    RichText::new(format!(
                                        "{}  ·  {}  ·  SHA-256 verified",
                                        wad.game(),
                                        wad.size_hint()
                                    ))
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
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
                                            Btn::primary("Use this")
                                                .icon(Icon::ArrowRight)
                                                .height(32.0)
                                                .width(150.0),
                                        )
                                        .clicked()
                                    {
                                        use_this = true;
                                    }
                                } else if ui
                                    .add_enabled(
                                        !busy,
                                        Btn::primary("Install & continue")
                                            .icon(Icon::Download)
                                            .height(32.0)
                                            .width(150.0),
                                    )
                                    .on_hover_text(
                                        "Download, verify and add this game IWAD, then continue",
                                    )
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
            if use_this && let Some(id) = installed_id {
                self.prepare_profile_draft(
                    Some(&id),
                    Some(wad.name.clone()),
                    Some(format!("{} running on UZDoom.", wad.name)),
                );
                self.ui.onboarding.step = OnboardingStep::Profile;
                return;
            }
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add(Btn::new("Back").icon(Icon::ArrowLeft).height(38.0).width(110.0))
                .clicked()
            {
                self.ui.onboarding.step = OnboardingStep::Display;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Btn::ghost("I'll add a game later").height(38.0))
                    .on_hover_text("Skip to an empty library; Engine & IWADs stays available")
                    .clicked()
                {
                    self.skip_onboarding();
                }
                ui.add_space(4.0);
                if ui
                    .add(
                        Btn::new("Import your own IWAD…")
                            .icon(Icon::Folder)
                            .height(38.0),
                    )
                    .on_hover_text(
                        "Register doom2.wad, doom.wad, heretic.wad, hexen.wad, another game you own, or a standalone .ipk3/.iwad game",
                    )
                    .clicked()
                {
                    self.import_iwads_dialog(true);
                }
            });
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "WADlock never downloads games from third-party sites; importing only registers files already on this computer. For a free Heretic-style game, look up the Blasphemer project on GitHub.",
            )
            .font(theme::body(11.5))
            .color(TEXT_FAINT),
        );
    }

    // ── Step 5: First profile ──────────────────────────────────────────────

    fn onboarding_profile(&mut self, ui: &mut Ui) {
        ui.label(
            RichText::new("Make it yours")
                .font(theme::display_bold(30.0))
                .color(TEXT),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(
                "This is your first profile. Its banner and icon are generated automatically from the game artwork, and everything can be changed later.",
            )
            .font(theme::body(14.0))
            .color(TEXT_FAINT),
        );
        ui.add_space(14.0);

        if self.state.iwads.is_empty() {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("There's no game IWAD to build a profile from yet.")
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(8.0);
                if ui
                    .add(
                        Btn::primary("Back to game IWADs")
                            .icon(Icon::ArrowLeft)
                            .height(36.0),
                    )
                    .clicked()
                {
                    self.ui.onboarding.step = OnboardingStep::GameWad;
                }
            });
            return;
        }

        match self.profile_form(ui, true) {
            FormOutcome::Back => {
                self.ui.onboarding.step = OnboardingStep::GameWad;
            }
            FormOutcome::Idle => {}
        }
    }
}

// ── Onboarding helpers ─────────────────────────────────────────────────────

fn feature_row(ui: &mut Ui, icon: Icon, title: &str, body: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), alpha(ACCENT, 28));
        paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
            icon,
            ACCENT_HOVER,
        );
        let w = ui.available_width().max(120.0);
        ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(w);
            ui.label(RichText::new(title).font(theme::semibold(14.5)).color(TEXT));
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(body)
                        .font(theme::body(12.5))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
    });
    ui.add_space(8.0);
}

/// A numbered-looking option card for the onboarding engine step.
fn option_card(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    subtitle: &str,
    badge: Option<(String, egui::Color32)>,
    add: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(
            1.0,
            if badge
                .as_ref()
                .is_some_and(|(text, color)| *color == ACCENT_HOVER && text == "Selected")
            {
                alpha(ACCENT, 140)
            } else {
                BORDER
            },
        ))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(9), alpha(ACCENT, 26));
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
                    icon,
                    ACCENT_HOVER,
                );
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).font(theme::semibold(16.5)).color(TEXT));
                    ui.label(
                        RichText::new(subtitle)
                            .font(theme::body(12.0))
                            .color(TEXT_FAINT),
                    );
                });
                if let Some((text, color)) = badge {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        status_badge(ui, &text, color);
                    });
                }
            });
            ui.add_space(7.0);
            add(ui);
        });
}
