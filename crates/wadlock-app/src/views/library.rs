//! The library home screen: a "continue playing" spotlight, the profile grid
//! and quick actions.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, Label, Layout, RichText, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2,
};

use wadlock_core::library;
use wadlock_core::model::{AppState, LibrarySort, Profile};
use wadlock_core::paths::AppPaths;
use wadlock_core::util;

use crate::app::{OnboardingStep, View, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, R_LG, callout, card_frame, h1, paint_bottom_scrim,
    paint_cover, paint_icon, paint_play_triangle,
};

const SORTS: [(LibrarySort, &str); 3] = [
    (LibrarySort::RecentlyPlayed, "Recently played"),
    (LibrarySort::Title, "A–Z"),
    (LibrarySort::RecentlyAdded, "Recently added"),
];

/// Minimum target width for profile cards controlled by the Library slider.
const CARD_WIDTH_MIN: f32 = 190.0;
const CARD_WIDTH_MAX: f32 = 460.0;

/// Small owned view model for library/sidebar rows. Avoids deep-cloning full
/// profiles (mods, banner choices, keymaps, overrides) on every frame.
#[derive(Clone)]
struct ProfileViewData {
    id: String,
    title: String,
    title_lower: String,
    description: String,
    description_lower: String,
    tags: Vec<String>,
    tags_lower: Vec<String>,
    banner: Option<PathBuf>,
    background: Option<PathBuf>,
    icon: Option<PathBuf>,
    favorite: bool,
    last_played: Option<u64>,
    created_at: u64,
    enabled_mods: usize,
    iwad_name: String,
    playtime_secs: u64,
    running: bool,
}

pub(crate) struct LibraryViewSnapshot {
    entries: Vec<ProfileViewData>,
    all_tags: Vec<String>,
    favorite_count: usize,
    /// Cached filtered index list for the current search/filter key so
    /// repaints, hover, sorting controls and sidebar animation frames do not
    /// re-run string matching/case-insensitive tag matching over every profile.
    filter_cache: Mutex<Option<(LibraryFilterKey, Arc<Vec<usize>>)>>,
}

#[derive(Clone, PartialEq, Eq)]
struct LibraryFilterKey {
    query: String,
    favorites_only: bool,
    tag: Option<String>,
}

impl LibraryViewSnapshot {
    fn filtered_indices(
        &self,
        query: String,
        favorites_only: bool,
        tag: Option<String>,
    ) -> Arc<Vec<usize>> {
        let key = LibraryFilterKey {
            query,
            favorites_only,
            tag,
        };
        if let Some((cached, indices)) = self
            .filter_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            && *cached == key
        {
            return Arc::clone(indices);
        }
        let indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, profile)| {
                (!key.favorites_only || profile.favorite)
                    && key.tag.as_ref().is_none_or(|tag| {
                        profile
                            .tags
                            .iter()
                            .any(|candidate| candidate.eq_ignore_ascii_case(tag))
                    })
                    && profile.matches_search(&key.query)
            })
            .map(|(index, _)| index)
            .collect();
        let indices = Arc::new(indices);
        *self
            .filter_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some((key, Arc::clone(&indices)));
        indices
    }
}

fn latest_played_visible_position(entries: &[ProfileViewData], indices: &[usize]) -> Option<usize> {
    indices
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            let a = &entries[**a];
            let b = &entries[**b];
            a.last_played
                .cmp(&b.last_played)
                .then_with(|| b.id.cmp(&a.id))
        })
        .filter(|(_, index)| entries[**index].last_played.is_some())
        .map(|(position, _)| position)
}

fn library_snapshot_fingerprint(state: &AppState, running_key: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    let sort = match state.ui.sort {
        LibrarySort::RecentlyPlayed => 0u8,
        LibrarySort::Title => 1,
        LibrarySort::RecentlyAdded => 2,
    };
    sort.hash(&mut hasher);
    running_key.hash(&mut hasher);
    for profile in &state.profiles {
        profile.id.hash(&mut hasher);
        profile.title.hash(&mut hasher);
        profile.description.hash(&mut hasher);
        profile.tags.hash(&mut hasher);
        profile.banner.hash(&mut hasher);
        profile.background.hash(&mut hasher);
        profile.icon.hash(&mut hasher);
        profile.icon_auto.hash(&mut hasher);
        profile.icon_bg_profile_card.hash(&mut hasher);
        profile.favorite.hash(&mut hasher);
        profile.last_played.hash(&mut hasher);
        profile.created_at.hash(&mut hasher);
        profile.playtime_secs.hash(&mut hasher);
        profile.iwad_id.hash(&mut hasher);
        profile
            .mods
            .iter()
            .filter(|entry| entry.enabled)
            .count()
            .hash(&mut hasher);
        if let Some(name) = profile
            .iwad_id
            .as_deref()
            .and_then(|id| state.iwad(id))
            .map(|iwad| &iwad.name)
        {
            name.hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl ProfileViewData {
    fn new(profile: &Profile, state: &AppState, paths: &AppPaths, running: bool) -> Self {
        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| state.iwad(id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No game IWAD selected".to_owned());
        Self {
            id: profile.id.clone(),
            title: profile.title.clone(),
            title_lower: profile.title.to_lowercase(),
            description: profile.description.clone(),
            description_lower: profile.description.to_lowercase(),
            tags: profile.tags.clone(),
            tags_lower: profile.tags.iter().map(|tag| tag.to_lowercase()).collect(),
            banner: profile.banner.clone(),
            background: profile.background.clone(),
            icon: library::profile_icon_path(paths, profile, profile.icon_bg_profile_card),
            favorite: profile.favorite,
            last_played: profile.last_played,
            created_at: profile.created_at,
            enabled_mods: profile.mods.iter().filter(|m| m.enabled).count(),
            iwad_name,
            playtime_secs: profile.playtime_secs,
            running,
        }
    }

    fn matches_search(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        self.title_lower.contains(query_lower)
            || self.description_lower.contains(query_lower)
            || self.tags_lower.iter().any(|tag| tag.contains(query_lower))
    }

    fn cmp_for(&self, other: &Self, sort: LibrarySort) -> Ordering {
        match sort {
            LibrarySort::Title => self
                .title_lower
                .cmp(&other.title_lower)
                .then_with(|| self.id.cmp(&other.id)),
            LibrarySort::RecentlyAdded => other
                .created_at
                .cmp(&self.created_at)
                .then_with(|| self.title_lower.cmp(&other.title_lower)),
            LibrarySort::RecentlyPlayed => other
                .last_played
                .unwrap_or(0)
                .cmp(&self.last_played.unwrap_or(0))
                .then_with(|| other.favorite.cmp(&self.favorite))
                .then_with(|| self.title_lower.cmp(&other.title_lower)),
        }
    }
}

/// Section heading used inline with tall controls. Barlow Condensed's line box
/// leaves extra space beneath the ink, so nudge the glyphs up to sit optically
/// centred against the buttons/combos in the same row.
fn centered_section_heading(ui: &mut Ui, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::display(21.0), TEXT);
    let size = galley.size();
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), text));
    ui.painter()
        .galley(pos2(rect.left(), rect.top() - 3.0), galley, TEXT);
}

impl WadlockApp {
    fn library_snapshot(&mut self) -> std::sync::Arc<LibraryViewSnapshot> {
        let running_key = self.active_games_running_key();
        if let Some((revision, cached_running, _, snapshot)) = &self.library_snapshot_cache
            && *revision == self.state_revision
            && *cached_running == running_key
        {
            return std::sync::Arc::clone(snapshot);
        }
        let fingerprint = library_snapshot_fingerprint(&self.state, running_key);
        if let Some((_, cached_running, cached_fingerprint, snapshot)) =
            &self.library_snapshot_cache
            && *cached_running == running_key
            && *cached_fingerprint == fingerprint
        {
            let snapshot = std::sync::Arc::clone(snapshot);
            self.library_snapshot_cache = Some((
                self.state_revision,
                running_key,
                fingerprint,
                std::sync::Arc::clone(&snapshot),
            ));
            return snapshot;
        }
        let sort = self.state.ui.sort;
        let mut entries: Vec<ProfileViewData> = self
            .state
            .profiles
            .iter()
            .map(|profile| {
                ProfileViewData::new(
                    profile,
                    &self.state,
                    &self.paths,
                    self.is_profile_running(&profile.id),
                )
            })
            .collect();
        entries.sort_by(|a, b| a.cmp_for(b, sort));
        let all_tags: Vec<String> = entries
            .iter()
            .flat_map(|profile| profile.tags.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let favorite_count = entries.iter().filter(|profile| profile.favorite).count();
        let snapshot = std::sync::Arc::new(LibraryViewSnapshot {
            entries,
            all_tags,
            favorite_count,
            filter_cache: Mutex::new(None),
        });
        self.library_snapshot_cache = Some((
            self.state_revision,
            running_key,
            fingerprint,
            std::sync::Arc::clone(&snapshot),
        ));
        snapshot
    }

    pub(crate) fn library_view(&mut self, ui: &mut Ui) {
        page_scroll(ui, "library-scroll", |ui| {
            self.library_header(ui);
            ui.add_space(16.0);

            let snapshot = self.library_snapshot();
            let total_profiles = snapshot.entries.len();
            if total_profiles == 0 {
                self.library_empty(ui);
                return;
            }
            let selected_id = self.state.ui.selected_profile.clone();
            if self.ui.library_tag_filter.as_ref().is_some_and(|tag| {
                !snapshot
                    .all_tags
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(tag))
            }) {
                self.ui.library_tag_filter = None;
            }
            let favorite_count = snapshot.favorite_count;
            let favorites_only = self.ui.library_favorites_only;
            let tag_filter = self.ui.library_tag_filter.clone();
            let query = self.ui.search.trim().to_lowercase();
            let filtering = !query.is_empty() || favorites_only || tag_filter.is_some();
            let indices =
                snapshot.filtered_indices(query.clone(), favorites_only, tag_filter.clone());

            // Engine reminder when profiles exist but no engine resolves.
            if !filtering && !self.engine.ready() && !self.engine_probing {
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

            let hero_index = if filtering || indices.is_empty() {
                None
            } else {
                let position = latest_played_visible_position(&snapshot.entries, &indices)
                    .or_else(|| {
                        selected_id.as_deref().and_then(|id| {
                            indices
                                .iter()
                                .position(|&index| snapshot.entries[index].id == id)
                        })
                    })
                    .unwrap_or(0);
                indices.get(position).copied()
            };
            let hero: Option<&ProfileViewData> = hero_index.map(|index| &snapshot.entries[index]);

            if let Some(hero) = hero {
                self.library_hero(ui, hero);
                ui.add_space(24.0);
            }

            // Grid header ──────────────────────────────────────────────────
            let grid_w = ui.available_width();
            ui.horizontal(|ui| {
                let title = if !query.is_empty() {
                    "Search results"
                } else if filtering {
                    "Filtered profiles"
                } else {
                    "All profiles"
                };
                centered_section_heading(ui, title);
                ui.add_space(2.0);
                let count = if filtering {
                    indices.len()
                } else {
                    total_profiles
                };
                let subtitle = if !query.is_empty() {
                    format!(
                        "{} match{} for \u{201c}{}\u{201d}",
                        count,
                        if count == 1 { "" } else { "es" },
                        self.ui.search.trim()
                    )
                } else {
                    format!("{} profile{}", count, if count == 1 { "" } else { "s" })
                };
                ui.label(
                    RichText::new(subtitle)
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                );
                if grid_w >= 980.0 {
                    self.library_filter_controls(ui, favorite_count, &snapshot.all_tags);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.library_sort_controls(ui, filtering);
                    });
                }
            });
            if grid_w < 980.0 {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    self.library_filter_controls(ui, favorite_count, &snapshot.all_tags);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.library_sort_controls(ui, filtering);
                    });
                });
            }
            ui.add_space(12.0);

            if filtering {
                if indices.is_empty() {
                    empty_hint(
                        ui,
                        Icon::Search,
                        "No profiles match your filters",
                        "Try a different search or tag, or clear the filters to see every profile.",
                    );
                    return;
                }
                self.render_grid(ui, &snapshot.entries, &indices, &[]);
                return;
            }

            // All profiles (including the spotlight profile) plus quick-action tiles.
            let only_spotlight = indices.len() <= 1;
            let extras: &[GridAction] = if only_spotlight {
                &[GridAction::NewProfile, GridAction::EngineSetup]
            } else {
                &[GridAction::NewProfile]
            };
            self.render_grid(ui, &snapshot.entries, &indices, extras);
            ui.add_space(6.0);
        });
    }

    fn library_sort_controls(&mut self, ui: &mut Ui, filtering: bool) {
        if filtering {
            if ui.add(Btn::ghost("Clear filters").small()).clicked() {
                self.ui.search.clear();
                self.ui.library_favorites_only = false;
                self.ui.library_tag_filter = None;
            }
            ui.add_space(6.0);
            let (divider, _) = ui.allocate_exact_size(vec2(1.0, 18.0), Sense::hover());
            ui.painter().rect_filled(divider, 0, alpha(BORDER, 180));
            ui.add_space(2.0);
            self.card_size_slider(ui);
        } else {
            let current = self.state.ui.sort;
            for (sort, label) in SORTS.iter().rev() {
                let selected = current == *sort;
                if ui
                    .add(
                        Btn::new(*label)
                            .small()
                            .height(28.0)
                            .selected(selected)
                            .kind(if selected {
                                BtnKind::Primary
                            } else {
                                BtnKind::Secondary
                            }),
                    )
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
            ui.add_space(6.0);
            let (divider, _) = ui.allocate_exact_size(vec2(1.0, 18.0), Sense::hover());
            ui.painter().rect_filled(divider, 0, alpha(BORDER, 180));
            ui.add_space(2.0);
            self.card_size_slider(ui);
        }
    }

    fn library_filter_controls(&mut self, ui: &mut Ui, favorite_count: usize, all_tags: &[String]) {
        ui.add_space(8.0);
        let favorites_selected = self.ui.library_favorites_only;
        if ui
            .add(
                Btn::new(format!("Favourites ({favorite_count})"))
                    .icon(if favorites_selected {
                        Icon::StarFilled
                    } else {
                        Icon::Star
                    })
                    .small()
                    .height(28.0)
                    .selected(favorites_selected)
                    .kind(if favorites_selected {
                        BtnKind::Primary
                    } else {
                        BtnKind::Secondary
                    }),
            )
            .on_hover_text("Show favourites only")
            .clicked()
        {
            self.ui.library_favorites_only = !favorites_selected;
        }
        let selected_tag = self.ui.library_tag_filter.clone();
        widgets::Select::new(
            egui::Id::unique("library-tag-filter"),
            selected_tag.as_deref().unwrap_or("All tags"),
        )
        .font(theme::medium(12.5))
        .text_color(if selected_tag.is_some() {
            HIGHLIGHT
        } else {
            TEXT_MUTED
        })
        .width(126.0)
        .menu_width(220.0)
        .show(ui, |ui| {
            if widgets::combo_option(ui, "All tags", selected_tag.is_none()).clicked() {
                self.ui.library_tag_filter = None;
            }
            for tag in all_tags {
                let selected = selected_tag
                    .as_deref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(tag));
                if widgets::combo_option(ui, tag, selected).clicked() {
                    self.ui.library_tag_filter = Some(tag.clone());
                }
            }
        });
    }

    /// Compact persisted slider in the grid header controlling the minimum
    /// profile-card width. The actual card width stretches to fill each row.
    fn card_size_slider(&mut self, ui: &mut Ui) {
        let mut value = self
            .state
            .ui
            .card_width
            .clamp(CARD_WIDTH_MIN, CARD_WIDTH_MAX);
        let response = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                ui.spacing_mut().slider_width = 92.0;
                // The parent header uses a right-to-left layout, so add the
                // slider first to visually place `CARD SIZE` to its left.
                let slider = ui
                    .scope(|ui| {
                        let visuals = ui.visuals_mut();
                        visuals.selection.bg_fill = ACCENT;
                        visuals.widgets.inactive.bg_fill = ELEVATED;
                        visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
                        visuals.widgets.hovered.bg_fill = ACCENT;
                        visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, ON_ACCENT);
                        visuals.widgets.active.bg_fill = ACCENT_HOVER;
                        visuals.widgets.active.fg_stroke = Stroke::new(1.5, ON_ACCENT);
                        ui.add(
                            egui::Slider::new(&mut value, CARD_WIDTH_MIN..=CARD_WIDTH_MAX)
                                .show_value(false)
                                .step_by(4.0)
                                .trailing_fill(true)
                                .handle_shape(egui::style::HandleShape::Circle),
                        )
                    })
                    .inner
                    .on_hover_text(
                        "Drag to change profile card size; columns adjust automatically",
                    );
                ui.label(
                    RichText::new("CARD SIZE")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                slider
            })
            .inner;
        if response.changed() {
            self.state.ui.card_width = value.clamp(CARD_WIDTH_MIN, CARD_WIDTH_MAX);
            self.dirty();
        }
    }

    fn library_header(&mut self, ui: &mut Ui) {
        let mods: usize = self.state.profiles.iter().map(|p| p.mods.len()).sum();
        let stats = format!(
            "{} profile{}  ·  {} game IWAD{}  ·  {} mod file{} in profiles",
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
        );
        let mut new_profile = false;
        {
            let mut controls = |ui: &mut Ui| {
                if ui
                    .add(
                        Btn::primary("New profile")
                            .icon(Icon::Plus)
                            .height(38.0)
                            .width(168.0),
                    )
                    .on_hover_text(
                        "Create a new profile, or load a profile bundle to prefill it (Ctrl+N)",
                    )
                    .clicked()
                {
                    new_profile = true;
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
                            if self.ui.focus_library_search {
                                response.request_focus();
                                ui.scroll_to_rect(response.rect, Some(Align::TOP));
                                self.ui.focus_library_search = false;
                            }
                            if response.has_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Escape))
                            {
                                self.ui.search.clear();
                            }
                            if !self.ui.search.is_empty()
                                && ui
                                    .add(
                                        IconBtn::ghost(Icon::Close)
                                            .size(24.0)
                                            .icon_scale(0.38)
                                            .label("Clear search"),
                                    )
                                    .on_hover_text("Clear search (Esc)")
                                    .clicked()
                            {
                                self.ui.search.clear();
                            }
                        });
                    });
            };
            if ui.available_width() < 900.0 {
                h1(ui, "Profile Library");
                ui.add_space(-2.0);
                ui.add(
                    Label::new(
                        RichText::new(&stats)
                            .font(theme::body(13.0))
                            .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 40.0),
                    Layout::right_to_left(Align::Center),
                    |ui| controls(ui),
                );
            } else {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        h1(ui, "Profile Library");
                        ui.add_space(-2.0);
                        ui.label(
                            RichText::new(&stats)
                                .font(theme::body(13.0))
                                .color(TEXT_FAINT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| controls(ui));
                });
            }
        }
        if new_profile {
            self.start_new_profile();
        }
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
                            "A profile bundles one way to play: a game IWAD, an ordered mod list, its own settings, saves and optional shortcuts.",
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
                    RichText::new("No engine or game IWADs yet? Setup can download UZDoom and Freedoom for you.")
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(26.0);
            });
        });
    }

    /// Library spotlight in the **Album Spotlight** layout: a blurred
    /// colour banner backdrop, a sharp 8:5 artwork card on the left and the
    /// profile info + actions on the right. Play/Details use the normal
    /// `.large()` buttons (12 px radius) and the favourite uses the standard
    /// 42 px `IconBtn` (also 12 px radius).
    fn library_hero(&mut self, ui: &mut Ui, profile: &ProfileViewData) {
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 1.0);
        let backdrop_path = profile.background.as_deref().or(profile.banner.as_deref());
        let backdrop_tex = self.images.album_backdrop(&ctx, backdrop_path, &profile.id);
        let iwad_name = profile.iwad_name.clone();
        let enabled_mods = profile.enabled_mods;

        let tex_size = banner_tex.resolution_vec2();
        let aspect = if tex_size.x > 0.0 && tex_size.y > 0.0 {
            tex_size.x / tex_size.y
        } else {
            8.0 / 5.0
        };
        let width = ui.available_width().max(400.0);
        let margin = 18.0;
        // Keep enough room for the right info column at narrow window sizes.
        let max_art_w = (width - margin * 2.0 - 26.0 - 300.0).max(300.0);
        let art_w = (width * 0.52).clamp(360.0, 680.0).min(max_art_w);
        let art_h = art_w / aspect;
        let card_h = art_h + margin * 2.0;
        let (card_rect, _) = ui.allocate_exact_size(vec2(width, card_h), Sense::hover());

        let painter = ui.painter_at(card_rect.expand(1.0));
        let card_corner = CornerRadius::same(18);

        // Blurred, darkened colour artwork as the atmospheric backdrop, with
        // an extra dark wash so bright banners (Ashes Afterglow, pale title
        // screens) stay faint behind the spotlight text.
        paint_cover(ui, card_rect, &backdrop_tex, 18);
        painter.rect_filled(card_rect, card_corner, scrim(88));
        painter.rect_stroke(
            card_rect,
            card_corner,
            Stroke::new(1.0, alpha(HIGHLIGHT, 46)),
            StrokeKind::Inside,
        );

        // Sharp 8:5 artwork card on the left.
        let art_rect = egui::Rect::from_min_size(
            pos2(card_rect.min.x + margin, card_rect.min.y + margin),
            vec2(art_w, art_h),
        );
        painter.rect_filled(art_rect.expand(3.0), CornerRadius::same(16), scrim(95));
        paint_cover(ui, art_rect, &banner_tex, 14);
        let art_resp = ui.interact(
            art_rect,
            ui.make_persistent_id(("library-hero-art", profile.id.as_str())),
            Sense::click(),
        );
        art_resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("Open profile details for {}", profile.title),
            )
        });
        let art_hovered = art_resp.hovered() || art_resp.has_focus();
        if art_hovered {
            self.prefetch_profile_artwork(&profile.id, true);
        }
        if art_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        painter.rect_stroke(
            art_rect,
            CornerRadius::same(14),
            Stroke::new(
                if art_resp.has_focus() {
                    2.0
                } else if art_hovered {
                    1.5
                } else {
                    1.0
                },
                if art_resp.has_focus() {
                    HIGHLIGHT
                } else if art_hovered {
                    alpha(ACCENT_HOVER, 210)
                } else {
                    alpha(TEXT, 58)
                },
            ),
            StrokeKind::Inside,
        );

        // Bottom-left frosted status chip on the artwork.
        let pill_text = if profile.running {
            "NOW PLAYING"
        } else if profile.last_played.is_some() {
            "CONTINUE PLAYING"
        } else {
            "READY TO PLAY"
        };
        let pill_font = theme::semibold(10.5);
        let galley = painter.layout_no_wrap(pill_text.to_owned(), pill_font, HIGHLIGHT);
        let chip_h = 26.0;
        let dot_r = 3.0;
        let pill_w = 10.0 + dot_r * 2.0 + 6.0 + galley.size().x + 10.0;
        let pill_rect = egui::Rect::from_min_size(
            pos2(art_rect.min.x + 14.0, art_rect.max.y - chip_h - 14.0),
            vec2(pill_w, chip_h),
        );
        painter.rect_filled(pill_rect, CornerRadius::same(9), scrim(185));
        painter.rect_stroke(
            pill_rect,
            CornerRadius::same(9),
            Stroke::new(1.0, alpha(ACCENT, 125)),
            StrokeKind::Inside,
        );
        painter.circle_filled(
            pos2(pill_rect.min.x + 10.0 + dot_r, pill_rect.center().y),
            dot_r,
            ACCENT,
        );
        painter.galley(
            pos2(
                pill_rect.min.x + 16.0 + dot_r * 2.0,
                pill_rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            HIGHLIGHT,
        );

        // Right info column.
        let info_x = art_rect.max.x + 26.0;
        let info_rect = egui::Rect::from_min_max(
            pos2(info_x, card_rect.min.y + 12.0),
            pos2(card_rect.max.x - margin, card_rect.max.y - 12.0),
        );
        let info_w = info_rect.width().max(120.0);
        let title_size = (width * 0.038).clamp(34.0, 42.0);
        let title_font = theme::display_bold(title_size);
        let kicker_font = theme::semibold(10.0);
        let meta_font = theme::body(12.5);
        let desc_font = theme::body(14.0);
        let description = if profile.description.trim().is_empty() {
            "No description yet — open the profile to add one.".to_string()
        } else {
            util::truncate_chars(profile.description.trim(), 190).to_string()
        };

        // Measure the info block so it is vertically centred in the card.
        let title_galley = painter.layout(profile.title.clone(), title_font.clone(), TEXT, info_w);
        let desc_galley =
            painter.layout(description.clone(), desc_font.clone(), TEXT_MUTED, info_w);
        let kicker_h = ctx.fonts_mut(|fonts| fonts.row_height(&kicker_font));
        let meta_h = ctx.fonts_mut(|fonts| fonts.row_height(&meta_font));
        let content_h = kicker_h
            + 3.0
            + title_galley.size().y
            + 7.0
            + meta_h * 2.0
            + 10.0
            + desc_galley.size().y
            + 20.0
            + 46.0;
        let top_pad = ((info_rect.height() - content_h) * 0.5).clamp(0.0, 90.0);
        let play_w = (art_w * 0.285).clamp(128.0, 152.0);
        let details_w = (art_w * 0.235).clamp(108.0, 126.0);

        let mut play_clicked = false;
        let mut details_clicked = false;
        let fav_clicked;
        {
            // Favourite button, top-right of the spotlight.
            let fav_rect = egui::Rect::from_min_size(
                pos2(card_rect.max.x - 16.0 - 42.0, card_rect.min.y + 16.0),
                Vec2::splat(42.0),
            );
            let mut fav_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt(("library-hero-fav", profile.id.as_str()))
                    .max_rect(fav_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            let fav_icon = if profile.favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            };
            fav_clicked = fav_ui
                .add(
                    IconBtn::new(fav_icon)
                        .size(42.0)
                        .icon_scale(0.5)
                        .label("Favourite"),
                )
                .on_hover_text(if profile.favorite {
                    "Remove from favourites"
                } else {
                    "Mark as favourite"
                })
                .clicked();

            let mut info_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt(("library-hero-info", profile.id.as_str()))
                    .max_rect(info_rect)
                    .layout(Layout::top_down(Align::Min)),
            );
            info_ui.set_width(info_w);
            info_ui.add_space(top_pad);
            info_ui.label(
                RichText::new("SPOTLIGHT")
                    .font(kicker_font)
                    .color(ACCENT_HOVER),
            );
            info_ui.add_space(1.0);
            info_ui
                .add(Label::new(RichText::new(&profile.title).font(title_font).color(TEXT)).wrap());
            info_ui.add_space(6.0);
            let played_line = if profile.last_played.is_some() {
                format!("Last played: {}", util::relative_time(profile.last_played))
            } else {
                "Not played yet".to_string()
            };
            info_ui.add(
                Label::new(
                    RichText::new(format!(
                        "{played_line}  ·  {} mod{} enabled",
                        enabled_mods,
                        if enabled_mods == 1 { "" } else { "s" }
                    ))
                    .font(meta_font.clone())
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            let iwad_line = if profile.playtime_secs > 0 {
                format!(
                    "{}  ·  Played {}",
                    iwad_name,
                    util::format_playtime(profile.playtime_secs)
                )
            } else {
                iwad_name
            };
            info_ui
                .add(Label::new(RichText::new(iwad_line).font(meta_font).color(TEXT_FAINT)).wrap());
            info_ui.add_space(10.0);
            info_ui.add(
                Label::new(RichText::new(description).font(desc_font).color(TEXT_MUTED)).wrap(),
            );
            info_ui.add_space(20.0);
            info_ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if ui
                    .add(Btn::primary("Play").icon(Icon::Play).large().width(play_w))
                    .clicked()
                {
                    play_clicked = true;
                }
                if ui
                    .add(
                        Btn::new("Details")
                            .icon(Icon::ArrowRight)
                            .large()
                            .width(details_w),
                    )
                    .clicked()
                {
                    details_clicked = true;
                }
            });
        }

        if play_clicked {
            self.play_profile(&profile.id);
        }
        if details_clicked || art_resp.clicked() {
            self.go_profile(&profile.id);
        }
        if fav_clicked {
            self.toggle_favorite(&profile.id);
        }
    }

    fn render_grid(
        &mut self,
        ui: &mut Ui,
        entries: &[ProfileViewData],
        indices: &[usize],
        extras: &[GridAction],
    ) {
        let gap = 18.0;
        let avail = ui.available_width();
        let target = self
            .state
            .ui
            .card_width
            .clamp(CARD_WIDTH_MIN, CARD_WIDTH_MAX);
        let cols = (((avail + gap) / (target + gap)).floor() as usize).max(1);
        let card_w =
            ((avail - gap * (cols.saturating_sub(1)) as f32) / cols as f32 - 1.0).max(160.0);
        let total = indices.len() + extras.len();
        for row_start in (0..total).step_by(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for slot in row_start..(row_start + cols).min(total) {
                    if let Some(&index) = indices.get(slot) {
                        self.profile_card(ui, &entries[index], card_w);
                    } else if let Some(extra) = extras.get(slot - indices.len()) {
                        match extra {
                            GridAction::NewProfile => {
                                if action_tile(
                                    ui,
                                    "Create a profile",
                                    "Start fresh or load a profile bundle",
                                    Icon::Plus,
                                    card_w,
                                    "new-profile",
                                )
                                .clicked()
                                {
                                    self.start_new_profile();
                                }
                            }
                            GridAction::EngineSetup => {
                                if action_tile(
                                    ui,
                                    "Engine & IWADs",
                                    "Install UZDoom and Freedoom, or import your own",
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
                }
            });
            ui.add_space(gap);
        }
    }

    fn profile_card(&mut self, ui: &mut Ui, profile: &ProfileViewData, width: f32) {
        let ctx = ui.ctx().clone();
        let banner_tex = self
            .images
            .banner(&ctx, profile.banner.as_deref(), &profile.id, 1.0);

        // Cinematic overlay card: follow the actual banner image dimensions
        // (WAD-extracted banners are rendered clean at 1280×800 = 8:5, while
        // custom or future banners keep their own aspect), so the artwork
        // fills the whole card without cropping or letterboxing.
        let tex_size = banner_tex.resolution_vec2();
        let aspect = if tex_size.x > 0.0 && tex_size.y > 0.0 {
            tex_size.x / tex_size.y
        } else {
            8.0 / 5.0
        };
        let card_h = width / aspect;
        let (rect, _) = ui.allocate_exact_size(vec2(width, card_h), Sense::hover());

        let margin = (width * 0.035).clamp(9.5, 12.0);
        let star_r = (width * 0.044).clamp(12.0, 15.0);
        let top_center_y = rect.min.y + margin + star_r;
        let star_center = pos2(rect.max.x - margin - star_r, top_center_y);
        let star_hit = (star_r * 2.0).max(28.0);
        let star_rect = egui::Rect::from_center_size(star_center, Vec2::splat(star_hit));

        let icon_s = (width * 0.112).clamp(30.0, 40.0);
        let icon_tex = self
            .images
            .icon_sized(&ctx, profile.icon.as_deref(), &profile.id, icon_s);
        let icon_rect = egui::Rect::from_min_size(
            pos2(rect.min.x + margin, rect.max.y - margin - icon_s),
            Vec2::splat(icon_s),
        );
        let title_size = (width * 0.049).clamp(13.8, 16.8);
        let meta_size = (width * 0.037).clamp(10.8, 12.2);
        let play_r = (width * 0.052).clamp(15.0, 19.0);
        let play_center = pos2(rect.max.x - margin - play_r, rect.max.y - margin - play_r);
        let play_rect = egui::Rect::from_center_size(play_center, Vec2::splat(play_r * 2.0));

        let card_resp = ui.interact(
            rect,
            ui.make_persistent_id(("profile-card", profile.id.as_str())),
            Sense::click(),
        );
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
        let play_resp = ui
            .interact(
                play_rect,
                ui.make_persistent_id(("profile-play", profile.id.as_str())),
                Sense::click(),
            )
            .on_hover_text("Launch this profile now");
        card_resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("Open profile {}", profile.title),
            )
        });
        play_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Play {}", profile.title))
        });
        star_resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::CheckBox,
                true,
                profile.favorite,
                format!("Favourite {}", profile.title),
            )
        });

        let play_hovered = play_resp.hovered();
        let star_hovered = star_resp.hovered();
        let play_focused = play_resp.has_focus();
        let star_focused = star_resp.has_focus();
        let hovered = card_resp.hovered()
            || play_hovered
            || star_hovered
            || card_resp.has_focus()
            || play_focused
            || star_focused;
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            self.prefetch_profile_artwork(&profile.id, true);
        }

        let painter = ui.painter_at(rect.expand(1.0));
        let corner = CornerRadius::same(R_LG);
        let focused = card_resp.has_focus();

        // Full-bleed 8:5 artwork, then the bottom/top readability scrims.
        paint_cover(ui, rect, &banner_tex, R_LG);
        paint_bottom_scrim(&painter, rect, R_LG, 0.38, 130);

        // Card outline / focus state.
        painter.rect_stroke(
            rect,
            corner,
            Stroke::new(
                if focused {
                    2.0
                } else if hovered {
                    1.4
                } else {
                    1.0
                },
                if focused {
                    HIGHLIGHT
                } else if hovered {
                    alpha(ACCENT_HOVER, 195)
                } else {
                    alpha(TEXT, 38)
                },
            ),
            StrokeKind::Inside,
        );

        // Top-left status chip.
        let chip_text = if profile.running {
            "NOW PLAYING"
        } else if profile.last_played.is_some() {
            "CONTINUE"
        } else {
            "READY"
        };
        let chip_font = theme::semibold((width * 0.028).clamp(8.8, 9.8));
        let chip_galley = painter.layout_no_wrap(chip_text.to_string(), chip_font, HIGHLIGHT);
        let chip_h = (width * 0.064).clamp(20.0, 23.0);
        let chip_pad = (width * 0.023).clamp(7.0, 8.5);
        let chip_dot = 2.5;
        let chip_gap = 5.0;
        let chip_w = chip_pad + chip_dot * 2.0 + chip_gap + chip_galley.size().x + chip_pad;
        let chip_rect = egui::Rect::from_min_size(
            pos2(rect.min.x + margin, top_center_y - chip_h / 2.0),
            vec2(chip_w, chip_h),
        );
        painter.rect_filled(chip_rect, CornerRadius::same(7), scrim(170));
        painter.rect_stroke(
            chip_rect,
            CornerRadius::same(7),
            Stroke::new(1.0, alpha(HIGHLIGHT, 38)),
            StrokeKind::Inside,
        );
        painter.circle_filled(
            pos2(chip_rect.min.x + chip_pad + chip_dot, chip_rect.center().y),
            chip_dot,
            ACCENT,
        );
        painter.galley(
            pos2(
                chip_rect.min.x + chip_pad + chip_dot * 2.0 + chip_gap,
                chip_rect.center().y - chip_galley.size().y / 2.0,
            ),
            chip_galley,
            HIGHLIGHT,
        );

        // Favourite glass button.
        let star_active = star_hovered || star_focused;
        painter.circle_filled(
            star_center,
            star_r,
            scrim(if star_active { 215 } else { 155 }),
        );
        painter.circle_stroke(
            star_center,
            star_r - 0.5,
            Stroke::new(
                1.0,
                if star_active {
                    alpha(HIGHLIGHT, 185)
                } else {
                    alpha(TEXT, 34)
                },
            ),
        );
        paint_icon(
            &painter,
            egui::Rect::from_center_size(star_center, Vec2::splat(star_r * 1.0)),
            if profile.favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            },
            if profile.favorite {
                HIGHLIGHT
            } else {
                alpha(TEXT, 228)
            },
        );

        // Profile icon + title + meta, bottom-left.
        let icon_corner = (icon_s * 0.22).round() as u8;
        paint_cover(ui, icon_rect, &icon_tex, icon_corner);
        painter.rect_stroke(
            icon_rect,
            CornerRadius::same(icon_corner),
            Stroke::new(1.0, alpha(TEXT, 62)),
            StrokeKind::Inside,
        );
        let text_x = icon_rect.max.x + 9.5;
        let text_right = play_center.x - play_r - 7.0;
        let text_w = (text_right - text_x).max(36.0);
        let title_y = icon_rect.min.y - 0.5;
        let title_font = theme::semibold(title_size);
        let title =
            widgets::truncate_to_width(&painter, &profile.title, title_font.clone(), text_w);
        painter.text(
            pos2(text_x, title_y),
            Align2::LEFT_TOP,
            title,
            title_font,
            TEXT,
        );
        let meta_font = theme::body(meta_size);
        let meta_text = format!(
            "{}  ·  {} mod{}",
            profile.iwad_name,
            profile.enabled_mods,
            if profile.enabled_mods == 1 { "" } else { "s" }
        );
        let meta = widgets::truncate_to_width(&painter, &meta_text, meta_font.clone(), text_w);
        painter.text(
            pos2(text_x, title_y + title_size * 1.28),
            Align2::LEFT_TOP,
            meta,
            meta_font,
            TEXT_MUTED,
        );

        // Cyan Play button with a standard, optically centred triangle.
        let play_active = play_hovered || play_focused;
        let draw_r = if play_active { play_r + 1.0 } else { play_r };
        painter.circle_filled(play_center, draw_r + 1.2, scrim(110));
        painter.circle_filled(
            play_center,
            draw_r,
            if play_active { ACCENT_HOVER } else { ACCENT },
        );
        paint_play_triangle(&painter, play_center, draw_r, ON_ACCENT);
        if play_focused {
            painter.circle_stroke(play_center, draw_r + 3.0, Stroke::new(2.0, HIGHLIGHT));
        }
        if star_focused {
            painter.circle_stroke(star_center, star_r + 3.0, Stroke::new(2.0, HIGHLIGHT));
        }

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

enum GridAction {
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
    // Match the 8:5 cinematic profile cards so grid rows stay aligned.
    let height = width * 5.0 / 8.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("action-tile", salt)),
        Sense::click(),
    );
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title} — {subtitle}"))
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, last_played: Option<u64>) -> ProfileViewData {
        ProfileViewData {
            id: id.to_string(),
            title: id.to_string(),
            title_lower: id.to_lowercase(),
            description: String::new(),
            description_lower: String::new(),
            tags: Vec::new(),
            tags_lower: Vec::new(),
            banner: None,
            background: None,
            icon: None,
            favorite: false,
            last_played,
            created_at: 0,
            enabled_mods: 0,
            iwad_name: String::new(),
            playtime_secs: 0,
            running: false,
        }
    }

    #[test]
    fn library_spotlight_keeps_the_last_played_profile() {
        let entries = [
            view("selected", Some(10)),
            view("never", None),
            view("last-played", Some(50)),
        ];
        assert_eq!(
            latest_played_visible_position(&entries, &[0, 1, 2]),
            Some(2)
        );
        let never = [view("never", None)];
        assert_eq!(latest_played_visible_position(&never, &[0]), None);
    }
}
