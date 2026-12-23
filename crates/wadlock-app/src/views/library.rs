//! The library home screen: a "continue playing" spotlight, the profile grid
//! and quick actions.

use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, Label, Layout, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};

use wadlock_core::model::{LibrarySort, Profile};
use wadlock_core::util;

use crate::app::{OnboardingStep, View, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{
    Btn, BtnKind, Icon, IconBtn, R_LG, R_MD, callout, card_frame, h1, paint_cover, paint_icon,
};

const SORTS: [(LibrarySort, &str); 3] = [
    (LibrarySort::RecentlyPlayed, "Recently played"),
    (LibrarySort::Title, "A–Z"),
    (LibrarySort::RecentlyAdded, "Recently added"),
];

impl WadlockApp {
    pub(crate) fn library_view(&mut self, ui: &mut Ui) {
        page_scroll(ui, "library-scroll", |ui| {
            self.library_header(ui);
            ui.add_space(16.0);

            let mut profiles = self.state.profiles.clone();
            sort_profiles(&mut profiles, self.state.ui.sort);
            let query = self.ui.search.trim().to_lowercase();
            let filtering = !query.is_empty();

            let filtered: Vec<Profile> = if filtering {
                profiles
                    .iter()
                    .filter(|p| {
                        let hay = format!("{} {} {}", p.title, p.description, p.tags.join(" "))
                            .to_lowercase();
                        hay.contains(&query)
                    })
                    .cloned()
                    .collect()
            } else {
                profiles.clone()
            };

            if profiles.is_empty() {
                self.library_empty(ui);
                return;
            }

            // Engine reminder when profiles exist but no engine resolves.
            if !filtering && !self.engine.ready() {
                let detail = match &self.engine.resolved {
                    Err(err) => err.clone(),
                    Ok(_) => String::new(),
                };
                callout(
                    ui,
                    WARNING,
                    Icon::Warning,
                    "UZDoom isn't set up yet",
                    &format!(
                        "Profiles can be edited and saved, but they cannot launch until an engine is available. {detail}"
                    ),
                );
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(Btn::new("Set up engine").small().icon(Icon::ArrowRight))
                        .clicked()
                    {
                        self.go(View::Engine);
                    }
                });
                ui.add_space(14.0);
            }

            let hero: Option<Profile> = if filtering {
                None
            } else {
                self.state
                    .ui
                    .selected_profile
                    .as_deref()
                    .and_then(|id| profiles.iter().find(|p| p.id == id).cloned())
                    .or_else(|| profiles.first().cloned())
            };

            if let Some(hero) = &hero {
                self.library_hero(ui, hero);
                ui.add_space(24.0);
            }

            // Grid header ──────────────────────────────────────────────────
            ui.horizontal(|ui| {
                if filtering {
                    ui.label(
                        RichText::new("Search results".to_string())
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} match{} for \u{201c}{}\u{201d}",
                            filtered.len(),
                            if filtered.len() == 1 { "" } else { "es" },
                            self.ui.search.trim()
                        ))
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(Btn::ghost("Clear search").small()).clicked() {
                            self.ui.search.clear();
                        }
                    });
                } else {
                    ui.label(
                        RichText::new("All profiles")
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!(
                            "{} profile{}",
                            profiles.len(),
                            if profiles.len() == 1 { "" } else { "s" }
                        ))
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let current = self.state.ui.sort;
                        for (sort, label) in SORTS.iter().rev() {
                            let selected = current == *sort;
                            if ui
                                .add(Btn::new(*label).small().height(28.0).kind(if selected {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Secondary
                                }))
                                .clicked()
                                && !selected
                            {
                                self.state.ui.sort = *sort;
                                self.dirty();
                            }
                        }
                        ui.label(
                            RichText::new("SORT")
                                .font(theme::semibold(10.5))
                                .color(TEXT_FAINT),
                        );
                    });
                }
            });
            ui.add_space(12.0);

            if filtering {
                if filtered.is_empty() {
                    empty_hint(
                        ui,
                        Icon::Search,
                        "No profiles match your search",
                        "Try a shorter word, or clear the search to see every profile in your library.",
                    );
                    return;
                }
                self.profile_grid(ui, &filtered, None);
                return;
            }

            // All profiles except the spotlight one, plus quick-action tiles.
            let rest: Vec<Profile> = filtered
                .iter()
                .filter(|p| hero.as_ref().map(|h| h.id != p.id).unwrap_or(true))
                .cloned()
                .collect();
            let mut items: Vec<GridItem> = rest
                .iter()
                .cloned()
                .map(|p| GridItem::Profile(Box::new(p)))
                .collect();
            items.push(GridItem::NewProfile);
            if rest.is_empty() {
                items.push(GridItem::EngineSetup);
            }
            self.render_grid(ui, &items);
            ui.add_space(6.0);
        });
    }

    fn library_header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                h1(ui, "Library");
                ui.add_space(-2.0);
                let mods: usize = self.state.profiles.iter().map(|p| p.mods.len()).sum();
                ui.label(
                    RichText::new(format!(
                        "{} profile{}  ·  {} game WAD{}  ·  {} mod file{} in profiles",
                        self.state.profiles.len(),
                        if self.state.profiles.len() == 1 {
                            ""
                        } else {
                            "s"
                        },
                        self.state.iwads.len(),
                        if self.state.iwads.len() == 1 { "" } else { "s" },
                        mods,
                        if mods == 1 { "" } else { "s" }
                    ))
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Btn::primary("New profile")
                            .icon(Icon::Plus)
                            .height(38.0)
                            .width(150.0),
                    )
                    .clicked()
                {
                    self.start_new_profile();
                }
                ui.add_space(4.0);
                let search_id = egui::Id::unique("wadlock-library-search");
                let focused = ui.memory(|memory| memory.has_focus(search_id));
                let field_w = if self.ui.search.is_empty() {
                    220.0
                } else {
                    251.0
                };
                egui::Frame::new()
                    .fill(if focused { alpha(ACCENT, 18) } else { INPUT })
                    .stroke(Stroke::new(
                        if focused { 1.5 } else { 1.0 },
                        if focused { ACCENT } else { BORDER },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(field_w);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                            paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                            let response = ui.add(
                                egui::TextEdit::singleline(&mut self.ui.search)
                                    .id(search_id)
                                    .frame(egui::Frame::NONE)
                                    .align(Align2::LEFT_CENTER)
                                    .hint_text(RichText::new("Search profiles").color(TEXT_FAINT))
                                    .font(theme::body(14.0))
                                    .desired_width(178.0)
                                    .margin(egui::Margin::symmetric(2, 0)),
                            );
                            if response.has_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Escape))
                            {
                                self.ui.search.clear();
                            }
                            if !self.ui.search.is_empty()
                                && ui
                                    .add(IconBtn::ghost(Icon::Close).size(24.0).icon_scale(0.38))
                                    .on_hover_text("Clear search (Esc)")
                                    .clicked()
                            {
                                self.ui.search.clear();
                            }
                        });
                    });
            });
        });
    }

    fn library_empty(&mut self, ui: &mut Ui) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(28.0);
                let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(76.0), Sense::hover());
                crate::widgets::paint_logo(ui.painter(), logo_rect);

                ui.add_space(16.0);
                ui.label(
                    RichText::new("Your library is empty")
                        .font(theme::display_bold(32.0))
                        .color(TEXT),
                );
                ui.add_space(6.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "A profile is one way to play: a game WAD (IWAD), an ordered list of mods, its own settings, saves and optional desktop shortcut.",
                        )
                        .font(theme::body(14.5))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    let total = ui.available_width();
                    let row_w = 372.0_f32.min(total);
                    ui.add_space(((total - row_w) / 2.0).max(0.0));
                    if ui
                        .add(
                            Btn::primary("Walk through setup")
                                .icon(Icon::ArrowRight)
                                .large()
                                .width(176.0),
                        )
                        .clicked()
                    {
                        self.state.first_run_complete = false;
                        self.ui.onboarding.step = OnboardingStep::Welcome;
                        self.dirty();
                        self.save_now();
                    }
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Btn::new("Create a profile")
                                .icon(Icon::Plus)
                                .large()
                                .width(176.0),
                        )
                        .clicked()
                    {
                        self.start_new_profile();
                    }
                });
                ui.add_space(12.0);
                ui.label(
                    RichText::new("No engine or game WADs yet? Setup can download Freedoom and UZDoom for you.")
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(26.0);
            });
        });
    }

    fn library_hero(&mut self, ui: &mut Ui, profile: &Profile) {
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 1.0);
        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No IWAD selected".to_owned());
        let enabled_mods = profile.mods.iter().filter(|m| m.enabled).count();

        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(18))
            .inner_margin(egui::Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let avail = ui.available_width();
                let banner_w = (avail * 0.47).clamp(330.0, 560.0);
                let hero_h = (banner_w * 9.0 / 16.0).max(240.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 22.0;

                    // Banner ─────────────────────────────────────────────────
                    let (banner_rect, banner_resp) =
                        ui.allocate_exact_size(vec2(banner_w, hero_h), Sense::click());
                    if banner_resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    paint_cover(ui, banner_rect, &banner_tex, R_MD);
                    let painter = ui.painter();
                    // Bottom-left status pill.
                    let pill_text = if profile.last_played.is_some() {
                        "CONTINUE PLAYING"
                    } else {
                        "READY TO PLAY"
                    };
                    let pill_font = theme::semibold(10.5);
                    let galley = painter.layout_no_wrap(pill_text.to_owned(), pill_font, ON_ACCENT);
                    let pill_rect = egui::Rect::from_min_size(
                        pos2(banner_rect.min.x + 12.0, banner_rect.max.y - 34.0),
                        vec2(galley.size().x + 20.0, 23.0),
                    );
                    painter.rect_filled(pill_rect, CornerRadius::same(7), alpha(ACCENT, 235));
                    painter.galley(
                        pos2(
                            pill_rect.min.x + 10.0,
                            pill_rect.center().y - galley.size().y / 2.0,
                        ),
                        galley,
                        ON_ACCENT,
                    );
                    if banner_resp.hovered() || banner_resp.has_focus() {
                        painter.rect_stroke(
                            banner_rect,
                            CornerRadius::same(R_MD),
                            Stroke::new(1.5, alpha(ACCENT_HOVER, 200)),
                            StrokeKind::Inside,
                        );
                    }

                    // Details column ─────────────────────────────────────────
                    let info_w = ui.available_width().max(200.0);
                    ui.allocate_ui_with_layout(
                        vec2(info_w, hero_h),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(info_w);
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(if profile.last_played.is_some() {
                                    "CONTINUE PLAYING"
                                } else {
                                    "READY TO PLAY"
                                })
                                .font(theme::semibold(11.0))
                                .color(ACCENT_HOVER),
                            );
                            ui.add_space(3.0);
                            ui.add(
                                Label::new(
                                    RichText::new(&profile.title)
                                        .font(theme::display_bold(33.0))
                                        .color(TEXT),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "Last played {}  ·  {} mod{} loaded  ·  {}",
                                        util::relative_time(profile.last_played),
                                        enabled_mods,
                                        if enabled_mods == 1 { "" } else { "s" },
                                        iwad_name
                                    ))
                                    .font(theme::body(13.0))
                                    .color(TEXT_FAINT),
                                )
                                .wrap(),
                            );
                            ui.add_space(10.0);
                            let description = if profile.description.trim().is_empty() {
                                "No description yet. Open the profile to add one."
                            } else {
                                profile.description.trim()
                            };
                            ui.add(
                                Label::new(
                                    RichText::new(util::truncate_chars(description, 170))
                                        .font(theme::body(14.0))
                                        .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if ui
                                        .add(
                                            Btn::primary("Play")
                                                .icon(Icon::Play)
                                                .large()
                                                .width(148.0),
                                        )
                                        .clicked()
                                    {
                                        self.play_profile(&profile.id);
                                    }
                                    if ui
                                        .add(
                                            Btn::new("Details")
                                                .icon(Icon::ArrowRight)
                                                .large()
                                                .width(124.0),
                                        )
                                        .clicked()
                                    {
                                        self.go_profile(&profile.id);
                                    }
                                    let fav_icon = if profile.favorite {
                                        Icon::StarFilled
                                    } else {
                                        Icon::Star
                                    };
                                    let fav = ui
                                        .add(IconBtn::new(fav_icon).size(46.0).icon_scale(0.5))
                                        .on_hover_text(if profile.favorite {
                                            "Remove from favourites"
                                        } else {
                                            "Mark as favourite"
                                        });
                                    if fav.clicked() {
                                        self.toggle_favorite(&profile.id);
                                    }
                                });
                            });
                        },
                    );

                    if banner_resp.clicked() {
                        self.go_profile(&profile.id);
                    }
                });
            });
    }

    fn profile_grid(&mut self, ui: &mut Ui, profiles: &[Profile], extra: Option<GridItem>) {
        let mut items: Vec<GridItem> = profiles
            .iter()
            .cloned()
            .map(|p| GridItem::Profile(Box::new(p)))
            .collect();
        if let Some(extra) = extra {
            items.push(extra);
        }
        self.render_grid(ui, &items);
    }

    fn render_grid(&mut self, ui: &mut Ui, items: &[GridItem]) {
        let gap = 18.0;
        let avail = ui.available_width();
        let cols = (((avail + gap) / (250.0 + gap)).floor() as usize).max(1);
        let card_w =
            ((avail - gap * (cols.saturating_sub(1)) as f32) / cols as f32 - 1.0).max(180.0);
        for chunk in items.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for item in chunk {
                    match item {
                        GridItem::Profile(profile) => self.profile_card(ui, profile, card_w),
                        GridItem::NewProfile => {
                            if action_tile(
                                ui,
                                "New profile",
                                "Another IWAD and its own mod list",
                                Icon::Plus,
                                card_w,
                                "new-profile",
                            )
                            .clicked()
                            {
                                self.start_new_profile();
                            }
                        }
                        GridItem::EngineSetup => {
                            if action_tile(
                                ui,
                                "Engine & WADs",
                                "Install UZDoom, Freedoom and import mods",
                                Icon::Download,
                                card_w,
                                "engine-setup",
                            )
                            .clicked()
                            {
                                self.go(View::Engine);
                            }
                        }
                    }
                }
            });
            ui.add_space(gap);
        }
    }

    fn profile_card(&mut self, ui: &mut Ui, profile: &Profile, width: f32) {
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 1.0);
        let icon_tex = self.images.icon(&ctx, profile.icon.as_deref(), &profile.id);

        let img_h = (width * 9.0 / 16.0).round();
        let info_h = 72.0;
        let card_h = img_h + info_h;

        let (rect, _) = ui.allocate_exact_size(vec2(width, card_h), Sense::hover());
        let image_rect = egui::Rect::from_min_size(rect.min, vec2(width, img_h));
        let play_center = pos2(image_rect.max.x - 30.0, image_rect.max.y - 30.0);
        let play_rect = egui::Rect::from_center_size(play_center, Vec2::splat(36.0));
        let star_center = pos2(image_rect.max.x - 25.0, image_rect.min.y + 25.0);
        let star_rect = egui::Rect::from_center_size(star_center, Vec2::splat(30.0));

        let card_resp = ui.interact(
            rect,
            ui.make_persistent_id(("profile-card", profile.id.as_str())),
            Sense::click(),
        );
        let play_resp = ui
            .interact(
                play_rect,
                ui.make_persistent_id(("profile-play", profile.id.as_str())),
                Sense::click(),
            )
            .on_hover_text("Launch this profile now");
        let star_resp = ui
            .interact(
                star_rect,
                ui.make_persistent_id(("profile-star", profile.id.as_str())),
                Sense::click(),
            )
            .on_hover_text(if profile.favorite {
                "Remove from favourites"
            } else {
                "Mark as favourite"
            });

        let play_hovered = play_resp.hovered();
        let star_hovered = star_resp.hovered();
        let hovered = card_resp.hovered() || play_hovered || star_hovered || card_resp.has_focus();
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        let painter = ui.painter_at(rect.expand(1.0));
        let corner = CornerRadius::same(R_LG);
        let focused = card_resp.has_focus();
        painter.rect(
            rect,
            corner,
            if hovered { CARD_HOVER } else { CARD },
            Stroke::new(
                if focused { 2.0 } else { 1.0 },
                if focused {
                    HIGHLIGHT
                } else if hovered {
                    alpha(ACCENT, 130)
                } else {
                    BORDER
                },
            ),
            StrokeKind::Inside,
        );

        let top_only = CornerRadius {
            nw: R_LG,
            ne: R_LG,
            sw: 0,
            se: 0,
        };
        paint_cover(ui, image_rect, &banner_tex, top_only);

        // Favourite star.
        painter.circle_filled(
            star_center,
            15.0,
            scrim(if star_hovered { 215 } else { 150 }),
        );
        if star_hovered {
            painter.circle_stroke(star_center, 14.5, Stroke::new(1.0, alpha(HIGHLIGHT, 170)));
        }
        paint_icon(
            &painter,
            egui::Rect::from_center_size(star_center, Vec2::splat(15.0)),
            if profile.favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            },
            if profile.favorite {
                HIGHLIGHT
            } else {
                alpha(TEXT, 225)
            },
        );

        // Play button.
        painter.circle_filled(
            play_center,
            if play_hovered { 19.0 } else { 18.0 },
            if play_hovered { ACCENT } else { scrim(190) },
        );
        painter.circle_stroke(
            play_center,
            if play_hovered { 18.5 } else { 17.5 },
            Stroke::new(
                1.0,
                if play_hovered {
                    alpha(ON_ACCENT, 120)
                } else {
                    alpha(TEXT, 80)
                },
            ),
        );
        // Icon::Play's triangle spans x = 0.30..0.84 inside its box (centre
        // 0.57), so shift the 14 px box 1 px left to centre the triangle in
        // the circle instead of pushing it to the right.
        paint_icon(
            &painter,
            egui::Rect::from_center_size(play_center - vec2(1.0, 0.0), Vec2::splat(14.0)),
            Icon::Play,
            if play_hovered { ON_ACCENT } else { TEXT },
        );

        // Info strip.
        let icon_rect = egui::Rect::from_min_size(
            pos2(rect.min.x + 12.0, image_rect.max.y + 12.0),
            Vec2::splat(32.0),
        );
        paint_cover(ui, icon_rect, &icon_tex, 8);

        let max_chars = (((width - 52.0 - 12.0) / 7.6).floor() as usize).max(8);
        let title = util::truncate_chars(&profile.title, max_chars);
        painter.text(
            pos2(rect.min.x + 52.0, image_rect.max.y + 10.0),
            Align2::LEFT_TOP,
            title,
            theme::semibold(15.5),
            TEXT,
        );
        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No IWAD".to_owned());
        let enabled = profile.mods.iter().filter(|m| m.enabled).count();
        let meta_max = (((width - 64.0) / 6.3).floor() as usize).max(8);
        let meta = util::truncate_chars(
            &format!(
                "{}  ·  {} mod{}",
                iwad_name,
                enabled,
                if enabled == 1 { "" } else { "s" }
            ),
            meta_max,
        );
        painter.text(
            pos2(rect.min.x + 52.0, image_rect.max.y + 33.0),
            Align2::LEFT_TOP,
            meta,
            theme::body(12.5),
            TEXT_FAINT,
        );

        if star_resp.clicked() {
            self.toggle_favorite(&profile.id);
        }
        if play_resp.clicked() {
            self.play_profile(&profile.id);
        } else if card_resp.clicked() {
            self.go_profile(&profile.id);
        }
    }
}

enum GridItem {
    Profile(Box<Profile>),
    NewProfile,
    EngineSetup,
}

/// A card-sized quick action tile with dashed-ish styling.
fn action_tile(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    icon: Icon,
    width: f32,
    salt: &str,
) -> egui::Response {
    let img_h = (width * 9.0 / 16.0).round();
    let height = img_h + 72.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("action-tile", salt)),
        Sense::click(),
    );
    let hovered = resp.hovered() || resp.has_focus();
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(rect.expand(1.0));
    let corner = CornerRadius::same(R_LG);
    let focused = resp.has_focus();
    painter.rect(
        rect,
        corner,
        if hovered {
            CARD_HOVER
        } else {
            alpha(CARD, 140)
        },
        Stroke::new(
            if focused { 2.0 } else { 1.0 },
            if focused {
                HIGHLIGHT
            } else if hovered {
                alpha(ACCENT, 140)
            } else {
                alpha(BORDER, 220)
            },
        ),
        StrokeKind::Inside,
    );
    let center = rect.center();
    let icon_center = pos2(center.x, center.y - 22.0);
    painter.circle_filled(
        icon_center,
        22.0,
        alpha(ACCENT, if hovered { 46 } else { 30 }),
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(icon_center, Vec2::splat(19.0)),
        icon,
        if hovered { ACCENT_HOVER } else { ACCENT },
    );
    painter.text(
        pos2(center.x, center.y + 14.0),
        Align2::CENTER_TOP,
        title,
        theme::semibold(15.5),
        if hovered { TEXT } else { TEXT_MUTED },
    );
    let sub_max = (((width - 28.0) / 6.4).floor() as usize).max(10);
    painter.text(
        pos2(center.x, center.y + 36.0),
        Align2::CENTER_TOP,
        util::truncate_chars(subtitle, sub_max),
        theme::body(12.0),
        TEXT_FAINT,
    );
    resp
}

fn empty_hint(ui: &mut Ui, icon: Icon, title: &str, body: &str) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(26.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
            paint_icon(ui.painter(), rect, icon, TEXT_FAINT);
            ui.add_space(10.0);
            ui.label(RichText::new(title).font(theme::semibold(17.0)).color(TEXT));
            ui.add_space(3.0);
            ui.add(
                Label::new(
                    RichText::new(body)
                        .font(theme::body(13.5))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(26.0);
        });
    });
}

fn sort_profiles(profiles: &mut [Profile], sort: LibrarySort) {
    match sort {
        LibrarySort::Title => profiles.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        }),
        LibrarySort::RecentlyAdded => profiles.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        }),
        LibrarySort::RecentlyPlayed => profiles.sort_by(|a, b| {
            b.last_played
                .unwrap_or(0)
                .cmp(&a.last_played.unwrap_or(0))
                .then_with(|| b.favorite.cmp(&a.favorite))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        }),
    }
}
