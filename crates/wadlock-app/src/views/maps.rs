//! Map Library and per-profile map selection/playlists.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{
    self, Align, Align2, CornerRadius, Label, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, vec2,
};
use wadlock_core::compat::CompatibilityReport;
use wadlock_core::library;
use wadlock_core::model::{AppState, GameFamily, MapPlaylist, MapPlaylistEntry, ModEntry, Profile};
use wadlock_core::util;

use crate::app::{
    BulkRelinkKind, LibraryItemKind, LoadoutAction, MapPackEditDraft, MapPlaylistDraft, ModalState,
    RelinkTarget, View, WadlockApp, page_scroll,
};
use crate::options::{panel_card, row_divider, setting_row};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path,
};

pub(crate) struct MapLibrarySnapshot {
    pub entries: Arc<Vec<ModEntry>>,
    pub map_names: Arc<BTreeMap<PathBuf, String>>,
    pub playlists: Arc<Vec<MapPlaylist>>,
    /// Cached profile/playlist usage counts per map path, recomputed only
    /// when usage inputs change instead of scanning state per card/frame.
    pub usage_by_path: Arc<HashMap<PathBuf, (usize, usize)>>,
    /// Number of map files in each source folder; folders with 2+ files are
    /// shown as collapsible Map Packs in the Map Library.
    folder_counts: Arc<HashMap<PathBuf, usize>>,
    /// Full member paths for each exact source folder, cached once per
    /// snapshot so pack actions and missing counts never rescan every entry.
    folder_paths: Arc<HashMap<PathBuf, Arc<[PathBuf]>>>,
    /// Custom Map Pack names keyed by parent folder (empty → folder name).
    pack_names: Arc<HashMap<PathBuf, String>>,
    pack_display_names: Arc<HashMap<PathBuf, String>>,
    pack_names_fingerprint: u64,
    entries_fingerprint: u64,
    playlists_fingerprint: u64,
    usage_fingerprint: u64,
    layout_fingerprint: u64,
    /// Cached filtered indices and pack grouping for the active search query.
    query_cache: Mutex<Option<MapQueryCache>>,
}

struct MapQueryCache {
    query: String,
    indices: Arc<Vec<usize>>,
    layout: Arc<MapGroupedLayout>,
}

struct MapGroupedLayout {
    packs: Vec<MapPackGroup>,
    singles: Vec<usize>,
}

struct MapPackGroup {
    dir: PathBuf,
    indices: Vec<usize>,
    total_files: usize,
    total_maps: usize,
    total_size: u64,
}

impl MapLibrarySnapshot {
    fn pack_name(&self, dir: &Path) -> &str {
        self.pack_display_names
            .get(dir)
            .map(String::as_str)
            .unwrap_or("Map files")
    }

    fn grouped(&self, query: &str) -> (Arc<Vec<usize>>, Arc<MapGroupedLayout>) {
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
                    .get(&map_entry_parent_dir(&entry.path))
                    .map(String::as_str);
                map_matches_search(entry, query, pack_name)
            })
            .map(|(index, _)| index)
            .collect();
        let indices = Arc::new(indices);
        let layout = Arc::new(build_map_layout(
            &self.entries,
            indices.as_slice(),
            &self.folder_counts,
        ));
        *self
            .query_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(MapQueryCache {
            query: query.to_owned(),
            indices: Arc::clone(&indices),
            layout: Arc::clone(&layout),
        });
        util::log_timing(
            &format!("map grouped layout ({} entries)", indices.len()),
            started,
        );
        (indices, layout)
    }
}

/// Persistent measured row advances for Map Library and profile Maps views.
/// Kept outside state snapshots so unrelated state changes do not force a full
/// remeasurement frame; cleared only when layout-affecting map/playlist data
/// changes (tracked by the snapshot's layout fingerprint).
#[derive(Default)]
pub(crate) struct MapLibraryRowHeights {
    /// Measured full-row advances (including the trailing 12 px gap) keyed by
    /// path and layout width; used to cull off-screen cards after first layout.
    pub entry_heights: Mutex<HashMap<(PathBuf, u32), f32>>,
    /// Same measured-advance cache for playlist cards, keyed by playlist id
    /// and layout width.
    pub playlist_heights: Mutex<HashMap<(String, u32), f32>>,
    /// Measured advance of one row in the expanded playlist editor, keyed by
    /// playlist id and layout width. Lets long playlists cull off-screen rows
    /// while keeping placeholder rects for drag-drop targeting.
    pub playlist_entry_heights: Mutex<HashMap<(String, u32), f32>>,
    /// Measured advance of one row in the profile Maps tab's Map Library
    /// picker, keyed by path and layout width.
    pub profile_picker_heights: Mutex<HashMap<(PathBuf, u32), f32>>,
    layout_fingerprint: Mutex<Option<u64>>,
}

impl MapLibraryRowHeights {
    fn prepare_layout(&self, fingerprint: u64) {
        let mut last = self
            .layout_fingerprint
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if *last == Some(fingerprint) {
            return;
        }
        *last = Some(fingerprint);
        self.entry_heights
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.playlist_heights
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.playlist_entry_heights
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.profile_picker_heights
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
    }
}

/// Cache key for the profile Maps tab's derived source/slot/playlist state.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProfileMapsCacheKey {
    profile_id: String,
    state_revision: u64,
    report_pending: bool,
    report_key: Option<u64>,
    file_generation: u64,
}

/// Derived per-profile map sources, slot owners/conflicts and playlist missing
/// counts, reused across frames until the profile/report/file-check generation
/// changes instead of rebuilding BTreeMaps and scanning playlists every frame.
pub(crate) struct ProfileMapsDerived {
    sources: Vec<(String, Vec<String>)>,
    slot_owners: BTreeMap<String, Vec<String>>,
    winners: BTreeMap<String, String>,
    all_slots: BTreeSet<String>,
    conflicts: Vec<String>,
    playlist_missing_counts: HashMap<String, PlaylistMissingCount>,
    profile_mod_state: HashMap<PathBuf, ProfileMapState>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct PlaylistMissingCount {
    /// Unique playlist files that are missing or no longer in the Map Library.
    pub files: usize,
    /// Playlist entries pointing at those missing files (a file may repeat).
    pub entries: usize,
}

fn playlist_missing_count_for(
    playlist: &MapPlaylist,
    mut is_missing: impl FnMut(&Path) -> bool,
) -> PlaylistMissingCount {
    let mut count = PlaylistMissingCount::default();
    let mut paths: HashSet<&Path> = HashSet::new();
    for entry in &playlist.entries {
        if is_missing(&entry.path) {
            count.entries += 1;
            paths.insert(entry.path.as_path());
        }
    }
    count.files = paths.len();
    count
}

#[derive(Clone, Copy, Debug)]
enum ProfileMapState {
    Loadout { index: usize, enabled: bool },
    MapFile { index: usize, enabled: bool },
}

enum ProfileMapAction {
    ToggleLoadout { index: usize, enabled: bool },
    ToggleMapFile { index: usize, enabled: bool },
    AddMapFile(PathBuf),
}

fn family_color(family: GameFamily) -> egui::Color32 {
    match family {
        GameFamily::Doom1 => HIGHLIGHT,
        GameFamily::Doom2 => ACCENT_HOVER,
        GameFamily::Heretic => SUCCESS,
        GameFamily::Hexen => WARNING,
        GameFamily::Strife => INFO,
        GameFamily::Chex => HIGHLIGHT,
        GameFamily::Unknown => TEXT_FAINT,
    }
}

fn map_matches_search(entry: &ModEntry, query: &str, pack_name: Option<&str>) -> bool {
    if query.is_empty() {
        return true;
    }
    entry.display_name().to_lowercase().contains(query)
        || pack_name.is_some_and(|name| name.to_lowercase().contains(query))
        || entry.path.to_string_lossy().to_lowercase().contains(query)
        || entry.note.to_lowercase().contains(query)
        || entry.kind.label().to_lowercase().contains(query)
        || entry.map_family.label().to_lowercase().contains(query)
        || entry
            .maps
            .iter()
            .any(|map| map.to_lowercase().contains(query))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaylistFormAction {
    Idle,
    Submit,
    Cancel,
}

fn playlist_edit_fields(ui: &mut Ui, draft: &mut MapPlaylistDraft) {
    ui.label(
        RichText::new("PLAYLIST NAME")
            .font(theme::semibold(10.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(2.0);
    ui.add(
        TextEdit::singleline(&mut draft.name)
            .id(egui::Id::unique("map-playlist-name"))
            .align(Align2::LEFT_CENTER)
            .hint_text("Playlist name (for example: Favourite Doom 2 maps)")
            .font(theme::body(13.5))
            .desired_width(ui.available_width())
            .margin(egui::Margin::symmetric(8, 6)),
    );
    ui.add_space(6.0);
    ui.label(
        RichText::new("DESCRIPTION / NOTE")
            .font(theme::semibold(10.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(2.0);
    ui.add(
        TextEdit::singleline(&mut draft.description)
            .id(egui::Id::unique("map-playlist-description"))
            .align(Align2::LEFT_CENTER)
            .hint_text("Optional note shown on the playlist and in profiles")
            .font(theme::body(12.5))
            .desired_width(ui.available_width())
            .margin(egui::Margin::symmetric(8, 6)),
    );
}

fn map_slots_text(entry: &ModEntry) -> String {
    if entry.maps.is_empty() {
        "No maps detected".to_string()
    } else {
        let shown: Vec<&str> = entry.maps.iter().take(8).map(String::as_str).collect();
        let mut text = shown.join(", ");
        if entry.maps.len() > shown.len() {
            text.push_str(&format!(" +{} more", entry.maps.len() - shown.len()));
        }
        text
    }
}

fn map_entries_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for entry in &state.mod_library {
        if entry.maps.is_empty() {
            continue;
        }
        entry.path.hash(&mut hasher);
        entry.title.hash(&mut hasher);
        entry.note.hash(&mut hasher);
        entry.kind.label().hash(&mut hasher);
        entry.map_family.label().hash(&mut hasher);
        entry.size.hash(&mut hasher);
        entry.maps.hash(&mut hasher);
    }
    hasher.finish()
}

fn map_playlists_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for playlist in &state.map_playlists {
        playlist.id.hash(&mut hasher);
        playlist.name.hash(&mut hasher);
        playlist.description.hash(&mut hasher);
        playlist.entries.len().hash(&mut hasher);
        for entry in &playlist.entries {
            entry.path.hash(&mut hasher);
            entry.map.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn map_usage_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for profile in &state.profiles {
        for entry in profile.all_mods() {
            entry.path.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn map_usage_by_path(state: &AppState, entries: &[ModEntry]) -> HashMap<PathBuf, (usize, usize)> {
    let mut profile_usage: HashMap<PathBuf, usize> = HashMap::new();
    for profile in &state.profiles {
        let mut seen = HashSet::new();
        for entry in profile.all_mods() {
            if seen.insert(entry.path.as_path()) {
                *profile_usage.entry(entry.path.clone()).or_default() += 1;
            }
        }
    }
    let mut playlist_usage: HashMap<PathBuf, usize> = HashMap::new();
    for playlist in &state.map_playlists {
        let mut seen = HashSet::new();
        for entry in &playlist.entries {
            if seen.insert(entry.path.as_path()) {
                *playlist_usage.entry(entry.path.clone()).or_default() += 1;
            }
        }
    }
    entries
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                (
                    profile_usage.get(&entry.path).copied().unwrap_or(0),
                    playlist_usage.get(&entry.path).copied().unwrap_or(0),
                ),
            )
        })
        .collect()
}

fn map_entry_parent_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or_else(|| Path::new("")).to_path_buf()
}

fn map_folder_counts(entries: &[ModEntry]) -> HashMap<PathBuf, usize> {
    let mut counts = HashMap::new();
    for entry in entries {
        *counts.entry(map_entry_parent_dir(&entry.path)).or_default() += 1;
    }
    counts
}

enum MapLibraryListItem {
    Single(usize),
    Pack { dir: PathBuf, indices: Vec<usize> },
}

/// Group filtered map-file indices by source folder while preserving the
/// library's sort order. Folders with 2+ map files become Map Packs; a lone
/// file in its folder stays a normal map card.
fn group_map_entries(
    entries: &[ModEntry],
    indices: &[usize],
    folder_counts: &HashMap<PathBuf, usize>,
) -> Vec<MapLibraryListItem> {
    let mut order = Vec::new();
    let mut packs: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for &index in indices {
        let Some(entry) = entries.get(index) else {
            continue;
        };
        let dir = map_entry_parent_dir(&entry.path);
        if folder_counts.get(&dir).copied().unwrap_or(0) >= 2 {
            if !packs.contains_key(&dir) {
                order.push(MapLibraryListItem::Pack {
                    dir: dir.clone(),
                    indices: Vec::new(),
                });
            }
            packs.entry(dir).or_default().push(index);
        } else {
            order.push(MapLibraryListItem::Single(index));
        }
    }
    order
        .into_iter()
        .map(|item| match item {
            MapLibraryListItem::Pack { dir, .. } => MapLibraryListItem::Pack {
                indices: packs.remove(&dir).unwrap_or_default(),
                dir,
            },
            MapLibraryListItem::Single(index) => MapLibraryListItem::Single(index),
        })
        .collect()
}

fn map_folder_paths(entries: &[ModEntry]) -> HashMap<PathBuf, Arc<[PathBuf]>> {
    let mut grouped: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for entry in entries {
        grouped
            .entry(map_entry_parent_dir(&entry.path))
            .or_default()
            .push(entry.path.clone());
    }
    grouped
        .into_iter()
        .map(|(dir, paths)| (dir, Arc::from(paths)))
        .collect()
}

fn map_pack_totals(entries: &[ModEntry]) -> HashMap<PathBuf, (usize, usize, u64)> {
    let mut totals: HashMap<PathBuf, (usize, usize, u64)> = HashMap::new();
    for entry in entries {
        let total = totals.entry(map_entry_parent_dir(&entry.path)).or_default();
        total.0 += 1;
        total.1 += entry.maps.len();
        total.2 = total.2.saturating_add(entry.size);
    }
    totals
}

fn build_map_layout(
    entries: &[ModEntry],
    indices: &[usize],
    folder_counts: &HashMap<PathBuf, usize>,
) -> MapGroupedLayout {
    let totals = map_pack_totals(entries);
    let mut packs = Vec::new();
    let mut singles = Vec::new();
    for item in group_map_entries(entries, indices, folder_counts) {
        match item {
            MapLibraryListItem::Pack { dir, indices } => {
                let (total_files, total_maps, total_size) =
                    totals.get(&dir).copied().unwrap_or_default();
                packs.push(MapPackGroup {
                    dir,
                    indices,
                    total_files,
                    total_maps,
                    total_size,
                });
            }
            MapLibraryListItem::Single(index) => singles.push(index),
        }
    }
    MapGroupedLayout { packs, singles }
}

fn map_pack_display_name(dir: &Path) -> String {
    dir.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let pretty = pretty_path(dir);
            if pretty.trim().is_empty() {
                "Map files".to_string()
            } else {
                pretty
            }
        })
}

fn paint_map_pack_chevron(
    painter: &egui::Painter,
    rect: egui::Rect,
    expanded: bool,
    color: egui::Color32,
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
enum MapPackHeaderAction {
    None,
    Toggle,
    Edit,
    Relink,
    Forget,
}

#[allow(clippy::too_many_arguments)]
fn map_pack_header(
    ui: &mut Ui,
    dir: &Path,
    name: &str,
    visible_count: usize,
    file_count: usize,
    map_count: usize,
    total_size: u64,
    expanded: bool,
    allow_edit: bool,
    missing: usize,
) -> MapPackHeaderAction {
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
        "{file_count} file{}",
        if file_count == 1 { "" } else { "s" }
    );
    let map_text = format!("{map_count} map{}", if map_count == 1 { "" } else { "s" });
    let pack_text = "Map pack";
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
                + pill_w(&map_text)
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
            pill(ui, &map_text, TEXT_MUTED, alpha(TEXT, 16));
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
        let path_text = format!("{}  ·  {}", pretty_path(dir), util::human_size(total_size));
        ui.add(
            Label::new(
                RichText::new(path_text.clone())
                    .font(theme::mono(11.5))
                    .color(TEXT_FAINT),
            )
            .truncate(),
        )
        .on_hover_text(format!(
            "{}\n{} file{} · {} map{} · {}{} · click to {}",
            dir.display(),
            file_count,
            if file_count == 1 { "" } else { "s" },
            map_count,
            if map_count == 1 { "" } else { "s" },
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
                    .label("Rename map pack"),
            )
            .on_hover_text("Rename map pack");
        if edit.clicked() {
            edit_clicked = true;
        }
        let popup_id = egui::Id::unique("map-pack-actions").with(dir);
        let (menu_trigger, _) = widgets::overflow_menu(
            &mut row_ui,
            popup_id,
            "Map pack actions",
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
                    "Forget map pack\u{2026}",
                    "Remove from library, profiles and playlists; files stay on disk",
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
    paint_map_pack_chevron(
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
                format!(
                    "Map pack {name}: {file_count} files, {map_count} maps, {visible_count} shown"
                )
            } else {
                format!("Map pack {name}: {file_count} files, {map_count} maps")
            },
        )
    });
    let keyboard_toggle = response.has_focus()
        && ui.input(|input| {
            input.key_pressed(egui::Key::Enter) || input.key_pressed(egui::Key::Space)
        });
    let clicked = response.clicked() || keyboard_toggle;
    let _ = response.on_hover_text(format!(
        "Map pack \u{201c}{name}\u{201d} · click to {}",
        if expanded { "collapse" } else { "expand" }
    ));
    if forget_clicked {
        MapPackHeaderAction::Forget
    } else if relink_clicked {
        MapPackHeaderAction::Relink
    } else if edit_clicked {
        MapPackHeaderAction::Edit
    } else if clicked && !menu_trigger_used {
        MapPackHeaderAction::Toggle
    } else {
        MapPackHeaderAction::None
    }
}

fn map_pack_names_fingerprint(state: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    for pack in &state.map_pack_names {
        pack.path.hash(&mut hasher);
        pack.name.hash(&mut hasher);
    }
    hasher.finish()
}

fn map_pack_custom_name(pack_names: &HashMap<PathBuf, String>, dir: &Path) -> String {
    pack_names
        .get(dir)
        .cloned()
        .unwrap_or_else(|| map_pack_display_name(dir))
}

fn map_pack_indices_for<'a>(items: &'a [MapLibraryListItem], dir: &Path) -> Option<&'a [usize]> {
    items.iter().find_map(|item| match item {
        MapLibraryListItem::Pack {
            dir: item_dir,
            indices,
        } if item_dir == dir => Some(indices.as_slice()),
        _ => None,
    })
}

fn first_map_in_pack(entries: &[ModEntry], indices: &[usize]) -> Option<(PathBuf, String)> {
    for &index in indices {
        let entry = entries.get(index)?;
        if let Some(map) = entry.maps.first() {
            return Some((entry.path.clone(), map.clone()));
        }
    }
    None
}

fn pending_maps_for_entry(entries: &[MapPlaylistEntry], entry: &ModEntry) -> usize {
    let existing: HashSet<String> = entries
        .iter()
        .filter(|existing| existing.path == entry.path)
        .map(|existing| existing.map.to_ascii_uppercase())
        .collect();
    entry
        .maps
        .iter()
        .map(|map| map.trim().to_ascii_uppercase())
        .filter(|map| util::valid_map_name(map) && !existing.contains(map))
        .count()
}

fn append_missing_entry_maps(entries: &mut Vec<MapPlaylistEntry>, entry: &ModEntry) -> usize {
    let mut existing: HashSet<String> = entries
        .iter()
        .filter(|existing| existing.path == entry.path)
        .map(|existing| existing.map.to_ascii_uppercase())
        .collect();
    let mut added = 0usize;
    for raw_map in &entry.maps {
        let map = raw_map.trim().to_ascii_uppercase();
        if util::valid_map_name(&map) && existing.insert(map.clone()) {
            entries.push(MapPlaylistEntry {
                path: entry.path.clone(),
                map,
            });
            added += 1;
        }
    }
    added
}

fn pack_duplicate_slots(entries: &[ModEntry], indices: &[usize]) -> usize {
    let mut owners: BTreeMap<String, HashSet<PathBuf>> = BTreeMap::new();
    for &index in indices {
        let Some(entry) = entries.get(index) else {
            continue;
        };
        for raw_map in &entry.maps {
            let map = raw_map.trim().to_ascii_uppercase();
            if util::valid_map_name(&map) {
                owners.entry(map).or_default().insert(entry.path.clone());
            }
        }
    }
    owners.values().filter(|files| files.len() > 1).count()
}

fn profile_map_picker_row(
    ui: &mut Ui,
    entry: &ModEntry,
    in_profile: Option<ProfileMapState>,
    heights: &mut HashMap<(PathBuf, u32), f32>,
    clip: egui::Rect,
    map_action: &mut Option<ProfileMapAction>,
) {
    let width_bucket = ui.available_width().max(1.0).round() as u32;
    let key = (entry.path.clone(), width_bucket);
    let row_top = ui.cursor().min.y;
    if let Some(&advance) = heights.get(&key)
        && (row_top > clip.max.y + 80.0 || row_top + advance < clip.min.y - 80.0)
    {
        ui.add_space(advance);
        return;
    }
    let row_before = ui.cursor().min.y;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(entry.display_name())
                    .font(theme::semibold(13.0))
                    .color(TEXT),
            );
            ui.label(
                RichText::new(format!(
                    "{} · {} maps · {}",
                    entry.map_family.short(),
                    entry.maps.len(),
                    map_slots_text(entry)
                ))
                .font(theme::body(11.5))
                .color(TEXT_FAINT),
            );
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match in_profile {
            Some(ProfileMapState::Loadout { index, enabled }) => {
                pill(
                    ui,
                    if enabled { "Enabled" } else { "Disabled" },
                    if enabled { SUCCESS } else { TEXT_FAINT },
                    if enabled {
                        alpha(SUCCESS, 24)
                    } else {
                        alpha(TEXT, 16)
                    },
                )
                .on_hover_text("Enabled in the visible profile Loadout");
                if ui
                    .add(
                        Btn::ghost(if enabled { "Disable" } else { "Enable" })
                            .small()
                            .height(28.0),
                    )
                    .clicked()
                {
                    *map_action = Some(ProfileMapAction::ToggleLoadout {
                        index,
                        enabled: !enabled,
                    });
                }
            }
            Some(ProfileMapState::MapFile { index, enabled }) => {
                pill(
                    ui,
                    if enabled { "Enabled" } else { "Disabled" },
                    if enabled { SUCCESS } else { TEXT_FAINT },
                    if enabled {
                        alpha(SUCCESS, 24)
                    } else {
                        alpha(TEXT, 16)
                    },
                )
                .on_hover_text(
                    "Selected on the profile Maps tab; loads with the profile but stays out of Loadout",
                );
                if ui
                    .add(
                        Btn::ghost(if enabled { "Disable" } else { "Enable" })
                            .small()
                            .height(28.0),
                    )
                    .clicked()
                {
                    *map_action = Some(ProfileMapAction::ToggleMapFile {
                        index,
                        enabled: !enabled,
                    });
                }
            }
            None => {
                if ui
                    .add(
                        Btn::new("Add to profile")
                            .icon(Icon::Plus)
                            .small()
                            .height(28.0),
                    )
                    .clicked()
                {
                    *map_action = Some(ProfileMapAction::AddMapFile(entry.path.clone()));
                }
            }
        });
    });
    ui.add_space(3.0);
    heights.insert(key, ui.cursor().min.y - row_before);
}

fn map_layout_fingerprint(entries: &[ModEntry], playlists: &[MapPlaylist]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for entry in entries {
        entry.path.hash(&mut hasher);
        entry.display_name().hash(&mut hasher);
        entry.note.hash(&mut hasher);
        entry.kind.label().hash(&mut hasher);
        entry.map_family.label().hash(&mut hasher);
        entry.maps.hash(&mut hasher);
    }
    for playlist in playlists {
        playlist.id.hash(&mut hasher);
        playlist.name.hash(&mut hasher);
        playlist.description.hash(&mut hasher);
        playlist.entries.len().hash(&mut hasher);
        for entry in &playlist.entries {
            entry.path.hash(&mut hasher);
            entry.map.hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl WadlockApp {
    fn map_library_snapshot(&mut self) -> std::sync::Arc<MapLibrarySnapshot> {
        if let Some((revision, snapshot)) = &self.map_library_snapshot_cache
            && *revision == self.state_revision
        {
            return std::sync::Arc::clone(snapshot);
        }
        let entries_fingerprint = map_entries_fingerprint(&self.state);
        let playlists_fingerprint = map_playlists_fingerprint(&self.state);
        let usage_fingerprint = map_usage_fingerprint(&self.state);
        let pack_names_fingerprint = map_pack_names_fingerprint(&self.state);
        let started = Instant::now();
        let previous = self
            .map_library_snapshot_cache
            .as_ref()
            .map(|(_, snapshot)| std::sync::Arc::clone(snapshot));
        if let Some(previous) = &previous
            && previous.entries_fingerprint == entries_fingerprint
            && previous.playlists_fingerprint == playlists_fingerprint
            && previous.usage_fingerprint == usage_fingerprint
            && previous.pack_names_fingerprint == pack_names_fingerprint
        {
            self.map_library_snapshot_cache =
                Some((self.state_revision, std::sync::Arc::clone(previous)));
            return std::sync::Arc::clone(previous);
        }
        let reuse_entries = previous
            .as_ref()
            .filter(|previous| previous.entries_fingerprint == entries_fingerprint);
        let entries = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.entries))
            .unwrap_or_else(|| std::sync::Arc::new(library::map_library_entries(&self.state)));
        let map_names = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.map_names))
            .unwrap_or_else(|| {
                std::sync::Arc::new(
                    entries
                        .iter()
                        .map(|entry| (entry.path.clone(), entry.display_name()))
                        .collect(),
                )
            });
        let reuse_playlists = previous
            .as_ref()
            .filter(|previous| previous.playlists_fingerprint == playlists_fingerprint);
        let playlists = reuse_playlists
            .map(|previous| std::sync::Arc::clone(&previous.playlists))
            .unwrap_or_else(|| std::sync::Arc::new(self.state.map_playlists.clone()));
        let reuse_usage = previous
            .as_ref()
            .filter(|previous| previous.usage_fingerprint == usage_fingerprint);
        let usage_by_path = reuse_usage
            .map(|previous| std::sync::Arc::clone(&previous.usage_by_path))
            .unwrap_or_else(|| std::sync::Arc::new(map_usage_by_path(&self.state, &entries)));
        let layout_fingerprint = if reuse_entries.is_some() && reuse_playlists.is_some() {
            previous
                .as_ref()
                .map(|previous| previous.layout_fingerprint)
                .unwrap_or_else(|| map_layout_fingerprint(&entries, &playlists))
        } else {
            map_layout_fingerprint(&entries, &playlists)
        };
        let reuse_entries = previous
            .as_ref()
            .filter(|previous| previous.entries_fingerprint == entries_fingerprint);
        let folder_counts = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.folder_counts))
            .unwrap_or_else(|| std::sync::Arc::new(map_folder_counts(&entries)));
        let folder_paths = reuse_entries
            .map(|previous| std::sync::Arc::clone(&previous.folder_paths))
            .unwrap_or_else(|| std::sync::Arc::new(map_folder_paths(&entries)));
        let pack_names: std::sync::Arc<HashMap<PathBuf, String>> = std::sync::Arc::new(
            self.state
                .map_pack_names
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
                        .unwrap_or_else(|| map_pack_display_name(dir));
                    (dir.clone(), name)
                })
                .collect::<HashMap<_, _>>(),
        );
        self.map_view_heights.prepare_layout(layout_fingerprint);
        let snapshot = std::sync::Arc::new(MapLibrarySnapshot {
            entries,
            map_names,
            playlists,
            usage_by_path,
            folder_counts,
            folder_paths,
            pack_names,
            pack_display_names,
            pack_names_fingerprint,
            entries_fingerprint,
            playlists_fingerprint,
            usage_fingerprint,
            layout_fingerprint,
            query_cache: Mutex::new(None),
        });
        self.map_library_snapshot_cache =
            Some((self.state_revision, std::sync::Arc::clone(&snapshot)));
        util::log_timing("map library snapshot rebuild", started);
        snapshot
    }

    pub(crate) fn maps_view(&mut self, ui: &mut Ui) {
        let (unscanned, changed_on_disk) = self.library_scan_status();
        let pending_scan = unscanned + changed_on_disk;
        // First open of the Map Library this session: pick up legacy Mod
        // Library entries that have not been inspected for map slots yet.
        if !self.ui.map_library_auto_scan_attempted
            && !self.jobs.lane_active(crate::jobs::JobLane::Library)
            && unscanned > 0
        {
            self.ui.map_library_auto_scan_attempted = true;
            self.start_library_refresh(None);
        }
        page_scroll(ui, "maps-scroll", |ui| {
            let snapshot = self.map_library_snapshot();
            let row_heights = Arc::clone(&self.map_view_heights);
            let entries = snapshot.entries.as_slice();
            let playlist_count = snapshot.playlists.len();
            let total_slots: usize = entries.iter().map(|entry| entry.maps.len()).sum();
            let pack_count = snapshot
                .folder_counts
                .values()
                .filter(|&&count| count >= 2)
                .count();

            let stats = {
                let mut parts = vec![
                    format!(
                        "{} map file{}",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    ),
                    format!(
                        "{} map slot{}",
                        total_slots,
                        if total_slots == 1 { "" } else { "s" }
                    ),
                ];
                if pack_count > 0 {
                    parts.push(format!(
                        "{} map pack{}",
                        pack_count,
                        if pack_count == 1 { "" } else { "s" }
                    ));
                }
                parts.push(format!(
                    "{} playlist{}",
                    playlist_count,
                    if playlist_count == 1 { "" } else { "s" }
                ));
                if changed_on_disk > 0 {
                    parts.push(format!("{changed_on_disk} changed on disk"));
                }
                if unscanned > 0 {
                    parts.push(format!("{unscanned} waiting for a map scan"));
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
                            Btn::primary("Add maps…")
                                .icon(Icon::Plus)
                                .height(38.0)
                                .width(150.0),
                        )
                        .on_hover_text(
                            "Add map files to the Map Library without assigning them to a profile",
                        )
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    ui.add_space(4.0);
                    if pending_scan > 0 {
                        let response = ui
                            .add_enabled(
                                !self.jobs.lane_active(crate::jobs::JobLane::Library),
                                Btn::new(if changed_on_disk > 0 {
                                    format!("Refresh library ({pending_scan})")
                                } else {
                                    format!("Scan for maps ({pending_scan})")
                                })
                                .icon(Icon::Refresh)
                                .height(38.0),
                            )
                            .on_hover_text(
                                "Recheck changed files and scan map slots in files that still need it",
                            );
                        if response.clicked() {
                            refresh_clicked = true;
                        }
                    }
                    if pending_scan > 0 {
                        ui.add_space(4.0);
                    }
                    let search_id = egui::Id::unique("wadlock-maps-search");
                    let focused = ui.memory(|memory| memory.has_focus(search_id));
                    let field_w = if self.ui.maps_search.is_empty() {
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
                                    TextEdit::singleline(&mut self.ui.maps_search)
                                        .id(search_id)
                                        .frame(egui::Frame::NONE)
                                        .align(Align2::LEFT_CENTER)
                                        .hint_text(RichText::new("Search maps").color(TEXT_FAINT))
                                        .font(theme::body(14.0))
                                        .desired_width(field_w - 42.0)
                                        .margin(egui::Margin::symmetric(2, 0)),
                                );
                                if response.has_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                                {
                                    clear_search = true;
                                }
                                if !self.ui.maps_search.is_empty()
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
                if ui.available_width() < 1120.0 {
                    h1(ui, "Map Library");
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
                            h1(ui, "Map Library");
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
                self.ui.maps_search.clear();
            }
            if add_clicked {
                self.add_map_library_mods_dialog();
            }
            if refresh_clicked {
                self.start_library_refresh(None);
            }
            ui.add_space(14.0);

            self.map_playlists_card(
                ui,
                entries,
                snapshot.map_names.as_ref(),
                snapshot.playlists.as_slice(),
                snapshot.folder_counts.as_ref(),
                snapshot.pack_names.as_ref(),
                &row_heights.playlist_heights,
                &row_heights.playlist_entry_heights,
            );
            ui.add_space(14.0);

            if entries.is_empty() {
                let mut scan_clicked = false;
                widgets::inset_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.add_space(6.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                        paint_icon(ui.painter(), rect, Icon::Map, TEXT_FAINT);
                        ui.add_space(4.0);
                        if unscanned > 0 {
                            let scanning = self.jobs.lane_active(crate::jobs::JobLane::Library);
                            ui.label(
                                RichText::new(if scanning {
                                    "Scanning your map files…"
                                } else {
                                    "Some files still need a map scan"
                                })
                                .font(theme::display(22.0))
                                .color(TEXT),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                Label::new(
                                    RichText::new(if scanning {
                                        format!(
                                            "Checking {} file{} in the background for map slots. You can keep using the rest of WADlock while it runs.",
                                            unscanned,
                                            if unscanned == 1 { "" } else { "s" },
                                        )
                                    } else {
                                        format!(
                                            "{} map file{} haven't been scanned for maps yet. The automatic scan didn't finish. Scanning only reads the files, so they stay where they are.",
                                            unscanned,
                                            if unscanned == 1 { "" } else { "s" },
                                        )
                                    })
                                    .font(theme::body(13.5))
                                    .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                let response = ui
                                    .add_enabled(
                                        !scanning,
                                        Btn::primary(format!(
                                            "Scan {unscanned} file{} for maps",
                                            if unscanned == 1 { "" } else { "s" }
                                        ))
                                        .icon(Icon::Refresh)
                                        .height(36.0),
                                    );
                                if response.clicked() {
                                    scan_clicked = true;
                                }
                                if ui
                                    .add(Btn::new("Add maps…").icon(Icon::Plus).height(36.0))
                                    .clicked()
                                {
                                    self.add_map_library_mods_dialog();
                                }
                            });
                        } else {
                            ui.label(
                                RichText::new("No map files yet")
                                    .font(theme::display(22.0))
                                    .color(TEXT),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                Label::new(
                                    RichText::new(
                                        "Add WAD, PK3, ZIP or PK7 files that contain maps. Map selection and playlists live in each profile's Maps tab.",
                                    )
                                    .font(theme::body(13.5))
                                    .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                            ui.add_space(10.0);
                            if ui
                                .add(Btn::primary("Add maps…").icon(Icon::Plus).height(36.0))
                                .clicked()
                            {
                                self.add_map_library_mods_dialog();
                            }
                        }
                        ui.add_space(6.0);
                    });
                });
                if scan_clicked {
                    self.start_library_refresh(None);
                }
                return;
            }

            let query = self.ui.maps_search.trim().to_lowercase();
            let (indices, layout) = snapshot.grouped(&query);
            if !query.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} match{} for \u{201c}{}\u{201d}",
                            indices.len(),
                            if indices.len() == 1 { "" } else { "es" },
                            self.ui.maps_search.trim()
                        ))
                        .font(theme::medium(12.5))
                        .color(TEXT_FAINT),
                    );
                    if ui.add(Btn::ghost("Clear search").small()).clicked() {
                        self.ui.maps_search.clear();
                    }
                });
                ui.add_space(8.0);
            }
            if indices.is_empty() {
                widgets::inset_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        Label::new(
                            RichText::new(
                                "No map files match. Try a filename, map name, family or format.",
                            )
                            .font(theme::body(13.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
                return;
            }
            let mut refresh_path: Option<PathBuf> = None;
            {
                let mut heights = row_heights
                    .entry_heights
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                let clip = ui.clip_rect();
                let edit_path = self.ui.mod_edit.as_ref().map(|draft| draft.path.clone());
                let search_active = !query.is_empty();
                let had_packs = !layout.packs.is_empty();
                if had_packs {
                    widgets::section_intro(
                        ui,
                        "Map packs",
                        "Map files in the same folder are grouped into a Map Pack. Expand a pack to see its files, or use the \u{22ef} menu to relink missing files or forget the pack. Files stay on disk.",
                    );
                    ui.add_space(8.0);
                }
                for pack in &layout.packs {
                    let dir = &pack.dir;
                    let indices = &pack.indices;
                    let editing_inside = edit_path.as_ref().is_some_and(|path| {
                        indices.iter().any(|&index| &entries[index].path == path)
                    });
                    let pack_editing = self
                        .ui
                        .map_pack_edit
                        .as_ref()
                        .is_some_and(|draft| &draft.dir == dir);
                    let force_expanded = search_active || editing_inside || pack_editing;
                    let stored_expanded = self.ui.expanded_map_packs.contains(dir);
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
                        self.map_pack_edit_header(ui, dir, pack.total_size, expanded);
                    } else {
                        match map_pack_header(
                            ui,
                            dir,
                            pack_name,
                            indices.len(),
                            pack.total_files,
                            pack.total_maps,
                            pack.total_size,
                            expanded,
                            true,
                            missing_count,
                        ) {
                            MapPackHeaderAction::Toggle if !force_expanded => {
                                if stored_expanded {
                                    self.ui.expanded_map_packs.remove(dir);
                                } else {
                                    self.ui.expanded_map_packs.insert(dir.clone());
                                }
                            }
                            MapPackHeaderAction::Edit => {
                                self.ui.map_pack_edit = Some(MapPackEditDraft {
                                    dir: dir.clone(),
                                    name: pack_name.to_owned(),
                                    focus: true,
                                });
                            }
                            MapPackHeaderAction::Relink => {
                                let missing = pack_paths
                                    .iter()
                                    .filter(|path| !self.file_check(path).present())
                                    .cloned()
                                    .map(|path| (path, Vec::new()))
                                    .collect();
                                self.start_bulk_relink(
                                    BulkRelinkKind::MapPack,
                                    pack_name.to_owned(),
                                    missing,
                                );
                            }
                            MapPackHeaderAction::Forget => {
                                self.open_forget_dialog(
                                    LibraryItemKind::MapPack,
                                    pack_name.to_owned(),
                                    pack_paths.to_vec(),
                                );
                            }
                            _ => {}
                        }
                    }
                    if expanded {
                        ui.add_space(6.0);
                        ui.indent(("map-pack-children", dir), |ui| {
                            for &index in indices {
                                let entry = &entries[index];
                                let usage = snapshot
                                    .usage_by_path
                                    .get(&entry.path)
                                    .copied()
                                    .unwrap_or((0, 0));
                                self.map_library_entry_row(
                                    ui,
                                    entry,
                                    usage,
                                    &mut heights,
                                    clip,
                                    &mut refresh_path,
                                );
                            }
                        });
                        ui.add_space(2.0);
                    }
                }
                if !layout.singles.is_empty() {
                    if had_packs {
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("INDIVIDUAL MAP FILES")
                                .font(theme::semibold(10.5))
                                .color(TEXT_FAINT),
                        );
                        ui.add_space(4.0);
                    }
                    for &index in &layout.singles {
                        let entry = &entries[index];
                        let usage = snapshot
                            .usage_by_path
                            .get(&entry.path)
                            .copied()
                            .unwrap_or((0, 0));
                        self.map_library_entry_row(
                            ui,
                            entry,
                            usage,
                            &mut heights,
                            clip,
                            &mut refresh_path,
                        );
                    }
                }
            }
            if let Some(path) = refresh_path {
                self.start_library_refresh(Some(path));
            }
        });
    }

    fn map_pack_edit_header(&mut self, ui: &mut Ui, dir: &Path, total_size: u64, expanded: bool) {
        let Some(mut draft) = self.ui.map_pack_edit.take() else {
            return;
        };
        if draft.dir != dir {
            self.ui.map_pack_edit = Some(draft);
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
        let mut edited = false;
        let field_id = egui::Id::unique("map-pack-name-edit").with(dir);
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
                                "Map pack name ({})",
                                map_pack_display_name(dir)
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
                edited = response.changed();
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
        paint_map_pack_chevron(row_ui.painter(), chevron_rect, expanded, ACCENT);
        let _ = edited;
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            save = true;
        }
        if save && !cancel {
            if !self.set_map_pack_name(dir, &draft.name) {
                draft.focus = false;
                self.ui.map_pack_edit = Some(draft);
            }
        } else if !cancel {
            draft.focus = false;
            self.ui.map_pack_edit = Some(draft);
        }
    }

    fn map_library_entry_row(
        &mut self,
        ui: &mut Ui,
        entry: &ModEntry,
        usage: (usize, usize),
        heights: &mut HashMap<(PathBuf, u32), f32>,
        clip: egui::Rect,
        refresh_path: &mut Option<PathBuf>,
    ) {
        let width_bucket = ui.available_width().max(1.0).round() as u32;
        let editing = self
            .ui
            .mod_edit
            .as_ref()
            .is_some_and(|draft| draft.path == entry.path);
        let key = (entry.path.clone(), width_bucket);
        let row_top = ui.cursor().min.y;
        if !editing
            && let Some(&advance) = heights.get(&key)
            && (row_top > clip.max.y + 80.0 || row_top + advance < clip.min.y - 80.0)
        {
            ui.add_space(advance);
            return;
        }
        let before = ui.cursor().min.y;
        let action = self.map_entry_card(ui, entry, usage);
        match action {
            MapEntryAction::None => {}
            MapEntryAction::Open => {
                if let Some(parent) = entry.path.parent() {
                    self.open_path_or_toast(parent);
                }
            }
            MapEntryAction::Relink => {
                self.start_relink_mod_dialog(entry.path.clone(), true);
            }
            MapEntryAction::Refresh => *refresh_path = Some(entry.path.clone()),
            MapEntryAction::Edit => {
                self.ui.mod_edit = Some(crate::app::ModEditDraft {
                    path: entry.path.clone(),
                    title: entry.title.clone().unwrap_or_default(),
                    note: entry.note.clone(),
                });
            }
            MapEntryAction::Forget => {
                self.open_forget_dialog(
                    LibraryItemKind::Map,
                    entry.display_name(),
                    vec![entry.path.clone()],
                );
            }
        }
        if self
            .ui
            .mod_edit
            .as_ref()
            .is_some_and(|draft| draft.path == entry.path)
        {
            self.mods_row_edit(ui, entry);
        }
        ui.add_space(12.0);
        heights.insert(key, ui.cursor().min.y - before);
    }

    fn map_entry_card(
        &mut self,
        ui: &mut Ui,
        entry: &ModEntry,
        usage_counts: (usize, usize),
    ) -> MapEntryAction {
        let (usage, playlist_uses) = usage_counts;
        let check = self.file_check(&entry.path);
        let missing = !check.present();
        let changed = !missing && check.needs_refresh(entry);
        let mut action = MapEntryAction::None;
        let card = card_frame()
            .inner_margin(Margin::symmetric(18, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(entry.display_name())
                                    .font(theme::semibold(17.0))
                                    .color(if missing { DANGER } else { TEXT }),
                            );
                            pill(ui, entry.kind.label(), ACCENT_HOVER, alpha(ACCENT, 30));
                            pill(
                                ui,
                                entry.map_family.label(),
                                family_color(entry.map_family),
                                alpha(family_color(entry.map_family), 24),
                            );
                            if missing {
                                pill(ui, "Missing", DANGER, alpha(DANGER, 26));
                            } else if changed {
                                pill(ui, "Changed on disk", WARNING, alpha(WARNING, 26));
                            }
                        });
                        ui.add_space(1.0);
                        let mut meta = vec![
                            format!(
                                "{} map{}",
                                entry.maps.len(),
                                if entry.maps.len() == 1 { "" } else { "s" }
                            ),
                            util::human_size(entry.size),
                            if usage == 0 {
                                "Not in any profile".to_string()
                            } else {
                                format!("In {} profile{}", usage, if usage == 1 { "" } else { "s" })
                            },
                        ];
                        if playlist_uses > 0 {
                            meta.push(format!(
                                "In {} playlist{}",
                                playlist_uses,
                                if playlist_uses == 1 { "" } else { "s" }
                            ));
                        }
                        ui.label(
                            RichText::new(meta.join("  ·  "))
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                        );
                    });
                });
                if !entry.note.trim().is_empty() {
                    ui.add_space(2.0);
                    ui.add(
                        Label::new(
                            RichText::new(entry.note.trim())
                                .font(theme::body(12.5))
                                .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                    for map in entry.maps.iter().take(24) {
                        pill(ui, map, TEXT, alpha(TEXT, 16));
                    }
                    if entry.maps.len() > 24 {
                        ui.label(
                            RichText::new(format!("+{} more", entry.maps.len() - 24))
                                .font(theme::body(12.0))
                                .color(TEXT_FAINT),
                        );
                    }
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.add(
                        Label::new(
                            RichText::new(pretty_path(&entry.path))
                                .font(theme::mono(11.5))
                                .color(TEXT_FAINT),
                        )
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let parent_ok = check.parent_exists();
                        if missing
                            && ui
                                .add(
                                    IconBtn::ghost(Icon::Link)
                                        .size(30.0)
                                        .label("Relink missing map file"),
                                )
                                .on_hover_text("Locate the moved or renamed map file…")
                                .clicked()
                        {
                            action = MapEntryAction::Relink;
                        }
                        if ui
                            .add_enabled(
                                parent_ok,
                                IconBtn::ghost(Icon::Folder)
                                    .size(30.0)
                                    .label("Open containing folder"),
                            )
                            .on_hover_text("Open containing folder")
                            .clicked()
                        {
                            action = MapEntryAction::Open;
                        }
                        let can_refresh = changed;
                        if ui
                            .add_enabled(
                                can_refresh,
                                IconBtn::ghost(Icon::Refresh)
                                    .size(30.0)
                                    .label("Refresh map metadata"),
                            )
                            .on_hover_text("Recheck this file and refresh its map list")
                            .clicked()
                        {
                            action = MapEntryAction::Refresh;
                        }
                        if ui
                            .add(
                                IconBtn::ghost(Icon::Edit)
                                    .size(30.0)
                                    .label("Edit title and note"),
                            )
                            .on_hover_text(
                                "Change the display title or note; the file is untouched",
                            )
                            .clicked()
                        {
                            action = MapEntryAction::Edit;
                        }
                        if ui
                            .add(
                                IconBtn::ghost(Icon::Trash)
                                    .size(30.0)
                                    .label("Forget map from library"),
                            )
                            .on_hover_text(
                                "Forget this map (removes it from profiles and playlists; the file stays on disk)",
                            )
                            .clicked()
                        {
                            action = MapEntryAction::Forget;
                        }
                    });
                });
            });
        if missing {
            self.mark_relink_drop_target(
                ui,
                card.response.rect,
                RelinkTarget::Mod {
                    old_path: entry.path.clone(),
                    require_maps: true,
                },
            );
        }
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn map_playlists_card(
        &mut self,
        ui: &mut Ui,
        entries: &[ModEntry],
        map_names: &BTreeMap<PathBuf, String>,
        playlists: &[MapPlaylist],
        folder_counts: &HashMap<PathBuf, usize>,
        pack_names: &HashMap<PathBuf, String>,
        playlist_heights: &std::sync::Mutex<HashMap<(String, u32), f32>>,
        playlist_entry_heights: &std::sync::Mutex<HashMap<(String, u32), f32>>,
    ) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 142.0).max(220.0);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.label(
                        RichText::new("Map playlists")
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.add_space(1.0);
                    ui.add(
                        Label::new(
                            RichText::new(
                                "Map playlists give a profile a fixed campaign order. Selecting one loads its map files and follows the playlist order during play. Use the \u{22ef} menu to relink missing files or remove a playlist.",
                            )
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(Btn::new("New playlist").icon(Icon::Plus).small().height(32.0))
                        .clicked()
                    {
                        self.ui.map_playlist_edit = Some(MapPlaylistDraft::default());
                    }
                });
            });
            ui.add_space(10.0);

            if self
                .ui
                .map_playlist_edit
                .as_ref()
                .and_then(|draft| draft.id.as_deref())
                .is_some_and(|id| !playlists.iter().any(|playlist| playlist.id == id))
            {
                self.ui.map_playlist_edit = None;
            }
            let new_playlist_draft = if self
                .ui
                .map_playlist_edit
                .as_ref()
                .is_some_and(|draft| draft.id.is_none())
            {
                self.ui.map_playlist_edit.take()
            } else {
                None
            };
            if let Some(draft) = new_playlist_draft {
                self.map_playlist_edit_form(ui, draft);
                ui.add_space(8.0);
            }

            if playlists.is_empty() && self.ui.map_playlist_edit.is_none() {
                ui.add(
                    Label::new(
                        RichText::new(
                            "No playlists yet. Create one, add map slots from your Map Library files, then select it on a profile.",
                        )
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                return;
            }

            if entries.is_empty() {
                ui.add(
                    Label::new(
                        RichText::new(
                            "Create or add map files before adding slots to a playlist.",
                        )
                        .font(theme::body(13.0))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
            }

            let clip = ui.clip_rect();
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            let mut heights = playlist_heights
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            for playlist in playlists {
                let editing = self
                    .ui
                    .map_playlist_edit
                    .as_ref()
                    .is_some_and(|draft| draft.id.as_deref() == Some(playlist.id.as_str()));
                let key = (playlist.id.clone(), width_bucket);
                let row_top = ui.cursor().min.y;
                if !editing
                    && let Some(&advance) = heights.get(&key)
                    && (row_top > clip.max.y + 80.0
                        || row_top + advance < clip.min.y - 80.0)
                {
                    ui.add_space(advance);
                    continue;
                }
                let before = ui.cursor().min.y;
                self.map_playlist_card(
                    ui,
                    playlist,
                    entries,
                    map_names,
                    folder_counts,
                    pack_names,
                    playlist_entry_heights,
                );
                ui.add_space(8.0);
                heights.insert(key, ui.cursor().min.y - before);
            }
        });
    }

    fn map_playlist_edit_form(&mut self, ui: &mut Ui, mut draft: MapPlaylistDraft) {
        let mut action = PlaylistFormAction::Idle;
        egui::Frame::new()
            .fill(INPUT)
            .stroke(Stroke::new(1.0, alpha(ACCENT, 120)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("New playlist")
                            .font(theme::semibold(14.5))
                            .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Btn::primary("Create playlist")
                                    .icon(Icon::Check)
                                    .small()
                                    .height(30.0),
                            )
                            .clicked()
                        {
                            action = PlaylistFormAction::Submit;
                        }
                        if ui.add(Btn::ghost("Cancel").small().height(30.0)).clicked() {
                            action = PlaylistFormAction::Cancel;
                        }
                    });
                });
                ui.add_space(6.0);
                playlist_edit_fields(ui, &mut draft);
            });
        match action {
            PlaylistFormAction::Submit => {
                if self
                    .create_map_playlist(&draft.name, &draft.description)
                    .is_some()
                {
                    self.ui.map_playlist_edit = None;
                } else {
                    self.ui.map_playlist_edit = Some(draft);
                }
            }
            PlaylistFormAction::Cancel => self.ui.map_playlist_edit = None,
            PlaylistFormAction::Idle => self.ui.map_playlist_edit = Some(draft),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn map_playlist_card(
        &mut self,
        ui: &mut Ui,
        playlist: &MapPlaylist,
        library_entries: &[ModEntry],
        map_names: &BTreeMap<PathBuf, String>,
        folder_counts: &HashMap<PathBuf, usize>,
        pack_names: &HashMap<PathBuf, String>,
        playlist_entry_heights: &std::sync::Mutex<HashMap<(String, u32), f32>>,
    ) {
        let editing = self
            .ui
            .map_playlist_edit
            .as_ref()
            .is_some_and(|draft| draft.id.as_deref() == Some(playlist.id.as_str()));
        if editing {
            self.map_playlist_edit_card(
                ui,
                playlist,
                library_entries,
                map_names,
                folder_counts,
                pack_names,
                playlist_entry_heights,
            );
            return;
        }

        let expanded = self.ui.expanded_map_playlists.contains(&playlist.id);
        let mut toggle = false;
        let mut edit = false;
        let mut relink = false;
        let mut delete = false;
        let mut missing_entries = 0usize;
        let mut missing_paths: Vec<(PathBuf, Vec<String>)> = Vec::new();
        let mut playlist_rows: Vec<(String, bool)> = Vec::with_capacity(playlist.entries.len());
        for entry in &playlist.entries {
            let entry_missing =
                !(self.file_check(&entry.path).present() && map_names.contains_key(&entry.path));
            let name = map_names.get(&entry.path).cloned().unwrap_or_else(|| {
                entry
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
                    .to_string()
            });
            playlist_rows.push((name, entry_missing));
            if !entry_missing {
                continue;
            }
            missing_entries += 1;
            if let Some((_, maps)) = missing_paths
                .iter_mut()
                .find(|(path, _)| path == &entry.path)
            {
                if !maps
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(&entry.map))
                {
                    maps.push(entry.map.clone());
                }
            } else {
                missing_paths.push((entry.path.clone(), vec![entry.map.clone()]));
            }
        }
        let missing = missing_paths.len();
        let has_description = !playlist.description.trim().is_empty();
        let description = if has_description {
            playlist.description.trim().to_string()
        } else {
            "No description or note".to_string()
        };
        egui::Frame::new()
            .fill(INPUT)
            .stroke(Stroke::new(1.0, alpha(BORDER, 210)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let count_text = format!("{} maps", playlist.entries.len());
                let missing_text = (missing > 0).then(|| format!("{missing} missing"));
                let row_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    vec2(row_w, 40.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let (tile, _) =
                            ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                        ui.painter()
                            .rect_filled(tile, CornerRadius::same(10), alpha(ACCENT, 20));
                        ui.painter().rect_stroke(
                            tile,
                            CornerRadius::same(10),
                            Stroke::new(1.0, alpha(ACCENT, 40)),
                            StrokeKind::Inside,
                        );
                        paint_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(tile.center(), Vec2::splat(21.0)),
                            Icon::Map,
                            ACCENT_HOVER,
                        );
                        ui.add_space(4.0);
                        let action_w = 108.0;
                        let text_w = (ui.available_width() - action_w).max(140.0);
                        let pill_font = theme::semibold(11.0);
                        let pill_w = |text: &str| {
                            ui.painter()
                                .layout_no_wrap(text.to_uppercase(), pill_font.clone(), TEXT)
                                .size()
                                .x
                                + 16.0
                        };
                        let pills_w = 6.0
                            + pill_w(&count_text)
                            + missing_text
                                .as_deref()
                                .map(|text| 6.0 + pill_w(text))
                                .unwrap_or(0.0);
                        let name_w = (text_w - pills_w).max(60.0);
                        let shown_name = widgets::truncate_to_width(
                            ui.painter(),
                            &playlist.name,
                            theme::semibold(16.0),
                            name_w,
                        );
                        ui.allocate_ui_with_layout(
                            vec2(text_w, 40.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(text_w);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.add(
                                        Label::new(
                                            RichText::new(shown_name)
                                                .font(theme::semibold(16.0))
                                                .color(TEXT),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&playlist.name);
                                    pill(
                                        ui,
                                        &count_text,
                                        ACCENT_HOVER,
                                        alpha(ACCENT, 28),
                                    );
                                    if let Some(missing_text) = missing_text.as_deref() {
                                        let mut tip = format!(
                                            "{missing} map file{} in this playlist {} missing or no longer in the Map Library",
                                            if missing == 1 { "" } else { "s" },
                                            if missing == 1 { "is" } else { "are" }
                                        );
                                        if missing_entries > missing {
                                            tip.push_str(&format!(
                                                " across {missing_entries} playlist entr{}",
                                                if missing_entries == 1 { "y" } else { "ies" }
                                            ));
                                        }
                                        tip.push_str(". Use the \u{22ef} menu to relink missing files or edit the playlist to remove entries.");
                                        pill(ui, missing_text, DANGER, alpha(DANGER, 26))
                                            .on_hover_text(tip);
                                    }
                                });
                                ui.add_space(2.0);
                                let desc_resp = ui.add(
                                    Label::new(
                                        RichText::new(description)
                                            .font(theme::body(12.5))
                                            .color(if has_description {
                                                TEXT_MUTED
                                            } else {
                                                TEXT_FAINT
                                            }),
                                    )
                                    .truncate(),
                                );
                                if has_description {
                                    desc_resp
                                        .on_hover_text(playlist.description.trim());
                                }
                            },
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let chevron = if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            };
                            if ui
                                .add(
                                    IconBtn::ghost(chevron)
                                        .size(30.0)
                                        .icon_scale(0.45)
                                        .label(if expanded {
                                            "Collapse playlist"
                                        } else {
                                            "Expand playlist"
                                        }),
                                )
                                .on_hover_text(if expanded {
                                    "Hide the maps in this playlist"
                                } else {
                                    "Show the maps in this playlist"
                                })
                                .clicked()
                            {
                                toggle = true;
                            }
                            let popup_id = egui::Id::unique("map-playlist-actions")
                                .with(playlist.id.as_str());
                            widgets::overflow_menu(
                                ui,
                                popup_id,
                                "Playlist actions",
                                30.0,
                                widgets::OVERFLOW_MENU_WIDTH,
                                |ui| {
                                    let detail = if missing > 0 {
                                        "Match missing files in a folder or one by one"
                                    } else {
                                        "No files are missing"
                                    };
                                    let relink_response = ui
                                        .add_enabled_ui(
                                            missing > 0,
                                            |ui| {
                                                widgets::menu_item(
                                                    ui,
                                                    Icon::Link,
                                                    "Relink missing\u{2026}",
                                                    detail,
                                                    false,
                                                )
                                            },
                                        )
                                        .inner;
                                    if missing > 0 && relink_response.clicked() {
                                        relink = true;
                                        ui.close();
                                    }
                                    widgets::menu_divider(ui);
                                    if widgets::menu_item(
                                        ui,
                                        Icon::Trash,
                                        "Remove playlist\u{2026}",
                                        "Delete the playlist; map files stay in the library",
                                        true,
                                    )
                                    .clicked()
                                    {
                                        delete = true;
                                        ui.close();
                                    }
                                },
                            );
                            if ui
                                .add(
                                    IconBtn::ghost(Icon::Edit)
                                        .size(30.0)
                                        .icon_scale(0.45)
                                        .label("Edit playlist"),
                                )
                                .on_hover_text("Edit the title, note and map order")
                                .clicked()
                            {
                                edit = true;
                            }
                        });
                    },
                );
                if expanded {
                    ui.add_space(6.0);
                    row_divider(ui);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "MAPS IN THIS PLAYLIST ({})",
                            playlist.entries.len()
                        ))
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                    );
                    ui.add_space(4.0);
                    for (index, (entry, (name, entry_missing))) in playlist
                        .entries
                        .iter()
                        .zip(playlist_rows.iter())
                        .enumerate()
                    {
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), 24.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    RichText::new(format!("{}.", index + 1))
                                        .font(theme::mono(12.0))
                                        .color(TEXT_FAINT),
                                );
                                pill(ui, &entry.map, HIGHLIGHT, alpha(ACCENT, 26));
                                let label = ui
                                    .add(
                                        Label::new(
                                            RichText::new(name)
                                                .font(theme::body(13.0))
                                                .color(if *entry_missing { DANGER } else { TEXT }),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(if *entry_missing {
                                        format!(
                                            "{}
Missing from disk or no longer in the Map Library",
                                            entry.path.display()
                                        )
                                    } else {
                                        entry.path.display().to_string()
                                    });
                                let _ = label;
                                if *entry_missing {
                                    pill(ui, "Missing", DANGER, alpha(DANGER, 26));
                                }
                            },
                        );
                    }
                    ui.add_space(2.0);
                }
            });
        if toggle {
            if expanded {
                self.ui.expanded_map_playlists.remove(&playlist.id);
            } else {
                self.ui.expanded_map_playlists.insert(playlist.id.clone());
            }
        }
        if edit {
            self.ui.map_playlist_edit = Some(MapPlaylistDraft {
                id: Some(playlist.id.clone()),
                name: playlist.name.clone(),
                description: playlist.description.clone(),
                entries: playlist.entries.clone(),
            });
        }
        if relink && !missing_paths.is_empty() {
            self.start_bulk_relink(
                BulkRelinkKind::Playlist,
                playlist.name.clone(),
                missing_paths,
            );
        }
        if delete {
            let linked_profiles = self
                .state
                .profiles
                .iter()
                .filter(|profile| profile.launch.map_playlist_id.as_deref() == Some(&playlist.id))
                .count();
            self.ui.modal = Some(ModalState::DeleteMapPlaylist {
                id: playlist.id.clone(),
                name: playlist.name.clone(),
                entry_count: playlist.entries.len(),
                linked_profiles,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn map_playlist_edit_card(
        &mut self,
        ui: &mut Ui,
        playlist: &MapPlaylist,
        library_entries: &[ModEntry],
        map_names: &BTreeMap<PathBuf, String>,
        folder_counts: &HashMap<PathBuf, usize>,
        pack_names: &HashMap<PathBuf, String>,
        playlist_entry_heights: &std::sync::Mutex<HashMap<(String, u32), f32>>,
    ) {
        let Some(mut draft) = self.ui.map_playlist_edit.take() else {
            return;
        };
        let filename_by_path = |path: &std::path::Path| {
            map_names.get(path).cloned().unwrap_or_else(|| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
                    .to_string()
            })
        };
        let mut action = PlaylistFormAction::Idle;
        let mut move_entry: Option<(usize, isize)> = None;
        let mut move_to_entry: Option<(usize, usize)> = None;
        let mut remove_entry: Option<usize> = None;
        let mut add_entry: Option<(PathBuf, String)> = None;
        let mut add_all_entry: Option<PathBuf> = None;
        let mut add_all_pack: Option<PathBuf> = None;
        let mut relink_entry: Option<PathBuf> = None;
        let all_indices: Vec<usize> = (0..library_entries.len()).collect();
        let sources = group_map_entries(library_entries, &all_indices, folder_counts);
        let pack_dirs: HashSet<PathBuf> = sources
            .iter()
            .filter_map(|item| match item {
                MapLibraryListItem::Pack { dir, .. } => Some(dir.clone()),
                MapLibraryListItem::Single(_) => None,
            })
            .collect();
        let mut selected_pack = self
            .ui
            .map_playlist_add_pack
            .clone()
            .filter(|dir| pack_dirs.contains(dir));
        let mut selected_path = self
            .ui
            .map_playlist_add_path
            .clone()
            .filter(|path| library_entries.iter().any(|entry| &entry.path == path));
        let mut selected_slot = self.ui.map_playlist_add_slot.clone();
        if let Some(dir) = selected_pack.as_ref() {
            let indices = map_pack_indices_for(&sources, dir).unwrap_or(&[]);
            let path_in_pack = selected_path.as_ref().is_some_and(|path| {
                indices
                    .iter()
                    .any(|&index| &library_entries[index].path == path)
            });
            if !path_in_pack {
                selected_path = None;
                selected_slot.clear();
                if let Some((path, slot)) = first_map_in_pack(library_entries, indices) {
                    selected_path = Some(path);
                    selected_slot = slot;
                }
            }
        }
        if selected_pack.is_none() && selected_path.is_none() {
            match sources.first() {
                Some(MapLibraryListItem::Pack { dir, indices }) => {
                    selected_pack = Some(dir.clone());
                    if let Some((path, slot)) = first_map_in_pack(library_entries, indices) {
                        selected_path = Some(path);
                        selected_slot = slot;
                    }
                }
                Some(MapLibraryListItem::Single(index)) => {
                    let entry = &library_entries[*index];
                    selected_path = Some(entry.path.clone());
                    selected_slot = entry.maps.first().cloned().unwrap_or_default();
                }
                None => {}
            }
        }
        let selected_entry = selected_path
            .as_ref()
            .and_then(|path| library_entries.iter().find(|entry| &entry.path == path));
        if let Some(entry) = selected_entry
            && !entry.maps.contains(&selected_slot)
        {
            selected_slot = entry.maps.first().cloned().unwrap_or_default();
        }
        self.ui.map_playlist_add_pack = selected_pack.clone();
        self.ui.map_playlist_add_path = selected_path.clone();
        self.ui.map_playlist_add_slot = selected_slot.clone();

        egui::Frame::new()
            .fill(INPUT)
            .stroke(Stroke::new(1.0, alpha(ACCENT, 130)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        ui.label(
                            RichText::new("Edit playlist")
                                .font(theme::semibold(15.5))
                                .color(TEXT),
                        );
                        pill(
                            ui,
                            &format!("{} maps", draft.entries.len()),
                            ACCENT_HOVER,
                            alpha(ACCENT, 28),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Btn::primary("Apply")
                                    .icon(Icon::Check)
                                    .small()
                                    .height(28.0),
                            )
                            .clicked()
                        {
                            action = PlaylistFormAction::Submit;
                        }
                        if ui.add(Btn::ghost("Cancel").small().height(28.0)).clicked() {
                            action = PlaylistFormAction::Cancel;
                        }
                    });
                });
                ui.add_space(8.0);
                playlist_edit_fields(ui, &mut draft);
                ui.add_space(8.0);
                row_divider(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("MAPS IN THIS PLAYLIST ({})", draft.entries.len()))
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(4.0);

                let dragged_payload = egui::DragAndDrop::payload::<PlaylistDrag>(ui.ctx());
                let mut row_rects: Vec<egui::Rect> = Vec::with_capacity(draft.entries.len());
                if draft.entries.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new("No maps in this playlist yet. Add one below.")
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                } else {
                    let clip = ui.clip_rect();
                    let width_bucket = ui.available_width().max(1.0).round() as u32;
                    let entry_height_key = (playlist.id.clone(), width_bucket);
                    let mut entry_heights = playlist_entry_heights
                        .lock()
                        .unwrap_or_else(|err| err.into_inner());
                    for (index, entry) in draft.entries.iter().enumerate() {
                        let row_top = ui.cursor().min.y;
                        if let Some(&advance) = entry_heights.get(&entry_height_key)
                            && (row_top > clip.max.y + 120.0
                                || row_top + advance < clip.min.y - 120.0)
                        {
                            let row_rect = egui::Rect::from_min_size(
                                egui::pos2(ui.cursor().min.x, row_top),
                                vec2(
                                    ui.available_width(),
                                    (advance - 2.0).max(1.0),
                                ),
                            );
                            row_rects.push(row_rect);
                            ui.add_space(advance);
                            continue;
                        }
                        let missing = !self.file_check(&entry.path).present()
                            || !map_names.contains_key(&entry.path);
                        let being_dragged = dragged_payload.as_deref().is_some_and(|drag| {
                            drag.playlist_id == playlist.id && drag.index == index
                        });
                        let mut row_frame = egui::Frame::new()
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(4, 3));
                        if being_dragged {
                            row_frame = row_frame
                                .fill(alpha(ACCENT, 12))
                                .stroke(Stroke::new(1.2, alpha(ACCENT, 140)));
                        } else {
                            row_frame = row_frame.fill(egui::Color32::TRANSPARENT);
                        }
                        let row_response = row_frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let drag_id = ui.make_persistent_id((
                                    "map-playlist-entry-drag",
                                    playlist.id.as_str(),
                                    index,
                                ));
                                let drag_response = ui
                                    .dnd_drag_source(
                                        drag_id,
                                        PlaylistDrag {
                                            playlist_id: playlist.id.clone(),
                                            index,
                                        },
                                        |ui| {
                                            let (rect, _) = ui.allocate_exact_size(
                                                vec2(24.0, 28.0),
                                                Sense::hover(),
                                            );
                                            if !ui.ctx().is_being_dragged(drag_id) {
                                                let hovered = ui.rect_contains_pointer(rect);
                                                if hovered {
                                                    ui.painter().rect_filled(
                                                        rect,
                                                        CornerRadius::same(6),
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
                                        },
                                    )
                                    .response;
                                let _ = drag_response.on_hover_text(
                                    "Drag to reorder — a line shows where the map will land",
                                );
                                ui.label(
                                    RichText::new(format!("{}.", index + 1))
                                        .font(theme::mono(12.0))
                                        .color(TEXT_FAINT),
                                );
                                pill(ui, &entry.map, HIGHLIGHT, alpha(ACCENT, 26));
                                let name_response = ui.add(
                                    Label::new(
                                        RichText::new(filename_by_path(&entry.path))
                                            .font(theme::body(13.0))
                                            .color(if missing { DANGER } else { TEXT }),
                                    )
                                    .truncate(),
                                );
                                if missing {
                                    name_response.on_hover_text(
                                        "This map file is missing or no longer in the Map Library. Remove this entry or add the file back.",
                                    );
                                    pill(ui, "Missing", DANGER, alpha(DANGER, 26));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if missing
                                        && ui
                                            .add(
                                                IconBtn::ghost(Icon::Link)
                                                    .size(26.0)
                                                    .icon_scale(0.45)
                                                    .label("Relink missing map file"),
                                            )
                                            .on_hover_text("Locate the moved or renamed map file…")
                                            .clicked()
                                    {
                                        relink_entry = Some(entry.path.clone());
                                    }
                                    if ui
                                        .add(
                                            IconBtn::ghost(Icon::Trash)
                                                .size(26.0)
                                                .icon_scale(0.45)
                                                .label("Remove from playlist"),
                                        )
                                        .on_hover_text("Remove from playlist")
                                        .clicked()
                                    {
                                        remove_entry = Some(index);
                                    }
                                    if index + 1 < draft.entries.len()
                                        && ui
                                            .add(
                                                IconBtn::ghost(Icon::ArrowDown)
                                                    .size(26.0)
                                                    .icon_scale(0.45)
                                                    .label("Move down"),
                                            )
                                            .on_hover_text("Move down")
                                            .clicked()
                                    {
                                        move_entry = Some((index, 1));
                                    }
                                    if index > 0
                                        && ui
                                            .add(
                                                IconBtn::ghost(Icon::ArrowUp)
                                                    .size(26.0)
                                                    .icon_scale(0.45)
                                                    .label("Move up"),
                                            )
                                            .on_hover_text("Move up")
                                            .clicked()
                                    {
                                        move_entry = Some((index, -1));
                                    }
                                });
                            });
                        });
                        if missing {
                            self.mark_relink_drop_target(
                                ui,
                                row_response.response.rect,
                                RelinkTarget::Mod {
                                    old_path: entry.path.clone(),
                                    require_maps: true,
                                },
                            );
                        }
                        row_rects.push(row_response.response.rect);
                        ui.add_space(2.0);
                        entry_heights.insert(
                            entry_height_key.clone(),
                            ui.cursor().min.y - row_top,
                        );
                    }

                    if let Some(drag) = dragged_payload
                        .as_deref()
                        .filter(|drag| drag.playlist_id == playlist.id)
                        && drag.index < row_rects.len()
                    {
                        if let Some(pointer) = ui.ctx().pointer_interact_pos() {
                            let title = filename_by_path(&draft.entries[drag.index].path);
                            let map = &draft.entries[drag.index].map;
                            egui::Area::new(egui::Id::unique("map-playlist-drag-preview"))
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
                                                paint_icon(
                                                    ui.painter(),
                                                    rect,
                                                    Icon::Grip,
                                                    ACCENT_HOVER,
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Move {} · {}",
                                                        map,
                                                        util::truncate_chars(&title, 32)
                                                    ))
                                                    .font(theme::semibold(12.5))
                                                    .color(TEXT),
                                                );
                                            });
                                        });
                                });
                        }
                        if !row_rects.is_empty() {
                            let list_rect = row_rects
                                .iter()
                                .skip(1)
                                .fold(row_rects[0], |acc, rect| acc.union(*rect));
                            let active_drop =
                                ui.ctx().pointer_interact_pos().is_some_and(|pointer| {
                                    pointer.x >= list_rect.left() - 12.0
                                        && pointer.x <= list_rect.right() + 12.0
                                        && pointer.y >= list_rect.top() - 12.0
                                        && pointer.y <= list_rect.bottom() + 12.0
                                });
                            if active_drop {
                                let pointer =
                                    ui.ctx().pointer_interact_pos().expect("checked above");
                                let mut gap = row_rects.len();
                                for (index, rect) in row_rects.iter().enumerate() {
                                    if pointer.y < rect.center().y {
                                        gap = index;
                                        break;
                                    }
                                }
                                let target =
                                    playlist_drop_target(drag.index, gap, row_rects.len());
                                let line_y = if gap == 0 {
                                    row_rects[0].top() - 2.0
                                } else if gap >= row_rects.len() {
                                    row_rects[row_rects.len() - 1].bottom() + 2.0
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
                                            egui::pos2(x0, line_y - 4.0),
                                            egui::pos2(x1, line_y + 4.0),
                                        ),
                                        CornerRadius::same(4),
                                        alpha(ACCENT, 26),
                                    );
                                }
                                painter.line_segment(
                                    [
                                        egui::pos2(x0 + 8.0, line_y),
                                        egui::pos2(x1 - 4.0, line_y),
                                    ],
                                    Stroke::new(if target.is_some() { 3.0 } else { 2.0 }, color),
                                );
                                let knob = if target.is_some() { 4.5 } else { 3.0 };
                                painter.circle_filled(egui::pos2(x0 + 8.0, line_y), knob, color);
                                painter.circle_filled(egui::pos2(x1 - 4.0, line_y), knob, color);
                                if ui.input(|input| input.pointer.any_released()) {
                                    let _ = egui::DragAndDrop::take_payload::<PlaylistDrag>(ui.ctx());
                                    if let Some(target) = target {
                                        move_to_entry = Some((drag.index, target));
                                    }
                                }
                            } else if ui.input(|input| input.pointer.any_released()) {
                                let _ = egui::DragAndDrop::take_payload::<PlaylistDrag>(ui.ctx());
                            }
                        }
                    }
                }
                ui.add_space(6.0);

                if !library_entries.is_empty() {
                    let mut pack_warning: Option<String> = None;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        let selected_source_text = if let Some(dir) = selected_pack.as_ref() {
                            format!(
                                "Pack: {}",
                                util::truncate_chars(&map_pack_custom_name(pack_names, dir), 24)
                            )
                        } else if let Some(entry) = selected_entry {
                            format!("File: {}", util::truncate_chars(&entry.display_name(), 24))
                        } else {
                            "Choose map source".to_string()
                        };
                        let mut new_pack: Option<PathBuf> = None;
                        let mut new_file: Option<PathBuf> = None;
                        widgets::Select::new(
                            egui::Id::unique("playlist-map-source").with(playlist.id.as_str()),
                            selected_source_text,
                        )
                        .font(theme::body(12.5))
                        .width(250.0)
                        .menu_width(360.0)
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for item in &sources {
                                match item {
                                    MapLibraryListItem::Pack { dir, indices } => {
                                        let file_count = indices.len();
                                        let map_count: usize = indices
                                            .iter()
                                            .filter_map(|&index| library_entries.get(index))
                                            .map(|entry| entry.maps.len())
                                            .sum();
                                        let selected =
                                            selected_pack.as_deref() == Some(dir.as_path());
                                        let label = format!(
                                            "Map pack · {}  ({} files · {} maps)",
                                            util::truncate_chars(
                                                &map_pack_custom_name(pack_names, dir),
                                                28
                                            ),
                                            file_count,
                                            map_count
                                        );
                                        if widgets::combo_option(ui, &label, selected).clicked()
                                            && !selected
                                        {
                                            new_pack = Some(dir.clone());
                                        }
                                        for &index in indices {
                                            let Some(entry) = library_entries.get(index) else {
                                                continue;
                                            };
                                            let file_selected = selected_pack.is_none()
                                                && selected_path.as_ref() == Some(&entry.path);
                                            let label = format!(
                                                "    {}  ({} maps)",
                                                util::truncate_chars(&entry.display_name(), 32),
                                                entry.maps.len()
                                            );
                                            if widgets::combo_option(
                                                ui,
                                                &label,
                                                file_selected,
                                            )
                                            .clicked()
                                                && !file_selected
                                            {
                                                new_file = Some(entry.path.clone());
                                            }
                                        }
                                    }
                                    MapLibraryListItem::Single(index) => {
                                        let Some(entry) = library_entries.get(*index) else {
                                            continue;
                                        };
                                        let selected = selected_pack.is_none()
                                            && selected_path.as_ref() == Some(&entry.path);
                                        let label = format!(
                                            "File · {}  ({} maps)",
                                            util::truncate_chars(&entry.display_name(), 34),
                                            entry.maps.len()
                                        );
                                        if widgets::combo_option(ui, &label, selected).clicked()
                                            && !selected
                                        {
                                            new_file = Some(entry.path.clone());
                                        }
                                    }
                                }
                            }
                        });
                        if let Some(dir) = new_pack {
                            let indices = map_pack_indices_for(&sources, &dir).unwrap_or(&[]);
                            let (path, slot) = first_map_in_pack(library_entries, indices)
                                .map(|(path, slot)| (Some(path), slot))
                                .unwrap_or((None, String::new()));
                            selected_pack = Some(dir);
                            selected_path = path;
                            selected_slot = slot;
                        } else if let Some(path) = new_file {
                            let slot = library_entries
                                .iter()
                                .find(|entry| entry.path == path)
                                .and_then(|entry| entry.maps.first().cloned())
                                .unwrap_or_default();
                            selected_pack = None;
                            selected_path = Some(path);
                            selected_slot = slot;
                        }
                        let selected_entry = selected_path
                            .as_ref()
                            .and_then(|path| library_entries.iter().find(|entry| &entry.path == path));
                        let pack_indices: Vec<usize> = selected_pack
                            .as_ref()
                            .and_then(|dir| map_pack_indices_for(&sources, dir))
                            .map(|indices| indices.to_vec())
                            .unwrap_or_default();
                        let file_name = |path: &Path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("file")
                                .to_string()
                        };
                        let slots: Vec<(PathBuf, String, String)> =
                            if selected_pack.is_some() {
                                pack_indices
                                    .iter()
                                    .filter_map(|&index| library_entries.get(index))
                                    .flat_map(|entry| {
                                        let file = file_name(&entry.path);
                                        entry.maps.iter().map(move |slot| {
                                            (
                                                entry.path.clone(),
                                                slot.clone(),
                                                format!("{slot} · {file}"),
                                            )
                                        })
                                    })
                                    .collect()
                            } else {
                                selected_entry
                                    .map(|entry| {
                                        entry
                                            .maps
                                            .iter()
                                            .map(|slot| {
                                                (entry.path.clone(), slot.clone(), slot.clone())
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            };
                        let selected_slot_text = slots
                            .iter()
                            .find(|(path, slot, _)| {
                                selected_path.as_ref() == Some(path)
                                    && selected_slot.eq_ignore_ascii_case(slot)
                            })
                            .map(|(_, _, label)| label.clone())
                            .unwrap_or_else(|| {
                                if selected_slot.is_empty() {
                                    "Map slot".to_string()
                                } else {
                                    selected_slot.clone()
                                }
                            });
                        let mut new_slot: Option<(PathBuf, String)> = None;
                        let pack_selected = selected_pack.is_some();
                        widgets::Select::new(
                            egui::Id::unique("playlist-map-slot").with(playlist.id.as_str()),
                            selected_slot_text,
                        )
                        .font(theme::mono(12.5))
                        .width(if pack_selected { 190.0 } else { 110.0 })
                        .menu_width(if pack_selected { 290.0 } else { 140.0 })
                        .show(ui, |ui| {
                            for (path, slot, label) in &slots {
                                let selected = selected_path.as_ref() == Some(path)
                                    && selected_slot.eq_ignore_ascii_case(slot);
                                if widgets::combo_option(ui, label, selected).clicked() && !selected {
                                    new_slot = Some((path.clone(), slot.clone()));
                                }
                            }
                        });
                        if let Some((path, slot)) = new_slot {
                            selected_path = Some(path);
                            selected_slot = slot;
                        }
                        self.ui.map_playlist_add_pack = selected_pack.clone();
                        self.ui.map_playlist_add_path = selected_path.clone();
                        self.ui.map_playlist_add_slot = selected_slot.clone();
                        let selected_entry = selected_path
                            .as_ref()
                            .and_then(|path| library_entries.iter().find(|entry| &entry.path == path));
                        let selected_slot_upper = selected_slot.to_ascii_uppercase();
                        let duplicate = selected_path.as_ref().is_some_and(|path| {
                            draft.entries.iter().any(|entry| {
                                &entry.path == path && entry.map.eq_ignore_ascii_case(&selected_slot_upper)
                            })
                        });
                        let can_add = !selected_slot.is_empty()
                            && !duplicate
                            && selected_path.is_some()
                            && selected_path.as_ref().is_some_and(|path| {
                                library_entries.iter().any(|entry| {
                                    &entry.path == path && entry.maps.contains(&selected_slot)
                                })
                            });
                        if ui
                            .add_enabled(
                                can_add,
                                Btn::new("Add map").icon(Icon::Plus).small().height(28.0),
                            )
                            .on_disabled_hover_text(if duplicate {
                                "That map is already in this playlist."
                            } else {
                                "Choose a map file and slot first."
                            })
                            .clicked()
                            && let Some(path) = selected_path.clone()
                        {
                            add_entry = Some((path, selected_slot.clone()));
                        }
                        let pending_map_count = if let Some(dir) = selected_pack.as_ref() {
                            map_pack_indices_for(&sources, dir)
                                .unwrap_or(&[])
                                .iter()
                                .filter_map(|&index| library_entries.get(index))
                                .map(|entry| pending_maps_for_entry(&draft.entries, entry))
                                .sum()
                        } else {
                            selected_entry
                                .map(|entry| pending_maps_for_entry(&draft.entries, entry))
                                .unwrap_or(0)
                        };
                        let duplicate_slots = if let Some(dir) = selected_pack.as_ref() {
                            pack_duplicate_slots(
                                library_entries,
                                map_pack_indices_for(&sources, dir).unwrap_or(&[]),
                            )
                        } else {
                            0
                        };
                        if duplicate_slots > 0 {
                            pack_warning = Some(format!(
                                "{} map slot{} in this pack {} defined by multiple files — playlist campaigns wrap each entry so both can play in order.",
                                duplicate_slots,
                                if duplicate_slots == 1 { "" } else { "s" },
                                if duplicate_slots == 1 { "is" } else { "are" }
                            ));
                        }
                        let can_add_all = pending_map_count > 0;
                        let add_all_label = if selected_pack.is_some() {
                            "Add all maps from pack".to_string()
                        } else {
                            "Add all maps".to_string()
                        };
                        let add_all_hover = if let Some(dir) = selected_pack.as_ref() {
                            let pack_name = map_pack_custom_name(pack_names, dir);
                            if pending_map_count == 0 {
                                "All maps from this pack are already in this playlist."
                                    .to_string()
                            } else {
                                let mut tip = format!(
                                    "Add {} remaining map{} from all files in {}",
                                    pending_map_count,
                                    if pending_map_count == 1 { "" } else { "s" },
                                    pack_name
                                );
                                if duplicate_slots > 0 {
                                    tip.push_str(&format!(
                                        ". {} duplicate map slot{} {} wrapped per playlist entry so they stay playable in order.",
                                        duplicate_slots,
                                        if duplicate_slots == 1 { "" } else { "s" },
                                        if duplicate_slots == 1 { "is" } else { "are" }
                                    ));
                                }
                                tip
                            }
                        } else {
                            match selected_entry {
                                None => "Choose a map file first".to_string(),
                                Some(entry) if entry.maps.is_empty() => {
                                    format!("{} has no detected maps to add.", entry.display_name())
                                }
                                Some(_) if pending_map_count == 0 => {
                                    "All maps from this file are already in this playlist."
                                        .to_string()
                                }
                                Some(entry) => format!(
                                    "Add {} remaining map{} from {} to this playlist",
                                    pending_map_count,
                                    if pending_map_count == 1 { "" } else { "s" },
                                    entry.display_name()
                                ),
                            }
                        };
                        let add_all_clicked = ui
                            .add_enabled(
                                can_add_all,
                                Btn::new(add_all_label)
                                    .icon(Icon::Plus)
                                    .small()
                                    .height(28.0),
                            )
                            .on_hover_text(&add_all_hover)
                            .on_disabled_hover_text(&add_all_hover)
                            .clicked();
                        if add_all_clicked {
                            if let Some(dir) = selected_pack.clone() {
                                add_all_pack = Some(dir);
                            } else if let Some(path) = selected_path.clone() {
                                add_all_entry = Some(path);
                            }
                        }
                    });
                    if let Some(warning) = pack_warning {
                        ui.add_space(4.0);
                        ui.add(
                            Label::new(
                                RichText::new(warning)
                                    .font(theme::body(12.0))
                                    .color(WARNING),
                            )
                            .wrap(),
                        );
                    }
                }
                ui.add_space(4.0);
                if self.ui.map_playlist_add_path.is_none() {
                    self.ui.map_playlist_add_path =
                        library_entries.first().map(|entry| entry.path.clone());
                }
            });

        if let Some((from, to)) = move_to_entry {
            if from < draft.entries.len() && to < draft.entries.len() && from != to {
                let entry = draft.entries.remove(from);
                draft.entries.insert(to, entry);
            }
        } else if let Some((index, delta)) = move_entry
            && let Some(target) = index.checked_add_signed(delta)
            && index < draft.entries.len()
            && target < draft.entries.len()
        {
            draft.entries.swap(index, target);
        }
        if let Some(index) = remove_entry
            && index < draft.entries.len()
        {
            draft.entries.remove(index);
        }
        if let Some((path, map)) = add_entry {
            let map = map.trim().to_ascii_uppercase();
            if !map.is_empty()
                && !draft
                    .entries
                    .iter()
                    .any(|entry| entry.path == path && entry.map.eq_ignore_ascii_case(&map))
            {
                draft.entries.push(MapPlaylistEntry { path, map });
            }
        }
        if let Some(path) = add_all_entry
            && let Some(entry) = library_entries.iter().find(|entry| entry.path == path)
        {
            append_missing_entry_maps(&mut draft.entries, entry);
        }
        if let Some(dir) = add_all_pack
            && let Some(indices) = map_pack_indices_for(&sources, &dir)
        {
            for &index in indices {
                if let Some(entry) = library_entries.get(index) {
                    append_missing_entry_maps(&mut draft.entries, entry);
                }
            }
        }
        if let Some(path) = relink_entry {
            self.start_relink_mod_dialog(path, true);
        }
        match action {
            PlaylistFormAction::Submit => {
                if self.apply_map_playlist_edit(&playlist.id, &draft) {
                    self.ui.map_playlist_edit = None;
                } else {
                    self.ui.map_playlist_edit = Some(draft);
                }
            }
            PlaylistFormAction::Cancel => self.ui.map_playlist_edit = None,
            PlaylistFormAction::Idle => self.ui.map_playlist_edit = Some(draft),
        }
    }

    fn profile_maps_derived(
        &mut self,
        profile: &Profile,
        report: &CompatibilityReport,
        pending: bool,
        snapshot: &MapLibrarySnapshot,
    ) -> Arc<ProfileMapsDerived> {
        let mut sources: Vec<(String, Vec<String>)> = Vec::new();
        let iwad_name = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .map(|iwad| iwad.name.clone())
            .unwrap_or_else(|| "Game IWAD".to_string());
        if !report.iwad_maps.is_empty() {
            sources.push((format!("Game IWAD · {iwad_name}"), report.iwad_maps.clone()));
        }
        let mut seen_mod_sources = false;
        for checked in &report.checked {
            if checked.enabled && !checked.maps().is_empty() {
                seen_mod_sources = true;
                sources.push((checked.name.clone(), checked.maps().to_vec()));
            }
        }
        if pending && !seen_mod_sources {
            for entry in profile.all_mods() {
                if entry.enabled && !entry.maps.is_empty() {
                    sources.push((entry.display_name(), entry.maps.clone()));
                }
            }
        }
        let mut slot_owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (source, maps) in &sources {
            for map in maps {
                slot_owners
                    .entry(map.clone())
                    .or_default()
                    .push(source.clone());
            }
        }
        let winners: BTreeMap<String, String> = slot_owners
            .iter()
            .filter_map(|(map, owners)| owners.last().map(|winner| (map.clone(), winner.clone())))
            .collect();
        let all_slots: BTreeSet<String> = slot_owners.keys().cloned().collect();
        let conflicts: Vec<String> = slot_owners
            .iter()
            .filter(|(_, owners)| owners.len() > 1)
            .map(|(map, _)| map.clone())
            .collect();
        let known_paths: HashSet<&Path> = snapshot
            .entries
            .iter()
            .map(|entry| entry.path.as_path())
            .collect();
        let mut playlist_missing_counts = HashMap::with_capacity(snapshot.playlists.len());
        for playlist in snapshot.playlists.iter() {
            let missing = playlist_missing_count_for(playlist, |path| {
                !known_paths.contains(path) || !self.file_check(path).present()
            });
            playlist_missing_counts.insert(playlist.id.clone(), missing);
        }
        let mut profile_mod_state: HashMap<PathBuf, ProfileMapState> = profile
            .mods
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                (
                    entry.path.clone(),
                    ProfileMapState::Loadout {
                        index,
                        enabled: entry.enabled,
                    },
                )
            })
            .collect();
        for (index, entry) in profile.map_files.iter().enumerate() {
            profile_mod_state
                .entry(entry.path.clone())
                .or_insert(ProfileMapState::MapFile {
                    index,
                    enabled: entry.enabled,
                });
        }
        Arc::new(ProfileMapsDerived {
            sources,
            slot_owners,
            winners,
            all_slots,
            conflicts,
            playlist_missing_counts,
            profile_mod_state,
        })
    }

    /// Per-profile Maps tab: start map, playlist selection, detected map
    /// slots and Map Library files.
    pub(crate) fn detail_maps(
        &mut self,
        ui: &mut Ui,
        profile: &Profile,
        report: &CompatibilityReport,
        pending: bool,
        report_cache_key: Option<u64>,
    ) {
        let snapshot = self.map_library_snapshot();
        let row_heights = Arc::clone(&self.map_view_heights);
        let map_entries = snapshot.entries.as_slice();
        let playlists = snapshot.playlists.as_slice();
        let cache_key = ProfileMapsCacheKey {
            profile_id: profile.id.clone(),
            state_revision: self.state_revision,
            report_pending: pending,
            report_key: if pending { None } else { report_cache_key },
            file_generation: self.file_check_generation(),
        };
        let cached = self
            .profile_maps_cache
            .as_ref()
            .filter(|(key, _)| *key == cache_key)
            .map(|(_, derived)| Arc::clone(derived));
        let derived = if let Some(derived) = cached {
            derived
        } else {
            let derived = self.profile_maps_derived(profile, report, pending, &snapshot);
            self.profile_maps_cache = Some((cache_key, Arc::clone(&derived)));
            derived
        };
        let selected_playlist = profile.launch.map_playlist_id.clone();
        let playlist_missing_count = |playlist: &MapPlaylist| {
            derived
                .playlist_missing_counts
                .get(&playlist.id)
                .copied()
                .unwrap_or_default()
        };
        let mut apply_playlist: Option<Option<String>> = None;
        let mut map_action: Option<ProfileMapAction> = None;
        let mut set_start: Option<String> = None;
        let mut play_map: Option<String> = None;
        let mut open_library = false;

        // Sources in load order: IWAD first, then enabled mods.
        let sources = &derived.sources;
        let slot_owners = &derived.slot_owners;
        let winners = &derived.winners;
        let all_slots = &derived.all_slots;
        let conflicts = &derived.conflicts;

        // Start map and playlist card.
        let mut launch = profile.launch.clone();
        let mut launch_changed = false;
        let mut explicit_custom = self.ui.launch_custom_map;
        let mut custom_map = explicit_custom
            || (!launch.map.trim().is_empty()
                && !all_slots
                    .iter()
                    .any(|map| map.eq_ignore_ascii_case(launch.map.trim())));
        let mut playlist_text = "Manual map selection".to_string();
        if let Some(id) = selected_playlist.as_deref()
            && let Some(playlist) = playlists.iter().find(|playlist| playlist.id == id)
        {
            playlist_text = format!("Playlist: {}", playlist.name);
        }
        panel_card(
            ui,
            "Start map & playlist",
            "Pick a Map Library playlist or a single start map for this profile. Applying a playlist loads its map files, starts on its first map and follows the playlist order during play.",
            |ui| {
                let mut chosen_playlist: Option<Option<String>> = None;
                setting_row(
                    ui,
                    "Map playlist",
                    "Applying a playlist loads its map files in campaign order, starts on its first map and wraps each map so UZDoom follows the sequence. Choosing a map manually removes playlist map files but keeps manually selected map files.",
                    |ui| {
                        widgets::Select::new(
                            egui::Id::unique("profile-map-playlist"),
                            playlist_text.clone(),
                        )
                        .font(theme::medium(13.5))
                        .width(280.0)
                        .menu_width(360.0)
                        .show(ui, |ui| {
                            if widgets::combo_option(
                                ui,
                                "Manual map selection",
                                selected_playlist.is_none(),
                            )
                            .clicked()
                                && selected_playlist.is_some()
                            {
                                chosen_playlist = Some(None);
                            }
                            if !playlists.is_empty() {
                                widgets::menu_divider(ui);
                            }
                            for playlist in playlists {
                                let selected =
                                    selected_playlist.as_deref() == Some(playlist.id.as_str());
                                let missing = playlist_missing_count(playlist);
                                let missing_text = if missing.files > 0 {
                                    format!(" · {} missing", missing.files)
                                } else {
                                    String::new()
                                };
                                let label = format!(
                                    "{}  ({} map{}{missing_text})",
                                    playlist.name,
                                    playlist.entries.len(),
                                    if playlist.entries.len() == 1 { "" } else { "s" }
                                );
                                if widgets::combo_option(ui, &label, selected).clicked() {
                                    chosen_playlist = Some(Some(playlist.id.clone()));
                                }
                            }
                        });
                    },
                );
                if let Some(choice) = chosen_playlist {
                    apply_playlist = Some(choice);
                }
                if playlists.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new("No playlists yet — create one in the Map Library.")
                                .font(theme::body(12.0))
                                .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                } else if let Some(id) = selected_playlist.as_deref()
                    && let Some(playlist) = playlists.iter().find(|playlist| playlist.id == id)
                {
                    if playlist.entries.is_empty() {
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "This playlist has no maps yet. Add map slots in the Map Library, then re-select it here.",
                                )
                                .font(theme::body(12.0))
                                .color(WARNING),
                            )
                            .wrap(),
                        );
                    } else {
                        let summary: Vec<String> = playlist
                            .entries
                            .iter()
                            .take(6)
                            .map(|entry| entry.map.clone())
                            .collect();
                        let mut text = format!(
                            "{} · {} map{}{}",
                            playlist.name,
                            playlist.entries.len(),
                            if playlist.entries.len() == 1 { "" } else { "s" },
                            if !playlist.description.trim().is_empty() {
                                format!(" · {}", playlist.description.trim())
                            } else {
                                String::new()
                            }
                        );
                        if !summary.is_empty() {
                            text.push_str(&format!(" — {}", summary.join(" → ")));
                            if playlist.entries.len() > 6 {
                                text.push_str(" → …");
                            }
                        }
                        ui.add(
                            Label::new(
                                RichText::new(text)
                                    .font(theme::body(12.0))
                                    .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                        let missing = playlist_missing_count(playlist);
                        if missing.files > 0 {
                            let entry_note = if missing.entries > missing.files {
                                format!(
                                    " across {} playlist entr{}",
                                    missing.entries,
                                    if missing.entries == 1 { "y" } else { "ies" }
                                )
                            } else {
                                String::new()
                            };
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "{} playlist map file{}{} {} missing or no longer in the Map Library. Remove or re-add {} in the Map Library before applying.",
                                        missing.files,
                                        if missing.files == 1 { "" } else { "s" },
                                        entry_note,
                                        if missing.files == 1 { "is" } else { "are" },
                                        if missing.files == 1 { "it" } else { "them" },
                                    ))
                                    .font(theme::body(12.0))
                                    .color(WARNING),
                                )
                                .wrap(),
                            );
                        }
                    }
                }
                row_divider(ui);
                setting_row(
                    ui,
                    "Start map",
                    "Optional map to jump straight into. Pick Default (menu), a slot detected in this profile's game IWAD and enabled map files, or choose Custom map… to enter another map name.",
                    |ui| {
                        let current = launch.map.trim().to_ascii_uppercase();
                        let selected_text = if custom_map {
                            if current.is_empty() {
                                "Custom map…".to_string()
                            } else {
                                current.clone()
                            }
                        } else if current.is_empty() {
                            "Default (menu)".to_string()
                        } else {
                            current.clone()
                        };
                        let mut choose_custom = false;
                        let mut chosen: Option<Option<String>> = None;
                        widgets::Select::new(egui::Id::unique("profile-start-map"), selected_text)
                            .font(theme::medium(13.5))
                            .width(196.0)
                            .menu_width(240.0)
                            .max_height(260.0)
                            .show(ui, |ui| {
                                if widgets::combo_option(
                                    ui,
                                    "Default (menu)",
                                    !custom_map && current.is_empty(),
                                )
                                .clicked()
                                {
                                    chosen = Some(None);
                                }
                                for map in all_slots {
                                    let selected = !custom_map && current.eq_ignore_ascii_case(map);
                                    if widgets::combo_option(ui, map, selected).clicked() {
                                        chosen = Some(Some(map.clone()));
                                    }
                                }
                                widgets::menu_divider(ui);
                                if widgets::combo_option(ui, "Custom map…", custom_map).clicked()
                                {
                                    choose_custom = true;
                                }
                            });
                        if choose_custom {
                            custom_map = true;
                            explicit_custom = true;
                        }
                        if let Some(choice) = chosen {
                            launch.map = choice.unwrap_or_default();
                            launch.map_playlist_id = None;
                            custom_map = false;
                            explicit_custom = false;
                            launch_changed = true;
                        }
                    },
                );
                if custom_map {
                    setting_row(
                        ui,
                        "Custom map",
                        "Map name such as MAP01 or E1M1. Use only letters, digits, '_' and '-'.",
                        |ui| {
                            if ui
                                .add(
                                    TextEdit::singleline(&mut launch.map)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .hint_text("MAP01")
                                        .font(theme::mono(13.0))
                                        .desired_width(116.0)
                                        .char_limit(16)
                                        .margin(egui::Margin::symmetric(8, 6)),
                                )
                                .changed()
                            {
                                launch.map_playlist_id = None;
                                explicit_custom = true;
                                custom_map = true;
                                launch_changed = true;
                            }
                        },
                    );
                }
                if !launch.map.trim().is_empty() && !util::valid_map_name(&launch.map) {
                    ui.label(
                        RichText::new("Map names may only contain letters, digits, '_' or '-'.")
                            .font(theme::body(12.0))
                            .color(WARNING),
                    );
                }
            },
        );

        // Detected slots and Map Library files.
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Map slots & files")
                            .font(theme::display(21.0))
                            .color(TEXT),
                    );
                    ui.add_space(1.0);
                    ui.label(
                        RichText::new(
                            "Choose map files from your Map Library and pick a slot to play or set as the start map. If two files define the same slot, the later file in the load order wins.",
                        )
                        .font(theme::body(12.5))
                        .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(Btn::ghost("Open Map Library").small().height(30.0))
                        .clicked()
                    {
                        open_library = true;
                    }
                });
            });
            ui.add_space(10.0);
            ui.columns(2, |columns| {
                let ui = &mut columns[0];
                // Detected slots in this profile.
                ui.label(
                    RichText::new(format!(
                        "SLOTS IN THIS PROFILE ({})",
                        all_slots.len()
                    ))
                    .font(theme::semibold(10.5))
                    .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
                if pending && all_slots.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new("Checking the loadout for map slots in the background…")
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                } else if all_slots.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new(
                                "No map slots detected yet. Add a map file, pick a game IWAD, or wait for the loadout check.",
                            )
                            .font(theme::body(12.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                } else {
                    if !conflicts.is_empty() {
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "{} slot{} defined by multiple files — the last loaded file wins: {}",
                                    conflicts.len(),
                                    if conflicts.len() == 1 { "" } else { "s" },
                                    conflicts.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
                                ))
                                .font(theme::body(12.0))
                                .color(WARNING),
                            )
                            .wrap(),
                        );
                        ui.add_space(5.0);
                    }
                    let selected_start = launch.map.trim().to_ascii_uppercase();
                    for (source, maps) in sources {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(source)
                                .font(theme::semibold(12.5))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                            for map in maps {
                                let is_start = selected_start.eq_ignore_ascii_case(map);
                                let owner = winners.get(map).map(String::as_str).unwrap_or("");
                                let mut tip = format!(
                                    "{} · defined by {} — click to set as the start map",
                                    map, owner
                                );
                                if let Some(owners) = slot_owners.get(map)
                                    && owners.len() > 1
                                {
                                    tip.push_str(&format!(
                                        " (also defined by: {})",
                                        owners[..owners.len() - 1].join(", ")
                                    ));
                                }
                                if ui
                                    .add(
                                        Btn::new(map)
                                            .small()
                                            .height(26.0)
                                            .font_size(12.5)
                                            .kind(if is_start {
                                                BtnKind::Primary
                                            } else {
                                                BtnKind::Secondary
                                            }),
                                    )
                                    .on_hover_text(tip)
                                    .clicked()
                                {
                                    set_start = Some(map.clone());
                                }
                                if ui
                                    .add(
                                        IconBtn::ghost(Icon::Play)
                                            .size(26.0)
                                            .icon_scale(0.45)
                                            .label(format!("Play {map} now")),
                                    )
                                    .on_hover_text(format!("Play {} now", map))
                                    .clicked()
                                {
                                    play_map = Some(map.clone());
                                }
                            }
                        });
                    }
                    if !selected_start.is_empty() && !all_slots.contains(&selected_start) {
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Start map {} isn't provided by the game IWAD or enabled map files.",
                                    selected_start
                                ))
                                .font(theme::body(12.0))
                                .color(WARNING),
                            )
                            .wrap(),
                        );
                    }
                }

                let ui = &mut columns[1];
                ui.label(
                    RichText::new("MAP FILES FROM THE MAP LIBRARY")
                        .font(theme::semibold(10.5))
                        .color(TEXT_FAINT),
                );
                ui.add_space(4.0);
                if map_entries.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new(
                                "No map files in the Map Library yet. Open the Map Library to add WAD, PK3, ZIP or PK7 map files.",
                            )
                            .font(theme::body(12.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                } else {
                    let search_id = egui::Id::unique("profile-map-add-search");
                    let focused = ui.memory(|memory| memory.has_focus(search_id));
                    let search_w = ui.available_width().min(340.0);
                    egui::Frame::new()
                        .fill(if focused { alpha(ACCENT, 18) } else { INPUT })
                        .stroke(Stroke::new(
                            if focused { 1.5 } else { 1.0 },
                            if focused { ACCENT } else { BORDER },
                        ))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(egui::Margin::symmetric(9, 6))
                        .show(ui, |ui| {
                            ui.allocate_ui_with_layout(
                                vec2(search_w, 24.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    let (rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                    paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                                    ui.add(
                                        TextEdit::singleline(&mut self.ui.profile_map_add_search)
                                            .id(search_id)
                                            .frame(egui::Frame::NONE)
                                            .align(Align2::LEFT_CENTER)
                                            .hint_text(
                                                RichText::new("Filter Map Library files")
                                                    .color(TEXT_FAINT),
                                            )
                                            .font(theme::body(13.0))
                                            .desired_width((search_w - 42.0).max(100.0))
                                            .margin(egui::Margin::symmetric(2, 0)),
                                    );
                                },
                            );
                        });
                    ui.add_space(6.0);
                    let query = self.ui.profile_map_add_search.trim().to_lowercase();
                    let search_active = !query.is_empty();
                    let (visible_indices, layout) = snapshot.grouped(&query);
                    if visible_indices.is_empty() {
                        ui.label(
                            RichText::new("No Map Library files match this filter.")
                                .font(theme::body(12.0))
                                .color(TEXT_FAINT),
                        );
                    } else {
                        let picker_heights = &row_heights.profile_picker_heights;
                        ScrollArea::vertical()
                            .id_salt("profile-map-library-list")
                            .max_height(520.0)
                            .show(ui, |ui| {
                                let mut heights = picker_heights
                                    .lock()
                                    .unwrap_or_else(|err| err.into_inner());
                                let clip = ui.clip_rect();
                                for pack in &layout.packs {
                                    let dir = &pack.dir;
                                    let indices = &pack.indices;
                                    let stored_expanded =
                                        self.ui.expanded_map_packs.contains(dir);
                                    let expanded = search_active || stored_expanded;
                                    let action = map_pack_header(
                                        ui,
                                        dir,
                                        snapshot.pack_name(dir),
                                        indices.len(),
                                        pack.total_files,
                                        pack.total_maps,
                                        pack.total_size,
                                        expanded,
                                        false,
                                        0,
                                    );
                                    if action == MapPackHeaderAction::Toggle && !search_active {
                                        if stored_expanded {
                                            self.ui.expanded_map_packs.remove(dir);
                                        } else {
                                            self.ui.expanded_map_packs.insert(dir.clone());
                                        }
                                    }
                                    if expanded {
                                        ui.add_space(4.0);
                                        ui.indent(("profile-map-pack", dir), |ui| {
                                            for &index in indices {
                                                let entry = &map_entries[index];
                                                let in_profile = derived
                                                    .profile_mod_state
                                                    .get(&entry.path)
                                                    .copied();
                                                profile_map_picker_row(
                                                    ui,
                                                    entry,
                                                    in_profile,
                                                    &mut heights,
                                                    clip,
                                                    &mut map_action,
                                                );
                                            }
                                        });
                                        ui.add_space(2.0);
                                    }
                                }
                                for &index in &layout.singles {
                                    let entry = &map_entries[index];
                                    let in_profile =
                                        derived.profile_mod_state.get(&entry.path).copied();
                                    profile_map_picker_row(
                                        ui,
                                        entry,
                                        in_profile,
                                        &mut heights,
                                        clip,
                                        &mut map_action,
                                    );
                                }
                            });
                    }
                }
            });
        });

        if open_library {
            self.go(View::Maps);
        }
        self.ui.launch_custom_map = explicit_custom;
        if let Some(choice) = apply_playlist {
            self.apply_map_playlist_to_profile(&profile.id, choice.as_deref());
        } else if launch_changed {
            let mut removed_playlist_maps = false;
            if let Some(profile_state) = self.state.profile_mut(&profile.id) {
                removed_playlist_maps = profile_state
                    .map_files
                    .iter()
                    .any(|entry| entry.playlist_managed);
                profile_state.launch = launch;
                profile_state.clear_playlist_map_files();
                profile_state.touch();
            }
            if removed_playlist_maps {
                self.invalidate_profile_map_files(&profile.id);
            }
            self.ui.launch_preview = None;
            self.dirty();
            self.save_now();
        }
        if let Some(map) = set_start {
            self.set_profile_start_map(&profile.id, &map);
        }
        if let Some(map) = play_map {
            self.play_profile_at_map(&profile.id, &map);
        }
        if let Some(action) = map_action {
            match action {
                ProfileMapAction::ToggleLoadout { index, enabled } => {
                    self.apply_loadout_action(&profile.id, LoadoutAction::Toggle(index, enabled))
                }
                ProfileMapAction::ToggleMapFile { index, enabled } => {
                    self.toggle_profile_map_file(&profile.id, index, enabled)
                }
                ProfileMapAction::AddMapFile(path) => self.add_profile_map_file(&profile.id, &path),
            }
        }
    }
}

#[derive(Debug, Clone)]
struct PlaylistDrag {
    playlist_id: String,
    index: usize,
}

/// Map a visual insertion gap for a remove-then-insert playlist drag to the
/// dragged entry's final index.
fn playlist_drop_target(dragged: usize, gap: usize, len: usize) -> Option<usize> {
    if dragged >= len || gap > len {
        return None;
    }
    let target = if gap > dragged { gap - 1 } else { gap };
    (target != dragged).then_some(target)
}

enum MapEntryAction {
    None,
    Open,
    Refresh,
    Edit,
    Forget,
    Relink,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, maps: &[&str]) -> ModEntry {
        ModEntry {
            path: PathBuf::from(path),
            maps: maps.iter().map(|m| m.to_string()).collect(),
            map_only: true,
            ..Default::default()
        }
    }

    #[test]
    fn groups_same_folder_maps_into_packs_and_keeps_single_files_plain() {
        let entries = vec![
            entry("/maps/pack/a.wad", &["MAP01"]),
            entry("/maps/single.wad", &["MAP02"]),
            entry("/maps/pack/b.wad", &["MAP03", "MAP04"]),
            entry("/other/c.wad", &["MAP05"]),
        ];
        let counts = map_folder_counts(&entries);
        let items = group_map_entries(&entries, &[0, 1, 2, 3], &counts);
        assert_eq!(items.len(), 3);
        match &items[0] {
            MapLibraryListItem::Pack { dir, indices } => {
                assert_eq!(dir, &PathBuf::from("/maps/pack"));
                assert_eq!(indices, &vec![0, 2]);
            }
            _ => panic!("first item should be the /maps/pack pack"),
        }
        assert!(matches!(items[1], MapLibraryListItem::Single(1)));
        assert!(matches!(items[2], MapLibraryListItem::Single(3)));

        // Filtered search indices only include matching files but keep their
        // parent pack grouping.
        let filtered = group_map_entries(&entries, &[2], &counts);
        match &filtered[0] {
            MapLibraryListItem::Pack { dir, indices } => {
                assert_eq!(dir, &PathBuf::from("/maps/pack"));
                assert_eq!(indices, &vec![2]);
            }
            _ => panic!("filtered pack file should stay in its pack"),
        }
    }

    #[test]
    fn snapshot_grouped_layout_cache_reuses_query_and_caches_pack_paths() {
        let entries = vec![
            entry("/maps/pack/a.wad", &["MAP01"]),
            entry("/maps/single.wad", &["MAP02"]),
            entry("/maps/pack/b.wad", &["MAP03"]),
            entry("/other/c.wad", &["MAP04"]),
        ];
        let counts = map_folder_counts(&entries);
        let folder_paths = map_folder_paths(&entries);
        let pack_display_names = counts
            .keys()
            .map(|dir| (dir.clone(), map_pack_display_name(dir)))
            .collect::<HashMap<_, _>>();
        assert_eq!(
            folder_paths[Path::new("/maps/pack")].as_ref(),
            &[
                PathBuf::from("/maps/pack/a.wad"),
                PathBuf::from("/maps/pack/b.wad"),
            ]
        );
        let snapshot = MapLibrarySnapshot {
            entries: Arc::new(entries),
            map_names: Arc::new(BTreeMap::new()),
            playlists: Arc::new(Vec::new()),
            usage_by_path: Arc::new(HashMap::new()),
            folder_counts: Arc::new(counts),
            folder_paths: Arc::new(folder_paths),
            pack_names: Arc::new(HashMap::new()),
            pack_display_names: Arc::new(pack_display_names),
            pack_names_fingerprint: 0,
            entries_fingerprint: 0,
            playlists_fingerprint: 0,
            usage_fingerprint: 0,
            layout_fingerprint: 0,
            query_cache: Mutex::new(None),
        };
        let (indices, layout) = snapshot.grouped("");
        assert_eq!(indices.as_slice(), &[0, 1, 2, 3]);
        assert_eq!(layout.packs.len(), 1);
        assert_eq!(layout.packs[0].dir, PathBuf::from("/maps/pack"));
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
    fn playlist_missing_count_uses_unique_files_and_reports_entries() {
        let playlist = MapPlaylist {
            id: "p".into(),
            name: "Tour".into(),
            description: String::new(),
            entries: vec![
                MapPlaylistEntry {
                    path: PathBuf::from("/maps/a.wad"),
                    map: "MAP01".into(),
                },
                MapPlaylistEntry {
                    path: PathBuf::from("/maps/a.wad"),
                    map: "MAP02".into(),
                },
                MapPlaylistEntry {
                    path: PathBuf::from("/maps/keep.wad"),
                    map: "MAP03".into(),
                },
            ],
        };
        let missing = playlist_missing_count_for(&playlist, |path| path.ends_with("a.wad"));
        assert_eq!(missing.files, 1);
        assert_eq!(missing.entries, 2);
        let none = playlist_missing_count_for(&playlist, |_| false);
        assert_eq!(none.files, 0);
        assert_eq!(none.entries, 0);
    }

    #[test]
    fn filtered_pack_layout_keeps_full_pack_totals() {
        let mut a = entry("/maps/pack/a.wad", &["MAP01"]);
        let mut b = entry("/maps/pack/b.wad", &["MAP02", "MAP03"]);
        a.size = 150;
        b.size = 350;
        let entries = vec![a, b, entry("/maps/other/c.wad", &["MAP04"])];
        let counts = map_folder_counts(&entries);
        let layout = build_map_layout(&entries, &[1], &counts);
        assert_eq!(layout.packs.len(), 1);
        assert_eq!(layout.packs[0].indices, vec![1]);
        assert_eq!(layout.packs[0].total_files, 2);
        assert_eq!(layout.packs[0].total_maps, 3);
        assert_eq!(layout.packs[0].total_size, 500);
    }

    #[test]
    fn map_pack_header_overflow_opens_menu_without_toggling() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let dir = Path::new("/maps/pack");
        let popup_id = egui::Id::unique("map-pack-actions").with(dir);
        let mut action = MapPackHeaderAction::None;
        let run =
            |ctx: &egui::Context, events: Vec<egui::Event>, action: &mut MapPackHeaderAction| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        vec2(900.0, 200.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    *action = map_pack_header(ui, dir, "pack", 2, 2, 2, 0, false, true, 1);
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
        assert_eq!(action, MapPackHeaderAction::None);
        assert!(
            egui::Popup::is_id_open(&ctx, popup_id),
            "the overflow trigger opens its actions menu"
        );
    }

    #[test]
    fn map_pack_header_click_reports_toggle() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let run = |events: Vec<egui::Event>| -> (bool, egui::Rect) {
            let mut clicked = false;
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
                clicked = map_pack_header(
                    ui,
                    Path::new("/maps/pack"),
                    "pack",
                    2,
                    2,
                    2,
                    0,
                    false,
                    false,
                    0,
                ) == MapPackHeaderAction::Toggle;
                header_rect = egui::Rect::from_min_size(before, vec2(width, 72.0));
            });
            output.textures_delta.clear();
            (clicked, header_rect)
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
        let (clicked, _) = run(vec![egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(clicked, "clicking the pack header should toggle it");
    }
    #[test]
    fn pack_helpers_count_duplicate_slots_and_append_missing_maps_in_order() {
        let entries = vec![
            entry("/maps/pack/a.wad", &["MAP01", "MAP02"]),
            entry("/maps/pack/b.wad", &["MAP02", "MAP03", "BAD MAP"]),
        ];
        let indices = [0usize, 1usize];
        assert_eq!(pack_duplicate_slots(&entries, &indices), 1);
        assert_eq!(pack_duplicate_slots(&entries, &[0]), 0);

        let mut playlist = vec![MapPlaylistEntry {
            path: entries[0].path.clone(),
            map: "MAP01".to_string(),
        }];
        assert_eq!(pending_maps_for_entry(&playlist, &entries[0]), 1);
        assert_eq!(pending_maps_for_entry(&playlist, &entries[1]), 2);
        let mut added = 0;
        for entry in &entries {
            added += append_missing_entry_maps(&mut playlist, entry);
        }
        assert_eq!(added, 3);
        assert_eq!(
            playlist
                .iter()
                .map(|entry| (entry.path.as_path(), entry.map.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (entries[0].path.as_path(), "MAP01"),
                (entries[0].path.as_path(), "MAP02"),
                (entries[1].path.as_path(), "MAP02"),
                (entries[1].path.as_path(), "MAP03"),
            ]
        );
        assert_eq!(pending_maps_for_entry(&playlist, &entries[0]), 0);
        assert_eq!(pending_maps_for_entry(&playlist, &entries[1]), 0);
        assert_eq!(append_missing_entry_maps(&mut playlist, &entries[0]), 0);
        assert_eq!(append_missing_entry_maps(&mut playlist, &entries[1]), 0);
    }
}
