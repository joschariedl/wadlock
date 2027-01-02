//! Profile detail page: hero banner, tabs for loadout, launch & desktop,
//! all options and artwork.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Align2, CollapsingHeader, Color32, CornerRadius, CursorIcon, Frame, Label, Layout,
    Margin, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2,
    vec2,
};
use wadlock_core::compat::{CheckedMod, CompatibilityReport, LaunchStatus, Severity};
use wadlock_core::desktop;
use wadlock_core::launch;
use wadlock_core::library;
use wadlock_core::model::{AppImageSandbox, BannerChoice, Iwad, LaunchOptions, Profile};
use wadlock_core::saves;
use wadlock_core::util;

use crate::app::{
    DetailTab, LoadoutAction, ModalState, RelinkTarget, ReportState, View, WadlockApp,
    page_scroll_opts,
};
use crate::images::PrefetchArtwork;
use crate::options::{panel_card, row_divider, setting_row};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, R_MD, callout, card_frame, paint_bottom_scrim, paint_cover,
    paint_focus_ring, paint_icon, pretty_path, status_badge, status_dot,
};

/// Lightweight report used while the background scan inspects mod archives:
/// it knows each mod's name, index, enabled/missing state and checksum-free
/// metadata, without reading any archive contents. This lets the loadout list
/// render and stay interactive immediately.
fn instant_report(profile: &Profile) -> CompatibilityReport {
    let checked = profile
        .all_mods()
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
        enabled_count: profile.all_mods().filter(|m| m.enabled).count(),
        ..Default::default()
    }
}

#[derive(Default)]
struct ArtworkIconActions {
    regenerate: bool,
    choose_banner: bool,
    choose_icon: bool,
    choose_background: bool,
    icon_bg_shortcut: Option<bool>,
    icon_bg_header: Option<bool>,
    icon_bg_quick_launch: Option<bool>,
    icon_bg_profile_card: Option<bool>,
}

impl WadlockApp {
    pub(crate) fn detail_view(&mut self, ui: &mut Ui, profile_id: &str) {
        let Some(snapshot) = self.detail_profile_snapshot(profile_id) else {
            self.go(View::Library);
            return;
        };
        let profile = snapshot.as_ref();
        self.sync_profile_draft(profile);
        if self.ui.detail_tab == DetailTab::Artwork
            && (!profile.banner_choices_scanned
                || profile.artwork_version < wadlock_core::artwork::ARTWORK_VERSION)
        {
            self.ensure_artwork_choices(profile_id);
        }
        let (report, report_pending) = match self.report_for(profile) {
            ReportState::Ready(report) => (report, false),
            ReportState::Pending => (std::sync::Arc::new(instant_report(profile)), true),
        };
        let report_cache_key = if report_pending {
            None
        } else {
            self.current_report_key_for(profile_id)
        };
        let reset_scroll = std::mem::take(&mut self.ui.reset_scroll);
        page_scroll_opts(
            ui,
            ("detail-scroll", profile.id.clone()),
            reset_scroll,
            |ui| {
                self.detail_hero(ui, profile);
                ui.add_space(12.0);
                self.detail_tabs(ui, &report, report_pending);
                ui.add_space(14.0);
                match self.ui.detail_tab {
                    DetailTab::Loadout => self.detail_loadout(ui, profile, &report, report_pending),
                    DetailTab::Launch => self.detail_launch(ui, profile),
                    DetailTab::Maps => {
                        self.detail_maps(ui, profile, &report, report_pending, report_cache_key)
                    }
                    DetailTab::Backups => self.detail_backups(ui, profile),
                    DetailTab::Keymap => self.detail_keymap(ui, profile),
                    DetailTab::Options => self.detail_options(ui, profile),
                    DetailTab::Artwork => self.detail_artwork(ui, profile),
                }
            },
        );
    }

    // ── Hero ───────────────────────────────────────────────────────────────

    fn detail_hero(&mut self, ui: &mut Ui, profile: &Profile) {
        let running = self.is_profile_running(&profile.id);
        let ctx = ui.ctx().clone();
        let avail = ui.available_width();
        let height = (avail * 0.285).clamp(228.0, 310.0);
        let hero_path = wadlock_core::artwork::profile_hero_path(&self.paths, &profile.id);
        let dedicated = hero_path.is_file();
        let hero_tex = dedicated.then(|| self.images.hero(&ctx, Some(&hero_path), &profile.id));
        let fallback_bg = profile.background.as_deref().or(profile.banner.as_deref());
        let banner_tex =
            (!dedicated).then(|| self.images.banner(&ctx, fallback_bg, &profile.id, 1.0));
        // The dedicated hero PNG is 1440×387. On very wide windows the card is
        // wider than that aspect at the clamped height; preserve the full-height
        // logo panel instead of cover-cropping its top/bottom, and extend the
        // right side with the profile background.
        let hero_natural_w =
            wadlock_core::artwork::HERO_W as f32 * height / wadlock_core::artwork::HERO_H as f32;
        let wide_hero = dedicated && hero_natural_w < avail - 1.0;
        let wide_bg_tex =
            wide_hero.then(|| self.images.banner(&ctx, fallback_bg, &profile.id, 0.0));
        let hero_content_w = if dedicated {
            avail.min(hero_natural_w)
        } else {
            avail
        };
        let hero_target = dedicated.then(|| PrefetchArtwork::hero(&hero_path));
        let wide_bg_target = wide_hero
            .then_some(fallback_bg)
            .flatten()
            .map(|path| PrefetchArtwork::banner(path, 0.0));
        let fallback_target = (!dedicated)
            .then_some(fallback_bg)
            .flatten()
            .map(|path| PrefetchArtwork::banner(path, 1.0));
        // The header is two textures on wide windows (hero panel + colour
        // background extension). Reveal them together: while either is still
        // loading for the first time, keep one coherent placeholder instead of
        // flashing a half-composed header and then filling the rest in later.
        let hero_loading = hero_target.as_ref().is_some_and(|target| {
            !self.images.has_texture(target) && self.images.is_pending(target)
        });
        let wide_bg_loading = wide_bg_target.as_ref().is_some_and(|target| {
            !self.images.has_texture(target) && self.images.is_pending(target)
        });
        let fallback_loading = fallback_target.as_ref().is_some_and(|target| {
            !self.images.has_texture(target) && self.images.is_pending(target)
        });
        let hold_placeholder = if dedicated {
            hero_loading || (wide_hero && wide_bg_loading)
        } else {
            fallback_loading
        };

        let (banner_rect, _) = ui.allocate_exact_size(vec2(avail, height), Sense::hover());
        if hold_placeholder {
            // Hold a calm dark skeleton while the first header pair decodes;
            // swapping the whole header in together avoids flashing the
            // circle-emblem placeholder or a half-composed hero/background.
            ui.painter()
                .rect_filled(banner_rect, CornerRadius::same(18), CARD);
            ui.painter().rect_stroke(
                banner_rect,
                CornerRadius::same(18),
                Stroke::new(1.0, BORDER),
                StrokeKind::Inside,
            );
        } else if let Some(hero_tex) = &hero_tex {
            let wide_extension_ready = wide_hero
                && wide_bg_target
                    .as_ref()
                    .is_some_and(|target| self.images.has_texture(target));
            if wide_extension_ready {
                if let Some(bg_tex) = &wide_bg_tex {
                    let bg_res = bg_tex.resolution_vec2();
                    let uv_h = if bg_res.y > 0.0 {
                        (wadlock_core::artwork::HERO_H as f32 / bg_res.y).clamp(0.05, 1.0)
                    } else {
                        1.0
                    };
                    let uv = egui::Rect::from_min_max(
                        pos2(0.0, (1.0 - uv_h) / 2.0),
                        pos2(1.0, (1.0 + uv_h) / 2.0),
                    );
                    egui::Image::new((bg_tex.id(), bg_res))
                        .uv(uv)
                        .fit_to_exact_size(banner_rect.size())
                        .maintain_aspect_ratio(false)
                        .corner_radius(18)
                        .tint(Color32::from_rgb(64, 58, 62))
                        .paint_at(ui, banner_rect);
                }
                // Keep the full-height logo panel at its current size and fade
                // its right edge into the centered full-width backdrop.
                let hero_rect =
                    egui::Rect::from_min_size(banner_rect.min, vec2(hero_content_w, height));
                let mut panel = egui::Mesh::with_texture(hero_tex.id());
                let fade_start = 0.52_f32;
                let stops = [(0.0_f32, 255u8), (fade_start, 255), (0.78, 135), (1.0, 0)];
                for (frac, alpha) in stops {
                    let x = hero_rect.min.x + hero_rect.width() * frac;
                    let uv_x = frac;
                    let color = Color32::from_rgba_unmultiplied(255, 255, 255, alpha);
                    panel.vertices.push(egui::epaint::Vertex {
                        pos: pos2(x, hero_rect.min.y),
                        uv: pos2(uv_x, 0.0),
                        color,
                    });
                    panel.vertices.push(egui::epaint::Vertex {
                        pos: pos2(x, hero_rect.max.y),
                        uv: pos2(uv_x, 1.0),
                        color,
                    });
                }
                for index in 0..(stops.len() - 1) as u32 {
                    let a = index * 2;
                    let b = a + 1;
                    let c = a + 2;
                    let d = a + 3;
                    panel.add_triangle(a, c, b);
                    panel.add_triangle(b, c, d);
                }
                ui.painter().add(egui::Shape::mesh(panel));
            } else {
                paint_cover(ui, banner_rect, hero_tex, 18);
            }
        } else if let Some(banner_tex) = &banner_tex {
            paint_cover(ui, banner_rect, banner_tex, 18);
            // Faint the background behind the hero so bright artwork never
            // matches the white hero text's brightness (legacy fallback when
            // the dedicated composed hero file does not exist yet).
            ui.painter()
                .rect_filled(banner_rect, CornerRadius::same(18), scrim(96));
            paint_bottom_scrim(ui.painter(), banner_rect, 18, 0.16, 170);
        }

        // Top strip: back button + favourite toggle (absolute overlay; does
        // not take part in the page's vertical flow).
        let top_strip = egui::Rect::from_min_max(
            pos2(banner_rect.min.x + 16.0, banner_rect.min.y + 12.0),
            pos2(banner_rect.max.x - 16.0, banner_rect.min.y + 48.0),
        );
        let mut back_clicked = false;
        let mut fav_clicked = false;
        let mut duplicate_clicked = false;
        let mut export_clicked = false;
        let mut import_clicked = false;
        let mut delete_clicked = false;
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
                    Btn::new("Profile Library")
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
                ui.add_space(6.0);
                let popup_id = egui::Id::unique("profile-actions-menu").with(profile.id.as_str());
                let _ =
                    widgets::dropdown_menu(ui, popup_id, "Profile actions", 31.0, 316.0, |ui| {
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("PROFILE ACTIONS")
                                    .font(theme::semibold(9.5))
                                    .color(TEXT_FAINT),
                            );
                        });
                        ui.add_space(3.0);
                        if widgets::menu_item(
                            ui,
                            Icon::Plus,
                            "Duplicate profile",
                            "Copy setup and loadout with fresh saves",
                            false,
                        )
                        .clicked()
                        {
                            duplicate_clicked = true;
                            ui.close();
                        }
                        if widgets::menu_item(
                            ui,
                            Icon::Backup,
                            "Export bundle…",
                            "Save setup and loadout list as JSON",
                            false,
                        )
                        .clicked()
                        {
                            export_clicked = true;
                            ui.close();
                        }
                        if widgets::menu_item(
                            ui,
                            Icon::Restore,
                            "Import bundle…",
                            "Apply a bundle after confirmation",
                            false,
                        )
                        .clicked()
                        {
                            import_clicked = true;
                            ui.close();
                        }
                        widgets::menu_divider(ui);
                        if widgets::menu_item(
                            ui,
                            Icon::Trash,
                            "Delete profile…",
                            "Remove from WADlock; saves and files stay on disk",
                            true,
                        )
                        .clicked()
                        {
                            delete_clicked = true;
                            ui.close();
                        }
                    });
                ui.add_space(6.0);
                if ui
                    .add(Btn::danger("Delete").icon(Icon::Trash).small().height(31.0))
                    .on_hover_text("Delete this profile…")
                    .clicked()
                {
                    delete_clicked = true;
                }
            });
        }

        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No game IWAD selected".to_owned());
        let enabled_mods = profile.mods.iter().filter(|m| m.enabled).count();
        let played = if profile.playtime_secs > 0 {
            format!(
                "  ·  Played {}",
                util::format_playtime(profile.playtime_secs)
            )
        } else {
            String::new()
        };
        let last_played = if profile.last_played.is_some() {
            format!("Last played: {}", util::relative_time(profile.last_played))
        } else {
            "Not played yet".to_string()
        };
        let meta = format!(
            "{}  ·  {} mod{} enabled  ·  {last_played}{played}",
            iwad_name,
            enabled_mods,
            if enabled_mods == 1 { "" } else { "s" },
        );

        let mut play_clicked = false;
        if dedicated {
            // Dedicated hero layout: left logo panel + right panorama/info
            // column (matches the selected logo-panorama palette mockup).
            let info_x = banner_rect.min.x + hero_content_w * 0.395;
            let info_w = (banner_rect.min.x + hero_content_w - 24.0 - info_x).max(150.0);
            let compact = height < 268.0;
            let title_size = if compact { 31.0 } else { 42.0 };
            let body_size = if compact { 12.0 } else { 13.0 };
            let mut y = banner_rect.min.y + if compact { 46.0 } else { 68.0 };

            let title_chars = ((info_w / (title_size * 0.46)).floor() as usize).max(8);
            ui.painter().text(
                pos2(info_x, y),
                Align2::LEFT_TOP,
                util::truncate_chars(&profile.title, title_chars),
                theme::display_bold(title_size),
                TEXT,
            );
            y += title_size * 1.02 + if compact { 6.0 } else { 12.0 };

            let meta_chars = ((info_w / 6.5).floor() as usize).max(10);
            ui.painter().text(
                pos2(info_x, y),
                Align2::LEFT_TOP,
                util::truncate_chars(&meta, meta_chars),
                theme::body(body_size),
                alpha(TEXT, 215),
            );
            y += if compact { 19.0 } else { 24.0 };

            let desc = profile.description.trim();
            if !desc.is_empty() {
                let desc_chars = ((info_w / 6.6).floor() as usize).max(10);
                ui.painter().text(
                    pos2(info_x, y),
                    Align2::LEFT_TOP,
                    util::truncate_chars(desc, desc_chars),
                    theme::body(if compact { 12.5 } else { 13.5 }),
                    alpha(TEXT, 185),
                );
                y += if compact { 21.0 } else { 28.0 };
            }

            let play_w = 166.0;
            let play_y = (y + if compact { 8.0 } else { 14.0 })
                .min(banner_rect.max.y - 18.0 - 46.0)
                .max(y + 4.0);
            let play_rect = egui::Rect::from_min_size(pos2(info_x, play_y), vec2(play_w, 46.0));
            let mut play_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt("hero-play")
                    .max_rect(play_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            play_ui.set_clip_rect(banner_rect);
            let label = if running { "Running" } else { "Play" };
            let icon = if running { Icon::Check } else { Icon::Play };
            if play_ui
                .add_enabled(
                    !running,
                    Btn::primary(label).icon(icon).large().width(play_w),
                )
                .clicked()
            {
                play_clicked = true;
            }

            // The palette strip is also baked into the hero PNG, but cover
            // cropping at wide window sizes can crop its bottom-right corner.
            // Draw it anchored to the live hero rect so it always stays visible.
            if let Some(palette) =
                wadlock_core::artwork::profile_hero_palette(&self.paths, &profile.id)
            {
                let scale = avail / 1440.0;
                let bar_w = (32.0 * scale).max(16.0);
                let bar_h = (8.0 * scale).max(4.0);
                let gap = (8.0 * scale).max(4.0);
                let margin = (24.0 * scale).max(12.0);
                let total_w = bar_w * 5.0 + gap * 4.0;
                let x0 = banner_rect.max.x - margin - total_w;
                let y0 = banner_rect.max.y - margin - bar_h;
                let radius = CornerRadius::same((bar_h / 2.0).round().max(1.0) as u8);
                for (index, rgb) in palette.iter().enumerate() {
                    let rect = egui::Rect::from_min_size(
                        pos2(x0 + index as f32 * (bar_w + gap), y0),
                        vec2(bar_w, bar_h),
                    );
                    ui.painter().rect_filled(
                        rect,
                        radius,
                        Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                    );
                }
            }
        } else {
            // Legacy fallback for profiles whose auto hero PNG is not ready
            // yet: the original 8:5 banner crop with icon tile + bottom strip.
            let header_icon =
                library::profile_icon_path(&self.paths, profile, profile.icon_bg_header);
            let icon_tex = self
                .images
                .icon_sized(&ctx, header_icon.as_deref(), &profile.id, 68.0);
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

            let title =
                util::truncate_chars(&profile.title, ((text_w / 17.5).floor() as usize).max(8));
            ui.painter().text(
                pos2(text_x, banner_rect.max.y - 86.0),
                Align2::LEFT_TOP,
                title,
                theme::display_bold(38.0),
                TEXT,
            );
            ui.painter().text(
                pos2(text_x, banner_rect.max.y - 40.0),
                Align2::LEFT_TOP,
                util::truncate_chars(&meta, ((text_w / 6.6).floor() as usize).max(10)),
                theme::body(13.5),
                alpha(TEXT, 220),
            );

            let mut play_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt("hero-play")
                    .max_rect(play_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            play_ui.set_clip_rect(banner_rect);
            let label = if running { "Running" } else { "Play" };
            let icon = if running { Icon::Check } else { Icon::Play };
            if play_ui
                .add_enabled(
                    !running,
                    Btn::primary(label).icon(icon).large().width(play_w),
                )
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
        if duplicate_clicked {
            self.duplicate_profile(&profile.id);
        }
        if export_clicked {
            self.start_export_profile_bundle_dialog(&profile.id);
        }
        if import_clicked {
            self.start_import_profile_bundle_dialog(&profile.id);
        }
        if delete_clicked {
            self.ui.modal = Some(ModalState::DeleteProfile {
                id: profile.id.clone(),
                title: profile.title.clone(),
                delete_files: false,
            });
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
        let current = self.ui.detail_tab;
        let mut chosen: Option<DetailTab> = None;
        let mut draw_tabs = |ui: &mut Ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for tab in DetailTab::ALL {
                let selected = current == tab;
                if detail_tab_button(ui, tab, selected).clicked() && !selected {
                    chosen = Some(tab);
                }
            }
        };
        if ui.available_width() >= 830.0 {
            ui.horizontal(|ui| {
                draw_tabs(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    status_badge(ui, status, status_color);
                });
            });
        } else {
            ui.horizontal_wrapped(|ui| draw_tabs(ui));
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                status_badge(ui, status, status_color);
            });
        }
        if let Some(tab) = chosen {
            if self.ui.detail_tab == DetailTab::Loadout {
                self.commit_draft_if_dirty();
            }
            self.ui.detail_tab = tab;
            self.ui.options.keymap_capture = None;
            self.ui.options.keymap_capture_gamepad = None;
            self.ui.options.keymap_warning = None;
            self.ui.reset_scroll = true;
        }
    }

    // ── Loadout tab ────────────────────────────────────────────────────────

    fn detail_loadout(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        report: &CompatibilityReport,
        pending: bool,
    ) {
        let gap = 16.0;
        let card_gap = 14.0;
        let avail = ui.available_width();
        if avail < 980.0 {
            self.loadout_details_card(ui);
            ui.add_space(card_gap);
            self.loadout_iwad_card(ui, profile);
            ui.add_space(card_gap);
            self.readiness_card(ui, report, pending);
            ui.add_space(card_gap);
            self.loadout_mods_card(ui, profile, report, pending);
            ui.add_space(card_gap);
            self.loadout_lump_inspector_card(ui, profile, pending);
            ui.add_space(card_gap);
            self.loadout_engine_card(ui);
            return;
        }
        let col_w = ((avail - gap) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.loadout_details_card(ui);
                ui.add_space(card_gap);
                self.loadout_iwad_card(ui, profile);
                ui.add_space(card_gap);
                self.readiness_card(ui, report, pending);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.loadout_mods_card(ui, profile, report, pending);
                ui.add_space(card_gap);
                self.loadout_lump_inspector_card(ui, profile, pending);
                ui.add_space(card_gap);
                self.loadout_engine_card(ui);
            });
        });
    }

    fn loadout_details_card(&mut self, ui: &mut Ui) {
        let dirty = self.ui.draft.as_ref().map(|d| d.dirty).unwrap_or(false);
        let empty_title = self
            .ui
            .draft
            .as_ref()
            .is_some_and(|d| d.dirty && d.title.trim().is_empty());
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
                        .on_hover_text(
                            "Save profile details now (Ctrl+Enter). Changes also save automatically.",
                        )
                        .clicked()
                    {
                        save_clicked = true;
                    }
                    if dirty {
                        ui.label(
                            RichText::new(if empty_title {
                                "Title required"
                            } else {
                                "Saving…"
                            })
                            .font(theme::body(12.5))
                            .color(if empty_title { DANGER } else { WARNING }),
                        );
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "Shown on library cards, the Spotlight and shortcut names. Changes save automatically.",
                )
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
                        .align(egui::Align2::LEFT_CENTER)
                        .char_limit(80)
                        .hint_text("Profile title")
                        .font(theme::body(14.5))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                if resp.changed() {
                    draft.dirty = true;
                    draft.dirty_at = Some(std::time::Instant::now());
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
                        .hint_text("A short description of this profile and what you enjoy about it")
                        .font(theme::body(14.0))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                if resp.changed() {
                    draft.dirty = true;
                    draft.dirty_at = Some(std::time::Instant::now());
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("TAGS")
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            if let Some(draft) = self.ui.draft.as_mut() {
                let resp = ui.add(
                    TextEdit::singleline(&mut draft.tags)
                        .align(egui::Align2::LEFT_CENTER)
                        .char_limit(600)
                        .hint_text("Comma-separated, e.g. Doom 2, horror, favourite")
                        .font(theme::body(14.0))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                if resp.changed() {
                    draft.dirty = true;
                    draft.dirty_at = Some(std::time::Instant::now());
                }
            }
            ui.add_space(2.0);
            ui.label(
                RichText::new("Used by Profile Library search and tag filters; up to 16 tags.")
                    .font(theme::body(11.5))
                    .color(TEXT_FAINT),
            );
            if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter)) && dirty {
                save_clicked = true;
            }
        });
        if save_clicked {
            self.save_profile_draft(true);
        }
    }

    fn loadout_iwad_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let iwads: Vec<Iwad> = self.state.iwads.clone();
        let current_id = profile.iwad_id.clone();
        let missing_selected_iwad = current_id
            .as_deref()
            .and_then(|id| iwads.iter().find(|w| w.id == id))
            .filter(|w| !w.path.is_file())
            .map(|w| (w.id.clone(), w.path.clone()));
        let mut chosen: Option<String> = None;
        let mut open_engine = false;
        let mut open_folder: Option<PathBuf> = None;
        let mut relink_iwad: Option<(String, PathBuf)> = None;

        let iwad_card = card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Game IWAD").font(theme::display(21.0)).color(TEXT));
            ui.add_space(1.0);
            ui.label(
                RichText::new(
                    "The core game IWAD this profile starts from. Doom 2 mods usually want Freedoom: Phase 2 or doom2.wad; episode mods usually want Freedoom: Phase 1 or doom.wad.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            if iwads.is_empty() {
                ui.label(
                    RichText::new("No game IWADs are registered yet.")
                        .font(theme::medium(14.0))
                        .color(WARNING),
                );
                ui.add_space(8.0);
                if ui
                    .add(
                        Btn::primary("Install Freedoom or import a game IWAD")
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
                None => "Select a game IWAD".to_owned(),
            };
            let combo_w = ui.available_width().min(400.0);
            widgets::Select::new(egui::Id::unique("loadout-iwad"), selected_text)
                .font(theme::medium(14.0))
                .text_color(if current.is_some() { TEXT } else { WARNING })
                .width(combo_w)
                .menu_width(combo_w.max(320.0))
                .show(ui, |ui| {
                    for w in &iwads {
                        let selected = current_id.as_deref() == Some(w.id.as_str());
                        let label = if w.path.is_file() {
                            format!("{}  ·  {}  ·  {}", w.name, w.game.short(), w.source.label())
                        } else {
                            format!("{}  ·  file missing", w.name)
                        };
                        if widgets::combo_option(ui, &label, selected).clicked() && !selected {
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
                    if missing {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    Btn::new("Relink game IWAD…")
                                        .small()
                                        .height(28.0)
                                        .icon(Icon::Link),
                                )
                                .on_hover_text("Locate the moved or renamed game IWAD…")
                                .clicked()
                            {
                                relink_iwad = Some((w.id.clone(), w.path.clone()));
                            }
                        });
                    } else if w.path.parent().is_some() {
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
                    RichText::new("Pick a game IWAD from the list to make this profile launchable.")
                        .font(theme::body(12.5))
                        .color(WARNING),
                );
            }
        });
        if let Some((iwad_id, old_path)) = missing_selected_iwad {
            self.mark_relink_drop_target(
                ui,
                iwad_card.response.rect,
                RelinkTarget::Iwad { iwad_id, old_path },
            );
        }

        if let Some(id) = chosen {
            self.apply_loadout_action(&profile.id, LoadoutAction::SetIwad(id));
        }
        if open_engine {
            self.go(View::Engine);
        }
        if let Some(folder) = open_folder {
            self.open_path_or_toast(&folder);
        }
        if let Some((id, path)) = relink_iwad {
            self.start_relink_iwad_dialog(id, path);
        }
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
        let mut add_library_path: Option<PathBuf> = None;
        let mut row_action: Option<LoadoutAction> = None;
        let mut relink_mod: Option<PathBuf> = None;
        let library_candidates = library::library_candidates_for_profile(&self.state, profile);
        let card = card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Load order").font(theme::display(21.0)).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::primary("Add mods…")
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
                            !profile.mods.is_empty() && !pending,
                            Btn::new("Suggest order")
                                .icon(Icon::Refresh)
                                .small()
                                .height(30.0),
                        )
                        .on_hover_text(
                            "Try this order: maps first, then resources, then gameplay or total conversions, with DeHackEd last",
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
                    "Mods load from top to bottom. Drag the grip to reorder (the cyan line shows where it will land) or use the arrows. If two mods contain the same lump, the later one wins. Drop files or folders here to add more.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            );
            if !library_candidates.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        RichText::new("Reuse from Mod Library:")
                            .font(theme::semibold(12.0))
                            .color(TEXT_FAINT),
                    );
                    widgets::Select::new(
                        egui::Id::unique("loadout-add-library").with(profile.id.as_str()),
                        "Choose a known mod…",
                    )
                    .font(theme::medium(12.5))
                    .text_color(TEXT_MUTED)
                    .width(220.0)
                    .menu_width(320.0)
                    .show(ui, |ui| {
                        for entry in &library_candidates {
                            let label = format!(
                                "{}  ·  {}",
                                entry.display_name(),
                                util::human_size(entry.size)
                            );
                            if widgets::combo_option(ui, &label, false)
                                .on_hover_text(entry.path.display().to_string())
                                .clicked()
                            {
                                add_library_path = Some(entry.path.clone());
                            }
                        }
                    });
                    ui.label(
                        RichText::new(format!(
                            "{} mod{} ready to add",
                            library_candidates.len(),
                            if library_candidates.len() == 1 { "" } else { "s" }
                        ))
                        .font(theme::body(11.5))
                        .color(TEXT_FAINT),
                    );
                });
            }
            ui.add_space(10.0);

            if profile.mods.is_empty() {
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
                                    "Add WADs, PK3s, map packs, total conversions or DeHackEd patches. Optional — the game IWAD alone is already playable.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(12.0);
                        if ui
                            .add(
                                Btn::primary("Add mods…")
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

            let total = profile.mods.len();
            let mut row_rects: Vec<egui::Rect> = Vec::with_capacity(total);
            let clip = ui.clip_rect();
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            let row_height_key = (profile.id.clone(), width_bucket);
            let cached_row_advance = self.ui.loadout_row_heights.get(&row_height_key).copied();
            let mut measured_row_advance = cached_row_advance;
            let drag_active = egui::DragAndDrop::payload::<usize>(ui.ctx()).is_some();
            for m in report.checked.iter().take(profile.mods.len()) {
                let Some(entry) = profile.mods.get(m.index) else {
                    continue;
                };
                let row_top = ui.cursor().min.y;
                if !drag_active
                    && let Some(advance) = cached_row_advance
                    && (row_top > clip.max.y + 80.0 || row_top + advance < clip.min.y - 80.0)
                {
                    ui.add_space(advance);
                    continue;
                }
                let row_before = ui.cursor().min.y;
                let changed_on_disk = !m.missing && self.file_check(&entry.path).changed(entry);
                let dragged_index = egui::DragAndDrop::payload::<usize>(ui.ctx())
                    .map(|payload| *payload);
                let being_dragged = dragged_index == Some(m.index);
                let mut frame = egui::Frame::new()
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(10, 10));
                if being_dragged {
                    frame = frame
                        .fill(alpha(ACCENT, 12))
                        .stroke(Stroke::new(1.5, alpha(ACCENT, 140)));
                } else {
                    frame = frame.fill(INPUT).stroke(Stroke::new(1.0, BORDER));
                }
                let row_response = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 54.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            // Drag handle for reordering.
                            let drag_id = ui.make_persistent_id((
                                "loadout-mod-drag",
                                profile.id.as_str(),
                                m.index,
                            ));
                            let drag_response = ui
                                .dnd_drag_source(drag_id, m.index, |ui| {
                                    let (rect, _) =
                                        ui.allocate_exact_size(vec2(24.0, 40.0), Sense::hover());
                                    if !ui.ctx().is_being_dragged(drag_id) {
                                        let hovered = ui.rect_contains_pointer(rect);
                                        if hovered {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(7),
                                                alpha(TEXT, 12),
                                            );
                                        }
                                        paint_icon(
                                            ui.painter(),
                                            egui::Rect::from_center_size(
                                                rect.center(),
                                                Vec2::splat(16.0),
                                            ),
                                            Icon::Grip,
                                            if hovered { ACCENT_HOVER } else { TEXT_MUTED },
                                        );
                                    }
                                })
                                .response;
                            let _ = drag_response.on_hover_text(
                                "Drag to reorder — a line shows where the mod will land",
                            );
                            if being_dragged {
                                // Keep the row's grip slot stable; a floating
                                // preview chip is drawn at the pointer below.
                            }
                            // Reorder controls (keyboard/click alternatives).
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if ui
                                    .add_enabled(
                                        m.index > 0,
                                        IconBtn::ghost(Icon::ArrowUp)
                                            .size(26.0)
                                            .icon_scale(0.42)
                                            .label("Move earlier in the load order"),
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
                                            .icon_scale(0.42)
                                            .label("Move later in the load order"),
                                    )
                                    .on_hover_text("Move later in the load order")
                                    .clicked()
                                {
                                    row_action = Some(LoadoutAction::Move(m.index, 1));
                                }
                            });
                            // Enable toggle.
                            let enabled = m.enabled;
                            if widgets::toggle_labeled(ui, enabled, format!("Enable {}", m.name))
                                .on_hover_text(if enabled {
                                    "Enabled — click to disable it for this profile"
                                } else {
                                    "Disabled — click to enable it for this profile"
                                })
                                .clicked()
                            {
                                row_action = Some(LoadoutAction::Toggle(m.index, !enabled));
                            }
                            // Text column: both lines are measured so the two-line
                            // block is vertically centred.
                            let trailing = if m.missing { 70.0 } else { 40.0 };
                            let text_w = (ui.available_width() - trailing).max(120.0);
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
                                    let mut meta_color = if m.missing {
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
                                    if changed_on_disk {
                                        meta.push_str("  ·  Changed on disk");
                                        meta_color = WARNING;
                                    }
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
                            if m.missing
                                && ui
                                    .add(
                                        IconBtn::ghost(Icon::Link)
                                            .size(30.0)
                                            .label("Relink missing file"),
                                    )
                                    .on_hover_text("Locate the moved or renamed file…")
                                    .clicked()
                            {
                                relink_mod = Some(entry.path.clone());
                            }
                            if ui
                                .add(IconBtn::ghost(Icon::Trash).size(30.0).label("Remove from this profile"))
                                .on_hover_text("Remove from this profile (the file is kept)")
                                .clicked()
                            {
                                row_action = Some(LoadoutAction::Remove(m.index));
                            }
                        },
                    );
                });
                if m.missing {
                    self.mark_relink_drop_target(
                        ui,
                        row_response.response.rect,
                        RelinkTarget::Mod {
                            old_path: entry.path.clone(),
                            require_maps: false,
                        },
                    );
                }
                row_rects.push(row_response.response.rect);
                ui.add_space(7.0);
                if measured_row_advance.is_none() {
                    measured_row_advance = Some(ui.cursor().min.y - row_before);
                }
            }
            if let Some(advance) = measured_row_advance {
                self.ui.loadout_row_heights.insert(row_height_key, advance);
            }

            let dragged_payload =
                egui::DragAndDrop::payload::<usize>(ui.ctx()).map(|payload| *payload);
            if let Some(dragged) = dragged_payload
                && let Some(pointer) = ui.ctx().pointer_interact_pos()
            {
                let title = profile
                    .mods
                    .get(dragged)
                    .map(|entry| entry.display_name())
                    .unwrap_or_default();
                egui::Area::new(egui::Id::unique("loadout-drag-preview"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pointer + vec2(14.0, 16.0))
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::new()
                            .fill(ELEVATED)
                            .stroke(Stroke::new(1.5, ACCENT))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(9, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(16.0),
                                        Sense::hover(),
                                    );
                                    paint_icon(ui.painter(), rect, Icon::Grip, ACCENT_HOVER);
                                    ui.label(
                                        RichText::new(format!(
                                            "Move {}",
                                            util::truncate_chars(&title, 32)
                                        ))
                                        .font(theme::semibold(12.5))
                                        .color(TEXT),
                                    );
                                });
                            });
                    });
            }
            if row_rects.len() == total
                && !row_rects.is_empty()
                && let Some(dragged) = dragged_payload
                && dragged < row_rects.len()
            {
                let list_rect = row_rects
                    .iter()
                    .skip(1)
                    .fold(row_rects[0], |acc, rect| acc.union(*rect));
                let active_drop = ui.ctx().pointer_interact_pos().is_some_and(|pointer| {
                    pointer.x >= list_rect.left() - 12.0
                        && pointer.x <= list_rect.right() + 12.0
                        && pointer.y >= list_rect.top() - 12.0
                        && pointer.y <= list_rect.bottom() + 12.0
                });
                if active_drop {
                    let pointer = ui.ctx().pointer_interact_pos().expect("checked above");
                    let mut gap = row_rects.len();
                    for (index, rect) in row_rects.iter().enumerate() {
                        if pointer.y < rect.center().y {
                            gap = index;
                            break;
                        }
                    }
                    let target = loadout_drop_target(dragged, gap, row_rects.len());
                    let line_y = if gap == 0 {
                        row_rects[0].top() - 5.0
                    } else if gap >= row_rects.len() {
                        row_rects[row_rects.len() - 1].bottom() + 5.0
                    } else {
                        (row_rects[gap - 1].bottom() + row_rects[gap].top()) * 0.5
                    };
                    let color = if target.is_some() {
                        ACCENT_HOVER
                    } else {
                        alpha(TEXT_FAINT, 160)
                    };
                    let (x0, x1) = (list_rect.left() + 3.0, list_rect.right() - 3.0);
                    let painter = ui.painter();
                    if target.is_some() {
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                pos2(x0, line_y - 4.0),
                                pos2(x1, line_y + 4.0),
                            ),
                            CornerRadius::same(4),
                            alpha(ACCENT, 26),
                        );
                    }
                    painter.line_segment(
                        [pos2(x0 + 8.0, line_y), pos2(x1 - 4.0, line_y)],
                        Stroke::new(if target.is_some() { 3.0 } else { 2.0 }, color),
                    );
                    let knob = if target.is_some() { 4.5 } else { 3.0 };
                    painter.circle_filled(pos2(x0 + 8.0, line_y), knob, color);
                    painter.circle_filled(pos2(x1 - 4.0, line_y), knob, color);
                    if ui.input(|input| input.pointer.any_released()) {
                        let _ = egui::DragAndDrop::take_payload::<usize>(ui.ctx());
                        if let Some(target) = target {
                            row_action = Some(LoadoutAction::MoveTo(dragged, target));
                        }
                    }
                } else if ui.input(|input| input.pointer.any_released()) {
                    let _ = egui::DragAndDrop::take_payload::<usize>(ui.ctx());
                }
            }

            if !profile.mods.is_empty() {
                callout(
                    ui,
                    INFO,
                    Icon::Info,
                    "How mods are passed to UZDoom",
                    "Enabled mods are passed to UZDoom with -file in this order; DeHackEd patches use -deh. The Readiness card explains anything that looks risky.",
                );
            }
        });
        if crate::screenshots::scroll_anchor()
            == Some(crate::screenshots::ScrollAnchor::LoadOrderCard)
        {
            let mut target = card.response.rect;
            target.min.y -= 12.0;
            ui.scroll_to_rect(target, Some(Align::TOP));
        }

        if let Some(action) = row_action {
            self.apply_loadout_action(&profile.id, action);
        }
        if let Some(path) = add_library_path {
            self.apply_loadout_action(&profile.id, LoadoutAction::AddFromLibrary(path));
        }
        if let Some(path) = relink_mod {
            self.start_relink_mod_dialog(path, false);
        }
        if add_clicked {
            self.add_mods_dialog(&profile.id);
        }
        if suggest_clicked {
            self.apply_loadout_action(&profile.id, LoadoutAction::SuggestOrder);
        }
    }

    fn loadout_lump_inspector_card(&mut self, ui: &mut Ui, profile: &Profile, pending: bool) {
        let (overlaps, total) = self.report_overlaps_for(profile);
        let mut filter = self.ui.lump_filter.clone();
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Lump winners")
                        .font(theme::display(21.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !pending && total > 0 {
                        ui.label(
                            RichText::new(format!(
                                "{total} shared lump{}",
                                if total == 1 { "" } else { "s" }
                            ))
                            .font(theme::medium(12.0))
                            .color(WARNING),
                        );
                    } else if !pending {
                        ui.label(
                            RichText::new("No shared lumps")
                                .font(theme::medium(12.0))
                                .color(TEXT_FAINT),
                        );
                    }
                });
            });
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "When two enabled mods contain the same lump name, the mod later in the load order wins. This inspector lists shared lumps and which mod overrides the others; the game IWAD is always the base layer, and profile map playlists/map files are excluded.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            if pending {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Inspecting enabled archives in the background…")
                        .font(theme::body(12.5))
                        .color(INFO),
                );
                return;
            }
            if total == 0 {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "No lump names are shared between enabled mods — each mod only overrides the game IWAD where it defines one.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_MUTED),
                );
                return;
            }
            let query = filter.trim().to_lowercase();
            ui.add_space(8.0);
            ui.add(
                TextEdit::singleline(&mut filter)
                    .align(Align2::LEFT_CENTER)
                    .hint_text("Filter lump or mod…")
                    .font(theme::body(13.0))
                    .margin(egui::Margin::symmetric(9, 7))
                    .desired_width(ui.available_width()),
            );
            let filtered: Vec<&wadlock_core::compat::LumpOverlap> = overlaps
                .iter()
                .filter(|overlap| {
                    query.is_empty()
                        || overlap.lump.to_lowercase().contains(&query)
                        || overlap.winner_name.to_lowercase().contains(&query)
                        || overlap.owners.iter().any(|(_, name)| {
                            name.to_lowercase().contains(&query)
                        })
                })
                .collect();
            ui.add_space(4.0);
            let shown_note = if overlaps.len() < total {
                let mut note = format!("Showing {} of {} shared lumps", filtered.len(), total);
                if !query.is_empty() {
                    note.push_str(&format!(" (filter: {query})"));
                }
                note
            } else {
                format!(
                    "{} match{}",
                    filtered.len(),
                    if filtered.len() == 1 { "" } else { "es" }
                )
            };
            ui.label(
                RichText::new(shown_note)
                    .font(theme::body(11.8))
                    .color(TEXT_FAINT),
            );
            ui.add_space(4.0);
            if filtered.is_empty() {
                ui.label(
                    RichText::new("No shared lumps match this filter.")
                        .font(theme::body(12.5))
                        .color(TEXT_MUTED),
                );
                return;
            }
            theme::accent_scroll_area(
                ui,
                egui::ScrollArea::vertical()
                    .id_salt(("lump-inspector-scroll", profile.id.as_str()))
                    .min_scrolled_height(280.0)
                    .max_height(280.0)
                    .auto_shrink([false, true]),
                |ui| {
                    for overlap in &filtered {
                        let mut owners = String::new();
                        for (position, (_, name)) in overlap.owners.iter().enumerate() {
                            if position > 0 {
                                owners.push_str("  →  ");
                            }
                            owners.push_str(name);
                        }
                        egui::Frame::new()
                            .fill(INPUT)
                            .stroke(Stroke::new(1.0, BORDER))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_top(|ui| {
                                    ui.vertical(|ui| {
                                        ui.add(
                                            Label::new(
                                                RichText::new(util::truncate_chars(
                                                    &overlap.lump,
                                                    64,
                                                ))
                                                .font(theme::mono(12.5))
                                                .color(TEXT),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            Label::new(
                                                RichText::new(util::truncate_chars(
                                                    &owners, 84,
                                                ))
                                                .font(theme::body(11.8))
                                                .color(TEXT_FAINT),
                                            )
                                            .truncate(),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new("WINNER")
                                                    .font(theme::semibold(9.5))
                                                    .color(TEXT_FAINT),
                                            );
                                            ui.add(
                                                Label::new(
                                                    RichText::new(util::truncate_chars(
                                                        &overlap.winner_name,
                                                        28,
                                                    ))
                                                    .font(theme::semibold(12.5))
                                                    .color(HIGHLIGHT),
                                                )
                                                .truncate(),
                                            );
                                        });
                                    });
                                });
                            });
                        ui.add_space(5.0);
                    }
                },
            );
            if overlaps.len() < total {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Only the first {} shared lumps are shown; filter the list or use Recheck after editing.",
                        overlaps.len()
                    ))
                    .font(theme::body(11.5))
                    .color(TEXT_FAINT),
                );
            }
        });
        self.ui.lump_filter = filter;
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
                                            "Inspecting {} mod{} in the background. Results will appear here when the check finishes.",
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
                            "Nothing looks risky. WADlock checked WAD headers, map families, actor names and shared resource names. These checks are advisory — UZDoom has the final say.",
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
    }

    fn loadout_engine_card(&mut self, ui: &mut Ui) {
        let mut open_engine = false;
        let probing = self.engine_probing;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Engine")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            if probing {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    status_dot(ui.painter(), r.center(), TEXT_FAINT);
                    ui.label(
                        RichText::new("Checking installed engines…")
                            .font(theme::semibold(14.5))
                            .color(TEXT),
                    );
                });
                ui.add_space(3.0);
                ui.add(
                    Label::new(
                        RichText::new(if cfg!(windows) {
                            "Looking for the official Windows build and system UZDoom…"
                        } else {
                            "Looking for Flatpak, AppImage and system UZDoom…"
                        })
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
            } else {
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
                                Btn::new("Engine & IWADs")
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
            }
        });
        if open_engine {
            self.go(View::Engine);
        }
    }

    // ── Launch & desktop tab ───────────────────────────────────────────────

    fn detail_launch(&mut self, ui: &mut Ui, profile: &Profile) {
        let gap = 16.0;
        let card_gap = 14.0;
        let avail = ui.available_width();
        if avail < 980.0 {
            // launch_options_card/config_card use panel_card (14 px trailing).
            self.launch_options_card(ui, profile);
            self.config_card(ui, profile);
            self.desktop_card(ui, profile);
            ui.add_space(card_gap);
            self.launch_tips_card(ui, profile);
            ui.add_space(card_gap);
            self.delete_profile_card(ui, profile);
            return;
        }
        let col_w = ((avail - gap) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.launch_options_card(ui, profile);
                self.config_card(ui, profile);
                self.delete_profile_card(ui, profile);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.desktop_card(ui, profile);
                ui.add_space(card_gap);
                self.launch_tips_card(ui, profile);
            });
        });
    }

    fn delete_profile_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut confirm = false;
        egui::Frame::new()
            .fill(alpha(DANGER, 12))
            .stroke(Stroke::new(1.0, alpha(DANGER, 55)))
            .corner_radius(CornerRadius::same(widgets::R_LG))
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
                            "Deletes this profile and any launcher shortcuts it created from WADlock. By default its saves folder and artwork stay on disk; the confirmation dialog also lets you permanently delete them. Files in the loadout are never touched.",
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
                delete_files: false,
            });
        }
    }

    fn launch_options_card(&mut self, ui: &mut Ui, profile: &Profile) {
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
                        widgets::Select::new(
                            egui::Id::unique("launch-skill"),
                            LaunchOptions::skill_label(launch.skill),
                        )
                        .font(theme::medium(13.5))
                        .width(196.0)
                        .menu_width(220.0)
                        .show(ui, |ui| {
                            for opt in [None, Some(1), Some(2), Some(3), Some(4), Some(5)] {
                                let selected = launch.skill == opt;
                                if widgets::combo_option(
                                    ui,
                                    LaunchOptions::skill_label(opt),
                                    selected,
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
                ui.label(
                    RichText::new("Extra arguments")
                        .font(theme::semibold(14.5))
                        .color(TEXT),
                );
                ui.label(
                    RichText::new(
                        "Advanced: extra UZDoom arguments. Quotes work as usual, but no shell is run.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
                if ui
                    .add(
                        TextEdit::singleline(&mut launch.extra_args)
                            .align(egui::Align2::LEFT_CENTER)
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
                    "Silence music for this profile at launch, overriding the volume setting.",
                    |ui| {
                        let value = launch.no_music;
                        if widgets::toggle_labeled(ui, value, "Mute music").clicked() {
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
                        if widgets::toggle_labeled(ui, value, "Mute sound effects").clicked() {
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
            self.ui.launch_preview = None;
            self.dirty();
        }
    }

    fn config_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let config_path = self.paths.profile_runtime_config(&profile.id);
        let saves_dir = self.paths.profile_saves(&profile.id);
        let profile_dir = self.paths.profile_dir(&profile.id);
        let mut open_folder: Option<PathBuf> = None;
        panel_card(
            ui,
            "Profile config & folders",
            "Each launch builds a fresh UZDoom config for this profile from the vanilla baseline, Global defaults and profile settings. In-game changes sync back into the profile, and saves stay separate for every profile.",
            |ui| {
                path_line(ui, "Layered config", &config_path, None);
                ui.add_space(4.0);
                path_line(ui, "Saves folder", &saves_dir, None);
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "The built-in vanilla baseline is never edited. Global defaults and profile values layer on top, and UZDoom only reads and saves this profile's runtime file. Save-game backups and profile bundles live in the Backup/Restore tab.",
                        )
                        .font(theme::body(12.0))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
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
        if let Some(folder) = open_folder {
            self.open_path_or_toast(&folder);
        }
    }

    // ── Backup/Restore tab ─────────────────────────────────────────────────

    fn detail_backups(&mut self, ui: &mut Ui, profile: &Profile) {
        let gap = 16.0;
        let card_gap = 14.0;
        let avail = ui.available_width();
        if avail < 980.0 {
            self.backup_overview_card(ui);
            ui.add_space(card_gap);
            self.save_backup_card(ui, profile);
            ui.add_space(card_gap);
            self.profile_actions_card(ui, profile);
            return;
        }
        let col_w = ((avail - gap) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.save_backup_card(ui, profile);
            });
            ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(col_w);
                self.backup_overview_card(ui);
                ui.add_space(card_gap);
                self.profile_actions_card(ui, profile);
            });
        });
    }

    fn backup_overview_card(&mut self, ui: &mut Ui) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("What each backup handles")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Each backup covers a different part of your setup. Save games and profile configuration live here; Global defaults live in WADlock Settings.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            backup_summary_row(
                ui,
                "Global defaults backup",
                "JSON  ·  WADlock Settings → Backup & restore Global defaults",
                "UZDoom options, overrides and key bindings shared by profiles that inherit Global defaults. Restoring replaces only Global defaults after confirmation; profiles keep their own settings and files.",
            );
            ui.add_space(8.0);
            row_divider(ui);
            ui.add_space(8.0);
            backup_summary_row(
                ui,
                "Save-game backup",
                "ZIP  ·  saved and restored in this tab",
                "This profile's saves folder only. Restore validates the ZIP, takes a snapshot of current saves first and replaces only saves after confirmation; up to 8 automatic snapshots are kept (created before loadout changes and before a save backup or snapshot is restored). Settings, key bindings, game IWADs, mods and artwork aren't included.",
            );
            ui.add_space(8.0);
            row_divider(ui);
            ui.add_space(8.0);
            backup_summary_row(
                ui,
                "Profile bundle",
                "JSON  ·  exported and imported in this tab",
                "This profile's setup and ordered loadout list: UZDoom options, overrides, key bindings, launch options, tags, shortcut preference, game IWAD reference and mods (with enabled states and file hashes). Importing replaces those fields and the loadout after confirmation. Actual files, saves and artwork are never included.",
            );
        });
    }

    fn save_backup_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let saves_dir = self.paths.profile_saves(&profile.id);
        let profile_dir = self.paths.profile_dir(&profile.id);
        let save_summary = saves::saves_summary(&self.paths, &profile.id);
        let save_files = saves::list_save_files(&self.paths, &profile.id);
        let snapshots = saves::list_snapshots(&self.paths, &profile.id);
        let latest_snapshot = snapshots.first().cloned();
        let auto_snapshots = self.state.auto_save_snapshots;
        let mut open_folder: Option<PathBuf> = None;
        let mut backup_clicked = false;
        let mut restore_clicked = false;
        let mut restore_snapshot: Option<PathBuf> = None;
        let mut delete_snapshot: Option<PathBuf> = None;
        let mut delete_save: Option<String> = None;
        let mut restore_file: Option<(PathBuf, String, u64)> = None;

        panel_card(
            ui,
            "Save-game backup",
            "Portable ZIP of this profile's saves folder only. Restore validates the archive, takes a snapshot of current saves first and replaces only the saves after confirmation; settings, key bindings, launch options, game IWADs, mods and artwork stay untouched.",
            |ui| {
                path_line(ui, "Saves folder", &saves_dir, None);
                ui.add_space(8.0);
                ui.label(
                    RichText::new("SAVE GAMES IN THIS PROFILE")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(2.0);
                if save_summary.file_count == 0 {
                    ui.label(
                        RichText::new("No save files in this profile yet.")
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                } else {
                    let mut summary = format!(
                        "{} save file{}  ·  {}",
                        save_summary.file_count,
                        if save_summary.file_count == 1 {
                            ""
                        } else {
                            "s"
                        },
                        util::human_size(save_summary.total_bytes)
                    );
                    if let Some(latest) = save_summary.latest_modified {
                        summary.push_str(&format!(
                            "  ·  latest {}",
                            util::relative_time(Some(latest))
                        ));
                    }
                    if let Some(name) = &save_summary.latest_name {
                        summary.push_str(&format!(" ({})", util::truncate_chars(name, 34)));
                    }
                    ui.label(
                        RichText::new(summary)
                            .font(theme::body(12.5))
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(6.0);
                    let shown_max = 100usize;
                    theme::accent_scroll_area(
                        ui,
                        ScrollArea::vertical()
                            .id_salt(("profile-save-files", profile.id.as_str()))
                            .auto_shrink([false, true])
                            .min_scrolled_height(240.0)
                            .max_height(240.0),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            for entry in save_files.iter().take(shown_max) {
                                Frame::new()
                                    .fill(INPUT)
                                    .stroke(Stroke::new(1.0, BORDER))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(9, 7))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(&entry.relative)
                                                        .font(theme::medium(12.5))
                                                        .color(TEXT),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{}  ·  {}",
                                                        util::human_size(entry.size),
                                                        util::relative_time(entry.modified)
                                                    ))
                                                    .font(theme::body(11.5))
                                                    .color(TEXT_FAINT),
                                                );
                                            });
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(
                                                            Btn::new("Delete")
                                                                .icon(Icon::Trash)
                                                                .small()
                                                                .height(26.0),
                                                        )
                                                        .on_hover_text(
                                                            "Delete this save file after confirmation",
                                                        )
                                                        .clicked()
                                                    {
                                                        delete_save =
                                                            Some(entry.relative.clone());
                                                    }
                                                },
                                            );
                                        });
                                    });
                            }
                        },
                    );
                    if save_files.len() > shown_max {
                        ui.label(
                            RichText::new(format!(
                                "and {} more save file{} (use Open saves folder to inspect all).",
                                save_files.len() - shown_max,
                                if save_files.len() - shown_max == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ))
                            .font(theme::body(11.8))
                            .color(TEXT_FAINT),
                        );
                    }
                }
                ui.add_space(8.0);
                row_divider(ui);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("AUTOMATIC SNAPSHOTS")
                            .font(theme::semibold(10.5))
                            .color(TEXT_FAINT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} of 8 kept", snapshots.len()))
                                .font(theme::body(11.5))
                                .color(TEXT_FAINT),
                        );
                    });
                });
                ui.add_space(2.0);
                let snapshot_line = match &latest_snapshot {
                    Some(snapshot) => format!(
                        "{} automatic snapshot{} · latest {} ({} files, {})",
                        snapshots.len(),
                        if snapshots.len() == 1 { "" } else { "s" },
                        snapshot
                            .modified
                            .map(|modified| util::relative_time(Some(modified / 1_000_000_000)))
                            .unwrap_or_else(|| "unknown time".to_string()),
                        snapshot.file_count,
                        util::human_size(snapshot.size)
                    ),
                    None => "No automatic snapshots yet — they are created before loadout changes and before a save backup or snapshot is restored.".to_string(),
                };
                ui.add(
                    Label::new(
                        RichText::new(snapshot_line)
                            .font(theme::body(12.0))
                            .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                if !snapshots.is_empty() {
                    ui.add_space(6.0);
                    theme::accent_scroll_area(
                        ui,
                        ScrollArea::vertical()
                            .id_salt(("profile-save-snapshots", profile.id.as_str()))
                            .auto_shrink([false, true])
                            .min_scrolled_height(240.0)
                            .max_height(240.0),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            for snapshot in &snapshots {
                                let when = snapshot
                                    .modified
                                    .map(|modified| {
                                        util::relative_time(Some(modified / 1_000_000_000))
                                    })
                                    .unwrap_or_else(|| "unknown time".to_string());
                                Frame::new()
                                    .fill(INPUT)
                                    .stroke(Stroke::new(1.0, BORDER))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(9, 7))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{when}  ·  {} file{}  ·  {}",
                                                        snapshot.file_count,
                                                        if snapshot.file_count == 1 {
                                                            ""
                                                        } else {
                                                            "s"
                                                        },
                                                        util::human_size(snapshot.size)
                                                    ))
                                                    .font(theme::medium(12.5))
                                                    .color(TEXT),
                                                );
                                                ui.label(
                                                    RichText::new(util::truncate_chars(
                                                        &snapshot.name,
                                                        42,
                                                    ))
                                                    .font(theme::body(11.5))
                                                    .color(TEXT_FAINT),
                                                );
                                            });
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(
                                                            Btn::new("Delete")
                                                                .icon(Icon::Trash)
                                                                .small()
                                                                .height(26.0),
                                                        )
                                                        .on_hover_text(
                                                            "Delete this snapshot after confirmation",
                                                        )
                                                        .clicked()
                                                    {
                                                        delete_snapshot =
                                                            Some(snapshot.path.clone());
                                                    }
                                                    if ui
                                                        .add(
                                                            Btn::new("Restore")
                                                                .icon(Icon::Restore)
                                                                .small()
                                                                .height(26.0),
                                                        )
                                                        .on_hover_text(
                                                            "Restore all files from this snapshot after confirmation",
                                                        )
                                                        .clicked()
                                                    {
                                                        restore_snapshot =
                                                            Some(snapshot.path.clone());
                                                    }
                                                },
                                            );
                                        });
                                        let entries =
                                            self.snapshot_file_entries(&snapshot.path);
                                        if !entries.is_empty() {
                                            ui.add_space(2.0);
                                            CollapsingHeader::new(
                                                RichText::new(format!(
                                                    "Files in this snapshot ({})",
                                                    entries.len()
                                                ))
                                                .font(theme::body(11.8))
                                                .color(TEXT_FAINT),
                                            )
                                            .id_salt(("snapshot-files", snapshot.name.as_str()))
                                            .show(ui, |ui| {
                                                for entry in &entries {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(&entry.name)
                                                                .font(theme::body(12.0))
                                                                .color(TEXT_MUTED),
                                                        );
                                                        ui.label(
                                                            RichText::new(
                                                                util::human_size(entry.size),
                                                            )
                                                            .font(theme::body(11.5))
                                                            .color(TEXT_FAINT),
                                                        );
                                                        ui.with_layout(
                                                            Layout::right_to_left(
                                                                Align::Center,
                                                            ),
                                                            |ui| {
                                                                if ui
                                                                    .add(
                                                                        Btn::new("Restore file")
                                                                            .icon(
                                                                                Icon::Restore,
                                                                            )
                                                                            .small()
                                                                            .height(24.0),
                                                                    )
                                                                    .on_hover_text(
                                                                        "Restore only this save file from the snapshot",
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    restore_file = Some((
                                                                        snapshot.path.clone(),
                                                                        entry.name.clone(),
                                                                        entry.size,
                                                                    ));
                                                                }
                                                            },
                                                        );
                                                    });
                                                }
                                            });
                                        }
                                    });
                            }
                        },
                    );
                }
                ui.add_space(4.0);
                let snapshots_status = if auto_snapshots {
                    "Automatic save-game snapshots: On — keeps up to 8 automatic ZIP snapshots per profile: before loadout changes, and before a save backup or snapshot is restored. Every restore takes a safety snapshot first. (WADlock Settings → Storage & logs)".to_string()
                } else {
                    "Automatic save-game snapshots: Off — manual backups still work, and every restore takes a safety snapshot first. (WADlock Settings → Storage & logs)".to_string()
                };
                ui.add(
                    Label::new(
                        RichText::new(snapshots_status)
                            .font(theme::body(11.8))
                            .color(if auto_snapshots { SUCCESS } else { TEXT_FAINT }),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "Only this profile's saves folder is included. ZIP files are checked before restore (unsafe paths, symlinks, encryption and oversized files are rejected), and a snapshot of current saves is taken first. For settings and loadout, use Profile bundle or WADlock Settings.",
                        )
                        .font(theme::body(11.8))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    if ui
                        .add_enabled(
                            save_summary.file_count > 0,
                            Btn::new("Back up saves…")
                                .icon(Icon::Backup)
                                .small()
                                .height(30.0),
                        )
                        .on_hover_text(
                            "Save only this profile's saves folder as a portable ZIP archive",
                        )
                        .clicked()
                    {
                        backup_clicked = true;
                    }
                    if ui
                        .add(
                            Btn::new("Restore saves…")
                                .icon(Icon::Restore)
                                .small()
                                .height(30.0),
                        )
                        .on_hover_text(
                            "Replace this profile's saves from a ZIP archive after confirmation; settings, game IWADs and mods stay untouched",
                        )
                        .clicked()
                    {
                        restore_clicked = true;
                    }
                    if latest_snapshot.is_some()
                        && ui
                            .add(
                                Btn::new("Restore latest snapshot")
                                    .icon(Icon::Refresh)
                                    .small()
                                    .height(30.0),
                            )
                            .on_hover_text(
                                "Restore the newest automatic snapshot after confirmation",
                            )
                            .clicked()
                        && let Some(snapshot) = &latest_snapshot
                    {
                        restore_snapshot = Some(snapshot.path.clone());
                    }
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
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
        if let Some(folder) = open_folder {
            self.open_path_or_toast(&folder);
        }
        if backup_clicked {
            self.start_backup_saves_dialog(&profile.id);
        }
        if restore_clicked {
            self.start_restore_saves_dialog(&profile.id);
        }
        if let Some(snapshot) = restore_snapshot {
            self.request_restore_snapshot(&profile.id, &snapshot);
        }
        if let Some(relative) = delete_save {
            self.request_delete_save_file(&profile.id, &relative);
        }
        if let Some(path) = delete_snapshot {
            self.request_delete_snapshot(&profile.id, &path);
        }
        if let Some((archive, entry, size)) = restore_file {
            self.request_restore_save_file(&profile.id, &archive, &entry, size);
        }
    }

    fn desktop_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let shortcut_icon =
            library::profile_icon_path(&self.paths, profile, profile.icon_bg_shortcut);
        let icon_tex = self
            .images
            .icon_sized(&ctx, shortcut_icon.as_deref(), &profile.id, 44.0);
        let desktop_file = profile.desktop.desktop_file.clone();
        let desktop_exists = desktop_file.as_ref().map(|p| p.is_file()).unwrap_or(false);
        let desktop_enabled = profile.desktop.enabled;
        let stale = desktop_enabled && !desktop_exists;
        let desktop_name = desktop::desktop_file_name(profile);
        let target_path = self.paths.desktop_dir.join(&desktop_name);
        let windows = cfg!(windows);
        let desktop_folder = profile.desktop.desktop_folder;
        let desktop_folder_file = profile.desktop.desktop_folder_file.clone();
        let desktop_folder_exists = desktop_folder_file
            .as_ref()
            .is_some_and(|path| path.is_file());
        let desktop_folder_target = self.paths.desktop_folder_dir.join(&desktop_name);
        let card_title = if windows {
            "Start Menu shortcut"
        } else {
            "Desktop shortcut"
        };
        let create_label = if windows {
            if desktop_folder {
                "Create shortcuts"
            } else {
                "Create Start Menu shortcut"
            }
        } else {
            "Create desktop shortcut"
        };
        let update_hover = if windows {
            if desktop_folder {
                "Recreate the Start Menu and Desktop shortcuts after changing the title, icon or description"
            } else {
                "Recreate the Start Menu shortcut after changing the title, icon or description"
            }
        } else {
            "Recreate the entry after changing the title, icon or description"
        };
        let launch_command = if windows {
            format!("wadlock.exe --launch {}", profile.id)
        } else {
            format!("wadlock --launch {}", profile.id)
        };
        let footer = if windows {
            "The shortcut runs wadlock.exe --launch <profile-id>, so no shell command is stored in the file. Configure opens this page. WADlock keeps its shortcuts in a WADlock folder in the Start Menu."
        } else {
            "The entry runs wadlock --launch <profile-id>, so no shell command is stored in the file. Configure opens this page. WADlock validates the entry and refreshes the app launcher database."
        };

        let mut create_clicked = false;
        let mut update_clicked = false;
        let mut remove_clicked = false;
        let mut toggle_desktop_folder: Option<bool> = None;

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(card_title)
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
                RichText::new(if windows {
                    "Launches this exact profile — mods, settings and saves — straight from your Start Menu or Desktop."
                } else {
                    "Launches this exact profile — mods, settings and saves — straight from your app launcher."
                })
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
            if windows {
                ui.horizontal(|ui| {
                    let toggle_w = 104.0;
                    let text_w = (ui.available_width() - toggle_w).max(140.0);
                    ui.allocate_ui_with_layout(
                        vec2(text_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(text_w);
                            ui.label(
                                RichText::new("Also add a shortcut on my Desktop")
                                    .font(theme::semibold(13.0))
                                    .color(TEXT),
                            );
                            ui.add(
                                Label::new(
                                    RichText::new(
                                        "Places a second shortcut on your Desktop alongside the Start Menu one.",
                                    )
                                    .font(theme::body(11.5))
                                    .color(TEXT_FAINT),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::toggle_labeled(ui, desktop_folder, "Also add a shortcut on my Desktop").clicked() {
                            toggle_desktop_folder = Some(!desktop_folder);
                        }
                        ui.label(
                            RichText::new(if desktop_folder { "On" } else { "Off" })
                                .font(theme::medium(12.0))
                                .color(if desktop_folder { SUCCESS } else { TEXT_FAINT }),
                        );
                    });
                });
                ui.add_space(10.0);
            }
            let shown_file = if desktop_exists {
                desktop_file.clone().unwrap_or_else(|| target_path.clone())
            } else {
                target_path.clone()
            };
            path_line(
                ui,
                if desktop_exists {
                    if windows { "Start Menu file" } else { "Desktop file" }
                } else {
                    "Will be installed to"
                },
                &shown_file,
                None,
            );
            if windows && desktop_folder {
                ui.add_space(4.0);
                let shown_folder = if desktop_folder_exists {
                    desktop_folder_file
                        .clone()
                        .unwrap_or_else(|| desktop_folder_target.clone())
                } else {
                    desktop_folder_target.clone()
                };
                path_line(
                    ui,
                    if desktop_folder_exists {
                        "Desktop shortcut"
                    } else {
                        "Desktop target"
                    },
                    &shown_folder,
                    None,
                );
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("LAUNCH COMMAND")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add(
                Label::new(
                    RichText::new(launch_command)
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
                        .on_hover_text(update_hover)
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
                        Btn::primary(create_label)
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
                RichText::new(footer)
                    .font(theme::body(12.0))
                    .color(TEXT_FAINT),
            );
        });

        if let Some(enabled) = toggle_desktop_folder {
            self.set_desktop_folder_shortcut(&profile.id, enabled);
        }
        if create_clicked || update_clicked {
            self.create_or_update_desktop(&profile.id);
        }
        if remove_clicked {
            self.remove_desktop_shortcut(&profile.id);
        }
    }

    fn profile_actions_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut duplicate = false;
        let mut export = false;
        let mut import = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Profile bundle & duplicate")
                    .font(theme::display(21.0))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Export bundle… saves this profile's setup as a portable JSON file: UZDoom options, key bindings, launch options, tags, shortcut preference and the ordered loadout list (game IWAD and mods, without the actual files). Import bundle… applies a bundle to this profile after confirmation. Bundles never include saves, game or mod files, artwork or Global defaults; on import, WADlock matches local files by path or hash and leaves missing mods listed for relinking. Duplicate profile copies this profile with fresh saves and copied artwork.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if ui
                    .add(
                        Btn::primary("Duplicate profile")
                            .icon(Icon::Plus)
                            .small()
                            .height(32.0),
                    )
                    .on_hover_text("Copy the game IWAD, loadout, settings, launch options, tags and shortcut preference with fresh saves")
                    .clicked()
                {
                    duplicate = true;
                }
                if ui
                    .add(
                        Btn::new("Export bundle…")
                            .icon(Icon::Backup)
                            .small()
                            .height(32.0),
                    )
                    .on_hover_text(
                        "Save this profile's setup and loadout list to JSON — without actual files, saves or artwork",
                    )
                    .clicked()
                {
                    export = true;
                }
                if ui
                    .add(
                        Btn::new("Import bundle…")
                            .icon(Icon::Restore)
                            .small()
                            .height(32.0),
                    )
                    .on_hover_text(
                        "Apply a bundle's setup and loadout after confirmation; saves, artwork and actual files stay untouched",
                    )
                    .clicked()
                {
                    import = true;
                }
            });
        });
        if duplicate {
            self.duplicate_profile(&profile.id);
        }
        if export {
            self.start_export_profile_bundle_dialog(&profile.id);
        }
        if import {
            self.start_import_profile_bundle_dialog(&profile.id);
        }
    }

    fn launch_tips_card(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let logs_dir = self.paths.logs_dir.clone();
        let appimage_sandbox = self.state.appimage_sandbox;
        let preview = self
            .ui
            .launch_preview
            .clone()
            .filter(|(profile_id, _)| profile_id == &profile.id)
            .map(|(_, result)| result);
        let mut preview_clicked = false;
        let mut copy_command: Option<String> = None;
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
                if cfg!(windows) {
                    "Auto tries engines in this order: System, then the official Windows build. You can pin one in Engine & IWADs."
                } else {
                    "Auto tries engines in this order: System, then AppImage, then Flatpak. You can pin one in Engine & IWADs."
                },
            );
            bullet(
                ui,
                Icon::Info,
                "Enabled mods are passed with -file in load order; DeHackEd patches use -deh. Disabled mods are skipped.",
            );
            bullet(
                ui,
                Icon::Info,
                "Each launch builds a fresh UZDoom config for this profile from the vanilla baseline, Global defaults and profile settings, then syncs in-game changes back.",
            );
            if cfg!(windows) {
                bullet(
                    ui,
                    Icon::Info,
                    "The official Windows build is downloaded from GitHub, checked against its published SHA-256 digest and stored in WADlock's engines folder.",
                );
            } else {
                let sandbox_note = match appimage_sandbox {
                    AppImageSandbox::Bubblewrap => {
                        " AppImage launches use Bubblewrap: system files, the game IWAD and mods are read-only, and only this profile's folder is writable."
                    }
                    AppImageSandbox::Off => {
                        " You can enable the optional Bubblewrap AppImage sandbox in WADlock Settings → Compatibility for similar isolation."
                    }
                };
                bullet(
                    ui,
                    Icon::Info,
                    &format!(
                        "With the Flatpak engine, UZDoom gets read-only access to the game files it needs and write access only to this profile's config and saves.{sandbox_note}"
                    ),
                );
            }
            bullet(
                ui,
                Icon::Info,
                "Each launch writes its command and UZDoom's output to WADlock's log, which helps when a shortcut misbehaves.",
            );
            ui.add_space(6.0);
            row_divider(ui);
            ui.label(
                RichText::new("LAUNCH COMMAND PREVIEW")
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(4.0);
            match &preview {
                Some(Ok(command)) => {
                    egui::Frame::new()
                        .fill(INPUT)
                        .stroke(Stroke::new(1.0, BORDER))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                Label::new(
                                    RichText::new(command)
                                        .font(theme::mono(11.5))
                                        .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        if ui
                            .add(
                                Btn::primary("Copy command")
                                    .icon(Icon::Check)
                                    .small()
                                    .height(30.0),
                            )
                            .clicked()
                        {
                            copy_command = Some(command.clone());
                        }
                        if ui
                            .add(
                                Btn::new("Refresh preview")
                                    .icon(Icon::Refresh)
                                    .small()
                                    .height(30.0),
                            )
                            .clicked()
                        {
                            preview_clicked = true;
                        }
                    });
                }
                Some(Err(err)) => {
                    ui.add(
                        Label::new(
                            RichText::new(format!("Couldn't build the launch command: {err}"))
                                .font(theme::body(12.5))
                                .color(WARNING),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    if ui
                        .add(
                            Btn::new("Try preview again")
                                .icon(Icon::Refresh)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        preview_clicked = true;
                    }
                }
                None => {
                    ui.add(
                        Label::new(
                            RichText::new(
                                "Builds the exact UZDoom command WADlock would run with this profile's current loadout and options.",
                            )
                            .font(theme::body(12.0))
                            .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    if ui
                        .add(
                            Btn::new("Preview launch command")
                                .icon(Icon::Options)
                                .small()
                                .height(30.0),
                        )
                        .clicked()
                    {
                        preview_clicked = true;
                    }
                }
            }
            ui.add_space(8.0);
            if ui
                .add(Btn::new("Open logs folder").small().height(30.0).icon(Icon::Folder))
                .clicked()
            {
                let _ = std::fs::create_dir_all(&logs_dir);
                self.open_path_or_toast(&logs_dir);
            }
        });
        if preview_clicked {
            self.request_launch_preview(&profile.id, &ctx);
        }
        if let Some(command) = copy_command {
            ctx.copy_text(command);
            self.toast_success("Launch command copied to clipboard.");
        }
    }

    // ── Settings tab ───────────────────────────────────────────────────────

    // ── Artwork tab ────────────────────────────────────────────────────────

    fn detail_artwork(&mut self, ui: &mut Ui, profile: &Profile) {
        const LANE_BREAKPOINT: f32 = 900.0;
        const LANE_HEIGHT: f32 = 820.0;
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 0.0);
        let background_tex =
            self.images
                .banner(&ctx, profile.background.as_deref(), &profile.id, 0.0);
        let icon_tex = self
            .images
            .icon_sized(&ctx, profile.icon.as_deref(), &profile.id, 132.0);
        let banner_auto = profile.artwork_auto;
        let background_auto = profile.background_auto;
        let icon_auto = profile.icon_auto;

        let mut actions = ArtworkIconActions::default();
        let mut choose_extracted_banner: Option<String> = None;
        let mut choose_extracted_background: Option<String> = None;

        let gap = 14.0;
        let avail = ui.available_width();
        if avail >= LANE_BREAKPOINT {
            let col_w = ((avail - gap * 2.0) / 3.0).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(col_w);
                    choose_extracted_banner = self.artwork_banner_lane(
                        ui,
                        profile,
                        &banner_tex,
                        banner_auto,
                        Some(LANE_HEIGHT),
                        &mut actions,
                    );
                });
                ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(col_w);
                    choose_extracted_background = self.artwork_background_lane(
                        ui,
                        profile,
                        &background_tex,
                        background_auto,
                        Some(LANE_HEIGHT),
                        &mut actions,
                    );
                });
                ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(col_w);
                    self.artwork_icon_lane(
                        ui,
                        profile,
                        &icon_tex,
                        icon_auto,
                        Some(LANE_HEIGHT),
                        &mut actions,
                    );
                });
            });
        } else {
            choose_extracted_banner =
                self.artwork_banner_lane(ui, profile, &banner_tex, banner_auto, None, &mut actions);
            ui.add_space(gap);
            choose_extracted_background = self.artwork_background_lane(
                ui,
                profile,
                &background_tex,
                background_auto,
                None,
                &mut actions,
            );
            ui.add_space(gap);
            self.artwork_icon_lane(ui, profile, &icon_tex, icon_auto, None, &mut actions);
        }

        if actions.regenerate {
            self.regenerate_profile_art(&profile.id);
        }
        if actions.choose_banner {
            self.choose_custom_art(&profile.id, true);
        }
        if actions.choose_icon {
            self.choose_custom_art(&profile.id, false);
        }
        if actions.choose_background {
            self.choose_custom_background(&profile.id);
        }
        if let Some(choice_id) = choose_extracted_banner {
            self.select_profile_banner(&profile.id, &choice_id);
        }
        if let Some(choice_id) = choose_extracted_background {
            self.select_profile_background(&profile.id, &choice_id);
        }
        if actions.icon_bg_shortcut.is_some()
            || actions.icon_bg_header.is_some()
            || actions.icon_bg_quick_launch.is_some()
            || actions.icon_bg_profile_card.is_some()
        {
            self.update_profile_icon_background(
                &profile.id,
                actions.icon_bg_shortcut,
                actions.icon_bg_header,
                actions.icon_bg_quick_launch,
                actions.icon_bg_profile_card,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn artwork_banner_lane(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        banner_tex: &egui::TextureHandle,
        auto: bool,
        fixed_height: Option<f32>,
        actions: &mut ArtworkIconActions,
    ) -> Option<String> {
        const CARD_MARGIN: f32 = 36.0;
        let mut chosen = None;
        let choices = profile.banner_choices.clone();
        let active = profile.banner.clone();
        let banner_is_custom = !profile.artwork_auto;
        let icon_is_custom = !profile.icon_auto;
        let custom_note = if banner_is_custom && icon_is_custom {
            Some("Custom banner & icon active — picking a banner keeps your icon.")
        } else if banner_is_custom {
            Some("Custom banner active — picking an option returns to automatic.")
        } else if icon_is_custom {
            Some("Custom icon active — picking a banner keeps your icon.")
        } else {
            None
        };
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let start_y = ui.cursor().min.y;
            let target_inner = fixed_height.map(|height| (height - CARD_MARGIN).max(0.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Banner")
                        .font(theme::display(22.0))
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
            ui.add_space(9.0);
            let width = ui.available_width();
            let tex_size = banner_tex.resolution_vec2();
            let aspect = if tex_size.x > 0.0 && tex_size.y > 0.0 {
                tex_size.x / tex_size.y
            } else {
                8.0 / 5.0
            };
            let height = (width / aspect).round();
            let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            ui.painter()
                .rect_filled(rect.expand(4.0), CornerRadius::same(13), INPUT);
            ui.painter().rect_stroke(
                rect.expand(4.0),
                CornerRadius::same(13),
                Stroke::new(1.0, BORDER),
                StrokeKind::Inside,
            );
            paint_cover(ui, rect, banner_tex, R_MD);
            ui.add_space(9.0);
            match &active {
                Some(path) if path.is_file() => {
                    compact_path_line(ui, path);
                }
                _ => {
                    ui.label(
                        RichText::new("No banner image yet.")
                            .font(theme::body(11.5))
                            .color(WARNING),
                    );
                }
            }
            ui.add_space(8.0);
            if ui
                .add(
                    Btn::new("Choose banner image…")
                        .icon(Icon::Picture)
                        .height(32.0)
                        .fill_width(),
                )
                .clicked()
            {
                actions.choose_banner = true;
            }
            ui.add_space(9.0);
            row_divider(ui);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Banner options")
                        .font(theme::semibold(13.5))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !choices.is_empty() {
                        ui.label(
                            RichText::new(format!("{} options", choices.len()))
                                .font(theme::medium(10.8))
                                .color(TEXT_FAINT),
                        );
                    }
                });
            });
            if let Some(note) = custom_note {
                ui.add_space(2.0);
                ui.add(
                    Label::new(RichText::new(note).font(theme::body(10.8)).color(HIGHLIGHT)).wrap(),
                );
            }
            ui.add_space(7.0);
            let used = ui.cursor().min.y - start_y;
            let gallery_height = target_inner.map(|target| (target - used - 1.0).max(140.0));
            let custom_active = banner_is_custom || icon_is_custom;
            chosen = self.artwork_lane_gallery(
                ui,
                &choices,
                active.as_deref(),
                custom_active,
                8.0 / 5.0,
                "banner-choice",
                gallery_height,
                &profile.id,
                "banner artwork",
            );
            if let Some(target) = target_inner {
                let used = ui.cursor().min.y - start_y;
                if used < target {
                    ui.add_space(target - used);
                }
            }
        });
        chosen
    }

    #[allow(clippy::too_many_arguments)]
    fn artwork_background_lane(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        background_tex: &egui::TextureHandle,
        auto: bool,
        fixed_height: Option<f32>,
        actions: &mut ArtworkIconActions,
    ) -> Option<String> {
        const CARD_MARGIN: f32 = 36.0;
        let mut chosen = None;
        let choices = profile.background_choices.clone();
        let active = profile.background.clone();
        let custom_active = !profile.background_auto;
        let custom_note = custom_active
            .then_some("Custom background active — picking an option returns to automatic.");
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let start_y = ui.cursor().min.y;
            let target_inner = fixed_height.map(|height| (height - CARD_MARGIN).max(0.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Background")
                        .font(theme::display(22.0))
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
            ui.add_space(9.0);
            let width = ui.available_width();
            let tex_size = background_tex.resolution_vec2();
            let aspect = if tex_size.x > 0.0 && tex_size.y > 0.0 {
                tex_size.x / tex_size.y
            } else {
                16.0 / 9.0
            };
            let height = (width / aspect).round();
            let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            ui.painter()
                .rect_filled(rect.expand(4.0), CornerRadius::same(13), INPUT);
            ui.painter().rect_stroke(
                rect.expand(4.0),
                CornerRadius::same(13),
                Stroke::new(1.0, BORDER),
                StrokeKind::Inside,
            );
            paint_cover(ui, rect, background_tex, R_MD);
            ui.add_space(9.0);
            match &active {
                Some(path) if path.is_file() => {
                    compact_path_line(ui, path);
                }
                _ => {
                    ui.label(
                        RichText::new("No background image yet.")
                            .font(theme::body(11.5))
                            .color(WARNING),
                    );
                }
            }
            ui.add_space(8.0);
            if ui
                .add(
                    Btn::new("Choose background image…")
                        .icon(Icon::Picture)
                        .height(32.0)
                        .fill_width(),
                )
                .clicked()
            {
                actions.choose_background = true;
            }
            ui.add_space(9.0);
            row_divider(ui);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Background options")
                        .font(theme::semibold(13.5))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !choices.is_empty() {
                        ui.label(
                            RichText::new(format!("{} options", choices.len()))
                                .font(theme::medium(10.8))
                                .color(TEXT_FAINT),
                        );
                    }
                });
            });
            if let Some(note) = custom_note {
                ui.add_space(2.0);
                ui.add(
                    Label::new(RichText::new(note).font(theme::body(10.8)).color(HIGHLIGHT)).wrap(),
                );
            }
            ui.add_space(7.0);
            let used = ui.cursor().min.y - start_y;
            let gallery_height = target_inner.map(|target| (target - used - 1.0).max(140.0));
            chosen = self.artwork_lane_gallery(
                ui,
                &choices,
                active.as_deref(),
                custom_active,
                16.0 / 9.0,
                "background-choice",
                gallery_height,
                &profile.id,
                "background artwork",
            );
            if let Some(target) = target_inner {
                let used = ui.cursor().min.y - start_y;
                if used < target {
                    ui.add_space(target - used);
                }
            }
        });
        chosen
    }

    fn artwork_icon_lane(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        icon_tex: &egui::TextureHandle,
        auto: bool,
        fixed_height: Option<f32>,
        actions: &mut ArtworkIconActions,
    ) {
        const CARD_MARGIN: f32 = 36.0;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let start_y = ui.cursor().min.y;
            let target_inner = fixed_height.map(|height| (height - CARD_MARGIN).max(0.0));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Icon").font(theme::display(22.0)).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if auto {
                        status_badge(ui, "Automatic", SUCCESS);
                    } else {
                        status_badge(ui, "Custom", HIGHLIGHT);
                    }
                });
            });
            ui.add_space(10.0);
            let icon_size = 132.0;
            ui.horizontal(|ui| {
                let pad = ((ui.available_width() - icon_size) / 2.0).max(0.0);
                ui.add_space(pad);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(icon_size), Sense::hover());
                paint_cover(ui, rect, icon_tex, 18);
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(18),
                    Stroke::new(1.0, BORDER_STRONG),
                    StrokeKind::Inside,
                );
            });
            ui.add_space(9.0);
            if let Some(path) = &profile.icon
                && path.is_file()
            {
                compact_path_line(ui, path);
            }
            if !auto {
                ui.add_space(6.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "Custom icon active. Picking a banner or background keeps this icon; Regenerate artwork replaces it with automatic artwork.",
                        )
                        .font(theme::body(10.8))
                        .color(HIGHLIGHT),
                    )
                    .wrap(),
                );
            }
            ui.add_space(8.0);
            if ui
                .add(
                    Btn::new("Choose icon image…")
                        .icon(Icon::Picture)
                        .height(32.0)
                        .fill_width(),
                )
                .clicked()
            {
                actions.choose_icon = true;
            }
            ui.add_space(9.0);
            row_divider(ui);
            ui.label(
                RichText::new("ICON BACKGROUND")
                    .font(theme::semibold(10.2))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Choose where the icon keeps its generated background. Unchecked places use the transparent logo where available.",
                    )
                    .font(theme::body(10.8))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(5.0);
            if artwork_check_row(
                ui,
                profile.icon_bg_shortcut,
                "Render .desktop / .lnk icon with background",
            ) {
                actions.icon_bg_shortcut = Some(!profile.icon_bg_shortcut);
            }
            if artwork_check_row(
                ui,
                profile.icon_bg_header,
                "Render profile header icon with background",
            ) {
                actions.icon_bg_header = Some(!profile.icon_bg_header);
            }
            if artwork_check_row(
                ui,
                profile.icon_bg_quick_launch,
                "Render Quick Launch bar icon with background",
            ) {
                actions.icon_bg_quick_launch = Some(!profile.icon_bg_quick_launch);
            }
            if artwork_check_row(
                ui,
                profile.icon_bg_profile_card,
                "Render Profile Library card icon with background",
            ) {
                actions.icon_bg_profile_card = Some(!profile.icon_bg_profile_card);
            }
            ui.add_space(5.0);
            row_divider(ui);
            ui.label(
                RichText::new("Automatic artwork")
                    .font(theme::semibold(13.5))
                    .color(TEXT),
            );
            ui.add_space(3.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Automatic artwork scans enabled mods in reverse load order, then the game IWAD, using the game palette. Banners and backgrounds come from title screens and other artwork; icons come from M_DOOM* (including variants such as Project Brutality's HIRES/M_DOOMPB.png), M_HTIC, M_HEXEN, M_STRIFE or M_CHEX.",
                    )
                    .font(theme::body(11.0))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(5.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "If no artwork is found, WADlock generates a cyan lock icon. Automatic banner, background and icon artwork refreshes when the loadout changes; custom images stay fixed.",
                    )
                    .font(theme::body(10.8))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(9.0);
            if ui
                .add(
                    Btn::primary("Regenerate artwork")
                        .icon(Icon::Refresh)
                        .height(32.0)
                        .fill_width(),
                )
                .on_hover_text(
                    "Rebuild the banner, background and icon from enabled mods and the game IWAD, then turn automatic artwork back on",
                )
                .clicked()
            {
                actions.regenerate = true;
            }
            if let Some(target) = target_inner {
                let used = ui.cursor().min.y - start_y;
                if used < target {
                    ui.add_space(target - used);
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn artwork_lane_gallery(
        &mut self,
        ui: &mut Ui,
        choices: &[BannerChoice],
        active_path: Option<&Path>,
        custom_active: bool,
        aspect: f32,
        id_namespace: &str,
        fixed_height: Option<f32>,
        profile_id: &str,
        empty_kind: &str,
    ) -> Option<String> {
        let ctx = ui.ctx().clone();
        let images = &mut self.images;
        let mut chosen = None;
        if choices.is_empty() {
            ui.label(
                RichText::new(format!(
                    "No {empty_kind} found in enabled mods or the game IWAD yet. Use \"Regenerate artwork\" to scan again."
                ))
                .font(theme::body(11.5))
                .color(TEXT_FAINT),
            );
            return None;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt((id_namespace, profile_id))
            .auto_shrink([false, true]);
        if let Some(height) = fixed_height {
            scroll = scroll.min_scrolled_height(height).max_height(height);
        } else {
            scroll = scroll.max_height(300.0);
        }
        scroll.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let gap = 8.0;
            let avail = ui.available_width();
            let cols = 3usize;
            let tile_w = ((avail - gap * (cols - 1) as f32) / cols as f32)
                .floor()
                .max(64.0);
            let thumb_h = (tile_w / aspect).round();
            for (row_index, row) in choices.chunks(cols).enumerate() {
                if row_index > 0 {
                    ui.add_space(8.0);
                }
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for choice in row {
                        let active = active_path == Some(choice.path.as_path());
                        let texture =
                            images.banner_thumb(&ctx, Some(choice.path.as_path()), &choice.id);
                        ui.push_id((id_namespace, choice.id.as_str()), |ui| {
                            ui.allocate_ui_with_layout(
                                vec2(tile_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(tile_w);
                                    let (rect, response) = ui
                                        .allocate_exact_size(vec2(tile_w, thumb_h), Sense::click());
                                    response.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::Role::Button,
                                            true,
                                            active,
                                            format!(
                                                "Use {} from {} ({})",
                                                choice.label, choice.source, choice.asset
                                            ),
                                        )
                                    });
                                    if response.hovered() {
                                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    }
                                    let focused = response.has_focus();
                                    let hovered = response.hovered() || focused;
                                    ui.painter().rect_filled(
                                        rect.expand(2.0),
                                        CornerRadius::same(R_MD),
                                        INPUT,
                                    );
                                    paint_cover(ui, rect, &texture, R_MD);
                                    let border = if active {
                                        Stroke::new(2.0, ACCENT_HOVER)
                                    } else if hovered {
                                        Stroke::new(1.4, alpha(ACCENT_HOVER, 175))
                                    } else {
                                        Stroke::new(1.0, BORDER)
                                    };
                                    ui.painter().rect_stroke(
                                        rect,
                                        CornerRadius::same(R_MD),
                                        border,
                                        StrokeKind::Inside,
                                    );
                                    if focused {
                                        paint_focus_ring(ui.painter(), rect, R_MD);
                                    }
                                    if active {
                                        let font = theme::semibold(7.5);
                                        let galley = ui.painter().layout_no_wrap(
                                            "ACTIVE".to_string(),
                                            font,
                                            HIGHLIGHT,
                                        );
                                        let badge = egui::Rect::from_min_size(
                                            pos2(rect.min.x + 4.0, rect.min.y + 4.0),
                                            vec2(galley.size().x + 7.0, galley.size().y + 4.0),
                                        );
                                        ui.painter().rect_filled(
                                            badge,
                                            CornerRadius::same(4),
                                            scrim(210),
                                        );
                                        ui.painter().rect_stroke(
                                            badge,
                                            CornerRadius::same(4),
                                            Stroke::new(1.0, alpha(ACCENT, 150)),
                                            StrokeKind::Inside,
                                        );
                                        ui.painter().galley(
                                            pos2(
                                                badge.center().x - galley.size().x / 2.0,
                                                badge.center().y - galley.size().y / 2.0 + 0.5,
                                            ),
                                            galley,
                                            HIGHLIGHT,
                                        );
                                    }
                                    let response = response.on_hover_text(format!(
                                        "Use \u{201c}{}\u{201d} from {} ({})",
                                        choice.label, choice.source, choice.asset
                                    ));
                                    if response.clicked() && (!active || custom_active) {
                                        chosen = Some(choice.id.clone());
                                    }
                                    ui.add_space(2.0);
                                    ui.add(
                                        Label::new(
                                            RichText::new(&choice.label)
                                                .font(theme::semibold(10.8))
                                                .color(if active { HIGHLIGHT } else { TEXT }),
                                        )
                                        .truncate(),
                                    );
                                    ui.add_space(1.0);
                                    ui.add(
                                        Label::new(
                                            RichText::new(format!(
                                                "{}  ·  {}",
                                                choice.asset, choice.source
                                            ))
                                            .font(theme::body(9.2))
                                            .color(TEXT_FAINT),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        });
                    }
                });
            }
        });
        chosen
    }
}

/// App-styled checklist row used for the per-context icon-background options.
fn artwork_check_row(ui: &mut Ui, checked: bool, label: &str) -> bool {
    let mut toggled = false;
    ui.horizontal_top(|ui| {
        let (rect, box_resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
        let enabled = ui.is_enabled();
        box_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, checked, label)
        });
        let hovered = box_resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let fill = if checked {
            ACCENT
        } else if hovered {
            ELEVATED
        } else {
            INPUT
        };
        let stroke_color = if checked {
            ACCENT_HOVER
        } else if hovered {
            BORDER_STRONG
        } else {
            BORDER
        };
        ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(5),
            Stroke::new(1.0, stroke_color),
            StrokeKind::Inside,
        );
        if box_resp.has_focus() {
            paint_focus_ring(ui.painter(), rect, 5);
        }
        if checked {
            paint_icon(
                ui.painter(),
                rect.shrink(3.0),
                Icon::Check,
                Color32::from_rgb(4, 17, 23),
            );
        }
        let width = (ui.available_width() - 2.0).max(120.0);
        let mut text_clicked = false;
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            let response = ui
                .add(
                    Label::new(RichText::new(label).font(theme::body(12.2)).color(TEXT))
                        .wrap()
                        .sense(Sense::click()),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            text_clicked = response.clicked();
        });
        if box_resp.clicked() || text_clicked {
            toggled = true;
        }
    });
    ui.add_space(5.0);
    toggled
}

// ── Small helpers shared by the detail cards ───────────────────────────────

fn detail_tab_button(ui: &mut Ui, tab: DetailTab, selected: bool) -> egui::Response {
    ui.add(
        Btn::new(tab.label())
            .icon(tab.icon())
            .height(36.0)
            .selected(selected)
            .kind(if selected {
                BtnKind::Primary
            } else {
                BtnKind::Ghost
            }),
    )
}

/// A labelled, wrapped monospace path.
fn backup_summary_row(ui: &mut Ui, title: &str, scope: &str, body: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
            Icon::Info,
            INFO,
        );
        let width = ui.available_width().max(120.0);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.label(RichText::new(title).font(theme::semibold(13.2)).color(TEXT));
            ui.add_space(1.0);
            ui.label(
                RichText::new(scope)
                    .font(theme::semibold(10.8))
                    .color(HIGHLIGHT),
            );
            ui.add_space(2.0);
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

/// One-line compact file path for lane cards; hover shows the full path.
fn compact_path_line(ui: &mut Ui, path: &Path) {
    let text = pretty_path(path);
    ui.add(
        Label::new(
            RichText::new(text.clone())
                .font(theme::mono(10.2))
                .color(TEXT_FAINT),
        )
        .truncate(),
    )
    .on_hover_text(text);
}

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

/// Map a drop gap in the rendered mod list (0..=len, before row `gap`) and the
/// dragged row index to the final index for remove-then-insert (`move_mod_to`).
/// Returns `None` for invalid inputs or when the drop would not move the mod.
fn loadout_drop_target(dragged: usize, gap: usize, len: usize) -> Option<usize> {
    if dragged >= len || gap > len {
        return None;
    }
    let target = if gap > dragged { gap - 1 } else { gap };
    (target != dragged).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadout_drop_target_maps_visual_gaps_to_final_indices() {
        // [A,B,C,D] gaps: 0 before A, 1 between A/B, 2 between B/C, 3 between
        // C/D, 4 after D.
        assert_eq!(loadout_drop_target(0, 0, 4), None);
        assert_eq!(loadout_drop_target(0, 1, 4), None);
        assert_eq!(loadout_drop_target(0, 2, 4), Some(1));
        assert_eq!(loadout_drop_target(0, 4, 4), Some(3));
        assert_eq!(loadout_drop_target(2, 0, 4), Some(0));
        assert_eq!(loadout_drop_target(2, 2, 4), None);
        assert_eq!(loadout_drop_target(2, 3, 4), None);
        assert_eq!(loadout_drop_target(2, 4, 4), Some(3));
        assert_eq!(loadout_drop_target(3, 3, 4), None);
        assert_eq!(loadout_drop_target(0, 2, 0), None);
        assert_eq!(loadout_drop_target(0, 5, 4), None);
    }
}
