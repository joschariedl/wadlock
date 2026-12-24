//! Profile detail page: hero banner, tabs for loadout, launch & desktop,
//! per-profile settings and artwork.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Align2, ComboBox, CornerRadius, Label, Layout, RichText, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2, vec2,
};
use wadlock_core::compat::{CheckedMod, CompatibilityReport, LaunchStatus, Severity};
use wadlock_core::desktop;
use wadlock_core::launch;
use wadlock_core::model::{ConfigMode, Iwad, LaunchOptions, Profile};
use wadlock_core::settings::validate_settings;
use wadlock_core::util;

use crate::app::{
    DetailTab, LoadoutAction, ModalState, ReportState, View, WadlockApp, page_scroll_opts,
};
use crate::options::{panel_card, row_divider, setting_row, settings_controls};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, R_LG, R_MD, callout, card_frame, paint_cover, paint_icon,
    pretty_path, status_badge, status_dot,
};

/// Lightweight report used while the background scan inspects mod archives:
/// it knows each mod's name, index, enabled/missing state and checksum-free
/// metadata, without reading any archive contents. This lets the loadout list
/// render and stay interactive immediately.
fn instant_report(profile: &Profile) -> CompatibilityReport {
    let checked = profile
        .mods
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let missing = !entry.path.is_file();
            CheckedMod {
                index,
                path: entry.path.clone(),
                name: entry.display_name(),
                enabled: entry.enabled,
                missing,
                info: None,
                sha256: entry.sha256.clone(),
            }
        })
        .collect();
    CompatibilityReport {
        checked,
        enabled_count: profile.mods.iter().filter(|m| m.enabled).count(),
        ..Default::default()
    }
}

impl WadlockApp {
    pub(crate) fn detail_view(&mut self, ui: &mut Ui, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            self.go(View::Library);
            return;
        };
        self.sync_profile_draft(&profile);
        let (report, report_pending) = match self.report_for(&profile) {
            ReportState::Ready(report) => (report, false),
            ReportState::Pending => (instant_report(&profile), true),
        };
        let reset_scroll = std::mem::take(&mut self.ui.reset_scroll);
        page_scroll_opts(
            ui,
            ("detail-scroll", profile.id.clone()),
            reset_scroll,
            |ui| {
                self.detail_hero(ui, &profile);
                ui.add_space(12.0);
                self.detail_tabs(ui, &report, report_pending);
                ui.add_space(14.0);
                match self.ui.detail_tab {
                    DetailTab::Loadout => {
                        self.detail_loadout(ui, &profile, &report, report_pending)
                    }
                    DetailTab::Launch => self.detail_launch(ui, &profile, &report),
                    DetailTab::Settings => self.detail_settings(ui, &profile),
                    DetailTab::Options => self.detail_options(ui, &profile),
                    DetailTab::Artwork => self.detail_artwork(ui, &profile),
                }
            },
        );
    }

    // ── Hero ───────────────────────────────────────────────────────────────

    fn detail_hero(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 1.0);
        let icon_tex = self.images.icon(&ctx, profile.icon.as_deref(), &profile.id);

        let avail = ui.available_width();
        let height = (avail * 0.285).clamp(228.0, 310.0);
        let (banner_rect, _) = ui.allocate_exact_size(vec2(avail, height), Sense::hover());
        paint_cover(ui, banner_rect, &banner_tex, 18);

        // Top strip: back button + favourite toggle (absolute overlay; does
        // not take part in the page's vertical flow).
        let top_strip = egui::Rect::from_min_max(
            pos2(banner_rect.min.x + 16.0, banner_rect.min.y + 12.0),
            pos2(banner_rect.max.x - 16.0, banner_rect.min.y + 48.0),
        );
        let mut back_clicked = false;
        let mut fav_clicked = false;
        {
            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt("hero-top")
                    .max_rect(top_strip)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            child.set_clip_rect(banner_rect);
            if child
                .add(
                    Btn::new("Library")
                        .icon(Icon::ArrowLeft)
                        .small()
                        .height(31.0),
                )
                .clicked()
            {
                back_clicked = true;
            }
            child.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::favorite_button(ui, profile.favorite)
                    .on_hover_text(if profile.favorite {
                        "Remove from favourites"
                    } else {
                        "Mark as favourite"
                    })
                    .clicked()
                {
                    fav_clicked = true;
                }
            });
        }

        // Icon tile over the banner's lower-left.
        let icon_rect = egui::Rect::from_min_size(
            pos2(banner_rect.min.x + 20.0, banner_rect.max.y - 88.0),
            Vec2::splat(68.0),
        );
        paint_cover(ui, icon_rect, &icon_tex, 15);
        ui.painter().rect_stroke(
            icon_rect,
            CornerRadius::same(15),
            Stroke::new(1.2, alpha(TEXT, 85)),
            StrokeKind::Inside,
        );

        let play_w = 166.0;
        let play_rect = egui::Rect::from_min_size(
            pos2(
                banner_rect.max.x - 20.0 - play_w,
                banner_rect.max.y - 20.0 - 46.0,
            ),
            vec2(play_w, 46.0),
        );
        let text_x = icon_rect.max.x + 16.0;
        let text_w = (play_rect.min.x - 16.0 - text_x).max(150.0);

        let title = util::truncate_chars(&profile.title, ((text_w / 17.5).floor() as usize).max(8));
        ui.painter().text(
            pos2(text_x, banner_rect.max.y - 86.0),
            Align2::LEFT_TOP,
            title,
            theme::display_bold(38.0),
            TEXT,
        );
        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No IWAD selected".to_owned());
        let enabled_mods = profile.mods.iter().filter(|m| m.enabled).count();
        let meta = format!(
            "{}  ·  {} mod{} enabled  ·  Last played: {}",
            iwad_name,
            enabled_mods,
            if enabled_mods == 1 { "" } else { "s" },
            util::relative_time(profile.last_played)
        );
        ui.painter().text(
            pos2(text_x, banner_rect.max.y - 40.0),
            Align2::LEFT_TOP,
            util::truncate_chars(&meta, ((text_w / 6.6).floor() as usize).max(10)),
            theme::body(13.5),
            alpha(TEXT, 205),
        );

        let mut play_clicked = false;
        {
            let mut play_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt("hero-play")
                    .max_rect(play_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            play_ui.set_clip_rect(banner_rect);
            if play_ui
                .add(Btn::primary("Play").icon(Icon::Play).large().width(play_w))
                .clicked()
            {
                play_clicked = true;
            }
        }

        if back_clicked {
            self.go(View::Library);
        }
        if fav_clicked {
            self.toggle_favorite(&profile.id);
        }
        if play_clicked {
            self.play_profile(&profile.id);
        }
    }

    fn detail_tabs(&mut self, ui: &mut Ui, report: &CompatibilityReport, pending: bool) {
        let status = if pending {
            "Checking…"
        } else {
            report.status().label()
        };
        let status_color = if pending {
            INFO
        } else {
            match report.status() {
                LaunchStatus::Ready => SUCCESS,
                LaunchStatus::Warnings => WARNING,
                LaunchStatus::Blocked => DANGER,
            }
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for tab in DetailTab::ALL {
                let selected = self.ui.detail_tab == tab;
                if ui
                    .add(
                        Btn::new(tab.label())
                            .icon(tab.icon())
                            .height(36.0)
                            .kind(if selected {
                                BtnKind::Primary
                            } else {
                                BtnKind::Ghost
                            }),
                    )
                    .clicked()
                    && !selected
                {
                    if self.ui.detail_tab == DetailTab::Loadout {
                        self.commit_draft_if_dirty();
                    }
                    self.ui.detail_tab = tab;
                    self.ui.reset_scroll = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                status_badge(ui, status, status_color);
            });
        });
    }

    // ── Loadout tab ────────────────────────────────────────────────────────

    fn detail_loadout(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        report: &CompatibilityReport,
        pending: bool,
    ) {
        let profile = profile.clone();
        let report = report.clone();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let avail = ui.available_width();
            let left_w = ((avail - 16.0) * 0.635).floor().max(360.0);
            let right_w = (avail - 16.0 - left_w).max(250.0);
            ui.allocate_ui_with_layout(vec2(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left_w);
                self.loadout_details_card(ui);
                self.loadout_iwad_card(ui, &profile);
                self.loadout_mods_card(ui, &profile, &report, pending);
            });
            ui.allocate_ui_with_layout(vec2(right_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(right_w);
                self.readiness_card(ui, &report, pending);
                self.loadout_engine_card(ui);
            });
        });
    }

    fn loadout_details_card(&mut self, ui: &mut Ui) {
        let dirty = self.ui.draft.as_ref().map(|d| d.dirty).unwrap_or(false);
        let mut save_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Profile")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            dirty,
                            Btn::primary("Save details")
                                .icon(Icon::Check)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        save_clicked = true;
                    }
                    if dirty {
                        ui.label(
                            RichText::new("Unsaved changes")
                                .font(theme::body(12.5))
                                .color(WARNING),
                        );
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new("Shown on the library card, the spotlight and the desktop shortcut.")
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new("TITLE")
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            if let Some(draft) = self.ui.draft.as_mut() {
                let resp = ui.add(
                    TextEdit::singleline(&mut draft.title)
                        .char_limit(80)
                        .hint_text("Profile title")
                        .font(theme::body(14.5))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                if resp.changed() {
                    draft.dirty = true;
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("DESCRIPTION")
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            if let Some(draft) = self.ui.draft.as_mut() {
                let resp = ui.add(
                    TextEdit::multiline(&mut draft.description)
                        .char_limit(600)
                        .desired_rows(3)
                        .hint_text("A sentence about this loadout and what makes it fun")
                        .font(theme::body(14.0))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                if resp.changed() {
                    draft.dirty = true;
                }
            }
        });
        if save_clicked {
            self.save_profile_draft(true);
        }
        ui.add_space(14.0);
    }

    fn loadout_iwad_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let iwads: Vec<Iwad> = self.state.iwads.clone();
        let current_id = profile.iwad_id.clone();
        let mut chosen: Option<String> = None;
        let mut open_engine = false;
        let mut open_folder: Option<PathBuf> = None;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Game WAD").font(theme::display(21.0)).color(TEXT));
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "The core game (IWAD) every file in this profile starts from. Doom 2 mods usually want Freedoom: Phase 2 or doom2.wad; episode mods want Phase 1 or doom.wad.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            if iwads.is_empty() {
                ui.label(
                    RichText::new("No game WADs are registered yet.")
                        .font(theme::medium(14.0))
                        .color(WARNING),
                );
                ui.add_space(8.0);
                if ui
                    .add(
                        Btn::primary("Install Freedoom or import an IWAD")
                            .icon(Icon::Download)
                            .small()
                            .height(32.0),
                    )
                    .clicked()
                {
                    open_engine = true;
                }
                return;
            }

            let current = current_id
                .as_deref()
                .and_then(|id| iwads.iter().find(|w| w.id == id));
            let selected_text = match current {
                Some(w) => format!("{}  ·  {}", w.name, w.game.short()),
                None => "Select a game WAD".to_owned(),
            };
            ComboBox::from_id_salt("loadout-iwad")
                .selected_text(
                    RichText::new(selected_text)
                        .font(theme::medium(14.0))
                        .color(if current.is_some() { TEXT } else { WARNING }),
                )
                .width(ui.available_width().min(400.0))
                .show_ui(ui, |ui| {
                    for w in &iwads {
                        let selected = current_id.as_deref() == Some(w.id.as_str());
                        let label = if w.path.is_file() {
                            format!("{}  ·  {}  ·  {}", w.name, w.game.short(), w.source.label())
                        } else {
                            format!("{}  ·  file missing", w.name)
                        };
                        if ui
                            .selectable_label(
                                selected,
                                RichText::new(label).font(theme::body(14.0)),
                            )
                            .clicked()
                            && !selected
                        {
                            chosen = Some(w.id.clone());
                        }
                    }
                });
            ui.add_space(8.0);
            if let Some(w) = current {
                let missing = !w.path.is_file();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(if missing {
                            "The file is missing on disk".to_owned()
                        } else {
                            let mut text = format!(
                                "{}  ·  {}",
                                w.game.label(),
                                util::human_size(w.size)
                            );
                            if let Some(v) = &w.version {
                                text.push_str(&format!("  ·  version {v}"));
                            }
                            text
                        })
                        .font(theme::body(12.5))
                        .color(if missing { DANGER } else { TEXT_FAINT }),
                    );
                    if !missing && w.path.parent().is_some() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(Btn::new("Open folder").small().height(28.0).icon(Icon::Folder))
                                .clicked()
                            {
                                open_folder = w.path.parent().map(|p| p.to_path_buf());
                            }
                        });
                    }
                });
                ui.add_space(2.0);
                ui.add(
                    Label::new(
                        RichText::new(util::truncate_chars(&pretty_path(&w.path), 92))
                            .font(theme::mono(11.5))
                            .color(TEXT_FAINT),
                    )
                    .truncate(),
                );
            } else {
                ui.label(
                    RichText::new("Pick a game WAD from the list to make this profile launchable.")
                        .font(theme::body(12.5))
                        .color(WARNING),
                );
            }
        });

        if let Some(id) = chosen {
            self.apply_loadout_action(&profile.id, LoadoutAction::SetIwad(id));
        }
        if open_engine {
            self.go(View::Engine);
        }
        if let Some(folder) = open_folder {
            self.open_path_or_toast(&folder);
        }
        ui.add_space(14.0);
    }

    fn loadout_mods_card(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        report: &CompatibilityReport,
        pending: bool,
    ) {
        let mut add_clicked = false;
        let mut suggest_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Load order").font(theme::display(21.0)).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::primary("Add mods")
                                .icon(Icon::Plus)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    if ui
                        .add_enabled(
                            !report.checked.is_empty() && !pending,
                            Btn::new("Suggest order")
                                .icon(Icon::Refresh)
                                .small()
                                .height(30.0),
                        )
                        .on_hover_text(
                            "Heuristic sort: maps first, then resources, then gameplay/total conversions, with DeHackEd last",
                        )
                        .clicked()
                    {
                        suggest_clicked = true;
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "Files load from top to bottom. When two mods contain the same lump, the later one wins.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);

            if report.checked.is_empty() {
                widgets::inset_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.add_space(10.0);
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                        paint_icon(ui.painter(), rect, Icon::Library, TEXT_FAINT);
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("No mods in this loadout yet")
                                .font(theme::semibold(15.5))
                                .color(TEXT),
                        );
                        ui.add_space(2.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "Add WADs, PK3s, maps, total conversions or DeHackEd patches. The IWAD alone is already a complete game, so this is optional.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(12.0);
                        if ui
                            .add(
                                Btn::primary("Add mods")
                                    .icon(Icon::Plus)
                                    .small()
                                    .height(32.0),
                            )
                            .clicked()
                        {
                            add_clicked = true;
                        }
                        ui.add_space(10.0);
                    });
                });
            }

            let total = report.checked.len();
            for m in &report.checked {
                let Some(_entry) = profile.mods.get(m.index) else {
                    continue;
                };
                let mut row_action: Option<LoadoutAction> = None;
                egui::Frame::new()
                    .fill(INPUT)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(10, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), 54.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            // Reorder controls.
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if ui
                                    .add_enabled(
                                        m.index > 0,
                                        IconBtn::ghost(Icon::ArrowUp)
                                            .size(26.0)
                                            .icon_scale(0.42),
                                    )
                                    .on_hover_text("Move earlier in the load order")
                                    .clicked()
                                {
                                    row_action = Some(LoadoutAction::Move(m.index, -1));
                                }
                                if ui
                                    .add_enabled(
                                        m.index + 1 < total,
                                        IconBtn::ghost(Icon::ArrowDown)
                                            .size(26.0)
                                            .icon_scale(0.42),
                                    )
                                    .on_hover_text("Move later in the load order")
                                    .clicked()
                                {
                                    row_action = Some(LoadoutAction::Move(m.index, 1));
                                }
                            });
                            // Enable toggle.
                            let enabled = m.enabled;
                            if widgets::toggle(ui, enabled)
                                .on_hover_text(if enabled {
                                    "Enabled — click to keep it out of the launch"
                                } else {
                                    "Disabled — click to load it"
                                })
                                .clicked()
                            {
                                row_action = Some(LoadoutAction::Toggle(m.index, !enabled));
                            }
                            // Text column: both lines are measured so the two-line
                            // block is vertically centred in the 54 px row, just
                            // like the enable toggle and action icons.
                            let text_w = (ui.available_width() - 30.0 - 10.0).max(120.0);
                            let text_gap = 2.0;
                            let text_h = ui.ctx().fonts_mut(|fonts| {
                                fonts.row_height(&theme::semibold(15.0))
                                    + text_gap
                                    + fonts.row_height(&theme::body(12.5))
                            });
                            ui.allocate_ui_with_layout(
                                vec2(text_w, text_h),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(text_w);
                                    ui.spacing_mut().item_spacing.y = text_gap;
                                    let name_color = if m.missing {
                                        DANGER
                                    } else if m.enabled {
                                        TEXT
                                    } else {
                                        TEXT_MUTED
                                    };
                                    let name_resp = ui.add(
                                        Label::new(
                                            RichText::new(&m.name)
                                                .font(theme::semibold(15.0))
                                                .color(name_color),
                                        )
                                        .truncate(),
                                    );
                                    let _ = name_resp.on_hover_text(m.path.display().to_string());
                                    let summary = if m.missing {
                                        "File not found on disk".to_owned()
                                    } else if pending && m.info.is_none() {
                                        "Inspecting file in the background…".to_owned()
                                    } else {
                                        m.info
                                            .as_ref()
                                            .map(|i| i.summary())
                                            .unwrap_or_else(|| "Unknown file".into())
                                    };
                                    let has_error = m
                                        .info
                                        .as_ref()
                                        .and_then(|i| i.error.as_ref())
                                        .is_some();
                                    let meta_color = if m.missing {
                                        DANGER
                                    } else if has_error {
                                        WARNING
                                    } else {
                                        TEXT_FAINT
                                    };
                                    let mut meta = String::new();
                                    if !m.enabled {
                                        meta.push_str("Disabled  ·  ");
                                    }
                                    meta.push_str(&summary);
                                    ui.add(
                                        Label::new(
                                            RichText::new(meta)
                                                .font(theme::body(12.5))
                                                .color(meta_color),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                            if ui
                                .add(IconBtn::ghost(Icon::Trash).size(30.0))
                                .on_hover_text("Remove from this profile (the file is kept)")
                                .clicked()
                            {
                                row_action = Some(LoadoutAction::Remove(m.index));
                            }
                        },
                        );
                    });
                if let Some(action) = row_action {
                    self.apply_loadout_action(&profile.id, action);
                }
                ui.add_space(7.0);
            }

            if !report.checked.is_empty() {
                callout(
                    ui,
                    INFO,
                    Icon::Info,
                    "How mods are passed to UZDoom",
                    "Enabled files go through -file in this order; DeHackEd patches use -deh. The compatibility panel on the right explains anything that looks risky.",
                );
            }
        });

        if add_clicked {
            self.add_mods_dialog(&profile.id);
        }
        if suggest_clicked {
            self.apply_loadout_action(&profile.id, LoadoutAction::SuggestOrder);
        }
    }

    fn readiness_card(&mut self, ui: &mut Ui, report: &CompatibilityReport, pending: bool) {
        let status = report.status();
        let (color, icon, title) = match status {
            LaunchStatus::Ready => (SUCCESS, Icon::Check, "Ready to play"),
            LaunchStatus::Warnings => (WARNING, Icon::Warning, "Check the loadout"),
            LaunchStatus::Blocked => (DANGER, Icon::Warning, "Can't launch yet"),
        };
        let mut recheck = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Readiness").font(theme::display(21.0)).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !pending,
                            Btn::ghost("Recheck").icon(Icon::Refresh).small().height(28.0),
                        )
                        .on_hover_text("Re-read every file and run the checks again")
                        .clicked()
                    {
                        recheck = true;
                    }
                });
            });
            ui.add_space(8.0);

            if pending {
                let mod_count = report.checked.len();
                egui::Frame::new()
                    .fill(alpha(INFO, 18))
                    .stroke(Stroke::new(1.0, alpha(INFO, 60)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            ui.painter().circle_filled(rect.center(), 17.0, alpha(INFO, 42));
                            paint_icon(
                                ui.painter(),
                                egui::Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
                                Icon::Refresh,
                                INFO,
                            );
                            ui.add_space(2.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Checking the loadout…")
                                        .font(theme::semibold(15.5))
                                        .color(TEXT),
                                );
                                ui.add(
                                    Label::new(
                                        RichText::new(format!(
                                            "Inspecting {} mod{} in the background. The page stays responsive; results appear here when the scan finishes.",
                                            mod_count,
                                            if mod_count == 1 { "" } else { "s" }
                                        ))
                                        .font(theme::body(12.5))
                                        .color(TEXT_MUTED),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                        ui.add_space(8.0);
                        widgets::progress_bar(ui, None, ui.available_width(), 4.0);
                    });
            } else {
                egui::Frame::new()
                    .fill(alpha(color, 24))
                    .stroke(Stroke::new(1.0, alpha(color, 70)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 11))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                            ui.painter().circle_filled(rect.center(), 18.0, alpha(color, 45));
                            paint_icon(
                                ui.painter(),
                                egui::Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
                                icon,
                                color,
                            );
                            ui.add_space(2.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(title)
                                        .font(theme::semibold(16.0))
                                        .color(TEXT),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} error{}  ·  {} warning{}  ·  {} note{}",
                                        report.errors(),
                                        if report.errors() == 1 { "" } else { "s" },
                                        report.warnings(),
                                        if report.warnings() == 1 { "" } else { "s" },
                                        report.infos(),
                                        if report.infos() == 1 { "" } else { "s" }
                                    ))
                                    .font(theme::body(12.5))
                                    .color(TEXT_MUTED),
                                );
                            });
                        });
                    });
                ui.add_space(10.0);

                if report.issues.is_empty() {
                    ui.label(
                        RichText::new(
                            "Nothing looks wrong. WADlock compared WAD headers, map families, actor names and shared resource names. These checks are advisory — the engine has the final word.",
                        )
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                    );
                } else {
                    for issue in &report.issues {
                        let (color, icon) = match issue.severity {
                            Severity::Error => (DANGER, Icon::Warning),
                            Severity::Warning => (WARNING, Icon::Warning),
                            Severity::Info => (INFO, Icon::Info),
                        };
                        egui::Frame::new()
                            .fill(alpha(color, 16))
                            .stroke(Stroke::new(1.0, alpha(color, 55)))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                    paint_icon(ui.painter(), r, icon, color);
                                    ui.add_space(2.0);
                                    ui.add(
                                        Label::new(
                                            RichText::new(&issue.title)
                                                .font(theme::semibold(13.5))
                                                .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(2.0);
                                ui.add(
                                    Label::new(
                                        RichText::new(&issue.detail)
                                            .font(theme::body(12.5))
                                            .color(TEXT_MUTED),
                                    )
                                    .wrap(),
                                );
                            });
                        ui.add_space(6.0);
                    }
                }
            }
        });
        if recheck {
            self.invalidate_report();
        }
        ui.add_space(14.0);
    }

    fn loadout_engine_card(&mut self, ui: &mut Ui) {
        let mut open_engine = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Engine")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            match &self.engine.resolved {
                Ok(eng) => {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        status_dot(ui.painter(), r.center(), SUCCESS);
                        ui.label(
                            RichText::new("UZDoom is ready")
                                .font(theme::semibold(14.5))
                                .color(TEXT),
                        );
                    });
                    ui.add_space(3.0);
                    ui.add(
                        Label::new(
                            RichText::new(&eng.description)
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Btn::new("Engine & WADs")
                                .icon(Icon::ArrowRight)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        open_engine = true;
                    }
                }
                Err(err) => {
                    callout(ui, WARNING, Icon::Warning, "No engine available", err);
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Btn::new("Set up engine")
                                .icon(Icon::ArrowRight)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        open_engine = true;
                    }
                }
            }
        });
        if open_engine {
            self.go(View::Engine);
        }
    }

    // ── Launch & desktop tab ───────────────────────────────────────────────

    fn detail_launch(&mut self, ui: &mut Ui, profile: &Profile, report: &CompatibilityReport) {
        let profile = profile.clone();
        let report = report.clone();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let avail = ui.available_width();
            let left_w = ((avail - 16.0) * 0.60).floor().max(360.0);
            let right_w = (avail - 16.0 - left_w).max(260.0);
            ui.allocate_ui_with_layout(vec2(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left_w);
                self.launch_options_card(ui, &profile, &report);
                self.config_card(ui, &profile);
            });
            ui.allocate_ui_with_layout(vec2(right_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(right_w);
                self.desktop_card(ui, &profile);
                self.launch_tips_card(ui);
                ui.add_space(14.0);
                self.delete_profile_card(ui, &profile);
            });
        });
    }

    fn launch_options_card(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        report: &CompatibilityReport,
    ) {
        let mut launch = profile.launch.clone();
        let mut changed = false;
        panel_card(
            ui,
            "Launch options",
            "Defaults for this profile, passed to UZDoom on every launch.",
            |ui| {
                setting_row(
                    ui,
                    "Starting skill",
                    "Jump straight into a difficulty, or leave it to the game's menu.",
                    |ui| {
                        ComboBox::from_id_salt("launch-skill")
                            .selected_text(
                                RichText::new(LaunchOptions::skill_label(launch.skill))
                                    .font(theme::medium(13.5))
                                    .color(TEXT),
                            )
                            .width(196.0)
                            .show_ui(ui, |ui| {
                                for opt in [None, Some(1), Some(2), Some(3), Some(4), Some(5)] {
                                    let selected = launch.skill == opt;
                                    if ui
                                        .selectable_label(
                                            selected,
                                            RichText::new(LaunchOptions::skill_label(opt))
                                                .font(theme::body(13.5)),
                                        )
                                        .clicked()
                                        && !selected
                                    {
                                        launch.skill = opt;
                                        changed = true;
                                    }
                                }
                            });
                    },
                );
                row_divider(ui);
                setting_row(
                    ui,
                    "Start map",
                    "Optional map lump to jump straight into, such as MAP01 or E1M1. Empty opens the game's menu.",
                    |ui| {
                        if ui
                            .add(
                                TextEdit::singleline(&mut launch.map)
                                    .hint_text("MAP01")
                                    .font(theme::mono(13.0))
                                    .desired_width(116.0)
                                    .char_limit(16)
                                    .margin(egui::Margin::symmetric(8, 6)),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    },
                );
                if !launch.map.trim().is_empty() && !util::valid_map_name(&launch.map) {
                    ui.label(
                        RichText::new("Map names may only contain letters, digits, '_' or '-'.")
                            .font(theme::body(12.0))
                            .color(WARNING),
                    );
                    ui.add_space(4.0);
                }
                if !report.maps.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        ui.label(
                            RichText::new("DETECTED")
                                .font(theme::semibold(10.5))
                                .color(TEXT_FAINT),
                        );
                        for map in report.maps.iter().take(8) {
                            if ui
                                .add(Btn::ghost(map).small().height(26.0).font_size(12.5))
                                .on_hover_text("Jump here on launch")
                                .clicked()
                            {
                                launch.map = map.clone();
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                row_divider(ui);
                ui.label(
                    RichText::new("Extra arguments")
                        .font(theme::semibold(14.5))
                        .color(TEXT),
                );
                ui.label(
                    RichText::new(
                        "Advanced: additional UZDoom parameters, split like a shell (quotes work, no shell is run).",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
                if ui
                    .add(
                        TextEdit::singleline(&mut launch.extra_args)
                            .hint_text("-fast +set sv_cheats 1")
                            .font(theme::mono(13.0))
                            .margin(egui::Margin::symmetric(10, 8))
                            .desired_width(ui.available_width())
                            .char_limit(1024),
                    )
                    .changed()
                {
                    changed = true;
                }
                if let Err(err) = launch::validate_extra_args(&launch.extra_args) {
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(format!("{err:#}"))
                            .font(theme::body(12.0))
                            .color(WARNING),
                    );
                }
                ui.add_space(8.0);
                row_divider(ui);
                setting_row(
                    ui,
                    "Mute music",
                    "Silence music for this profile at launch (overrides the volume setting).",
                    |ui| {
                        let value = launch.no_music;
                        if widgets::toggle(ui, value).clicked() {
                            launch.no_music = !value;
                            changed = true;
                        }
                    },
                );
                row_divider(ui);
                setting_row(
                    ui,
                    "Mute sound effects",
                    "Silence weapons, monsters and ambience for this profile at launch.",
                    |ui| {
                        let value = launch.no_sfx;
                        if widgets::toggle(ui, value).clicked() {
                            launch.no_sfx = !value;
                            changed = true;
                        }
                    },
                );
            },
        );
        if changed {
            if let Some(p) = self.state.profile_mut(&profile.id) {
                p.launch = launch;
                p.touch();
            }
            self.dirty();
        }
    }

    fn config_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut config_mode = profile.config_mode;
        let mut open_folder: Option<PathBuf> = None;
        let mut changed = false;
        let config_path = match config_mode {
            ConfigMode::Global => self.paths.global_config.clone(),
            ConfigMode::Isolated => self.paths.profile_config(&profile.id),
        };
        let saves_dir = self.paths.profile_saves(&profile.id);
        let profile_dir = self.paths.profile_dir(&profile.id);

        panel_card(
            ui,
            "Config & saves",
            "Saves always stay separate for every profile. The config choice decides whether key bindings and menu settings are shared.",
            |ui| {
                setting_row(
                    ui,
                    "UZDoom config",
                    "Global shares one ini across profiles. Isolated copies the global ini into this profile's folder on first launch, so key binds and menu changes stay separate.",
                    |ui| {
                        let iso_selected = config_mode == ConfigMode::Isolated;
                        if ui
                            .add(
                                Btn::new("Isolated")
                                    .small()
                                    .height(29.0)
                                    .kind(if iso_selected {
                                        BtnKind::Primary
                                    } else {
                                        BtnKind::Secondary
                                    }),
                            )
                            .clicked()
                            && !iso_selected
                        {
                            config_mode = ConfigMode::Isolated;
                            changed = true;
                        }
                        let global_selected = config_mode == ConfigMode::Global;
                        if ui
                            .add(
                                Btn::new("Global")
                                    .small()
                                    .height(29.0)
                                    .kind(if global_selected {
                                        BtnKind::Primary
                                    } else {
                                        BtnKind::Secondary
                                    }),
                            )
                            .clicked()
                            && !global_selected
                        {
                            config_mode = ConfigMode::Global;
                            changed = true;
                        }
                    },
                );
                row_divider(ui);
                path_line(ui, "Config file", &config_path, None);
                ui.add_space(4.0);
                path_line(ui, "Saves folder", &saves_dir, None);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Isolated configs are created from your global ini the first time this profile launches. Neither file is rewritten by WADlock's settings — those are passed at launch.",
                    )
                    .font(theme::body(12.0))
                    .color(TEXT_FAINT),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .add(
                            Btn::new("Open profile folder")
                                .small()
                                .height(30.0)
                                .icon(Icon::Folder),
                        )
                        .clicked()
                    {
                        let _ = std::fs::create_dir_all(&profile_dir);
                        open_folder = Some(profile_dir.clone());
                    }
                    if ui
                        .add(
                            Btn::new("Open saves folder")
                                .small()
                                .height(30.0)
                                .icon(Icon::Folder),
                        )
                        .clicked()
                    {
                        let _ = std::fs::create_dir_all(&saves_dir);
                        open_folder = Some(saves_dir.clone());
                    }
                });
            },
        );
        if changed {
            if let Some(p) = self.state.profile_mut(&profile.id) {
                p.config_mode = config_mode;
                p.touch();
            }
            self.dirty();
        }
        if let Some(folder) = open_folder {
            self.open_path_or_toast(&folder);
        }
    }

    fn desktop_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let icon_tex = self.images.icon(&ctx, profile.icon.as_deref(), &profile.id);
        let desktop_file = profile.desktop.desktop_file.clone();
        let desktop_exists = desktop_file.as_ref().map(|p| p.is_file()).unwrap_or(false);
        let desktop_enabled = profile.desktop.enabled;
        let stale = desktop_enabled && !desktop_exists;
        let desktop_name = desktop::desktop_file_name(profile);
        let target_path = self.paths.desktop_dir.join(&desktop_name);

        let mut create_clicked = false;
        let mut update_clicked = false;
        let mut remove_clicked = false;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Desktop shortcut")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if desktop_exists {
                        status_badge(ui, "Active", SUCCESS);
                    } else if stale {
                        status_badge(ui, "Missing", WARNING);
                    } else {
                        status_badge(ui, "Not created", TEXT_FAINT);
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "Launches this exact profile — mods, settings and saves — straight from your app launcher.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);

            // Launcher-style preview.
            egui::Frame::new()
                .fill(INPUT)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
                        paint_cover(ui, rect, &icon_tex, 10);
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.add(
                                Label::new(
                                    RichText::new(&profile.title)
                                        .font(theme::semibold(15.0))
                                        .color(TEXT),
                                )
                                .truncate(),
                            );
                            ui.add(
                                Label::new(
                                    RichText::new(format!("Launch {} with UZDoom", profile.title))
                                        .font(theme::body(12.5))
                                        .color(TEXT_FAINT),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
            ui.add_space(10.0);
            let shown_file = if desktop_exists {
                desktop_file.clone().unwrap_or_else(|| target_path.clone())
            } else {
                target_path.clone()
            };
            path_line(
                ui,
                if desktop_exists { "Desktop file" } else { "Will be installed to" },
                &shown_file,
                None,
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("LAUNCH COMMAND")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add(
                Label::new(
                    RichText::new(format!("wadlock --launch {}", profile.id))
                        .font(theme::mono(12.0))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(12.0);

            if desktop_exists {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .add(Btn::new("Update shortcut").icon(Icon::Refresh).small().height(32.0))
                        .on_hover_text("Rewrite the entry after changing the title, icon or description")
                        .clicked()
                    {
                        update_clicked = true;
                    }
                    if ui
                        .add(Btn::new("Remove").icon(Icon::Trash).small().height(32.0).kind(BtnKind::Danger))
                        .clicked()
                    {
                        remove_clicked = true;
                    }
                });
            } else {
                if stale {
                    ui.label(
                        RichText::new("The shortcut file was removed outside WADlock. Create it again below.")
                            .font(theme::body(12.5))
                            .color(WARNING),
                    );
                    ui.add_space(6.0);
                }
                if ui
                    .add(
                        Btn::primary("Create desktop shortcut")
                            .icon(Icon::Desktop)
                            .height(36.0)
                            .fill_width(),
                    )
                    .clicked()
                {
                    create_clicked = true;
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "The entry calls `wadlock --launch <profile-id>` so no shell command is stored in the file. Its Configure action opens this page. WADlock validates it with desktop-file-validate and updates the launcher database.",
                )
                .font(theme::body(12.0))
                .color(TEXT_FAINT),
            );
        });

        if create_clicked || update_clicked {
            self.create_or_update_desktop(&profile.id);
        }
        if remove_clicked {
            self.remove_desktop_shortcut(&profile.id);
        }
        ui.add_space(14.0);
    }

    fn launch_tips_card(&mut self, ui: &mut Ui) {
        let logs_dir = self.paths.logs_dir.clone();
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("How launching works")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(8.0);
            bullet(
                ui,
                Icon::Info,
                "Auto strategy resolves the engine in this order: System, AppImage, then Flatpak. You can pin one in Engine & WADs.",
            );
            bullet(
                ui,
                Icon::Info,
                "Enabled mods are passed in load order with -file; DeHackEd patches go through -deh. Disabled mods are skipped.",
            );
            bullet(
                ui,
                Icon::Info,
                "Settings travel as +cvar value arguments, so neither the global ini nor UZDoom's menu are rewritten by WADlock.",
            );
            bullet(
                ui,
                Icon::Info,
                "With the Flatpak engine, the sandbox only receives read-only access to the WAD folders and read-write access to this profile's config and saves folders.",
            );
            bullet(
                ui,
                Icon::Info,
                "Each launch appends its command and UZDoom output to WADlock's log, which is handy when a desktop shortcut misbehaves.",
            );
            ui.add_space(6.0);
            if ui
                .add(Btn::new("Open logs folder").small().height(30.0).icon(Icon::Folder))
                .clicked()
            {
                let _ = std::fs::create_dir_all(&logs_dir);
                self.open_path_or_toast(&logs_dir);
            }
        });
    }

    // ── Settings tab ───────────────────────────────────────────────────────

    fn detail_settings(&mut self, ui: &mut Ui, profile: &Profile) {
        let profile = profile.clone();
        let col_w = ui.available_width().min(940.0);
        let pad = ((ui.available_width() - col_w) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(pad);
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(col_w);

            let mut inherit = profile.inherit_global_settings;
            let mut toggle_clicked = false;
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Layering").font(theme::display(21.0)).color(TEXT),
                );
                ui.add_space(1.0);
                ui.label(
                    RichText::new(
                        "Choose whether this profile builds on your global defaults or starts from the engine defaults.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                );
                ui.add_space(8.0);
                setting_row(
                    ui,
                    "Use global defaults as base",
                    "On: every value left on Inherit follows the global default, and this profile only sends its own overrides. Off: this profile ignores the global defaults; Inherit becomes Default.",
                    |ui| {
                        let value = inherit;
                        if widgets::toggle(ui, value).clicked() {
                            inherit = !value;
                            toggle_clicked = true;
                        }
                    },
                );
            });
            if toggle_clicked {
                if let Some(p) = self.state.profile_mut(&profile.id) {
                    p.inherit_global_settings = inherit;
                    p.touch();
                }
                self.dirty();
            }
            ui.add_space(14.0);

            let mut settings = profile.settings.clone();
            let global_for_controls = if inherit {
                Some(self.state.global_settings.clone())
            } else {
                None
            };
            let mut changed = false;
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Profile settings")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.add_space(1.0);
                ui.label(
                    RichText::new(if inherit {
                        "Only values switched to On or Override are sent for this profile. Inherit follows the global defaults."
                    } else {
                        "Global defaults are ignored for this profile. Values left on Default use the engine defaults."
                    })
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                );
                ui.add_space(10.0);
                changed = settings_controls(ui, &mut settings, global_for_controls.as_ref());
            });
            if changed {
                let prefix = profile
                    .iwad_id
                    .as_deref()
                    .and_then(|id| self.state.iwad(id))
                    .map(|iwad| wadlock_core::catalog::config_section_prefix(iwad.game))
                    .unwrap_or("doom");
                let config_path =
                    wadlock_core::sync::active_config_path(&profile, &self.paths);
                if let Some(p) = self.state.profile_mut(&profile.id) {
                    let old_settings = p.settings.clone();
                    p.settings = settings.clone();
                    wadlock_core::sync::record_setting_changes(
                        p,
                        &old_settings,
                        &settings,
                        &config_path,
                        prefix,
                    );
                    p.touch();
                }
                self.dirty();
            }

            let effective = match &global_for_controls {
                Some(global) => global.overlay(&settings),
                None => settings.clone(),
            };
            let errors = validate_settings(&effective);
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
            ui.add_space(4.0);
            });
        });
    }

    // ── Artwork tab ────────────────────────────────────────────────────────

    fn detail_artwork(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let profile = profile.clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 0.0);
        let icon_tex = self.images.icon(&ctx, profile.icon.as_deref(), &profile.id);
        let auto = profile.artwork_auto;

        let mut regenerate = false;
        let mut choose_banner = false;
        let mut choose_icon = false;

        let col_w = ui.available_width().min(1100.0);
        let pad = ((ui.available_width() - col_w) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(pad);
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    let avail = ui.available_width();
                    let left_w = ((avail - 16.0) * 0.555).floor().max(320.0);
                    let right_w = (avail - 16.0 - left_w).max(280.0);

                    // Banner preview ───────────────────────────────────────
                    ui.allocate_ui_with_layout(
                        vec2(left_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(left_w);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Banner")
                                            .font(theme::display(21.0))
                                            .color(TEXT),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if auto {
                                            status_badge(ui, "Automatic", SUCCESS);
                                        } else {
                                            status_badge(ui, "Custom", HIGHLIGHT);
                                        }
                                    });
                                });
                                ui.add_space(1.0);
                                ui.label(
                                    RichText::new(
                                        "1280 × 720 PNG, shown on the library card and at the top of this page. Built from artwork in your enabled mods (last one wins), then the IWAD — TITLEPIC/TITLE/INTERPIC for banners, or M_DOOM*/M_HTIC/M_HEXEN/M_STRIFE/M_CHEX logos when a mod ships a logo but no title picture.",
                                    )
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                                );
                                ui.add_space(10.0);
                                let width = ui.available_width();
                                let height = (width * 9.0 / 16.0).round();
                                let (rect, _) =
                                    ui.allocate_exact_size(vec2(width, height), Sense::hover());
                                ui.painter().rect_filled(
                                    rect.expand(5.0),
                                    CornerRadius::same(15),
                                    INPUT,
                                );
                                ui.painter().rect_stroke(
                                    rect.expand(5.0),
                                    CornerRadius::same(15),
                                    Stroke::new(1.0, BORDER),
                                    StrokeKind::Inside,
                                );
                                paint_cover(ui, rect, &banner_tex, R_MD);
                                ui.add_space(12.0);
                                match &profile.banner {
                                    Some(path) if path.is_file() => {
                                        path_line(ui, "Banner file", path, None);
                                    }
                                    _ => {
                                        ui.label(
                                            RichText::new(
                                                "No banner file yet — regenerate artwork to create one.",
                                            )
                                            .font(theme::body(12.5))
                                            .color(WARNING),
                                        );
                                    }
                                }
                            });
                        },
                    );

                    // Icon preview + actions ───────────────────────────────
                    ui.allocate_ui_with_layout(
                        vec2(right_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(right_w);
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("Icon & sources")
                                        .font(theme::display(21.0))
                                        .color(TEXT),
                                );
                                ui.add_space(1.0);
                                ui.label(
                                    RichText::new(
                                        "512 × 512 PNG. Shown beside the profile title and used as the desktop shortcut icon.",
                                    )
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                                );
                                ui.add_space(10.0);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 14.0;
                                    let (rect, _) = ui
                                        .allocate_exact_size(Vec2::splat(132.0), Sense::hover());
                                    paint_cover(ui, rect, &icon_tex, 18);
                                    ui.painter().rect_stroke(
                                        rect,
                                        CornerRadius::same(18),
                                        Stroke::new(1.0, BORDER_STRONG),
                                        StrokeKind::Inside,
                                    );
                                    let w = (ui.available_width() - 2.0).max(140.0);
                                    ui.allocate_ui_with_layout(
                                        vec2(w, 0.0),
                                        Layout::top_down(Align::Min),
                                        |ui| {
                                            ui.set_width(w);
                                            ui.add(
                                                Label::new(
                                                    RichText::new(
                                                        "Banner sources: TITLEPIC, TITLE, INTERPIC, or a mod logo when no title picture exists. Icon sources: M_DOOM* (including variants such as Project Brutality's HIRES/M_DOOMPB.png), M_HTIC, M_HEXEN, M_STRIFE, M_CHEX. WADlock reads them from enabled mods in reverse load order, then the IWAD, using the game palette.",
                                                    )
                                                    .font(theme::body(13.0))
                                                    .color(TEXT_MUTED),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(6.0);
                                            ui.add(
                                                Label::new(
                                                    RichText::new(
                                                        "Missing art becomes a generated cyan lock emblem. Artwork refreshes automatically when the loadout changes unless custom images are active.",
                                                    )
                                                    .font(theme::body(12.0))
                                                    .color(TEXT_FAINT),
                                                )
                                                .wrap(),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(10.0);
                                if let Some(path) = &profile.icon
                                    && path.is_file()
                                {
                                    path_line(ui, "Icon file", path, None);
                                    ui.add_space(8.0);
                                }
                                if !auto {
                                    ui.add_space(2.0);
                                    ui.add(
                                        Label::new(
                                            RichText::new(
                                                "Custom artwork is active. Regenerating replaces both images with automatic ones.",
                                            )
                                            .font(theme::body(12.5))
                                            .color(HIGHLIGHT),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(6.0);
                                }
                                if ui
                                    .add(
                                        Btn::primary("Regenerate from mods & WADs")
                                            .icon(Icon::Refresh)
                                            .height(34.0)
                                            .fill_width(),
                                    )
                                    .on_hover_text(
                                        "Rebuild the banner and icon from enabled mods and game WADs, and re-enable automatic artwork",
                                    )
                                    .clicked()
                                {
                                    regenerate = true;
                                }
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        Btn::new("Choose banner image…")
                                            .icon(Icon::Picture)
                                            .height(34.0)
                                            .fill_width(),
                                    )
                                    .clicked()
                                {
                                    choose_banner = true;
                                }
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        Btn::new("Choose icon image…")
                                            .icon(Icon::Picture)
                                            .height(34.0)
                                            .fill_width(),
                                    )
                                    .clicked()
                                {
                                    choose_icon = true;
                                }
                                ui.add_space(8.0);
                                ui.add(
                                    Label::new(
                                        RichText::new(
                                            "Custom images: PNG, JPG or WebP up to 64 MB. They are centre-cropped to fit and stored as PNG inside WADlock's artwork folder.",
                                        )
                                        .font(theme::body(11.5))
                                        .color(TEXT_FAINT),
                                    )
                                    .wrap(),
                                );
                            });
                        },
                    );
                });
            });
        });

        if regenerate {
            self.regenerate_profile_art(&profile.id);
        }
        if choose_banner {
            self.choose_custom_art(&profile.id, true);
        }
        if choose_icon {
            self.choose_custom_art(&profile.id, false);
        }
    }

    fn delete_profile_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut confirm = false;
        egui::Frame::new()
            .fill(alpha(DANGER, 12))
            .stroke(Stroke::new(1.0, alpha(DANGER, 55)))
            .corner_radius(CornerRadius::same(R_LG))
            .inner_margin(egui::Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Remove from library")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.add_space(1.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "Deletes this profile and its desktop shortcut from WADlock. The saves folder and artwork stay on disk, so nothing is lost by accident. Files in the loadout are never touched.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                if ui
                    .add(
                        Btn::danger("Delete profile…")
                            .icon(Icon::Trash)
                            .height(34.0),
                    )
                    .clicked()
                {
                    confirm = true;
                }
            });
        if confirm {
            self.ui.modal = Some(ModalState::DeleteProfile {
                id: profile.id.clone(),
                title: profile.title.clone(),
            });
        }
    }
}

// ── Small helpers shared by the detail cards ───────────────────────────────

/// A labelled, wrapped monospace path.
fn path_line(ui: &mut Ui, label: &str, path: &Path, max_chars: Option<usize>) {
    ui.label(
        RichText::new(label.to_uppercase())
            .font(theme::semibold(10.5))
            .color(TEXT_FAINT),
    );
    let text = pretty_path(path);
    let text = match max_chars {
        Some(max) => util::truncate_chars(&text, max),
        None => text,
    };
    ui.add(
        Label::new(
            RichText::new(text)
                .font(theme::mono(12.0))
                .color(TEXT_MUTED),
        )
        .wrap(),
    );
}

fn bullet(ui: &mut Ui, icon: Icon, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        let icon_rect =
            egui::Rect::from_min_size(pos2(rect.min.x, rect.min.y + 2.0), Vec2::splat(15.0));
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
