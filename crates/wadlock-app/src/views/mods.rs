//! Mod Library: reusable shared metadata and SHA-256 hashes for known mod
//! files, with per-profile usage, changed-on-disk detection, background
//! rehashing and non-destructive "forget" removal from the cache.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Label, Layout, RichText, Sense, Stroke, TextEdit,
    Ui, Vec2, vec2,
};

use wadlock_core::library;
use wadlock_core::model::{AppState, ModEntry, ModKind};
use wadlock_core::util;

use crate::app::{ModEditDraft, ModalState, RelinkTarget, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{self, Btn, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path};

fn kind_color(kind: ModKind) -> Color32 {
    match kind {
        ModKind::Wad => HIGHLIGHT,
        ModKind::Archive => ACCENT_HOVER,
        ModKind::Pk7 => INFO,
        ModKind::Dehacked => WARNING,
        ModKind::Other => TEXT_FAINT,
    }
}

pub(crate) struct ModsViewSnapshot {
    pub entries: Arc<Vec<ModEntry>>,
    pub usage_by_path: Arc<HashMap<PathBuf, Vec<(String, bool)>>>,
    pub used_total: usize,
    pub total_bytes: u64,
    entries_fingerprint: u64,
    usage_fingerprint: u64,
    /// Cached filtered index list for the current search query so repaints and
    /// scrolling never re-run lowercase path/note/hash matching over every mod.
    filter_cache: Mutex<Option<(String, Arc<Vec<usize>>)>>,
    /// Cached text/font measurements keyed by exact content width + row flags.
    sizing_cache: Mutex<HashMap<(u32, bool, bool), ModRowSizing>>,
}

impl ModsViewSnapshot {
    fn row_sizing(
        &self,
        ctx: &egui::Context,
        content_w: f32,
        missing: bool,
        has_checksum: bool,
    ) -> ModRowSizing {
        let key = (content_w.max(1.0).to_bits(), missing, has_checksum);
        if let Some(&sizing) = self
            .sizing_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&key)
        {
            return sizing;
        }
        let sizing = mod_row_sizing(ctx, content_w, missing, has_checksum);
        self.sizing_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(key, sizing);
        sizing
    }

    fn filtered_indices(&self, query: String) -> Arc<Vec<usize>> {
        if let Some((cached, indices)) = self
            .filter_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            && *cached == query
        {
            return Arc::clone(indices);
        }
        let indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| mod_matches_search(entry, &query))
            .map(|(index, _)| index)
            .collect();
        let indices = Arc::new(indices);
        *self
            .filter_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some((query, Arc::clone(&indices)));
        indices
    }
}

#[derive(Clone, Copy)]
struct ModRowSizing {
    title_h: f32,
    body_h: f32,
    path_h: f32,
    gap: f32,
    text_w: f32,
    hint_inline: bool,
    checksum_row_h: f32,
    text_h: f32,
    row_h: f32,
    outer_h: f32,
}

fn mod_row_sizing(
    ctx: &egui::Context,
    content_w: f32,
    missing: bool,
    has_checksum: bool,
) -> ModRowSizing {
    let title_font = theme::semibold(16.0);
    let meta_font = theme::body(12.5);
    let path_font = theme::mono(11.0);
    let hash_font = theme::mono(11.0);
    let hint_font = theme::semibold(9.0);
    let hint_text = "CLICK CHECKSUM TO COPY TO CLIPBOARD";
    let (title_h, body_h, path_h, hash_h, hint_h) = ctx.fonts_mut(|fonts| {
        (
            fonts.row_height(&title_font).max(21.0),
            fonts.row_height(&meta_font),
            fonts.row_height(&path_font),
            fonts.row_height(&hash_font),
            fonts.row_height(&hint_font),
        )
    });
    let gap = 3.0;
    let action_count = if missing { 5.0 } else { 4.0 };
    let actions_w = action_count * 32.0 + 8.0 * action_count + 8.0;
    let text_w = (content_w - 56.0 - actions_w).max(180.0);
    let (hash_width, hint_width) = ctx.fonts_mut(|fonts| {
        (
            fonts
                .layout_no_wrap("0".repeat(64), hash_font.clone(), HIGHLIGHT)
                .size()
                .x,
            fonts
                .layout_no_wrap(hint_text.to_owned(), hint_font.clone(), TEXT_FAINT)
                .size()
                .x,
        )
    });
    let hint_inline = has_checksum && hash_width + 10.0 + hint_width <= text_w;
    let checksum_row_h = if has_checksum && !hint_inline {
        hash_h + 2.0 + hint_h
    } else {
        hash_h
    };
    let text_h = title_h + body_h * 2.0 + checksum_row_h + path_h + gap * 4.0;
    let row_h = text_h.max(44.0).max(32.0);
    ModRowSizing {
        title_h,
        body_h,
        path_h,
        gap,
        text_w,
        hint_inline,
        checksum_row_h,
        text_h,
        row_h,
        // Frame inner_margin is 14 horizontal / 12 vertical.
        outer_h: row_h + 24.0,
    }
}

fn mod_matches_search(entry: &ModEntry, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    entry.display_name().to_lowercase().contains(query)
        || entry.path.to_string_lossy().to_lowercase().contains(query)
        || entry.kind.label().to_lowercase().contains(query)
        || entry.note.to_lowercase().contains(query)
        || entry
            .sha256
            .as_deref()
            .is_some_and(|hash| hash.to_lowercase().starts_with(query))
}

fn mods_entries_fingerprint(entries: &[ModEntry]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for entry in entries {
        entry.path.hash(&mut hasher);
        entry.title.hash(&mut hasher);
        entry.note.hash(&mut hasher);
        entry.kind.label().hash(&mut hasher);
        entry.size.hash(&mut hasher);
        entry.sha256.hash(&mut hasher);
        entry.map_only.hash(&mut hasher);
    }
    hasher.finish()
}

fn mods_usage_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for profile in &state.profiles {
        profile.id.hash(&mut hasher);
        profile.title.hash(&mut hasher);
        for entry in profile.all_mods() {
            entry.path.hash(&mut hasher);
            entry.enabled.hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl WadlockApp {
    fn mods_snapshot(&mut self) -> std::sync::Arc<ModsViewSnapshot> {
        if let Some((revision, snapshot)) = &self.mods_snapshot_cache
            && *revision == self.state_revision
        {
            return std::sync::Arc::clone(snapshot);
        }
        let entries_fingerprint = mods_entries_fingerprint(&self.state.mod_library);
        let usage_fingerprint = mods_usage_fingerprint(&self.state);
        if let Some((_, previous)) = &self.mods_snapshot_cache
            && previous.entries_fingerprint == entries_fingerprint
            && previous.usage_fingerprint == usage_fingerprint
        {
            let snapshot = std::sync::Arc::clone(previous);
            self.mods_snapshot_cache =
                Some((self.state_revision, std::sync::Arc::clone(&snapshot)));
            return snapshot;
        }
        let (reuse_entries, reuse_usage) = self
            .mods_snapshot_cache
            .as_ref()
            .map(|(_, previous)| {
                (
                    (previous.entries_fingerprint == entries_fingerprint)
                        .then(|| std::sync::Arc::clone(&previous.entries)),
                    (previous.usage_fingerprint == usage_fingerprint)
                        .then(|| std::sync::Arc::clone(&previous.usage_by_path)),
                )
            })
            .unwrap_or((None, None));
        let entries = reuse_entries.unwrap_or_else(|| {
            let mut entries: Vec<ModEntry> = self
                .state
                .mod_library
                .iter()
                .filter(|entry| !entry.map_only)
                .cloned()
                .collect();
            entries.sort_by_cached_key(|entry| {
                (entry.display_name().to_lowercase(), entry.path.clone())
            });
            std::sync::Arc::new(entries)
        });
        let usage_by_path = reuse_usage.unwrap_or_else(|| {
            let mut usage_by_path: HashMap<PathBuf, Vec<(String, bool)>> = HashMap::new();
            for profile in &self.state.profiles {
                let mut seen = HashSet::new();
                for used in profile.all_mods() {
                    if seen.insert(used.path.clone()) {
                        usage_by_path
                            .entry(used.path.clone())
                            .or_default()
                            .push((profile.title.clone(), used.enabled));
                    }
                }
            }
            std::sync::Arc::new(usage_by_path)
        });
        let used_total = entries
            .iter()
            .filter(|entry| usage_by_path.contains_key(&entry.path))
            .count();
        let total_bytes: u64 = entries.iter().map(|entry| entry.size).sum();
        let snapshot = std::sync::Arc::new(ModsViewSnapshot {
            entries,
            usage_by_path,
            used_total,
            total_bytes,
            entries_fingerprint,
            usage_fingerprint,
            filter_cache: Mutex::new(None),
            sizing_cache: Mutex::new(HashMap::new()),
        });
        self.mods_snapshot_cache = Some((self.state_revision, std::sync::Arc::clone(&snapshot)));
        snapshot
    }

    pub(crate) fn mods_view(&mut self, ui: &mut Ui) {
        // Upgrade older libraries once: map-only classification hides pure map
        // files from the Mod Library without needing a manual refresh first.
        if !self.ui.map_library_auto_scan_attempted
            && !self.jobs.lane_active(crate::jobs::JobLane::Library)
            && self
                .state
                .mod_library
                .iter()
                .any(library::map_entry_needs_scan)
        {
            self.ui.map_library_auto_scan_attempted = true;
            self.start_library_refresh(None);
        }
        page_scroll(ui, "mods-scroll", |ui| {
            let snapshot = self.mods_snapshot();
            let entries = snapshot.entries.as_slice();
            let usage_by_path = &snapshot.usage_by_path;
            let used_total = snapshot.used_total;
            let total_bytes = snapshot.total_bytes;
            let changed_total = self.mods_changed_status();

            let stats = {
                let mut parts = vec![
                    format!(
                        "{} mod{}",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    ),
                    format!("{used_total} in profiles"),
                    util::human_size(total_bytes),
                ];
                if changed_total > 0 {
                    parts.push(format!("{changed_total} changed on disk"));
                }
                parts.join("  ·  ")
            };
            let mut add_clicked = false;
            let mut refresh_clicked = false;
            let mut clear_search = false;
            {
                let mut controls = |ui: &mut Ui| {
                    if ui
                        .add(
                            Btn::primary("Add mods…")
                                .icon(Icon::Plus)
                                .height(38.0)
                                .width(150.0),
                        )
                        .on_hover_text(
                            "Add mods to the Mod Library without assigning them to a profile",
                        )
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    ui.add_space(4.0);
                    if changed_total > 0
                        && ui
                            .add(
                                Btn::new(format!("Refresh changed ({changed_total})"))
                                    .icon(Icon::Refresh)
                                    .height(38.0),
                            )
                            .on_hover_text(
                                "Recheck changed files and update the profiles that use them",
                            )
                            .clicked()
                    {
                        refresh_clicked = true;
                    }
                    if changed_total > 0 {
                        ui.add_space(4.0);
                    }
                    let search_id = egui::Id::unique("wadlock-mods-search");
                    let focused = ui.memory(|memory| memory.has_focus(search_id));
                    let field_w = if self.ui.mods_search.is_empty() {
                        210.0
                    } else {
                        241.0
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
                                    egui::TextEdit::singleline(&mut self.ui.mods_search)
                                        .id(search_id)
                                        .frame(egui::Frame::NONE)
                                        .align(Align2::LEFT_CENTER)
                                        .hint_text(RichText::new("Search mods").color(TEXT_FAINT))
                                        .font(theme::body(14.0))
                                        .desired_width(field_w - 42.0)
                                        .margin(egui::Margin::symmetric(2, 0)),
                                );
                                if response.has_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                                {
                                    clear_search = true;
                                }
                                if !self.ui.mods_search.is_empty()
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
                                    clear_search = true;
                                }
                            });
                        });
                };
                if ui.available_width() < 1020.0 {
                    h1(ui, "Mod Library");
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
                            h1(ui, "Mod Library");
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
            if clear_search {
                self.ui.mods_search.clear();
            }
            if add_clicked {
                self.add_library_mods_dialog();
            }
            if refresh_clicked {
                self.start_library_refresh(None);
            }
            ui.add_space(14.0);

            if entries.is_empty() {
                self.mods_empty_card(ui);
                return;
            }

            let query = self.ui.mods_search.trim().to_lowercase();
            let filtering = !query.is_empty();
            let indices = snapshot.filtered_indices(query);
            if filtering {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} match{} for \u{201c}{}\u{201d}",
                            indices.len(),
                            if indices.len() == 1 { "" } else { "es" },
                            self.ui.mods_search.trim()
                        ))
                        .font(theme::medium(12.5))
                        .color(TEXT_FAINT),
                    );
                    if ui.add(Btn::ghost("Clear search").small()).clicked() {
                        self.ui.mods_search.clear();
                    }
                });
                ui.add_space(8.0);
            }
            if indices.is_empty() {
                widgets::inset_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                        paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "No mods match. Try a name, note, path, format or SHA-256 prefix.",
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

            let editing = self.ui.mod_edit.is_some();
            let clip = ui.clip_rect();
            let outer_w = ui.available_width();
            for &index in indices.iter() {
                let entry = &entries[index];
                let usage = usage_by_path
                    .get(&entry.path)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let check = self.file_check(&entry.path);
                let missing = !check.present();
                let has_checksum = entry
                    .sha256
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|hash| !hash.is_empty());
                let sizing =
                    snapshot.row_sizing(ui.ctx(), (outer_w - 28.0).max(1.0), missing, has_checksum);
                let outer_h = sizing.outer_h;
                let row_top = ui.cursor().min.y;
                // Keep a small overscan so rows entering the viewport while
                // scrolling are already laid out; offscreen rows still reserve
                // their exact height without building widgets/text layouts.
                let near_viewport = editing
                    || (row_top <= clip.max.y + 80.0 && row_top + outer_h >= clip.min.y - 80.0);
                if near_viewport {
                    self.mods_row(ui, entry, usage, sizing);
                    ui.add_space(8.0);
                } else {
                    // A rendered Frame advances outer_h + item spacing (8),
                    // then the loop adds 8; add_space advances without item
                    // spacing, so reserve the full outer_h + 16 here.
                    ui.add_space(outer_h + 16.0);
                }
            }
        });
    }

    fn mods_row(
        &mut self,
        ui: &mut Ui,
        entry: &ModEntry,
        usage: &[(String, bool)],
        sizing: ModRowSizing,
    ) {
        if self
            .ui
            .mod_edit
            .as_ref()
            .is_some_and(|draft| draft.path == entry.path)
        {
            self.mods_row_edit(ui, entry);
            return;
        }
        let check = self.file_check(&entry.path);
        let missing = !check.present();
        let changed = !missing && check.needs_refresh(entry);
        let kind_color = kind_color(entry.kind);
        let mut refresh_clicked = false;
        let mut open_clicked = false;
        let mut forget_clicked = false;
        let mut edit_clicked = false;
        let mut relink_clicked = false;
        let checksum = entry
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|hash| !hash.is_empty());
        let hash_text = checksum.unwrap_or("No SHA-256 yet");
        let mut meta = format!(
            "{}  ·  {}",
            entry.kind.label(),
            util::human_size(entry.size)
        );
        if !entry.note.trim().is_empty() {
            meta.push_str(&format!("  ·  {}", entry.note.trim()));
        }
        let (usage_line, usage_color) = if usage.is_empty() {
            (
                "Not used in any profile yet. Open a profile's Loadout and choose Reuse from Mod Library to add it."
                    .to_string(),
                TEXT_MUTED,
            )
        } else {
            let any_enabled = usage.iter().any(|(_, enabled)| *enabled);
            let names = usage
                .iter()
                .map(|(title, enabled)| {
                    if *enabled {
                        title.clone()
                    } else {
                        format!("{title} (disabled)")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "Used by {} profile{}: {}",
                    usage.len(),
                    if usage.len() == 1 { "" } else { "s" },
                    util::truncate_chars(&names, 110)
                ),
                if any_enabled { TEXT_MUTED } else { TEXT_FAINT },
            )
        };
        let path_line = util::truncate_chars(&pretty_path(&entry.path), 140);
        let mut checksum_clicked: Option<String> = None;

        let row_response = egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(
                1.0,
                if missing {
                    alpha(DANGER, 90)
                } else if changed {
                    alpha(WARNING, 95)
                } else {
                    BORDER
                },
            ))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title_font = theme::semibold(16.0);
                let meta_font = theme::body(12.5);
                let path_font = theme::mono(11.0);
                let hash_font = theme::mono(11.0);
                let hint_font = theme::semibold(9.0);
                let hint_text = "CLICK CHECKSUM TO COPY TO CLIPBOARD";
                let row_w = ui.available_width();
                let title_h = sizing.title_h;
                let body_h = sizing.body_h;
                let path_h = sizing.path_h;
                let gap = sizing.gap;
                let text_w = sizing.text_w;
                let hint_inline = sizing.hint_inline;
                let checksum_row_h = sizing.checksum_row_h;
                let text_h = sizing.text_h;
                let row_h = sizing.row_h;
                ui.allocate_ui_with_layout(
                    vec2(row_w, row_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(row_w);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let (tile, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
                        ui.painter().rect_filled(
                            tile,
                            CornerRadius::same(11),
                            alpha(kind_color, 24),
                        );
                        paint_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(tile.center(), Vec2::splat(23.0)),
                            Icon::Mods,
                            kind_color,
                        );
                        ui.add_space(4.0);
                        ui.allocate_ui_with_layout(
                            vec2(text_w, text_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(text_w);
                                ui.spacing_mut().item_spacing.y = gap;
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, title_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                        ui.add(
                                            Label::new(
                                                RichText::new(util::truncate_chars(
                                                    &entry.display_name(),
                                                    72,
                                                ))
                                                .font(title_font.clone())
                                                .color(if missing { TEXT_MUTED } else { TEXT }),
                                            )
                                            .truncate(),
                                        );
                                        pill(
                                            ui,
                                            entry.kind.label(),
                                            kind_color,
                                            alpha(kind_color, 24),
                                        );
                                        if missing {
                                            pill(ui, "Missing", DANGER, alpha(DANGER, 28));
                                        } else if changed {
                                            pill(
                                                ui,
                                                "Changed on disk",
                                                WARNING,
                                                alpha(WARNING, 26),
                                            );
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, body_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(meta)
                                                    .font(meta_font.clone())
                                                    .color(TEXT_FAINT),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, checksum_row_h),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            let label = Label::new(
                                                RichText::new(hash_text)
                                                    .font(hash_font.clone())
                                                    .color(if checksum.is_some() {
                                                        HIGHLIGHT
                                                    } else {
                                                        TEXT_FAINT
                                                    })
                                                    .underline(),
                                            );
                                            let response = ui.add(if checksum.is_some() {
                                                label.sense(Sense::click())
                                            } else {
                                                label
                                            });
                                            if checksum.is_some() {
                                                if response.hovered() {
                                                    ui.ctx().set_cursor_icon(
                                                        egui::CursorIcon::PointingHand,
                                                    );
                                                }
                                                let clicked = response.clicked();
                                                let _ = response.on_hover_text(
                                                    "Click to copy the full SHA-256 checksum",
                                                );
                                                if clicked {
                                                    checksum_clicked = Some(hash_text.to_owned());
                                                }
                                                if hint_inline {
                                                    ui.add(Label::new(
                                                        RichText::new(hint_text)
                                                            .font(hint_font.clone())
                                                            .color(TEXT_FAINT),
                                                    ));
                                                }
                                            }
                                        });
                                        if checksum.is_some() && !hint_inline {
                                            ui.add(Label::new(
                                                RichText::new(hint_text)
                                                    .font(hint_font.clone())
                                                    .color(TEXT_FAINT),
                                            ));
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, body_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(usage_line)
                                                    .font(meta_font.clone())
                                                    .color(usage_color),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, path_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(path_line)
                                                    .font(path_font.clone())
                                                    .color(alpha(TEXT_FAINT, 205)),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                            },
                        );
                        if missing
                            && ui
                                .add(
                                    IconBtn::ghost(Icon::Link)
                                        .size(32.0)
                                        .label("Relink missing file"),
                                )
                                .on_hover_text("Locate the moved or renamed file…")
                                .clicked()
                        {
                            relink_clicked = true;
                        }
                        if ui
                            .add(
                                IconBtn::ghost(Icon::Edit)
                                    .size(32.0)
                                    .label("Edit title and note"),
                            )
                            .on_hover_text(
                                "Change the display title or note; the file is untouched",
                            )
                            .clicked()
                        {
                            edit_clicked = true;
                        }
                        let can_forget = usage.is_empty();
                        if ui
                            .add_enabled(
                                can_forget,
                                IconBtn::ghost(Icon::Trash)
                                    .size(32.0)
                                    .label("Forget mod from library"),
                            )
                            .on_hover_text(if can_forget {
                                "Forget this entry from the Mod Library (the file stays on disk)"
                            } else {
                                "Still used by a profile; remove it from that loadout first"
                            })
                            .on_disabled_hover_text(
                                "Still used by a profile; remove it from that loadout first",
                            )
                            .clicked()
                        {
                            forget_clicked = true;
                        }
                        let can_refresh = changed;
                        if ui
                            .add_enabled(
                                can_refresh,
                                IconBtn::ghost(Icon::Refresh)
                                    .size(32.0)
                                    .label("Refresh mod metadata"),
                            )
                            .on_hover_text("Recheck this file and refresh its details")
                            .on_disabled_hover_text(if missing {
                                "The mod file is missing from disk"
                            } else {
                                "Metadata is already up to date"
                            })
                            .clicked()
                        {
                            refresh_clicked = true;
                        }
                        let parent_ok = check.parent_exists();
                        if ui
                            .add_enabled(
                                parent_ok,
                                IconBtn::ghost(Icon::Folder)
                                    .size(32.0)
                                    .label("Open containing folder"),
                            )
                            .on_hover_text("Open containing folder")
                            .on_disabled_hover_text("The containing folder no longer exists")
                            .clicked()
                        {
                            open_clicked = true;
                        }
                    },
                );
            });
        if missing {
            self.mark_relink_drop_target(
                ui,
                row_response.response.rect,
                RelinkTarget::Mod {
                    old_path: entry.path.clone(),
                    require_maps: false,
                },
            );
        }

        if relink_clicked {
            self.start_relink_mod_dialog(entry.path.clone(), false);
        }
        if refresh_clicked {
            self.start_library_refresh(Some(entry.path.clone()));
        }
        if open_clicked && let Some(parent) = entry.path.parent() {
            let parent = parent.to_path_buf();
            self.open_path_or_toast(&parent);
        }
        if edit_clicked {
            self.ui.mod_edit = Some(ModEditDraft {
                path: entry.path.clone(),
                title: entry.title.clone().unwrap_or_default(),
                note: entry.note.clone(),
            });
        }
        if forget_clicked {
            self.ui.modal = Some(ModalState::ForgetLibraryMod {
                path: entry.path.clone(),
                name: entry.display_name(),
            });
        }
        if let Some(checksum) = checksum_clicked {
            self.ctx.copy_text(checksum);
            self.toast_success("SHA-256 checksum copied to clipboard.");
        }
    }

    pub(crate) fn mods_row_edit(&mut self, ui: &mut Ui, entry: &ModEntry) {
        let Some(mut draft) = self.ui.mod_edit.clone() else {
            return;
        };
        let mut save_clicked = false;
        let mut cancel_clicked = false;
        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, alpha(ACCENT, 120)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!("Edit details — {}", entry.display_name()))
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(2.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "The title is shown instead of the filename in the Mod Library, Map Library and profile loadouts. The note appears on this row. The path, SHA-256 checksum, dates and file stay unchanged; profiles using this mod update too.",
                        )
                        .font(theme::body(12.0))
                        .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("TITLE")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                let title_resp = ui.add(
                    TextEdit::singleline(&mut draft.title)
                        .align(Align2::LEFT_CENTER)
                        .char_limit(80)
                        .hint_text("Leave empty to use the filename")
                        .font(theme::body(14.0))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("NOTE")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                let note_resp = ui.add(
                    TextEdit::singleline(&mut draft.note)
                        .align(Align2::LEFT_CENTER)
                        .char_limit(300)
                        .hint_text("Optional note: maps, version, source…")
                        .font(theme::body(14.0))
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(ui.available_width()),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Btn::primary("Save details")
                                .icon(Icon::Check)
                                .small()
                                .height(32.0),
                        )
                        .on_hover_text("Save title and note (Enter in a field)")
                        .clicked()
                    {
                        save_clicked = true;
                    }
                    if ui
                        .add(Btn::new("Cancel").small().height(32.0))
                        .on_hover_text("Cancel editing (Esc)")
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                    ui.add(
                        Label::new(
                            RichText::new(pretty_path(&entry.path))
                                .font(theme::mono(11.0))
                                .color(TEXT_FAINT),
                        )
                        .truncate(),
                    );
                });
                if ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && (title_resp.lost_focus() || note_resp.lost_focus())
                {
                    save_clicked = true;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel_clicked = true;
                }
            });
        if save_clicked {
            match library::update_mod_text(&mut self.state, &entry.path, &draft.title, &draft.note)
            {
                Ok(_) => {
                    let label = if draft.title.trim().is_empty() {
                        entry
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("mod")
                            .to_string()
                    } else {
                        draft.title.trim().to_string()
                    };
                    self.ui.mod_edit = None;
                    self.clear_report_keys();
                    self.dirty();
                    self.save_now();
                    self.toast_success(format!("Updated details for {label}."));
                }
                Err(err) => self.toast_error(format!("Couldn't update mod details: {err:#}")),
            }
        } else if cancel_clicked {
            self.ui.mod_edit = None;
        } else {
            self.ui.mod_edit = Some(draft);
        }
    }

    fn mods_empty_card(&mut self, ui: &mut Ui) {
        let mut add_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(26.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                paint_icon(ui.painter(), rect, Icon::Mods, TEXT_FAINT);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No mods yet")
                        .font(theme::semibold(17.0))
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "The Mod Library keeps track of the WAD, PK3/ZIP, PK7 and DeHackEd mods you use: where they are, their size and their SHA-256 checksum. Map-only files live in the Map Library instead. Add mods here, drop files or folders onto this page, or add them from a profile loadout. WADlock skips files that haven't changed.",
                        )
                        .font(theme::body(13.5))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(16.0);
                if ui
                    .add(
                        Btn::primary("Add mods…")
                            .icon(Icon::Plus)
                            .height(38.0)
                            .width(150.0),
                    )
                    .clicked()
                {
                    add_clicked = true;
                }
                ui.add_space(26.0);
            });
        });
        if add_clicked {
            self.add_library_mods_dialog();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn mod_search_matches_name_kind_path_and_hash_prefix() {
        let entry = ModEntry {
            path: PathBuf::from("/tmp/MyCoolMod.pk3"),
            enabled: true,
            kind: ModKind::Archive,
            title: Some("Cool Pack".into()),
            sha256: Some("abcdef0123456789".into()),
            size: 1234,
            file_mtime: None,
            file_ctime: None,
            note: "favourite maps".into(),

            maps: Vec::new(),

            map_family: Default::default(),

            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        };
        assert!(mod_matches_search(&entry, ""));
        assert!(mod_matches_search(&entry, "cool pack"));
        assert!(mod_matches_search(&entry, "pk3"));
        assert!(mod_matches_search(&entry, "mycoolmod"));
        assert!(mod_matches_search(&entry, "abcdef"));
        assert!(mod_matches_search(&entry, "favourite"));
        assert!(!mod_matches_search(&entry, "herpq"));
    }
}
