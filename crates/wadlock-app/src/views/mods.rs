//! Mod Library: reusable shared metadata and SHA-256 hashes for known mod
//! files, with per-profile usage, changed-on-disk detection, background
//! rehashing and non-destructive "forget" removal from the cache.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Label, Layout, Margin, RichText, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, vec2,
};

use wadlock_core::library;
use wadlock_core::model::{AppState, ModEntry, ModKind};
use wadlock_core::util;

use crate::app::{
    BulkRelinkKind, LibraryItemKind, ModEditDraft, ModPackEditDraft, RelinkTarget, WadlockApp,
    page_scroll,
};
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
    pub folder_counts: Arc<HashMap<PathBuf, usize>>,
    /// Full member paths for each exact source folder, cached once per
    /// snapshot so pack actions and missing counts never rescan every entry.
    folder_paths: Arc<HashMap<PathBuf, Arc<[PathBuf]>>>,
    pub used_total: usize,
    pub total_bytes: u64,
    entries_fingerprint: u64,
    usage_fingerprint: u64,
    pack_names: Arc<HashMap<PathBuf, String>>,
    pack_display_names: Arc<HashMap<PathBuf, String>>,
    pack_names_fingerprint: u64,
    /// Cached filtered indices and pack grouping for the active search query.
    query_cache: Mutex<Option<ModsQueryCache>>,
    /// Cached text/font measurements keyed by exact content width + row flags.
    sizing_cache: Mutex<HashMap<(u32, bool, bool), ModRowSizing>>,
}

struct ModsQueryCache {
    query: String,
    indices: Arc<Vec<usize>>,
    layout: Arc<ModsGroupedLayout>,
}

struct ModsGroupedLayout {
    packs: Vec<ModPackGroup>,
    singles: Vec<usize>,
}

struct ModPackGroup {
    dir: PathBuf,
    indices: Vec<usize>,
    total_files: usize,
    total_size: u64,
}

impl ModsViewSnapshot {
    fn pack_name(&self, dir: &Path) -> &str {
        self.pack_display_names
            .get(dir)
            .map(String::as_str)
            .unwrap_or("Mod files")
    }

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

    fn grouped(&self, query: &str) -> (Arc<Vec<usize>>, Arc<ModsGroupedLayout>) {
        if let Some(cache) = self
            .query_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            && cache.query == query
        {
            return (Arc::clone(&cache.indices), Arc::clone(&cache.layout));
        }
        let started = Instant::now();
        let indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                let pack_name = self
                    .pack_names
                    .get(&mod_entry_parent_dir(&entry.path))
                    .map(String::as_str);
                mod_matches_search(entry, query, pack_name)
            })
            .map(|(index, _)| index)
            .collect();
        let indices = Arc::new(indices);
        let layout = Arc::new(build_mod_layout(
            &self.entries,
            indices.as_slice(),
            &self.folder_counts,
        ));
        *self
            .query_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(ModsQueryCache {
            query: query.to_owned(),
            indices: Arc::clone(&indices),
            layout: Arc::clone(&layout),
        });
        util::log_timing(
            &format!("mods grouped layout ({} entries)", indices.len()),
            started,
        );
        (indices, layout)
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

fn mod_matches_search(entry: &ModEntry, query: &str, pack_name: Option<&str>) -> bool {
    if query.is_empty() {
        return true;
    }
    entry.display_name().to_lowercase().contains(query)
        || pack_name.is_some_and(|name| name.to_lowercase().contains(query))
        || entry.path.to_string_lossy().to_lowercase().contains(query)
        || entry.kind.label().to_lowercase().contains(query)
        || entry.note.to_lowercase().contains(query)
        || entry
            .sha256
            .as_deref()
            .is_some_and(|hash| hash.to_lowercase().starts_with(query))
}

fn mod_entry_parent_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or_else(|| Path::new("")).to_path_buf()
}

fn mod_folder_counts(entries: &[ModEntry]) -> HashMap<PathBuf, usize> {
    let mut counts = HashMap::new();
    for entry in entries {
        *counts.entry(mod_entry_parent_dir(&entry.path)).or_default() += 1;
    }
    counts
}

fn mod_pack_display_name(dir: &Path) -> String {
    dir.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let pretty = pretty_path(dir);
            if pretty.trim().is_empty() {
                "Mod files".to_string()
            } else {
                pretty
            }
        })
}

enum ModLibraryListItem {
    Single(usize),
    Pack { dir: PathBuf, indices: Vec<usize> },
}

/// Group filtered Mod Library indices by exact parent folder while preserving
/// the library's sorted order. Folders with 2+ visible mods become collapsible
/// Mod Packs; a lone mod in its folder stays a normal row.
fn group_mod_entries(
    entries: &[ModEntry],
    indices: &[usize],
    folder_counts: &HashMap<PathBuf, usize>,
) -> Vec<ModLibraryListItem> {
    let mut order = Vec::new();
    let mut packs: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for &index in indices {
        let Some(entry) = entries.get(index) else {
            continue;
        };
        let dir = mod_entry_parent_dir(&entry.path);
        if folder_counts.get(&dir).copied().unwrap_or(0) >= 2 {
            if !packs.contains_key(&dir) {
                order.push(ModLibraryListItem::Pack {
                    dir: dir.clone(),
                    indices: Vec::new(),
                });
            }
            packs.entry(dir).or_default().push(index);
        } else {
            order.push(ModLibraryListItem::Single(index));
        }
    }
    order
        .into_iter()
        .map(|item| match item {
            ModLibraryListItem::Pack { dir, .. } => ModLibraryListItem::Pack {
                indices: packs.remove(&dir).unwrap_or_default(),
                dir,
            },
            ModLibraryListItem::Single(index) => ModLibraryListItem::Single(index),
        })
        .collect()
}

fn mod_folder_paths(entries: &[ModEntry]) -> HashMap<PathBuf, Arc<[PathBuf]>> {
    let mut grouped: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for entry in entries {
        grouped
            .entry(mod_entry_parent_dir(&entry.path))
            .or_default()
            .push(entry.path.clone());
    }
    grouped
        .into_iter()
        .map(|(dir, paths)| (dir, Arc::from(paths)))
        .collect()
}

fn mod_pack_totals(entries: &[ModEntry]) -> HashMap<PathBuf, (usize, u64)> {
    let mut totals: HashMap<PathBuf, (usize, u64)> = HashMap::new();
    for entry in entries {
        let total = totals.entry(mod_entry_parent_dir(&entry.path)).or_default();
        total.0 += 1;
        total.1 = total.1.saturating_add(entry.size);
    }
    totals
}

fn build_mod_layout(
    entries: &[ModEntry],
    indices: &[usize],
    folder_counts: &HashMap<PathBuf, usize>,
) -> ModsGroupedLayout {
    let totals = mod_pack_totals(entries);
    let mut packs = Vec::new();
    let mut singles = Vec::new();
    for item in group_mod_entries(entries, indices, folder_counts) {
        match item {
            ModLibraryListItem::Pack { dir, indices } => {
                let (total_files, total_size) = totals.get(&dir).copied().unwrap_or_default();
                packs.push(ModPackGroup {
                    dir,
                    indices,
                    total_files,
                    total_size,
                });
            }
            ModLibraryListItem::Single(index) => singles.push(index),
        }
    }
    ModsGroupedLayout { packs, singles }
}

fn mod_pack_names_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for pack in &state.mod_pack_names {
        pack.path.hash(&mut hasher);
        pack.name.hash(&mut hasher);
    }
    hasher.finish()
}

fn paint_mod_pack_chevron(
    painter: &egui::Painter,
    rect: egui::Rect,
    expanded: bool,
    color: Color32,
) {
    let s = rect.width().min(rect.height()).max(4.0);
    let rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(s));
    let p = |x: f32, y: f32| egui::pos2(rect.min.x + x * s, rect.min.y + y * s);
    let stroke = Stroke::new((s * 0.13).clamp(1.7, 2.4), color);
    let points = if expanded {
        vec![p(0.25, 0.38), p(0.50, 0.65), p(0.75, 0.38)]
    } else {
        vec![p(0.38, 0.25), p(0.65, 0.50), p(0.38, 0.75)]
    };
    painter.add(egui::Shape::line(points, stroke));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModPackHeaderAction {
    None,
    Toggle,
    Edit,
    Relink,
    Forget,
}

#[allow(clippy::too_many_arguments)]
fn mod_pack_header(
    ui: &mut Ui,
    dir: &Path,
    name: &str,
    visible_count: usize,
    file_count: usize,
    total_size: u64,
    expanded: bool,
    allow_edit: bool,
    missing: usize,
) -> ModPackHeaderAction {
    let width = ui.available_width().max(160.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 72.0), Sense::click());
    let hovered = response.hovered() || response.has_focus();
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if hovered { CARD_HOVER } else { CARD };
    let stroke = if expanded || hovered {
        alpha(ACCENT, 120)
    } else {
        alpha(BORDER, 220)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(14), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    if response.has_focus() {
        widgets::paint_focus_ring(painter, rect, 14);
    }

    let inner = rect.shrink2(vec2(14.0, 10.0));
    let mut row_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row_ui.set_width(inner.width());
    row_ui.set_height(inner.height());
    row_ui.spacing_mut().item_spacing.x = 10.0;

    let (tile, _) = row_ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    row_ui
        .painter()
        .rect_filled(tile, CornerRadius::same(10), alpha(ACCENT, 20));
    row_ui.painter().rect_stroke(
        tile,
        CornerRadius::same(10),
        Stroke::new(1.0, alpha(ACCENT, 40)),
        StrokeKind::Inside,
    );
    paint_icon(
        row_ui.painter(),
        egui::Rect::from_center_size(tile.center(), Vec2::splat(21.0)),
        Icon::Folder,
        ACCENT_HOVER,
    );

    let chevron_w = 24.0;
    let controls_w = if allow_edit { 96.0 } else { chevron_w };
    let text_w = (row_ui.available_width() - controls_w - 10.0).max(120.0);
    let file_text = format!(
        "{} mod{}",
        file_count,
        if file_count == 1 { "" } else { "s" }
    );
    let size_text = util::human_size(total_size);
    let pack_text = "Mod pack";
    let shown_text = (visible_count < file_count).then(|| format!("{visible_count} shown"));
    let missing_text = (missing > 0).then(|| format!("{missing} missing"));
    row_ui.allocate_ui_with_layout(vec2(text_w, 48.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(text_w);
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let pill_font = theme::semibold(11.0);
            let pill_w = |text: &str| {
                ui.painter()
                    .layout_no_wrap(text.to_uppercase(), pill_font.clone(), TEXT)
                    .size()
                    .x
                    + 16.0
            };
            let pills_w = pill_w(pack_text)
                + pill_w(&file_text)
                + pill_w(&size_text)
                + 12.0
                + shown_text
                    .as_deref()
                    .map(|text| 6.0 + pill_w(text))
                    .unwrap_or(0.0)
                + missing_text
                    .as_deref()
                    .map(|text| 6.0 + pill_w(text))
                    .unwrap_or(0.0);
            let name_w = (text_w - pills_w - 6.0).max(60.0);
            let shown_name =
                widgets::truncate_to_width(ui.painter(), name, theme::semibold(16.0), name_w);
            ui.add(
                Label::new(
                    RichText::new(shown_name)
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                )
                .truncate(),
            )
            .on_hover_text(name);
            pill(ui, pack_text, HIGHLIGHT, alpha(ACCENT, 32));
            pill(ui, &file_text, ACCENT_HOVER, alpha(ACCENT, 22));
            pill(ui, &size_text, TEXT_MUTED, alpha(TEXT, 16));
            if let Some(text) = shown_text.as_deref() {
                pill(ui, text, TEXT_MUTED, alpha(TEXT, 16)).on_hover_text(
                    "Only files matching the current search are listed below; pack counts and actions cover the whole pack.",
                );
            }
            if let Some(text) = missing_text.as_deref() {
                pill(ui, text, DANGER, alpha(DANGER, 26)).on_hover_text(
                    "Some files in this pack are missing from disk — use the \u{22ef} menu to relink them.",
                );
            }
        });
        ui.add(
            Label::new(
                RichText::new(pretty_path(dir))
                    .font(theme::mono(11.5))
                    .color(TEXT_FAINT),
            )
            .truncate(),
        )
        .on_hover_text(format!(
            "{}\n{} mod{} · {}{} · click to {}",
            dir.display(),
            file_count,
            if file_count == 1 { "" } else { "s" },
            util::human_size(total_size),
            if visible_count < file_count {
                format!(" · {visible_count} of {file_count} shown by search")
            } else {
                String::new()
            },
            if expanded { "collapse" } else { "expand" }
        ));
    });
    let mut edit_clicked = false;
    let mut relink_clicked = false;
    let mut forget_clicked = false;
    let mut menu_trigger_used = false;
    if allow_edit {
        let edit = row_ui
            .add(
                IconBtn::ghost(Icon::Edit)
                    .size(26.0)
                    .icon_scale(0.45)
                    .label("Rename mod pack"),
            )
            .on_hover_text("Rename mod pack");
        if edit.clicked() {
            edit_clicked = true;
        }
        let popup_id = egui::Id::unique("mod-pack-actions").with(dir);
        let (menu_trigger, _) = widgets::overflow_menu(
            &mut row_ui,
            popup_id,
            "Mod pack actions",
            26.0,
            widgets::OVERFLOW_MENU_WIDTH,
            |ui| {
                let detail = if missing > 0 {
                    "Match missing files in a folder or one by one"
                } else {
                    "No files are missing"
                };
                let relink = ui
                    .add_enabled_ui(missing > 0, |ui| {
                        widgets::menu_item(ui, Icon::Link, "Relink missing\u{2026}", detail, false)
                    })
                    .inner;
                if missing > 0 && relink.clicked() {
                    relink_clicked = true;
                    ui.close();
                }
                widgets::menu_divider(ui);
                if widgets::menu_item(
                    ui,
                    Icon::Trash,
                    "Forget mod pack\u{2026}",
                    "Remove from library and profiles; files stay on disk",
                    true,
                )
                .clicked()
                {
                    forget_clicked = true;
                    ui.close();
                }
            },
        );
        menu_trigger_used = menu_trigger.clicked()
            || menu_trigger.is_pointer_button_down_on()
            || egui::Popup::is_id_open(ui.ctx(), popup_id);
    }
    let (chevron_rect, _) = row_ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
    paint_mod_pack_chevron(
        row_ui.painter(),
        chevron_rect,
        expanded,
        if hovered { ACCENT_HOVER } else { ACCENT },
    );

    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            if visible_count < file_count {
                format!("Mod pack {name}: {file_count} mods, {size_text}, {visible_count} shown")
            } else {
                format!("Mod pack {name}: {file_count} mods, {size_text}")
            },
        )
    });
    let keyboard_toggle = response.has_focus()
        && ui.input(|input| {
            input.key_pressed(egui::Key::Enter) || input.key_pressed(egui::Key::Space)
        });
    let clicked = response.clicked() || keyboard_toggle;
    let _ = response.on_hover_text(format!(
        "Mod pack \u{201c}{name}\u{201d} · click to {}",
        if expanded { "collapse" } else { "expand" }
    ));
    if forget_clicked {
        ModPackHeaderAction::Forget
    } else if relink_clicked {
        ModPackHeaderAction::Relink
    } else if edit_clicked {
        ModPackHeaderAction::Edit
    } else if clicked && !menu_trigger_used {
        ModPackHeaderAction::Toggle
    } else {
        ModPackHeaderAction::None
    }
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
        let pack_names_fingerprint = mod_pack_names_fingerprint(&self.state);
        if let Some((_, previous)) = &self.mods_snapshot_cache
            && previous.entries_fingerprint == entries_fingerprint
            && previous.usage_fingerprint == usage_fingerprint
            && previous.pack_names_fingerprint == pack_names_fingerprint
        {
            let snapshot = std::sync::Arc::clone(previous);
            self.mods_snapshot_cache =
                Some((self.state_revision, std::sync::Arc::clone(&snapshot)));
            return snapshot;
        }
        let started = Instant::now();
        let previous = self
            .mods_snapshot_cache
            .as_ref()
            .map(|(_, snapshot)| std::sync::Arc::clone(snapshot));
        let reuse_entries = previous
            .as_ref()
            .filter(|previous| previous.entries_fingerprint == entries_fingerprint);
        let reuse_usage = previous
            .as_ref()
            .filter(|previous| previous.usage_fingerprint == usage_fingerprint);
        let entries = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.entries))
            .unwrap_or_else(|| {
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
        let usage_by_path = reuse_usage
            .map(|previous| std::sync::Arc::clone(&previous.usage_by_path))
            .unwrap_or_else(|| {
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
        let folder_counts = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.folder_counts))
            .unwrap_or_else(|| std::sync::Arc::new(mod_folder_counts(&entries)));
        let folder_paths = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.folder_paths))
            .unwrap_or_else(|| std::sync::Arc::new(mod_folder_paths(&entries)));
        let pack_names: std::sync::Arc<HashMap<PathBuf, String>> = std::sync::Arc::new(
            self.state
                .mod_pack_names
                .iter()
                .map(|pack| (pack.path.clone(), pack.name.clone()))
                .collect(),
        );
        let pack_display_names = std::sync::Arc::new(
            folder_counts
                .keys()
                .map(|dir| {
                    let name = pack_names
                        .get(dir)
                        .cloned()
                        .unwrap_or_else(|| mod_pack_display_name(dir));
                    (dir.clone(), name)
                })
                .collect::<HashMap<_, _>>(),
        );
        let snapshot = std::sync::Arc::new(ModsViewSnapshot {
            entries,
            usage_by_path,
            folder_counts,
            folder_paths,
            used_total,
            total_bytes,
            entries_fingerprint,
            usage_fingerprint,
            pack_names,
            pack_display_names,
            pack_names_fingerprint,
            query_cache: Mutex::new(None),
            sizing_cache: Mutex::new(HashMap::new()),
        });
        self.mods_snapshot_cache = Some((self.state_revision, std::sync::Arc::clone(&snapshot)));
        util::log_timing("mods snapshot rebuild", started);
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
                let pack_count = snapshot
                    .folder_counts
                    .values()
                    .filter(|&&count| count >= 2)
                    .count();
                let mut parts = vec![
                    format!(
                        "{} mod{}",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    ),
                    format!("{used_total} in profiles"),
                    util::human_size(total_bytes),
                ];
                if pack_count > 0 {
                    parts.push(format!(
                        "{pack_count} mod pack{}",
                        if pack_count == 1 { "" } else { "s" }
                    ));
                }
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
            let (indices, layout) = snapshot.grouped(&query);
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

            if self.ui.mod_pack_edit.as_ref().is_some_and(|draft| {
                snapshot.folder_counts.get(&draft.dir).copied().unwrap_or(0) < 2
            }) {
                self.ui.mod_pack_edit = None;
            }
            let editing = self.ui.mod_edit.is_some() || self.ui.mod_pack_edit.is_some();
            let edit_path = self.ui.mod_edit.as_ref().map(|draft| draft.path.clone());
            let had_packs = !layout.packs.is_empty();
            if had_packs {
                widgets::section_intro(
                    ui,
                    "Mod packs",
                    "Mods in the same folder are grouped into a Mod Pack. Expand a pack to see its files, or use the \u{22ef} menu to relink missing files or forget the pack. Files stay on disk.",
                );
                ui.add_space(8.0);
            }
            for pack in &layout.packs {
                let dir = &pack.dir;
                let indices = &pack.indices;
                let editing_inside = edit_path
                    .as_ref()
                    .is_some_and(|path| indices.iter().any(|&index| &entries[index].path == path));
                let pack_editing = self
                    .ui
                    .mod_pack_edit
                    .as_ref()
                    .is_some_and(|draft| &draft.dir == dir);
                let force_expanded = filtering || editing_inside || pack_editing;
                let stored_expanded = self.ui.expanded_mod_packs.contains(dir);
                let expanded = force_expanded || stored_expanded;
                let pack_name = snapshot.pack_name(dir);
                let pack_paths: &[PathBuf] = snapshot
                    .folder_paths
                    .get(dir)
                    .map(|paths| paths.as_ref())
                    .unwrap_or(&[]);
                let missing_count = pack_paths
                    .iter()
                    .filter(|path| !self.file_check(path).present())
                    .count();
                if pack_editing {
                    self.mod_pack_edit_header(ui, dir, pack.total_size, expanded);
                } else {
                    match mod_pack_header(
                        ui,
                        dir,
                        pack_name,
                        indices.len(),
                        pack.total_files,
                        pack.total_size,
                        expanded,
                        true,
                        missing_count,
                    ) {
                        ModPackHeaderAction::Toggle if !force_expanded => {
                            if stored_expanded {
                                self.ui.expanded_mod_packs.remove(dir);
                            } else {
                                self.ui.expanded_mod_packs.insert(dir.clone());
                            }
                        }
                        ModPackHeaderAction::Edit => {
                            self.ui.mod_pack_edit = Some(ModPackEditDraft {
                                dir: dir.clone(),
                                name: pack_name.to_owned(),
                                focus: true,
                            });
                        }
                        ModPackHeaderAction::Relink => {
                            let missing = pack_paths
                                .iter()
                                .filter(|path| !self.file_check(path).present())
                                .cloned()
                                .map(|path| (path, Vec::new()))
                                .collect();
                            self.start_bulk_relink(
                                BulkRelinkKind::ModPack,
                                pack_name.to_owned(),
                                missing,
                            );
                        }
                        ModPackHeaderAction::Forget => {
                            self.open_forget_dialog(
                                LibraryItemKind::ModPack,
                                pack_name.to_owned(),
                                pack_paths.to_vec(),
                            );
                        }
                        _ => {}
                    }
                }
                if expanded {
                    ui.add_space(6.0);
                    ui.indent(("mod-pack-children", dir), |ui| {
                        for &index in indices {
                            self.mods_list_row(
                                ui,
                                &snapshot,
                                &entries[index],
                                usage_by_path,
                                editing,
                            );
                        }
                    });
                } else {
                    ui.add_space(8.0);
                }
            }
            if !layout.singles.is_empty() {
                if had_packs {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("INDIVIDUAL MODS")
                            .font(theme::semibold(10.5))
                            .color(TEXT_FAINT),
                    );
                    ui.add_space(4.0);
                }
                for &index in &layout.singles {
                    self.mods_list_row(ui, &snapshot, &entries[index], usage_by_path, editing);
                }
            }
        });
    }

    fn mods_list_row(
        &mut self,
        ui: &mut Ui,
        snapshot: &ModsViewSnapshot,
        entry: &ModEntry,
        usage_by_path: &HashMap<PathBuf, Vec<(String, bool)>>,
        editing: bool,
    ) {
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
        let outer_w = ui.available_width();
        let sizing =
            snapshot.row_sizing(ui.ctx(), (outer_w - 28.0).max(1.0), missing, has_checksum);
        let outer_h = sizing.outer_h;
        let row_top = ui.cursor().min.y;
        let clip = ui.clip_rect();
        // Keep a small overscan so rows entering the viewport while scrolling
        // are already laid out; offscreen rows still reserve their exact height
        // without building widgets/text layouts.
        let near_viewport =
            editing || (row_top <= clip.max.y + 80.0 && row_top + outer_h >= clip.min.y - 80.0);
        if near_viewport {
            self.mods_row(ui, entry, usage, sizing);
            ui.add_space(8.0);
        } else {
            // A rendered Frame advances outer_h + item spacing (8), then the
            // loop adds 8; add_space advances without item spacing, so reserve
            // the full outer_h + 16 here.
            ui.add_space(outer_h + 16.0);
        }
    }

    fn mod_pack_edit_header(&mut self, ui: &mut Ui, dir: &Path, total_size: u64, expanded: bool) {
        let Some(mut draft) = self.ui.mod_pack_edit.take() else {
            return;
        };
        if draft.dir != dir {
            self.ui.mod_pack_edit = Some(draft);
            return;
        }
        let width = ui.available_width().max(160.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, 72.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(14), CARD);
        painter.rect_stroke(
            rect,
            CornerRadius::same(14),
            Stroke::new(1.0, alpha(ACCENT, 130)),
            StrokeKind::Inside,
        );
        let inner = rect.shrink2(vec2(14.0, 10.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        row_ui.set_width(inner.width());
        row_ui.set_height(inner.height());
        row_ui.spacing_mut().item_spacing.x = 10.0;

        let (tile, _) = row_ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
        row_ui
            .painter()
            .rect_filled(tile, CornerRadius::same(10), alpha(ACCENT, 20));
        row_ui.painter().rect_stroke(
            tile,
            CornerRadius::same(10),
            Stroke::new(1.0, alpha(ACCENT, 40)),
            StrokeKind::Inside,
        );
        paint_icon(
            row_ui.painter(),
            egui::Rect::from_center_size(tile.center(), Vec2::splat(21.0)),
            Icon::Folder,
            ACCENT_HOVER,
        );

        let text_w = (row_ui.available_width() - 24.0 - 10.0).max(160.0);
        let mut save = false;
        let mut cancel = false;
        let field_id = egui::Id::unique("mod-pack-name-edit").with(dir);
        row_ui.allocate_ui_with_layout(vec2(text_w, 48.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let save_w = 58.0;
                let cancel_w = 64.0;
                let field_w = (text_w - save_w - cancel_w - 12.0).clamp(110.0, 360.0);
                let response = ui.add(
                    TextEdit::singleline(&mut draft.name)
                        .id(field_id)
                        .align(Align2::LEFT_CENTER)
                        .hint_text(
                            RichText::new(format!(
                                "Mod pack name ({})",
                                mod_pack_display_name(dir)
                            ))
                            .color(TEXT_FAINT),
                        )
                        .font(theme::body(13.0))
                        .desired_width(field_w)
                        .margin(Margin::symmetric(8, 5)),
                );
                if draft.focus {
                    response.request_focus();
                    draft.focus = false;
                }
                if ui
                    .add(Btn::primary("Save").icon(Icon::Check).small().height(28.0))
                    .clicked()
                {
                    save = true;
                }
                if ui.add(Btn::ghost("Cancel").small().height(28.0)).clicked() {
                    cancel = true;
                }
            });
            let path_text = format!("{}  ·  {}", pretty_path(dir), util::human_size(total_size));
            ui.add(
                Label::new(
                    RichText::new(path_text)
                        .font(theme::mono(11.5))
                        .color(TEXT_FAINT),
                )
                .truncate(),
            )
            .on_hover_text(dir.display().to_string());
        });
        let (chevron_rect, _) = row_ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
        paint_mod_pack_chevron(row_ui.painter(), chevron_rect, expanded, ACCENT);
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            save = true;
        }
        if save && !cancel {
            if !self.set_mod_pack_name(dir, &draft.name) {
                draft.focus = false;
                self.ui.mod_pack_edit = Some(draft);
            }
        } else if !cancel {
            draft.focus = false;
            self.ui.mod_pack_edit = Some(draft);
        }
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
                        if ui
                            .add(
                                IconBtn::ghost(Icon::Trash)
                                    .size(32.0)
                                    .label("Forget mod from library"),
                            )
                            .on_hover_text(
                                "Forget this mod (removes it from profiles and playlists; the file stays on disk)",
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
            self.open_forget_dialog(
                LibraryItemKind::Mod,
                entry.display_name(),
                vec![entry.path.clone()],
            );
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
        assert!(mod_matches_search(&entry, "", None));
        assert!(mod_matches_search(&entry, "cool pack", None));
        assert!(mod_matches_search(&entry, "pk3", None));
        assert!(mod_matches_search(&entry, "mycoolmod", None));
        assert!(mod_matches_search(&entry, "abcdef", None));
        assert!(mod_matches_search(&entry, "favourite", None));
        assert!(!mod_matches_search(&entry, "herpq", None));
        assert!(mod_matches_search(
            &entry,
            "cool collection",
            Some("Cool Collection")
        ));
        assert!(!mod_matches_search(&entry, "cool collection", None));
    }

    fn pack_entry(path: &str) -> ModEntry {
        ModEntry {
            path: PathBuf::from(path),
            map_only: false,
            ..Default::default()
        }
    }

    #[test]
    fn groups_same_folder_mods_into_packs_and_keeps_single_files_plain() {
        let entries = vec![
            pack_entry("/mods/pack/a.pk3"),
            pack_entry("/mods/single.pk3"),
            pack_entry("/mods/pack/b.pk3"),
            pack_entry("/other/c.pk3"),
        ];
        let counts = mod_folder_counts(&entries);
        let items = group_mod_entries(&entries, &[0, 1, 2, 3], &counts);
        assert_eq!(items.len(), 3);
        match &items[0] {
            ModLibraryListItem::Pack { dir, indices } => {
                assert_eq!(dir, &PathBuf::from("/mods/pack"));
                assert_eq!(indices, &vec![0, 2]);
            }
            _ => panic!("first item should be the /mods/pack pack"),
        }
        assert!(matches!(items[1], ModLibraryListItem::Single(1)));
        assert!(matches!(items[2], ModLibraryListItem::Single(3)));

        let filtered = group_mod_entries(&entries, &[2], &counts);
        match &filtered[0] {
            ModLibraryListItem::Pack { dir, indices } => {
                assert_eq!(dir, &PathBuf::from("/mods/pack"));
                assert_eq!(indices, &vec![2]);
            }
            _ => panic!("filtered pack file should stay in its pack"),
        }
    }

    #[test]
    fn snapshot_grouped_layout_cache_reuses_query_and_caches_pack_paths() {
        let entries = vec![
            pack_entry("/mods/pack/a.pk3"),
            pack_entry("/mods/single.pk3"),
            pack_entry("/mods/pack/b.pk3"),
            pack_entry("/other/c.pk3"),
        ];
        let counts = mod_folder_counts(&entries);
        let folder_paths = mod_folder_paths(&entries);
        let pack_display_names = counts
            .keys()
            .map(|dir| (dir.clone(), mod_pack_display_name(dir)))
            .collect::<HashMap<_, _>>();
        assert_eq!(
            folder_paths[Path::new("/mods/pack")].as_ref(),
            &[
                PathBuf::from("/mods/pack/a.pk3"),
                PathBuf::from("/mods/pack/b.pk3"),
            ]
        );
        let snapshot = ModsViewSnapshot {
            entries: Arc::new(entries),
            usage_by_path: Arc::new(HashMap::new()),
            folder_counts: Arc::new(counts),
            folder_paths: Arc::new(folder_paths),
            used_total: 0,
            total_bytes: 0,
            entries_fingerprint: 0,
            usage_fingerprint: 0,
            pack_names: Arc::new(HashMap::new()),
            pack_display_names: Arc::new(pack_display_names),
            pack_names_fingerprint: 0,
            query_cache: Mutex::new(None),
            sizing_cache: Mutex::new(HashMap::new()),
        };
        let (indices, layout) = snapshot.grouped("");
        assert_eq!(indices.as_slice(), &[0, 1, 2, 3]);
        assert_eq!(layout.packs.len(), 1);
        assert_eq!(layout.packs[0].dir, PathBuf::from("/mods/pack"));
        assert_eq!(layout.packs[0].indices, vec![0, 2]);
        assert_eq!(layout.singles, vec![1, 3]);

        let (cached_indices, cached_layout) = snapshot.grouped("");
        assert!(Arc::ptr_eq(&indices, &cached_indices));
        assert!(Arc::ptr_eq(&layout, &cached_layout));

        let (filtered, filtered_layout) = snapshot.grouped("single");
        assert_eq!(filtered.as_slice(), &[1]);
        assert!(filtered_layout.packs.is_empty());
        assert_eq!(filtered_layout.singles, vec![1]);
    }

    #[test]
    fn filtered_pack_layout_keeps_full_pack_totals() {
        let mut a = pack_entry("/mods/pack/a.pk3");
        let b = pack_entry("/mods/pack/b.pk3");
        a.size = 120;
        let mut b = b;
        b.size = 380;
        let entries = vec![a, b, pack_entry("/mods/other/c.pk3")];
        let counts = mod_folder_counts(&entries);
        let layout = build_mod_layout(&entries, &[1], &counts);
        assert_eq!(layout.packs.len(), 1);
        assert_eq!(layout.packs[0].indices, vec![1]);
        assert_eq!(layout.packs[0].total_files, 2);
        assert_eq!(layout.packs[0].total_size, 500);
    }

    #[test]
    fn mod_pack_header_overflow_opens_menu_without_toggling() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let dir = Path::new("/mods/pack");
        let popup_id = egui::Id::unique("mod-pack-actions").with(dir);
        let mut action = ModPackHeaderAction::None;
        let run =
            |ctx: &egui::Context, events: Vec<egui::Event>, action: &mut ModPackHeaderAction| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        vec2(900.0, 200.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    *action = mod_pack_header(ui, dir, "pack", 2, 2, 0, false, true, 1);
                });
                output.textures_delta.clear();
            };
        run(&ctx, Vec::new(), &mut action);
        let target = egui::pos2(839.0, 36.0);
        run(&ctx, vec![egui::Event::PointerMoved(target)], &mut action);
        run(
            &ctx,
            vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut action,
        );
        run(
            &ctx,
            vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut action,
        );
        assert_eq!(action, ModPackHeaderAction::None);
        assert!(
            egui::Popup::is_id_open(&ctx, popup_id),
            "the overflow trigger opens its actions menu"
        );
    }

    #[test]
    fn mod_pack_header_click_reports_toggle() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let run = |events: Vec<egui::Event>| -> (ModPackHeaderAction, egui::Rect) {
            let mut action = ModPackHeaderAction::None;
            let mut header_rect = egui::Rect::NOTHING;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    vec2(900.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let before = ui.cursor().min;
                let width = ui.available_width();
                action = mod_pack_header(
                    ui,
                    Path::new("/mods/pack"),
                    "pack",
                    2,
                    2,
                    0,
                    false,
                    false,
                    0,
                );
                header_rect = egui::Rect::from_min_size(before, vec2(width, 72.0));
            });
            output.textures_delta.clear();
            (action, header_rect)
        };
        let (_, header_rect) = run(Vec::new());
        let center = header_rect.center();
        run(vec![egui::Event::PointerMoved(center)]);
        run(vec![egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        let (action, _) = run(vec![egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert_eq!(action, ModPackHeaderAction::Toggle);
    }
}
