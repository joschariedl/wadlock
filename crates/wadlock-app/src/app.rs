//! Application state, navigation, background-job orchestration and the
//! top-level eframe wiring. Individual screens live in `crate::views`.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, Align2, Area, Color32, CornerRadius, CursorIcon, Frame, Id, Label, Layout, Margin,
    Order, Panel, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use wadlock_core::artwork::{ProfileArtwork, ProfileArtworkChoices};
use wadlock_core::backup::{self, SettingsBackup};
use wadlock_core::catalog::{IniValues, WadCvar};
use wadlock_core::compat::{self, CompatibilityReport};
use wadlock_core::desktop;
use wadlock_core::download::{self, FreedoomWad, UzdoomRelease};
use wadlock_core::engine::{self, ResolvedEngine};
use wadlock_core::keymap::{self, BindingKind, Keymap, ModKeybindSource};
use wadlock_core::launch;
use wadlock_core::library;
use wadlock_core::library_backup::{self, LibraryArchiveSummary};
use wadlock_core::mod_options::{self, ModOptionSource};
use wadlock_core::model::{
    AppState, EngineConfig, EngineKind, GameFamily, GameSettings, Iwad, IwadSource, LibrarySort,
    MapPlaylistEntry, ModEntry, Profile, ProfileSource, UpdateChannel, WadlockUpdateInfo,
};
use wadlock_core::paths::AppPaths;
use wadlock_core::saves;
use wadlock_core::state::{self, LoadedState};
use wadlock_core::updater;
use wadlock_core::updates;
use wadlock_core::util;
use wadlock_core::wad::inspect_mod;

use crate::dialogs::{self, DialogHandle, DialogPoll};
use crate::discord::{DiscordActivity, DiscordPresence};
use crate::images::{ImageCache, PrefetchArtwork};
use crate::jobs::{self, JobBoard, JobLane, JobPoll};
use crate::screenshots::ScreenshotScene;
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, Icon, paint_cover_tinted, paint_focus_ring, paint_icon, paint_logo,
    paint_sidebar_chevron, pretty_path, status_dot,
};

const REPO_URL: &str = "https://github.com/joschariedl/wadlock";
const SITE_URL: &str = "https://wadlock.de";
/// Automatic GitHub release metadata checks are reused for six hours.
const RELEASE_CHECK_TTL_SECS: u64 = 6 * 60 * 60;
const WADLOCK_UPDATE_JOB_LABEL: &str = "Checking for WADlock updates";
const UPDATE_INSTALL_JOB_LABEL: &str = "Downloading and installing WADlock update";

/// Startup artwork prewarm is capped to the header pair so large libraries do
/// not churn the LRU texture cache; other profiles and page backdrops warm on
/// hover.
const PREFETCH_PROFILE_LIMIT: usize = 4;
/// When many queued prefetch targets are already cached, skip them in bounded
/// batches without blocking a UI frame for long.
const PREFETCH_SKIP_PER_PUMP: usize = 32;

// Sidebar Quick Launch layout constants (logical px).
const QUICK_LAUNCH_ROW_H: f32 = 36.0;
const QUICK_LAUNCH_ROW_GAP: f32 = 2.0;
const QUICK_LAUNCH_OVERFLOW_H: f32 = 30.0;
const QUICK_LAUNCH_FOOTER_RESERVE: f32 = 24.0 + 8.0 + 62.0 + 16.0;

/// Sidebar dimensions and expansion animation (matches sidebar mockups #1/#8).
const SIDEBAR_COLLAPSED_W: f32 = 76.0;
const SIDEBAR_EXPANDED_W: f32 = 264.0;
const SIDEBAR_ANIMATION_SECS: f32 = 0.24;

fn sidebar_width_for_progress(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    SIDEBAR_COLLAPSED_W + (SIDEBAR_EXPANDED_W - SIDEBAR_COLLAPSED_W) * t
}

/// Smoothstep easing for the sidebar width. Starting and ending slow avoids
/// the visible first-frame jump of an ease-out curve, and hides any single
/// dropped frame during the beginning of the motion.
fn sidebar_animation_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarQuickAction {
    None,
    Open,
    Play,
}

/// One cached sidebar Quick Launch row (profile id, title, cover icon).
pub(crate) struct QuickLaunchEntry {
    id: String,
    title: String,
    icon: Option<PathBuf>,
}

/// Cached Quick Launch ordering keyed by state revision and visible count.
pub(crate) struct QuickLaunchCache {
    revision: u64,
    visible: usize,
    entries: Vec<QuickLaunchEntry>,
}

/// Left-click opens the profile; right-clicking a collapsed-rail icon starts
/// the game directly (expanded rows have their own Play button).
fn sidebar_quick_action(
    primary_clicked: bool,
    secondary_clicked: bool,
    collapsed: bool,
) -> SidebarQuickAction {
    if secondary_clicked && collapsed {
        SidebarQuickAction::Play
    } else if primary_clicked {
        SidebarQuickAction::Open
    } else {
        SidebarQuickAction::None
    }
}

/// How many Quick Launch profiles fit above the engine/footer block, keeping
/// room for the `+N in Library` overflow button when profiles remain.
fn quick_launch_visible_count(total: usize, available_height: f32, item_spacing_y: f32) -> usize {
    if total == 0 {
        return 0;
    }
    let row_step = (QUICK_LAUNCH_ROW_H + item_spacing_y + QUICK_LAUNCH_ROW_GAP).max(1.0);
    let usable = (available_height - QUICK_LAUNCH_FOOTER_RESERVE).max(row_step);
    let mut rows = (usable / row_step).floor().max(1.0) as usize;
    if total > rows {
        let overflow_step = QUICK_LAUNCH_OVERFLOW_H + item_spacing_y + QUICK_LAUNCH_ROW_GAP + 2.0;
        let with_overflow = (usable - overflow_step).max(row_step);
        rows = (with_overflow / row_step).floor().max(1.0) as usize;
    }
    total.min(rows.max(1))
}

/// Keyboard shortcut for the main sidebar views: Ctrl+1…6.
fn shortcut_view_for_digit(key: egui::Key) -> Option<View> {
    match key {
        egui::Key::Num1 => Some(View::Library),
        egui::Key::Num2 => Some(View::Engine),
        egui::Key::Num3 => Some(View::Mods),
        egui::Key::Num4 => Some(View::Maps),
        egui::Key::Num5 => Some(View::Options),
        egui::Key::Num6 => Some(View::Settings),
        _ => None,
    }
}

const PROFILE_DRAFT_AUTOSAVE: Duration = Duration::from_millis(450);

const FOCUSED_REPAINT_INTERVAL: Duration = Duration::from_millis(8);

fn focused_repaint_delay(focused: bool) -> Option<Duration> {
    (cfg!(windows) && focused).then_some(FOCUSED_REPAINT_INTERVAL)
}

fn profile_draft_autosave_due(draft: Option<&ProfileDraft>, now: Instant) -> bool {
    draft.is_some_and(|draft| {
        draft.dirty
            && !draft.title.trim().is_empty()
            && draft
                .dirty_at
                .is_some_and(|at| now.saturating_duration_since(at) >= PROFILE_DRAFT_AUTOSAVE)
    })
}

// ── Views & UI-only state ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Library,
    Profile(String),
    Engine,
    Mods,
    Maps,
    Options,
    Settings,
    Create,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Loadout,
    Launch,
    Maps,
    Keymap,
    Options,
    Artwork,
    Backups,
}

impl DetailTab {
    pub const ALL: [DetailTab; 7] = [
        DetailTab::Loadout,
        DetailTab::Launch,
        DetailTab::Maps,
        DetailTab::Keymap,
        DetailTab::Options,
        DetailTab::Artwork,
        DetailTab::Backups,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Loadout => "Loadout",
            Self::Launch => "Launch & desktop",
            Self::Maps => "Maps",
            Self::Backups => "Backup/Restore",
            Self::Keymap => "Keymap",
            Self::Options => "All options",
            Self::Artwork => "Artwork",
        }
    }
    pub fn icon(self) -> Icon {
        match self {
            Self::Loadout => Icon::Library,
            Self::Launch => Icon::Desktop,
            Self::Maps => Icon::Map,
            Self::Backups => Icon::Backup,
            Self::Keymap => Icon::Keyboard,
            Self::Options => Icon::Options,
            Self::Artwork => Icon::Picture,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Info,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub kind: ToastKind,
    pub text: String,
    pub created: Instant,
}

/// Target of a missing-file relink action. Shared by the file browser,
/// drag-and-drop replacement, same-name suggestions and the relink jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelinkTarget {
    Mod {
        old_path: PathBuf,
        require_maps: bool,
    },
    Iwad {
        iwad_id: String,
        old_path: PathBuf,
    },
}

impl RelinkTarget {
    pub(crate) fn file_kind(&self) -> library::RelinkFileKind {
        match self {
            Self::Mod {
                require_maps: true, ..
            } => library::RelinkFileKind::Map,
            Self::Mod { .. } => library::RelinkFileKind::Mod,
            Self::Iwad { .. } => library::RelinkFileKind::Iwad,
        }
    }
}

/// Library item or pack targeted by a Forget action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryItemKind {
    Mod,
    Map,
    ModPack,
    MapPack,
}

impl LibraryItemKind {
    pub(crate) fn noun(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::Map => "map",
            Self::ModPack => "mod pack",
            Self::MapPack => "map pack",
        }
    }

    fn is_pack(self) -> bool {
        matches!(self, Self::ModPack | Self::MapPack)
    }
}

/// Container type for the missing-file relink dialog. Single missing files,
/// packs, playlists and game IWADs all use the same inline dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkRelinkKind {
    ModFile,
    MapFile,
    ModPack,
    MapPack,
    Playlist,
    Iwad,
}

impl BulkRelinkKind {
    fn file_kind(self) -> library::RelinkFileKind {
        match self {
            Self::ModFile | Self::ModPack => library::RelinkFileKind::Mod,
            Self::MapFile | Self::MapPack | Self::Playlist => library::RelinkFileKind::Map,
            Self::Iwad => library::RelinkFileKind::Iwad,
        }
    }

    fn require_maps(self) -> bool {
        matches!(self, Self::MapFile | Self::MapPack | Self::Playlist)
    }

    fn title(self) -> &'static str {
        match self {
            Self::ModFile => "Relink missing mod file",
            Self::MapFile => "Relink missing map file",
            Self::ModPack => "Relink missing mods",
            Self::MapPack => "Relink missing maps",
            Self::Playlist => "Relink missing playlist files",
            Self::Iwad => "Relink missing game IWAD",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::ModFile => {
                "Choose the moved mod file, match it by name in a folder, or pick it directly. Existing files are left unchanged."
            }
            Self::MapFile => {
                "Choose the moved map file, match it by name in a folder, or pick it directly. Replacements must contain any map slots playlists use from this file."
            }
            Self::ModPack => {
                "Choose the folder the mod pack moved to, or pick files one by one. Existing files are left unchanged."
            }
            Self::MapPack => {
                "Choose the folder the map pack moved to, or pick files one by one. Existing files are left unchanged."
            }
            Self::Playlist => {
                "Choose a folder to find missing files, or pick them one by one. Replacements must contain the map slots this playlist uses."
            }
            Self::Iwad => {
                "Choose the moved game IWAD, match it by name in a folder, or pick it directly. Profiles, saves and artwork are kept."
            }
        }
    }

    fn choose_folder_title(self) -> &'static str {
        match self {
            Self::ModFile => "Choose the folder containing the missing mod file",
            Self::MapFile => "Choose the folder containing the missing map file",
            Self::ModPack => "Choose the moved mod pack folder",
            Self::MapPack => "Choose the moved map pack folder",
            Self::Playlist => "Choose a folder with the missing playlist files",
            Self::Iwad => "Choose the folder containing the missing game IWAD",
        }
    }

    fn choose_file_title(self) -> &'static str {
        match self {
            Self::ModFile => "Choose replacement mod file",
            Self::MapFile => "Choose replacement map file",
            Self::ModPack => "Choose replacement mod file",
            Self::MapPack => "Choose replacement map file",
            Self::Playlist => "Choose replacement playlist map file",
            Self::Iwad => "Choose replacement game IWAD",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BulkRelinkEntry {
    pub old_path: PathBuf,
    pub required_maps: Vec<String>,
    pub replacement: Option<PathBuf>,
    pub manual: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BulkRelinkDraft {
    pub id: u64,
    pub kind: BulkRelinkKind,
    /// Target IWAD identity for `BulkRelinkKind::Iwad`.
    pub iwad_id: Option<String>,
    pub name: String,
    pub entries: Vec<BulkRelinkEntry>,
    pub folder: Option<PathBuf>,
    pub busy: bool,
    pub summary: Option<String>,
}

#[derive(Debug)]
enum BulkRelinkPrepared {
    Mod {
        old_path: PathBuf,
        result: Result<ModEntry, String>,
    },
    Iwad {
        old_path: PathBuf,
        result: Result<Iwad, String>,
    },
}

#[derive(Debug, Clone)]
pub enum ModalState {
    DeleteProfile {
        id: String,
        title: String,
        delete_files: bool,
    },
    RemoveIwad {
        id: String,
        name: String,
    },
    RemoveFreedoomFile {
        id: String,
        name: String,
        path: PathBuf,
    },
    DeleteAllData {
        confirmed: bool,
    },
    Alert {
        title: String,
        body: String,
    },
    RestoreSettings {
        backup: Box<SettingsBackup>,
        path: PathBuf,
    },
    RestoreSaves {
        profile_id: String,
        profile_title: String,
        path: PathBuf,
        file_count: usize,
        total_bytes: u64,
        from_snapshot: bool,
    },
    RestoreSaveFile {
        profile_id: String,
        profile_title: String,
        archive: PathBuf,
        entry: String,
        size: u64,
    },
    DeleteSaveFile {
        profile_id: String,
        profile_title: String,
        relative: String,
    },
    DeleteSnapshot {
        profile_id: String,
        profile_title: String,
        path: PathBuf,
        name: String,
    },
    ImportLibrary {
        path: PathBuf,
        summary: Box<LibraryArchiveSummary>,
    },
    ImportProfileBundle {
        profile_id: String,
        profile_title: String,
        bundle: Box<backup::ProfileBundle>,
        path: PathBuf,
        binding_warning: Option<String>,
    },
    ResetFlatpakOverrides {
        id: String,
    },
    UninstallFlatpak {
        id: String,
    },
    UninstallAppImage {
        path: PathBuf,
        version: Option<String>,
    },
    UninstallWindowsBuild {
        path: PathBuf,
        version: Option<String>,
    },
    DeleteMapPlaylist {
        id: String,
        name: String,
        entry_count: usize,
        linked_profiles: usize,
    },
    ForgetLibraryItem {
        kind: LibraryItemKind,
        name: String,
        paths: Vec<PathBuf>,
        preview: library::ForgetFilesOutcome,
    },
    InstallUpdate {
        version: String,
        package: updates::UpdatePackage,
    },
}

#[derive(Debug, Clone)]
pub struct ProfileDraft {
    pub profile_id: String,
    pub title: String,
    pub description: String,
    pub tags: String,
    pub dirty: bool,
    pub dirty_at: Option<Instant>,
}

#[derive(Debug, Clone, Default)]
pub struct MapPlaylistDraft {
    pub id: Option<String>,
    pub name: String,
    pub description: String,
    pub entries: Vec<MapPlaylistEntry>,
}

#[derive(Debug, Clone)]
pub struct ModEditDraft {
    pub path: PathBuf,
    pub title: String,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct MapPackEditDraft {
    pub dir: PathBuf,
    pub name: String,
    pub focus: bool,
}

#[derive(Debug, Clone)]
pub struct ModPackEditDraft {
    pub dir: PathBuf,
    pub name: String,
    pub focus: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CreateDraft {
    pub title: String,
    pub description: String,
    pub iwad_id: Option<String>,
    /// Ordered loadout being assembled for the new profile. Entries prefilled
    /// from a bundle may be disabled or missing (path still points to the
    /// bundle reference so it can be relinked after creation).
    pub mods: Vec<ModEntry>,
    /// Warnings from matching a loaded bundle's loadout against this library.
    pub bundle_warnings: Vec<String>,
    /// Optional configuration bundle loaded for this new profile. Applied
    /// after the profile shell is created (it never includes files or saves).
    pub bundle: Option<Box<backup::ProfileBundle>>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Welcome,
    Engine,
    Display,
    GameWad,
    Profile,
}

#[derive(Debug, Clone)]
pub struct OnboardingState {
    pub step: OnboardingStep,
}

impl Default for OnboardingState {
    fn default() -> Self {
        Self {
            step: OnboardingStep::Welcome,
        }
    }
}

/// A pending key capture for rebinding an action in the keymap editor.
#[derive(Debug, Clone)]
pub struct KeymapCapture {
    pub kind: BindingKind,
    pub command: String,
    pub action_label: String,
    pub replace_key: Option<String>,
    pub started_frame: u64,
}

/// Live, dismissible notice describing a bind that replaced another action's
/// key. It is shown only while `kind`/`key` still resolve to `command` and is
/// tied to the scope where the bind happened, so resolving or undoing the
/// conflict immediately clears it.
#[derive(Debug, Clone)]
pub struct KeymapBindNotice {
    pub scope_profile: Option<String>,
    pub kind: BindingKind,
    pub key: String,
    pub command: String,
    pub action_label: String,
    pub replaced_command: String,
    pub replaced_label: String,
    /// The action's previous key when a chip capture moved it to a new key.
    pub previous_key: Option<String>,
}

/// Transient state for the full UZDoom options browser.
pub struct OptionsUiState {
    /// Selected catalog category id (or "wad" for WAD & custom options).
    pub category: String,
    pub search: String,
    pub modified_only: bool,
    /// Top-level "UZDoom Options" view scope: `None` = global defaults,
    /// `Some(profile_id)` = edit that profile's options.
    pub scope_profile: Option<String>,
    pub custom_name: String,
    pub custom_value: String,
    pub custom_error: Option<String>,
    /// Keymap editor transient state.
    pub keymap_capture: Option<KeymapCapture>,
    /// Key id captured from a controller event by the background gamepad
    /// listener, consumed by the next keymap-capture pass.
    pub keymap_capture_gamepad: Option<String>,
    pub keymap_custom_open: bool,
    pub keymap_custom_kind: BindingKind,
    pub keymap_custom_key: String,
    pub keymap_custom_command: String,
    pub keymap_custom_error: Option<String>,
    /// Live notice when a binding replaced an already-assigned key.
    pub keymap_warning: Option<KeymapBindNotice>,
    /// Measured option-row advances (cvar + width bucket) used to cull
    /// off-screen rows in long options lists after their first layout.
    pub(crate) option_row_heights: std::collections::HashMap<(u64, u32), f32>,
}

impl Default for OptionsUiState {
    fn default() -> Self {
        Self {
            category: "video".to_string(),
            search: String::new(),
            modified_only: false,
            scope_profile: None,
            custom_name: String::new(),
            custom_value: String::new(),
            custom_error: None,
            keymap_capture: None,
            keymap_capture_gamepad: None,
            keymap_custom_open: false,
            keymap_custom_kind: BindingKind::Game,
            keymap_custom_key: String::new(),
            keymap_custom_command: String::new(),
            keymap_custom_error: None,
            keymap_warning: None,
            option_row_heights: std::collections::HashMap::new(),
        }
    }
}

pub struct UiState {
    pub search: String,
    pub detail_tab: DetailTab,
    pub draft: Option<ProfileDraft>,
    pub modal: Option<ModalState>,
    pub create: CreateDraft,
    pub onboarding: OnboardingState,
    pub options: OptionsUiState,
    /// Cached launch command preview for one profile (`Ok(command)` or error).
    pub launch_preview: Option<(String, Result<String, String>)>,
    /// Filter text in the profile Loadout's lump-winner inspector.
    pub lump_filter: String,
    /// Search text for the Mod Library view.
    pub mods_search: String,
    /// Folders the user has expanded as Mod Packs in the Mod Library.
    pub expanded_mod_packs: std::collections::HashSet<PathBuf>,
    /// Inline Mod Pack rename form in the Mod Library.
    pub mod_pack_edit: Option<ModPackEditDraft>,
    /// Inline title/note editor for one Mod Library entry.
    pub mod_edit: Option<ModEditDraft>,
    /// Search text for the Map Library view.
    pub maps_search: String,
    /// Folders the user has expanded as Map Packs in the Map Library.
    pub expanded_map_packs: std::collections::HashSet<PathBuf>,
    /// Set after the first Map Library open has triggered the automatic
    /// legacy map-scan pass for this session.
    pub map_library_auto_scan_attempted: bool,
    /// Inline playlist create/edit form.
    pub map_playlist_edit: Option<MapPlaylistDraft>,
    /// Map playlist ids currently expanded as read-only map lists.
    pub expanded_map_playlists: std::collections::HashSet<String>,
    /// Inline Map Pack rename form in the Map Library.
    pub map_pack_edit: Option<MapPackEditDraft>,
    /// Selected Map Pack folder, or `None` when adding from a single map file.
    pub map_playlist_add_pack: Option<PathBuf>,
    /// Selected file/slot for the Map Library playlist entry adder.
    pub map_playlist_add_path: Option<PathBuf>,
    pub map_playlist_add_slot: String,
    /// True while the Launch start-map picker is in custom-text mode.
    pub launch_custom_map: bool,
    /// Search for the profile's available Map Library files.
    pub profile_map_add_search: String,
    /// Library filters (transient per session).
    pub library_favorites_only: bool,
    pub library_tag_filter: Option<String>,
    /// Ask the Library to focus its search field on the next frame (Ctrl+F).
    pub focus_library_search: bool,
    /// Missing row under an external file drag, with its screen rectangle,
    /// consumed by the next frame's drop handler.
    pub relink_drop_target: Option<(RelinkTarget, egui::Rect)>,
    /// Bulk missing-file relink dialog state (packs and playlists).
    pub bulk_relink: Option<BulkRelinkDraft>,
    pub bulk_relink_seq: u64,
    /// Previous onboarding step so entering Display re-detects monitors.
    pub last_onboarding_step: Option<OnboardingStep>,
    /// Ask the detail page to jump back to the top (profile or tab change).
    pub reset_scroll: bool,
    /// Ask the Settings page to scroll the Updates card into view.
    pub scroll_to_updates: bool,
    /// Start of the brief accent highlight after jumping to Updates.
    pub(crate) updates_attention_started: Option<Instant>,
    /// Measured Loadout row advances keyed by profile id and width bucket for
    /// off-screen culling when no drag is active.
    pub(crate) loadout_row_heights: std::collections::HashMap<(String, u32), f32>,
    /// Cached sidebar Quick Launch rows keyed by `state_revision` and visible
    /// row count so profile sorting/cloning only runs when state changes.
    pub(crate) quick_launch_rows: Option<QuickLaunchCache>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            search: String::new(),
            detail_tab: DetailTab::Loadout,
            draft: None,
            modal: None,
            create: CreateDraft::default(),
            onboarding: OnboardingState::default(),
            options: OptionsUiState::default(),
            launch_preview: None,
            lump_filter: String::new(),
            mods_search: String::new(),
            expanded_mod_packs: std::collections::HashSet::new(),
            mod_pack_edit: None,
            mod_edit: None,
            maps_search: String::new(),
            expanded_map_packs: std::collections::HashSet::new(),
            map_library_auto_scan_attempted: false,
            map_playlist_edit: None,
            expanded_map_playlists: std::collections::HashSet::new(),
            map_pack_edit: None,
            map_playlist_add_pack: None,
            map_playlist_add_path: None,
            map_playlist_add_slot: String::new(),
            launch_custom_map: false,
            profile_map_add_search: String::new(),
            library_favorites_only: false,
            library_tag_filter: None,
            focus_library_search: false,
            relink_drop_target: None,
            bulk_relink: None,
            bulk_relink_seq: 0,
            last_onboarding_step: None,
            reset_scroll: true,
            scroll_to_updates: false,
            updates_attention_started: None,
            loadout_row_heights: std::collections::HashMap::new(),
            quick_launch_rows: None,
        }
    }
}

// ── Cached engine probe & reports ──────────────────────────────────────────

#[derive(Clone)]
pub struct EngineStatus {
    pub resolved: Result<ResolvedEngine, String>,
    pub flatpak_version: Option<String>,
    pub flatpak_bin: bool,
    /// True when the Flatpak is installed in the user's own installation
    /// (WADlock only uninstalls per-user Flatpaks, never system-wide ones).
    pub flatpak_user_installed: bool,
    pub system_engine: Option<PathBuf>,
    pub appimage_ok: bool,
    pub windows_ok: bool,
    pub summary: String,
}

impl EngineStatus {
    pub fn ready(&self) -> bool {
        self.resolved.is_ok()
    }

    /// Placeholder shown until the background engine probe finishes.
    fn checking() -> Self {
        Self {
            resolved: Err("Checking installed engines…".into()),
            flatpak_version: None,
            flatpak_bin: false,
            flatpak_user_installed: false,
            system_engine: None,
            appimage_ok: false,
            windows_ok: false,
            summary: "Checking engine…".into(),
        }
    }
}

pub fn probe_engine(state: &AppState) -> EngineStatus {
    probe_engine_config(&state.engine)
}

fn probe_engine_config(cfg: &EngineConfig) -> EngineStatus {
    let flatpak_bin = engine::flatpak_binary_available();
    let flatpak_version = if flatpak_bin {
        engine::flatpak_version(&cfg.flatpak_id)
    } else {
        None
    };
    let flatpak_user_installed = flatpak_bin
        && flatpak_version.is_some()
        && engine::flatpak_is_user_installed(&cfg.flatpak_id);
    let system_engine = engine::find_system_engine(cfg.system_path.as_deref());
    let resolved = engine::resolve_engine_with(cfg, flatpak_version.clone(), system_engine.clone())
        .map_err(|err| format!("{err:#}"));
    let appimage_ok = cfg.appimage_path.as_ref().is_some_and(|p| p.is_file());
    let windows_ok = cfg.windows_path.as_ref().is_some_and(|p| p.is_file());

    let summary = match &resolved {
        Ok(eng) => match eng.kind {
            EngineKind::Flatpak => format!(
                "Flatpak {}",
                flatpak_version
                    .clone()
                    .unwrap_or_else(|| cfg.flatpak_id.clone())
            ),
            EngineKind::AppImage => format!(
                "AppImage {}",
                cfg.appimage_version
                    .clone()
                    .unwrap_or_else(|| "installed".into())
            ),
            EngineKind::WindowsZip => format!(
                "Official Windows build {}",
                cfg.windows_version
                    .clone()
                    .unwrap_or_else(|| "ready".into())
            ),
            EngineKind::System => "System UZDoom".to_string(),
            EngineKind::Auto => "Auto".to_string(),
        },
        Err(_) => "Not set up yet".to_string(),
    };

    EngineStatus {
        resolved,
        flatpak_version,
        flatpak_bin,
        flatpak_user_installed,
        system_engine,
        appimage_ok,
        windows_ok,
        summary,
    }
}

struct ReportCache {
    profile_id: String,
    key: u64,
    report: Arc<CompatibilityReport>,
    /// Mod-defined options discovered from the enabled mods in the same
    /// background scan (CVARINFO/MENUDEF/LANGUAGE).
    mod_options: Arc<Vec<ModOptionSource>>,
    /// Mod-defined key actions discovered from enabled mods' KEYCONF lumps.
    mod_keybinds: Arc<Vec<ModKeybindSource>>,
    /// Lumps shared between enabled mods (last mod in load order wins).
    lump_overlaps: Arc<Vec<compat::LumpOverlap>>,
    lump_overlap_count: usize,
}

type ReportScanResult = (
    CompatibilityReport,
    Vec<ModOptionSource>,
    Vec<ModKeybindSource>,
    Vec<library::ModMetadataUpdate>,
    Vec<compat::LumpOverlap>,
    usize,
);

/// A background profile scan (compatibility + mod options). Reading large mod
/// archives (for example a several-hundred-MB PK3) must never block the UI
/// thread that just opened a profile.
struct PendingReport {
    profile_id: String,
    key: u64,
    receiver: mpsc::Receiver<ReportScanResult>,
}

/// Result of asking for a profile's compatibility report.
pub(crate) enum ReportState {
    Ready(Arc<CompatibilityReport>),
    Pending,
}

/// Compatibility loadout fingerprint lookup. `Pending` means a background
/// file check for the IWAD/mod paths has not produced its stamp yet, so the
/// caller should show the checking state instead of starting a scan with an
/// incomplete key.
enum ReportKeyState {
    Ready(u64),
    Pending,
}

/// Known compatibility fingerprint and when its filesystem metadata was last
/// sampled. Reused across frames/views; explicit mutations clear it early.
struct CachedReportKey {
    key: u64,
    checked_at: Instant,
}

/// How long per-path filesystem checks (existence, change stamp and parent
/// directory) are cached before re-statting. Long enough to avoid syscalls on
/// every frame; short enough that external edits surface on the next repaint.
const FILE_CHECK_TTL: Duration = Duration::from_millis(4000);
/// Fallback refresh interval for cached per-profile report keys. File-check
/// changes, loadout/settings edits and focus return invalidate keys directly,
/// so this is only a safety net for missed external changes.
const REPORT_KEY_TTL: Duration = Duration::from_secs(15);

/// Snapshot of one library file used by the Mod/Map Library views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedFileCheck {
    stamp: Option<util::FileStamp>,
    parent_exists: bool,
    /// True for a first-seen path while the background worker stats it.
    /// Optimistically treated as present so opening a large library does not
    /// flash every entry as missing (and does not stat synchronously).
    pending: bool,
}

fn stat_file_check(path: &Path) -> CachedFileCheck {
    let stamp = util::file_stamp(path);
    // A readable regular file implies its parent directory exists; only a
    // missing path needs the extra directory stat for the Open folder button.
    let parent_exists = stamp.is_some() || path.parent().is_some_and(|parent| parent.is_dir());
    CachedFileCheck {
        stamp,
        parent_exists,
        pending: false,
    }
}

impl CachedFileCheck {
    fn optimistic() -> Self {
        Self {
            stamp: None,
            parent_exists: true,
            pending: true,
        }
    }

    pub(crate) fn present(self) -> bool {
        self.pending || self.stamp.is_some()
    }

    pub(crate) fn parent_exists(self) -> bool {
        self.pending || self.parent_exists
    }

    /// Matches `library::mod_changed_on_disk` semantics without touching disk.
    pub(crate) fn changed(self, entry: &ModEntry) -> bool {
        if self.pending {
            return false;
        }
        let Some(stamp) = self.stamp else {
            return false;
        };
        entry.size != stamp.len
            || entry
                .file_mtime
                .is_some_and(|mtime| Some(mtime) != stamp.modified)
            || entry
                .file_ctime
                .is_some_and(|ctime| Some(ctime) != stamp.changed)
    }

    /// Matches `library::library_entry_needs_refresh` semantics without touching disk.
    pub(crate) fn needs_refresh(self, entry: &ModEntry) -> bool {
        entry.sha256.is_none() || self.changed(entry)
    }
}

struct FileCheckEntry {
    check: CachedFileCheck,
    checked_at: Instant,
    stale: bool,
    /// Token of the in-flight background refresh, if any, so stale replies are
    /// ignored after invalidation.
    pending_token: Option<u64>,
}

/// Per-path cache for the stat calls used by Mod Library, Map Library and
/// profile map/loadout rows. Keeps the last file stamp and parent-directory
/// state for `FILE_CHECK_TTL`. TTL expiry, focus return and invalidations are
/// revalidated on the background `FileCheckWorker`; stale values stay visible
/// until the worker replies so the UI thread never stats every library entry.
#[derive(Default)]
struct FileCheckCache {
    entries: HashMap<PathBuf, FileCheckEntry>,
    /// Bumped when a check is refreshed, removed or cleared so derived views
    /// (for example Map Library scan counts) can cache by generation.
    generation: u64,
    next_token: u64,
}

impl FileCheckCache {
    /// Synchronous stat used by tests and as a fallback if the worker thread
    /// cannot be started.
    fn get_at(&mut self, path: &Path, now: Instant) -> CachedFileCheck {
        if let Some(entry) = self.entries.get_mut(path)
            && !entry.stale
            && now.saturating_duration_since(entry.checked_at) < FILE_CHECK_TTL
        {
            let check = entry.check;
            entry.pending_token = None;
            return check;
        }
        let check = stat_file_check(path);
        self.entries.insert(
            path.to_path_buf(),
            FileCheckEntry {
                check,
                checked_at: now,
                stale: false,
                pending_token: None,
            },
        );
        self.generation = self.generation.wrapping_add(1);
        check
    }

    /// Returns the best known check immediately and, when a background stat is
    /// needed, a refresh token to send to the worker.
    fn lookup_async(&mut self, path: &Path, now: Instant) -> (CachedFileCheck, Option<u64>) {
        if let Some(entry) = self.entries.get_mut(path) {
            let fresh = !entry.check.pending
                && !entry.stale
                && now.saturating_duration_since(entry.checked_at) < FILE_CHECK_TTL;
            if fresh {
                return (entry.check, None);
            }
            let check = entry.check;
            if entry.pending_token.is_some() {
                return (check, None);
            }
            let token = self.next_token;
            self.next_token = self.next_token.wrapping_add(1);
            entry.pending_token = Some(token);
            return (check, Some(token));
        }
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        let check = CachedFileCheck::optimistic();
        self.entries.insert(
            path.to_path_buf(),
            FileCheckEntry {
                check,
                checked_at: now,
                stale: false,
                pending_token: Some(token),
            },
        );
        (check, Some(token))
    }

    /// Applies a worker result. Returns true when the visible check changed.
    fn apply_refresh(
        &mut self,
        path: &Path,
        token: u64,
        check: CachedFileCheck,
        now: Instant,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(path) else {
            return false;
        };
        if entry.pending_token != Some(token) {
            return false;
        }
        let changed = entry.check != check;
        entry.check = check;
        entry.checked_at = now;
        entry.stale = false;
        entry.pending_token = None;
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
        changed
    }

    /// Marks every cached path stale while keeping its last known value
    /// visible; the next lookups queue background revalidation.
    fn mark_all_stale(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        for entry in self.entries.values_mut() {
            entry.stale = true;
            entry.pending_token = None;
        }
        self.generation = self.generation.wrapping_add(1);
    }

    fn remove(&mut self, path: &Path) {
        if self.entries.remove(path).is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.entries.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

struct FileCheckRequest {
    path: PathBuf,
    token: u64,
}

struct FileCheckResult {
    path: PathBuf,
    token: u64,
    check: CachedFileCheck,
}

/// Single background worker that stats paths in batches so TTL expiry and
/// invalidation never block the UI thread on large or slow filesystems.
struct FileCheckWorker {
    requests: mpsc::Sender<FileCheckRequest>,
    results: mpsc::Receiver<FileCheckResult>,
}

impl FileCheckWorker {
    fn new(ctx: egui::Context) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<FileCheckRequest>();
        let (result_tx, result_rx) = mpsc::channel::<FileCheckResult>();
        let _ = std::thread::Builder::new()
            .name("wadlock-file-check".into())
            .spawn(move || {
                while let Ok(first) = request_rx.recv() {
                    let mut batch = vec![first];
                    while let Ok(next) = request_rx.try_recv() {
                        batch.push(next);
                        if batch.len() >= 256 {
                            break;
                        }
                    }
                    let run_one = |request: &FileCheckRequest| FileCheckResult {
                        path: request.path.clone(),
                        token: request.token,
                        check: stat_file_check(&request.path),
                    };
                    let results = if batch.len() >= 8 {
                        util::parallel_map(&batch, run_one)
                    } else {
                        batch.iter().map(run_one).collect()
                    };
                    for result in results {
                        if result_tx.send(result).is_err() {
                            return;
                        }
                    }
                    ctx.request_repaint();
                }
            });
        Self {
            requests: request_tx,
            results: result_rx,
        }
    }

    fn enqueue(&self, path: &Path, token: u64) -> bool {
        self.requests
            .send(FileCheckRequest {
                path: path.to_path_buf(),
                token,
            })
            .is_ok()
    }

    fn drain(&self) -> Vec<FileCheckResult> {
        let mut results = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            results.push(result);
        }
        results
    }
}

fn resolve_file_check(
    cache: &mut FileCheckCache,
    worker: &FileCheckWorker,
    path: &Path,
    now: Instant,
) -> CachedFileCheck {
    let (check, token) = cache.lookup_async(path, now);
    if let Some(token) = token
        && !worker.enqueue(path, token)
    {
        return cache.get_at(path, Instant::now());
    }
    check
}

struct StateWriteJob {
    paths: AppPaths,
    state: Arc<AppState>,
}

/// Copy-on-write application state shared with background jobs and the
/// background state writer. Taking a snapshot is an O(1) Arc clone; only a
/// mutation that happens while a snapshot is still in flight clones the state.
pub struct SharedState(Arc<AppState>);

impl SharedState {
    fn new(state: AppState) -> Self {
        Self(Arc::new(state))
    }

    fn snapshot(&self) -> Arc<AppState> {
        Arc::clone(&self.0)
    }

    fn replace(&mut self, state: AppState) {
        self.0 = Arc::new(state);
    }
}

impl Deref for SharedState {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.0
    }
}

impl DerefMut for SharedState {
    fn deref_mut(&mut self) -> &mut AppState {
        Arc::make_mut(&mut self.0)
    }
}

/// Serializes and writes `state.json` snapshots on a dedicated thread so the
/// debounced autosave never blocks the UI thread on JSON encoding or fsync.
/// The UI sends at most one job at a time and coalesces newer saves into a
/// pending flag; the latest snapshot is dispatched when the current write
/// completes.
struct StateWriter {
    requests: mpsc::Sender<StateWriteJob>,
    results: mpsc::Receiver<Result<(), String>>,
    in_flight: bool,
}

impl StateWriter {
    fn new(ctx: egui::Context) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<StateWriteJob>();
        let (result_tx, result_rx) = mpsc::channel::<Result<(), String>>();
        let _ = std::thread::Builder::new()
            .name("wadlock-state-writer".into())
            .spawn(move || {
                while let Ok(job) = request_rx.recv() {
                    let StateWriteJob { paths, state } = job;
                    let result = state::save_state_snapshot(&paths, &state)
                        .map_err(|err| format!("{err:#}"));
                    // Release the snapshot before signaling completion so the
                    // UI thread sees a unique Arc immediately after poll.
                    drop(state);
                    if result_tx.send(result).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        Self {
            requests: request_tx,
            results: result_rx,
            in_flight: false,
        }
    }

    fn dispatch(&mut self, paths: &AppPaths, state: Arc<AppState>) -> bool {
        let job = StateWriteJob {
            paths: paths.clone(),
            state,
        };
        if self.requests.send(job).is_ok() {
            self.in_flight = true;
            true
        } else {
            false
        }
    }

    fn poll_results(&mut self) -> Vec<Result<(), String>> {
        let mut results = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            self.in_flight = false;
            results.push(result);
        }
        results
    }

    fn wait_idle(&mut self) -> Option<String> {
        let mut error = None;
        while self.in_flight {
            match self.results.recv() {
                Ok(Ok(())) => self.in_flight = false,
                Ok(Err(err)) => {
                    self.in_flight = false;
                    error = Some(err);
                }
                Err(_) => {
                    self.in_flight = false;
                    error = Some("The state writer stopped unexpectedly.".to_string());
                }
            }
        }
        error
    }
}

/// Quiet-period debounce queue for opt-in automatic library refreshes.
const AUTO_REFRESH_QUIET: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct AutoRefreshQueue {
    paths: BTreeSet<PathBuf>,
    ready_at: Option<Instant>,
}

impl AutoRefreshQueue {
    fn queue(&mut self, paths: impl IntoIterator<Item = PathBuf>, now: Instant) {
        let mut added = false;
        for path in paths {
            self.paths.insert(path);
            added = true;
        }
        if added {
            self.ready_at = Some(now + AUTO_REFRESH_QUIET);
        }
    }

    fn clear(&mut self) {
        self.paths.clear();
        self.ready_at = None;
    }

    fn deadline(&self) -> Option<Instant> {
        self.ready_at
    }

    fn take_if_due(&mut self, now: Instant) -> Vec<PathBuf> {
        if self.ready_at.is_some_and(|deadline| now >= deadline) {
            self.ready_at = None;
            std::mem::take(&mut self.paths).into_iter().collect()
        } else {
            Vec::new()
        }
    }

    fn defer(&mut self, now: Instant, delay: Duration) {
        if !self.paths.is_empty() {
            self.ready_at = Some(now + delay);
        }
    }
}

/// Last parsed options INI and its WAD-section cvars. Revalidated by path,
/// size and mtime (a single stat) instead of reparsing/dumping every frame.
struct CachedIni {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    prefix: Option<String>,
    ini: Arc<IniValues>,
    wad_cvars: Arc<Vec<WadCvar>>,
}

/// A game process launched from WADlock, tracked until exit so it is reaped
/// and its play duration is folded back into the profile.
enum GameWait {
    /// A named `wadlock-game-wait` thread owns the child and sends elapsed
    /// seconds over the channel after blocking `wait()` returns.
    Thread(mpsc::Receiver<u64>),
    /// Rare fallback when the wait thread could not be spawned: keep the
    /// child and poll it in `logic()` until it exits.
    Fallback(Child),
}

struct ActiveGame {
    profile_id: String,
    started_at: Instant,
    wait: GameWait,
}

/// Hand a launched child to a dedicated blocking-wait thread. Returns the
/// child unchanged if the thread could not be started so the caller can fall
/// back to polling it.
fn spawn_game_waiter(
    child: Child,
    started_at: Instant,
    ctx: egui::Context,
) -> Result<mpsc::Receiver<u64>, Child> {
    let (done_tx, done_rx) = mpsc::channel();
    let (child_tx, child_rx) = mpsc::channel::<(Child, Instant)>();
    let spawned = std::thread::Builder::new()
        .name("wadlock-game-wait".into())
        .spawn(move || {
            let Ok((mut child, started_at)) = child_rx.recv() else {
                return;
            };
            let _ = child.wait();
            let secs = started_at.elapsed().as_secs();
            let _ = done_tx.send(secs);
            ctx.request_repaint();
        });
    if spawned.is_err() {
        return Err(child);
    }
    child_tx.send((child, started_at)).map_err(|err| err.0.0)?;
    Ok(done_rx)
}

/// A background artwork regeneration. `key` captures the artwork inputs so a
/// stale render is discarded if the loadout changed while it was running.
enum ArtworkJobResult {
    Full(Result<ProfileArtwork, String>),
    Choices(Result<ProfileArtworkChoices, String>),
}

fn run_artwork_refresh(
    profile: &Profile,
    iwad: Option<&Iwad>,
    paths: &AppPaths,
    scan_only: bool,
) -> ArtworkJobResult {
    if scan_only {
        ArtworkJobResult::Choices(
            library::prepare_profile_art_choices(profile, iwad, paths)
                .map_err(|err| format!("{err:#}")),
        )
    } else {
        ArtworkJobResult::Full(
            library::prepare_profile_art(profile, iwad, paths).map_err(|err| format!("{err:#}")),
        )
    }
}

struct ArtworkJob {
    profile_id: String,
    key: u64,
    announce: bool,
    receiver: mpsc::Receiver<ArtworkJobResult>,
}

type RuntimeSyncChange = (
    String,
    GameSettings,
    BTreeSet<String>,
    BTreeSet<String>,
    String,
);

struct JobCardSnapshot {
    lane: JobLane,
    label: String,
    stage: String,
    fraction: Option<f32>,
    done: u64,
    total: Option<u64>,
    cancellable: bool,
    cancelling: bool,
}

// ── The app ────────────────────────────────────────────────────────────────

pub struct WadlockApp {
    pub paths: AppPaths,
    pub state: SharedState,
    /// Monotonic counter bumped whenever app state is marked dirty or a
    /// background report/INI cache changes; lets views reuse per-frame copies.
    pub(crate) state_revision: u64,
    detail_snapshot: Option<(String, u64, Arc<Profile>)>,
    pub(crate) library_snapshot_cache:
        Option<(u64, u64, u64, Arc<crate::views::LibraryViewSnapshot>)>,
    pub(crate) mods_snapshot_cache: Option<(u64, Arc<crate::views::ModsViewSnapshot>)>,
    pub(crate) map_library_snapshot_cache: Option<(u64, Arc<crate::views::MapLibrarySnapshot>)>,
    pub(crate) map_view_heights: Arc<crate::views::MapLibraryRowHeights>,
    pub(crate) profile_maps_cache: Option<(
        crate::views::ProfileMapsCacheKey,
        Arc<crate::views::ProfileMapsDerived>,
    )>,
    pub(crate) options_scope_cache:
        Option<(Option<String>, u64, crate::views::options::OptionsScope)>,
    pub view: View,
    pub images: ImageCache,
    pub engine: EngineStatus,
    pub engine_probing: bool,
    engine_probe: Option<mpsc::Receiver<EngineStatus>>,
    pub freedoom: Vec<FreedoomWad>,
    pub freedoom_refreshed: bool,
    pub freedoom_error: Option<String>,
    pub release: Option<UzdoomRelease>,
    pub release_error: Option<String>,
    pub release_checked: bool,
    wadlock_update_checked: bool,
    wadlock_update_check_requested: bool,
    pub(crate) wadlock_update_checking: bool,
    pub(crate) wadlock_update_error: Option<String>,
    pub(crate) install_kind: updater::DetectedInstall,
    pub(crate) update_installed: Option<String>,
    pub(crate) update_install_error: Option<String>,
    pub last_engine_log: Option<String>,
    report_cache: Option<ReportCache>,
    pending_report: Option<PendingReport>,
    pub ctx: egui::Context,
    pub ui: UiState,
    pub jobs: JobBoard,
    pub dialog: Option<DialogHandle>,
    pub toasts: Vec<Toast>,
    gamepad: crate::gamepad::GamepadInput,
    active_games: Vec<ActiveGame>,
    artwork_job: Option<ArtworkJob>,
    /// Profiles waiting for a debounced background artwork refresh; the bool
    /// says whether completion should announce success with a toast.
    pending_artwork: BTreeMap<String, bool>,
    artwork_ready_at: Option<Instant>,
    /// Profiles whose legacy banner-choice scan is currently running in the
    /// Artwork lane, so opening the tab does not enqueue duplicate scans.
    pending_artwork_choice_scans: HashSet<String>,
    /// Low-priority idle artwork prewarm queue (one decode in flight at a time).
    prefetch_queue: VecDeque<PrefetchArtwork>,
    prefetch_attempted: HashSet<PrefetchArtwork>,
    prefetch_started: bool,
    /// Optional local Discord Rich Presence worker (opt-in, off by default).
    discord: Option<DiscordPresence>,
    discord_activity: Option<DiscordActivity>,
    discord_allowed: bool,
    report_key_cache: HashMap<String, CachedReportKey>,
    file_checks: FileCheckCache,
    file_check_worker: FileCheckWorker,
    state_writer: StateWriter,
    state_save_queued: bool,
    library_scan_cache: Option<(u64, u64, (usize, usize))>,
    mods_changed_cache: Option<(u64, u64, usize)>,
    file_watcher: crate::watcher::FileWatcher,
    auto_refresh: AutoRefreshQueue,
    ini_cache: Option<CachedIni>,
    snapshot_entries_cache: HashMap<PathBuf, Vec<saves::SaveArchiveEntry>>,
    runtime_seen: HashMap<String, Option<u64>>,
    window_focused: bool,
    dirty: bool,
    dirty_at: Instant,
    suppress_save_on_exit: bool,
    close_after_alert: bool,
    modal_last_frame: Option<u64>,
    /// Frames to wait before running deferred UI-thread startup housekeeping
    /// (watcher sync and sidebar text prewarm) after the first paint.
    startup_ui_housekeeping_delay: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryAddTarget {
    Mods,
    Maps,
}

/// Fingerprint for one profile/loadout. `stamp_for` returns `None` while an
/// async file check is still pending. Callers in the app pass the
/// authoritative profile from `state` (so a stale per-frame snapshot cannot
/// poison the key cache); the pure helper hashes whatever profile it is given.
fn report_key_fingerprint(
    state: &AppState,
    profile: &Profile,
    mut stamp_for: impl FnMut(&Path) -> Option<Option<util::FileStamp>>,
) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    let mut pending = false;
    profile.iwad_id.hash(&mut hasher);
    if let Some(iwad) = profile.iwad_id.as_deref().and_then(|id| state.iwad(id)) {
        iwad.path.hash(&mut hasher);
        (iwad.game as u8).hash(&mut hasher);
        match stamp_for(&iwad.path) {
            Some(stamp) => {
                stamp.is_some().hash(&mut hasher);
                stamp
                    .map(|s| (s.len, s.modified, s.changed))
                    .hash(&mut hasher);
            }
            None => pending = true,
        }
    }
    for m in profile.all_mods() {
        m.path.hash(&mut hasher);
        m.enabled.hash(&mut hasher);
        m.title.hash(&mut hasher);
        // Stored sha256 is refreshed by the scan when metadata changes;
        // fingerprint the current filesystem stamp instead so the key
        // stays stable before/after that refresh.
        match stamp_for(&m.path) {
            Some(stamp) => {
                stamp
                    .map(|s| (s.len, s.modified, s.changed))
                    .hash(&mut hasher);
            }
            None => pending = true,
        }
    }
    (!pending).then(|| hasher.finish())
}

/// Refresh mod metadata and inspect the profile for a compatibility report.
/// Unchanged files reuse the previous report's per-file inspection data, so
/// reordering or toggling mods does not re-read whole WAD/PK3 archives.
fn refresh_and_inspect_profile(
    profile: &mut Profile,
    previous: Option<&CompatibilityReport>,
    game: wadlock_core::model::GameFamily,
    cache_dir: &Path,
) -> compat::ProfileScanResult {
    let context = mod_options::ModMenuContext::for_game(game);
    compat::scan_profile_with_mod_options_cached(
        profile,
        previous.map(|report| report.checked.as_slice()),
        &context,
        Some(cache_dir),
    )
}

/// Shared modal action row: primary action on the right, Cancel on the left.
/// On the first frame the dialog opens, move keyboard focus to Cancel (or OK
/// for an alert) so Tab/Space/Enter stay inside the modal and the dialog is
/// immediately usable from the keyboard.
fn modal_actions(
    ui: &mut Ui,
    fresh_modal: bool,
    decision: &mut Option<bool>,
    primary: Btn<'_>,
    primary_value: bool,
    show_cancel: bool,
) {
    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
        let primary_response = ui.add(primary);
        let cancel_response = show_cancel.then(|| ui.add(Btn::new("Cancel")));
        if primary_response.clicked() {
            *decision = Some(primary_value);
        }
        if let Some(cancel_response) = &cancel_response
            && cancel_response.clicked()
        {
            *decision = Some(false);
        }
        if fresh_modal {
            if let Some(cancel_response) = cancel_response {
                cancel_response.request_focus();
            } else {
                primary_response.request_focus();
            }
            ui.ctx().request_repaint();
        }
    });
}

impl WadlockApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: AppPaths,
        loaded: LoadedState,
        initial_profile: Option<String>,
        screenshot_scene: Option<&'static ScreenshotScene>,
    ) -> Self {
        let startup_started = Instant::now();
        #[cfg(target_os = "windows")]
        crate::disable_windows_raw_input();
        theme::install(&cc.egui_ctx);
        let state = loaded.state;
        let mut app = Self {
            paths,
            state: SharedState::new(state),
            state_revision: 0,
            detail_snapshot: None,
            library_snapshot_cache: None,
            mods_snapshot_cache: None,
            map_library_snapshot_cache: None,
            map_view_heights: Arc::new(crate::views::MapLibraryRowHeights::default()),
            profile_maps_cache: None,
            options_scope_cache: None,
            view: View::Library,
            images: ImageCache::new(),
            prefetch_queue: VecDeque::new(),
            prefetch_attempted: HashSet::new(),
            prefetch_started: screenshot_scene.is_some(),
            discord: None,
            discord_activity: None,
            discord_allowed: screenshot_scene.is_none(),
            engine: EngineStatus::checking(),
            engine_probing: true,
            engine_probe: None,
            freedoom: download::bundled_freedoom_catalog(),
            freedoom_refreshed: false,
            freedoom_error: None,
            release: None,
            release_error: None,
            release_checked: false,
            wadlock_update_checked: false,
            wadlock_update_check_requested: false,
            wadlock_update_checking: false,
            wadlock_update_error: None,
            install_kind: updater::detect_current_install(),
            update_installed: None,
            update_install_error: None,
            last_engine_log: None,
            report_cache: None,
            pending_report: None,
            ctx: cc.egui_ctx.clone(),
            ui: UiState::default(),
            jobs: JobBoard::new(),
            dialog: None,
            toasts: Vec::new(),
            gamepad: crate::gamepad::GamepadInput::new(cc.egui_ctx.clone()),
            active_games: Vec::new(),
            artwork_job: None,
            pending_artwork: BTreeMap::new(),
            artwork_ready_at: None,
            pending_artwork_choice_scans: HashSet::new(),
            report_key_cache: HashMap::new(),
            file_checks: FileCheckCache::default(),
            file_check_worker: FileCheckWorker::new(cc.egui_ctx.clone()),
            state_writer: StateWriter::new(cc.egui_ctx.clone()),
            state_save_queued: false,
            library_scan_cache: None,
            mods_changed_cache: None,
            file_watcher: crate::watcher::FileWatcher::new(&cc.egui_ctx),
            auto_refresh: AutoRefreshQueue::default(),
            ini_cache: None,
            snapshot_entries_cache: HashMap::new(),
            runtime_seen: HashMap::new(),
            window_focused: cc.egui_ctx.input(|i| i.focused),
            dirty: false,
            dirty_at: Instant::now(),
            suppress_save_on_exit: false,
            close_after_alert: false,
            modal_last_frame: None,
            startup_ui_housekeeping_delay: 0,
        };

        for warning in loaded.warnings {
            app.toast(ToastKind::Info, warning);
        }

        if let Some(id) = initial_profile
            && app.state.profile(&id).is_some()
        {
            app.view = View::Profile(id.clone());
            app.state.ui.selected_profile = Some(id);
            app.dirty();
        }
        if let Some(scene) = screenshot_scene {
            app.apply_screenshot_scene(scene);
        }
        if screenshot_scene.is_some() {
            // Screenshot capture is a deterministic one-shot scene: keep the
            // legacy synchronous path so the captured frame is complete.
            app.ensure_current_artwork_sync();
            refresh_screenshot_heroes(&app.state, &app.paths);
            app.sync_runtime_changes();
            wadlock_core::playlist::prune_cached_playlist_campaigns(&app.state, &app.paths);
        } else {
            app.start_startup_background_tasks();
            app.start_startup_artwork_refresh();
            app.startup_ui_housekeeping_delay = 2;
        }
        app.start_engine_probe();
        if screenshot_scene.is_some() {
            app.sync_file_watches();
            app.cleanup_flatpak_overrides();
            app.prewarm_sidebar_text_cache();
        }
        wadlock_core::util::log_timing("startup app init", startup_started);
        app
    }

    /// Pre-layout the sidebar's static text at startup so the first
    /// expand/collapse animation does not pay font-layout/glyph setup costs.
    fn prewarm_sidebar_text_cache(&self) {
        let ctx = self.ctx.clone();
        let profile_titles: Vec<String> = self
            .state
            .profiles
            .iter()
            .map(|profile| profile.title.clone())
            .collect();
        let engine_title = if self.engine_probing {
            "Checking engine…".to_string()
        } else {
            self.engine.summary.clone()
        };
        ctx.fonts_mut(|fonts| {
            let subtitle = fonts.layout_delayed_color(
                "UZDOOM LIBRARY & LAUNCHER".to_string(),
                theme::semibold(10.0),
                f32::INFINITY,
            );
            let probe = fonts.layout_delayed_color(
                "WADlock".to_string(),
                theme::display_bold(10.0),
                f32::INFINITY,
            );
            let title_size = 10.0 * subtitle.size().x / probe.size().x;
            fonts.layout_delayed_color(
                "WADlock".to_string(),
                theme::display_bold(title_size),
                f32::INFINITY,
            );
            for text in [
                "MAIN",
                "OPTIONS",
                "QUICK LAUNCH",
                "GitHub",
                "Website",
                "Profile Library",
                "Engine & IWADs",
                "Mod Library",
                "Map Library",
                "UZDoom Options",
                "WADlock Settings",
            ] {
                fonts.layout_delayed_color(text.to_string(), theme::semibold(10.0), f32::INFINITY);
            }
            for text in [
                "Profile Library",
                "Engine & IWADs",
                "Mod Library",
                "Map Library",
                "UZDoom Options",
                "WADlock Settings",
            ] {
                fonts.layout_delayed_color(text.to_string(), theme::semibold(14.5), f32::INFINITY);
                fonts.layout_delayed_color(text.to_string(), theme::medium(14.5), f32::INFINITY);
            }
            let version_label = format!("v{}", env!("CARGO_PKG_VERSION"));
            for (text, font) in [
                ("PLAY".to_string(), theme::semibold(8.0)),
                (version_label.clone(), theme::semibold(8.0)),
                (version_label, theme::body(8.5)),
                ("Ready to launch".to_string(), theme::body(9.5)),
                ("Not set up yet".to_string(), theme::body(9.5)),
                (
                    "Looking for installed engines…".to_string(),
                    theme::body(9.5),
                ),
                ("AUTO".to_string(), theme::semibold(8.5)),
                ("FLATPAK".to_string(), theme::semibold(8.5)),
                ("APPIMAGE".to_string(), theme::semibold(8.5)),
                ("WINDOWS".to_string(), theme::semibold(8.5)),
                ("SYSTEM".to_string(), theme::semibold(8.5)),
            ] {
                fonts.layout_delayed_color(text, font, f32::INFINITY);
            }
            fonts.layout(
                engine_title.clone(),
                theme::semibold(11.5),
                TEXT,
                f32::INFINITY,
            );
            fonts.layout_delayed_color(engine_title, theme::semibold(11.5), f32::INFINITY);
            for title in &profile_titles {
                for font in [theme::medium(12.5), theme::semibold(12.5)] {
                    fonts.layout(title.clone(), font.clone(), TEXT, f32::INFINITY);
                    fonts.layout_delayed_color(title.clone(), font, f32::INFINITY);
                }
            }
        });
    }

    /// Apply a documentation screenshot scene selected by `--screenshot`.
    /// This is a deterministic starting route for tools/capture_screenshots.sh;
    /// normal launches leave it untouched.
    fn apply_screenshot_scene(&mut self, scene: &'static ScreenshotScene) {
        crate::screenshots::activate(Some(scene));
        if scene.expand_map_packs {
            self.ui.expanded_map_packs.clear();
            for entry in &self.state.mod_library {
                if !entry.maps.is_empty()
                    && let Some(parent) = entry.path.parent()
                {
                    self.ui.expanded_map_packs.insert(parent.to_path_buf());
                }
            }
        }
        if let Some(target) = scene.expand_map_pack {
            self.ui.expanded_map_packs.clear();
            for entry in &self.state.mod_library {
                if entry.maps.is_empty() {
                    continue;
                }
                let Some(parent) = entry.path.parent() else {
                    continue;
                };
                let name = self
                    .state
                    .map_pack_names
                    .iter()
                    .find(|pack| pack.path == parent)
                    .map(|pack| pack.name.as_str())
                    .or_else(|| parent.file_name().and_then(|name| name.to_str()))
                    .unwrap_or("");
                if name == target {
                    self.ui.expanded_map_packs.insert(parent.to_path_buf());
                }
            }
        }
        if let Some(target) = scene.expand_map_playlist {
            self.ui.expanded_map_playlists.clear();
            if let Some(playlist) = self.state.map_playlists.iter().find(|playlist| {
                playlist.id == target || playlist.name.eq_ignore_ascii_case(target)
            }) {
                self.ui.expanded_map_playlists.insert(playlist.id.clone());
            }
        }
        if let Some(target) = scene.expand_mod_pack {
            self.ui.expanded_mod_packs.clear();
            for entry in &self.state.mod_library {
                if entry.map_only {
                    continue;
                }
                let Some(parent) = entry.path.parent() else {
                    continue;
                };
                let name = self
                    .state
                    .mod_pack_names
                    .iter()
                    .find(|pack| pack.path == parent)
                    .map(|pack| pack.name.as_str())
                    .or_else(|| parent.file_name().and_then(|name| name.to_str()))
                    .unwrap_or("");
                if name == target {
                    self.ui.expanded_mod_packs.insert(parent.to_path_buf());
                }
            }
        }
        let profile_id_for = |profiles: &[Profile], value: &str| -> Option<String> {
            profiles
                .iter()
                .find(|profile| profile.id == value || profile.title.eq_ignore_ascii_case(value))
                .map(|profile| profile.id.clone())
        };
        match scene.view {
            "library" => self.view = View::Library,
            "engine" => self.view = View::Engine,
            "mods" => self.view = View::Mods,
            "maps" => self.view = View::Maps,
            "options" => self.view = View::Options,
            "settings" => self.view = View::Settings,
            "profile" => {
                let id = scene
                    .profile
                    .and_then(|value| profile_id_for(&self.state.profiles, value))
                    .or_else(|| {
                        self.state
                            .profiles
                            .first()
                            .map(|profile| profile.id.clone())
                    });
                if let Some(id) = id {
                    self.view = View::Profile(id.clone());
                    self.state.ui.selected_profile = Some(id);
                }
            }
            other => eprintln!("WADlock: unknown screenshot view '{other}'."),
        }
        if let Some(tab) = scene.tab {
            self.ui.detail_tab = match tab {
                "loadout" => DetailTab::Loadout,
                "launch" => DetailTab::Launch,
                "maps" => DetailTab::Maps,
                "keymap" => DetailTab::Keymap,
                "options" => DetailTab::Options,
                "artwork" => DetailTab::Artwork,
                "backups" => DetailTab::Backups,
                other => {
                    eprintln!("WADlock: unknown screenshot tab '{other}'.");
                    self.ui.detail_tab
                }
            };
        }
        if let Some(category) = scene.category {
            self.ui.options.category = category.to_string();
        }
        if let Some(scope) = scene.scope {
            self.ui.options.scope_profile = if scope == "global" {
                None
            } else {
                profile_id_for(&self.state.profiles, scope)
            };
        }
    }

    // ── Saving & small utilities ───────────────────────────────────────────

    /// Reconcile runtime-config changes written by UZDoom in a background job
    /// at startup so opening a library with many profiles never blocks on
    /// parsing snapshots/config files.
    fn start_startup_background_tasks(&mut self) {
        if self.jobs.lane_active(JobLane::Background) {
            return;
        }
        let has_cache = self.paths.cache_dir.join("playlists").is_dir();
        let has_flatpak = self.paths.flatpak_overrides_file().is_file();
        if self.state.profiles.is_empty() && !has_cache && !has_flatpak {
            return;
        }
        let profiles = self.state.profiles.clone();
        let paths = self.paths.clone();
        let seen = self.runtime_seen.clone();
        let state_snapshot = self.state.snapshot();
        let prewarm_state = AppState {
            map_playlists: self.state.map_playlists.clone(),
            ..Default::default()
        };
        let prewarm_targets: Vec<(Profile, Iwad)> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.launch.map_playlist_id.is_some())
            .filter_map(|profile| {
                let iwad = self.state.iwad(profile.iwad_id.as_deref()?).cloned()?;
                Some((profile.clone(), iwad))
            })
            .collect();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_silent_job(
            &ctx,
            "Preparing startup",
            false,
            move |progress, _cancel| {
                progress.set_stage("Cleaning old playlist caches");
                wadlock_core::playlist::prune_cached_playlist_campaigns(&state_snapshot, &paths);
                if paths.flatpak_overrides_file().is_file() {
                    progress.set_stage("Reconciling Flatpak sandbox access");
                    if let Err(err) = launch::reconcile_flatpak_overrides(&state_snapshot, &paths) {
                        eprintln!("Couldn't reconcile Flatpak sandbox access: {err:#}");
                    }
                }
                let mut seen_updates = Vec::new();
                let mut changed = Vec::new();
                for mut profile in profiles {
                    let runtime_path = paths.profile_runtime_config(&profile.id);
                    let mtime = util::file_mtime_nanos(&runtime_path);
                    if seen.get(&profile.id) == Some(&mtime) {
                        continue;
                    }
                    progress.set_stage(format!("Checking in-game changes for {}", profile.title));
                    match wadlock_core::sync::extract_profile_changes(&mut profile, &paths) {
                        Ok(true) => changed.push((
                            profile.id.clone(),
                            profile.settings.clone(),
                            profile.ingame_cvars.clone(),
                            profile.ingame_bindings.clone(),
                            profile.title.clone(),
                        )),
                        Ok(false) => {}
                        Err(err) => {
                            eprintln!(
                                "Couldn't sync runtime config for {}: {err:#}",
                                profile.title
                            );
                        }
                    }
                    seen_updates.push((profile.id.clone(), mtime));
                }
                for (profile, iwad) in prewarm_targets {
                    progress.set_stage(format!("Checking playlist campaign for {}", profile.title));
                    if let Err(err) = wadlock_core::playlist::prepare_playlist_campaign(
                        &prewarm_state,
                        &profile,
                        &paths,
                        &iwad,
                    ) {
                        eprintln!(
                            "WADlock: couldn't prewarm playlist campaign for {}: {err:#}",
                            profile.title
                        );
                    }
                }
                move |app: &mut WadlockApp| {
                    app.finish_runtime_sync_background(changed, seen_updates)
                }
            },
        );
        self.jobs.start(JobLane::Background, handle);
    }

    fn finish_runtime_sync_background(
        &mut self,
        changed: Vec<RuntimeSyncChange>,
        seen_updates: Vec<(String, Option<u64>)>,
    ) {
        for (id, mtime) in seen_updates {
            if self.state.profile(&id).is_some() {
                self.runtime_seen.insert(id, mtime);
            }
        }
        let mut changed_titles = Vec::new();
        for (id, settings, ingame_cvars, ingame_bindings, title) in changed {
            if let Some(profile) = self.state.profile_mut(&id) {
                profile.settings = settings;
                profile.ingame_cvars = ingame_cvars;
                profile.ingame_bindings = ingame_bindings;
                profile.touch();
                changed_titles.push(title);
            }
        }
        if !changed_titles.is_empty() {
            self.dirty();
            for title in changed_titles {
                self.toast_info(format!("Synced in-game changes for {title}"));
            }
            self.save_now();
        }
    }

    /// Fold runtime-config changes written by UZDoom back into profile settings.
    /// Called on startup, when a launched game exits, on window focus return,
    /// and before launching/opening a profile. Unchanged runtime configs are
    /// skipped with one stat, so this is cheap enough for those events.
    pub(crate) fn sync_runtime_changes(&mut self) {
        let paths = self.paths.clone();
        let mut changed_titles = Vec::new();
        let mut seen_updates: Vec<(String, Option<u64>)> = Vec::new();
        for profile in &mut self.state.profiles {
            let runtime_path = paths.profile_runtime_config(&profile.id);
            let mtime = util::file_mtime_nanos(&runtime_path);
            if self.runtime_seen.get(&profile.id) == Some(&mtime) {
                continue;
            }
            match wadlock_core::sync::extract_profile_changes(profile, &paths) {
                Ok(true) => {
                    profile.touch();
                    changed_titles.push(profile.title.clone());
                }
                Ok(false) => {}
                Err(err) => {
                    eprintln!(
                        "Couldn't sync runtime config for {}: {err:#}",
                        profile.title
                    );
                }
            }
            seen_updates.push((profile.id.clone(), mtime));
        }
        for (id, mtime) in seen_updates {
            self.runtime_seen.insert(id, mtime);
        }
        if !changed_titles.is_empty() {
            self.dirty();
            for title in changed_titles {
                self.toast_info(format!("Synced in-game changes for {title}"));
            }
        }
    }

    /// Parsed options INI + WAD-section cvars for `path`, revalidated with a
    /// cheap stat and reused across frames until the file changes.
    pub(crate) fn cached_ini(
        &mut self,
        path: &Path,
        prefix: Option<&str>,
    ) -> (Arc<IniValues>, Arc<Vec<WadCvar>>) {
        let meta = std::fs::metadata(path).ok();
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let prefix_owned = prefix.map(str::to_string);
        if let Some(cache) = &self.ini_cache
            && cache.path == path
            && cache.modified == modified
            && cache.len == len
            && cache.prefix == prefix_owned
        {
            return (cache.ini.clone(), cache.wad_cvars.clone());
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let ini = Arc::new(IniValues::parse(&text));
        let wad_cvars = Arc::new(match prefix {
            Some(prefix) => wadlock_core::catalog::wad_section_cvars(&ini, prefix),
            None => wadlock_core::catalog::all_wad_section_cvars(&ini),
        });
        self.ini_cache = Some(CachedIni {
            path: path.to_path_buf(),
            modified,
            len,
            prefix: prefix_owned,
            ini: ini.clone(),
            wad_cvars: wad_cvars.clone(),
        });
        self.options_scope_cache = None;
        (ini, wad_cvars)
    }

    pub(crate) fn dirty(&mut self) {
        self.dirty = true;
        self.dirty_at = Instant::now();
        self.state_revision = self.state_revision.wrapping_add(1);
        self.options_scope_cache = None;
        // State can change after a view was drawn (e.g. dropping a dragged mod).
        // Wake the UI immediately so the next frame shows the new state instead
        // of waiting for the debounced save timer or the next pointer event.
        self.ctx.request_repaint();
    }

    /// Persist a UI-only preference without invalidating data snapshots or
    /// option scopes. Used while animating (for example the sidebar toggle) so
    /// the first animation frame does not rebuild heavy cached view data.
    fn dirty_ui_only(&mut self) {
        self.dirty = true;
        self.dirty_at = Instant::now();
        self.ctx.request_repaint();
    }

    /// Prune stale Flatpak filesystem entries previously written by WADlock
    /// after profiles, loadouts or IWADs were removed. Cheap no-op when no
    /// managed override record exists (and on non-Linux platforms).
    fn cleanup_flatpak_overrides(&mut self) {
        if !self.paths.flatpak_overrides_file().is_file() {
            return;
        }
        if let Err(err) = launch::reconcile_flatpak_overrides(&self.state, &self.paths) {
            eprintln!("Couldn't reconcile Flatpak sandbox access: {err:#}");
        }
    }

    /// Merge play timestamps/playtime written by a headless shortcut launch
    /// (or another process) before persisting the GUI's state, so opening
    /// WADlock cannot clobber stats recorded while it was open.
    fn merge_external_play_stats(&mut self) -> bool {
        let Ok(bytes) = std::fs::read(&self.paths.state_file) else {
            return false;
        };
        let Ok(disk) = serde_json::from_slice::<AppState>(&bytes) else {
            return false;
        };
        let locally_running: HashSet<String> = self
            .active_games
            .iter()
            .map(|game| game.profile_id.clone())
            .collect();
        let mut changed = false;
        for profile in &mut self.state.profiles {
            let Some(other) = disk.profile(&profile.id) else {
                continue;
            };
            if other.last_played.unwrap_or(0) > profile.last_played.unwrap_or(0) {
                profile.last_played = other.last_played;
                changed = true;
            }
            if other.playtime_secs > profile.playtime_secs {
                profile.playtime_secs = other.playtime_secs;
                changed = true;
            }
            if let Some(disk_active) = &other.active_play {
                let newer_than_local = profile
                    .active_play
                    .as_ref()
                    .is_none_or(|local| disk_active.started_at > local.started_at);
                // A stale launch marker already reflected in last_played must
                // not resurrect after this process just finalized the session.
                let newer_than_known = profile
                    .last_played
                    .is_none_or(|last| disk_active.started_at > last);
                if newer_than_local && newer_than_known {
                    profile.active_play = Some(disk_active.clone());
                    changed = true;
                }
            } else if !locally_running.contains(&profile.id) && profile.active_play.is_some() {
                // Another WADlock process launched and finished this profile
                // outside the GUI; drop the stale marker copied from disk.
                profile.active_play = None;
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn save_now(&mut self) {
        self.merge_external_play_stats();
        self.cleanup_flatpak_overrides();
        self.dirty = false;
        self.state_save_queued = true;
        self.dispatch_queued_state_save();
    }

    fn dispatch_queued_state_save(&mut self) {
        if !self.state_save_queued || self.state_writer.in_flight {
            return;
        }
        self.state_save_queued = false;
        self.state.updated_at = util::now_unix();
        if !self
            .state_writer
            .dispatch(&self.paths, self.state.snapshot())
        {
            self.toast_error("Couldn't start saving the library: the state writer is unavailable.");
        }
    }

    fn poll_state_writer(&mut self) {
        let results = self.state_writer.poll_results();
        for result in results {
            if let Err(err) = result {
                self.toast_error(format!("Couldn't save the library: {err}"));
            }
        }
        self.dispatch_queued_state_save();
    }

    fn flush_save(&mut self) {
        if self.dirty && self.dirty_at.elapsed() >= Duration::from_millis(220) {
            self.save_now();
        }
    }

    pub(crate) fn set_mod_pack_name(&mut self, dir: &Path, raw: &str) -> bool {
        match library::set_mod_pack_name(&mut self.state, dir, raw) {
            Ok(()) => {
                self.dirty();
                self.save_now();
                if raw.trim().is_empty() {
                    self.toast_info("Mod pack name reset to the folder name.");
                } else {
                    self.toast_success("Mod pack renamed.");
                }
                true
            }
            Err(err) => {
                self.toast_error(format!("Couldn't rename mod pack: {err:#}"));
                false
            }
        }
    }

    pub(crate) fn set_map_pack_name(&mut self, dir: &Path, raw: &str) -> bool {
        match library::set_map_pack_name(&mut self.state, dir, raw) {
            Ok(()) => {
                self.dirty();
                self.save_now();
                if raw.trim().is_empty() {
                    self.toast_info("Map pack name reset to the folder name.");
                } else {
                    self.toast_success("Map pack renamed.");
                }
                true
            }
            Err(err) => {
                self.toast_error(format!("Couldn't rename map pack: {err:#}"));
                false
            }
        }
    }

    pub(crate) fn create_map_playlist(&mut self, name: &str, description: &str) -> Option<String> {
        match library::create_map_playlist(&mut self.state, name, description) {
            Ok(id) => {
                self.dirty();
                self.save_now();
                Some(id)
            }
            Err(err) => {
                self.toast_error(format!("Couldn't create playlist: {err:#}"));
                None
            }
        }
    }

    pub(crate) fn apply_map_playlist_edit(&mut self, id: &str, draft: &MapPlaylistDraft) -> bool {
        match library::apply_map_playlist_edit(
            &mut self.state,
            id,
            &draft.name,
            &draft.description,
            &draft.entries,
        ) {
            Ok(()) => {
                self.dirty();
                self.save_now();
                self.prewarm_playlist_campaign(id);
                true
            }
            Err(err) => {
                self.toast_error(format!("Couldn't update playlist: {err:#}"));
                false
            }
        }
    }

    /// Build the active playlist campaign wrapper on a background lane right
    /// after a playlist is applied or edited, so the first Play click only has
    /// to reuse the cache. Failures stay silent here; the launch itself
    /// reports any problem.
    fn prewarm_playlist_campaign(&mut self, playlist_id: &str) {
        let targets: Vec<(Profile, Iwad)> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.launch.map_playlist_id.as_deref() == Some(playlist_id))
            .filter_map(|profile| {
                let iwad = self.state.iwad(profile.iwad_id.as_deref()?).cloned()?;
                Some((profile.clone(), iwad))
            })
            .collect();
        self.start_playlist_prewarm_job(targets);
    }

    fn start_playlist_prewarm_job(&mut self, targets: Vec<(Profile, Iwad)>) {
        if targets.is_empty() {
            return;
        }
        let lane = if !self.jobs.lane_active(JobLane::Library) {
            JobLane::Library
        } else if !self.jobs.lane_active(JobLane::Background) {
            JobLane::Background
        } else {
            return;
        };
        let launch_state = AppState {
            map_playlists: self.state.map_playlists.clone(),
            ..Default::default()
        };
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_silent_job(
            &ctx,
            "Preparing playlist campaign",
            false,
            move |progress, _cancel| {
                let total = targets.len();
                for (index, (profile, iwad)) in targets.into_iter().enumerate() {
                    progress.set(index as u64, Some(total as u64));
                    progress.set_stage(format!("Preparing campaign for {}", profile.title));
                    if let Err(err) = wadlock_core::playlist::prepare_playlist_campaign(
                        &launch_state,
                        &profile,
                        &paths,
                        &iwad,
                    ) {
                        eprintln!(
                            "WADlock: couldn't prewarm playlist campaign for {}: {err:#}",
                            profile.title
                        );
                    }
                }
                progress.set(total as u64, Some(total as u64));
                |_app: &mut WadlockApp| {}
            },
        );
        self.jobs.start(lane, handle);
    }

    pub(crate) fn remove_map_playlist(&mut self, id: &str) -> bool {
        let playlist_name = self
            .state
            .map_playlists
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| playlist.name.clone())
            .unwrap_or_else(|| "playlist".into());
        let linked_profiles: Vec<String> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.launch.map_playlist_id.as_deref() == Some(id))
            .map(|profile| profile.id.clone())
            .collect();
        match library::remove_map_playlist(&mut self.state, id) {
            Ok(()) => {
                wadlock_core::playlist::remove_cached_playlist_campaign(&self.paths, id);
                for profile_id in &linked_profiles {
                    self.report_key_cache.remove(profile_id);
                }
                self.dirty();
                self.save_now();
                if linked_profiles.is_empty() {
                    self.toast_info(format!(
                        "Removed playlist \u{201c}{playlist_name}\u{201d}. Map files stay in the Map Library."
                    ));
                } else {
                    self.toast_info(format!(
                        "Removed playlist \u{201c}{playlist_name}\u{201d}. {} profile{} switched to Manual map selection and Default (menu). Map files stay in the Map Library.",
                        linked_profiles.len(),
                        if linked_profiles.len() == 1 { "" } else { "s" }
                    ));
                }
                true
            }
            Err(err) => {
                self.toast_error(format!("Couldn't remove playlist: {err:#}"));
                false
            }
        }
    }
    pub(crate) fn apply_map_playlist_to_profile(
        &mut self,
        profile_id: &str,
        playlist_id: Option<&str>,
    ) {
        if playlist_id.is_some() {
            self.maybe_auto_snapshot_saves(profile_id);
        }
        self.ui.launch_preview = None;
        self.ui.launch_custom_map = false;
        let had_playlist_maps = self
            .state
            .profile(profile_id)
            .is_some_and(|profile| profile.map_files.iter().any(|entry| entry.playlist_managed));
        let selected_name = playlist_id.and_then(|id| {
            self.state
                .map_playlists
                .iter()
                .find(|playlist| playlist.id == id)
                .map(|playlist| playlist.name.clone())
        });
        match library::apply_map_playlist_to_profile(&mut self.state, profile_id, playlist_id) {
            Ok(()) => {
                if playlist_id.is_some() || had_playlist_maps {
                    self.report_key_cache.remove(profile_id);
                }
                self.dirty();
                self.save_now();
                if let Some(id) = playlist_id {
                    self.prewarm_playlist_campaign(id);
                }
                if playlist_id.is_some()
                    && let Some(name) = selected_name
                {
                    self.toast_success(format!(
                        "Applied playlist \u{201c}{name}\u{201d}: campaign order and start map set."
                    ));
                }
            }
            Err(err) => self.toast_error(format!("Couldn't apply map playlist: {err:#}")),
        }
    }

    pub(crate) fn invalidate_profile_map_files(&mut self, profile_id: &str) {
        self.report_key_cache.remove(profile_id);
    }

    pub(crate) fn toggle_profile_map_file(
        &mut self,
        profile_id: &str,
        index: usize,
        enabled: bool,
    ) {
        match library::set_profile_map_file_enabled(&mut self.state, profile_id, index, enabled) {
            Ok(()) => {
                self.report_key_cache.remove(profile_id);
                self.dirty();
            }
            Err(err) => self.toast_error(format!("Couldn't update map file: {err:#}")),
        }
    }

    pub(crate) fn add_profile_map_file(&mut self, profile_id: &str, path: &Path) {
        match library::add_profile_map_file(&mut self.state, profile_id, path) {
            Ok(()) => {
                self.report_key_cache.remove(profile_id);
                self.dirty();
            }
            Err(err) => self.toast_error(format!("Couldn't add map file: {err:#}")),
        }
    }

    pub(crate) fn set_profile_start_map(&mut self, profile_id: &str, map: &str) {
        let map = map.trim().to_ascii_uppercase();
        let mut removed_playlist_maps = false;
        if let Some(profile) = self.state.profile_mut(profile_id) {
            removed_playlist_maps = profile.map_files.iter().any(|entry| entry.playlist_managed);
            profile.launch.map = map;
            profile.launch.map_playlist_id = None;
            profile.clear_playlist_map_files();
            profile.touch();
        }
        if removed_playlist_maps {
            self.report_key_cache.remove(profile_id);
        }
        self.ui.launch_preview = None;
        self.ui.launch_custom_map = false;
        self.dirty();
        self.save_now();
    }

    pub(crate) fn play_profile_at_map(&mut self, profile_id: &str, map: &str) {
        self.play_profile_with_map(profile_id, Some(map.trim().to_ascii_uppercase()));
    }

    pub(crate) fn refresh_engine(&mut self) {
        self.engine_probe = None;
        self.engine_probing = false;
        self.engine = probe_engine(&self.state);
    }

    /// Kick off the initial engine filesystem/Flatpak probe off the UI thread
    /// so launching the GUI is never blocked by `flatpak info` subprocesses.
    fn start_engine_probe(&mut self) {
        let cfg = self.state.engine.clone();
        let (tx, rx) = mpsc::channel::<EngineStatus>();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("wadlock-engine-probe".into())
            .spawn(move || {
                let status = probe_engine_config(&cfg);
                let _ = tx.send(status);
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.engine_probe = Some(rx);
            self.engine_probing = true;
        } else {
            self.engine_probing = false;
            self.engine = probe_engine(&self.state);
        }
    }

    fn poll_engine_probe(&mut self) {
        let Some(rx) = self.engine_probe.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(status) => {
                self.engine = status;
                self.engine_probe = None;
                self.engine_probing = false;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.engine_probe = None;
                self.engine_probing = false;
                self.engine = probe_engine(&self.state);
            }
        }
    }

    pub(crate) fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        // Collapse duplicates that are still on screen.
        if self.toasts.iter().any(|t| t.kind == kind && t.text == text) {
            return;
        }
        self.toasts.push(Toast {
            kind,
            text,
            created: Instant::now(),
        });
        if self.toasts.len() > 4 {
            let overflow = self.toasts.len() - 4;
            self.toasts.drain(0..overflow);
        }
    }

    pub(crate) fn toast_success(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Success, text);
    }

    pub(crate) fn toast_info(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Info, text);
    }

    pub(crate) fn toast_error(&mut self, text: impl Into<String>) {
        self.toast(ToastKind::Error, text);
    }

    pub(crate) fn alert(&mut self, title: impl Into<String>, body: impl Into<String>) {
        self.ui.modal = Some(ModalState::Alert {
            title: title.into(),
            body: body.into(),
        });
    }

    fn expire_toasts(&mut self) {
        let now = Instant::now();
        self.toasts.retain(|t| {
            let lifetime = match t.kind {
                ToastKind::Error => Duration::from_secs(9),
                ToastKind::Success | ToastKind::Info => Duration::from_secs(5),
            };
            now.duration_since(t.created) < lifetime
        });
    }

    pub(crate) fn open_path_or_toast(&mut self, path: &Path) {
        if let Err(err) = util::open_path(path) {
            self.toast_error(format!("Couldn't open {}: {err:#}", path.display()));
        }
    }

    pub(crate) fn open_url_or_toast(&mut self, url: &str) {
        if let Err(err) = util::open_url(url) {
            self.toast_error(format!("Couldn't open {url}: {err:#}"));
        }
    }

    // ── Navigation ─────────────────────────────────────────────────────────

    pub(crate) fn go(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.commit_draft_if_dirty();
        self.ui.options.keymap_capture = None;
        self.ui.options.keymap_capture_gamepad = None;
        self.ui.options.keymap_warning = None;
        match &view {
            View::Profile(id) => {
                self.sync_runtime_changes();
                self.ui.detail_tab = DetailTab::Loadout;
                self.ui.reset_scroll = true;
                self.ui.launch_custom_map = false;
                self.state.ui.selected_profile = Some(id.clone());
                self.dirty();
            }
            View::Options => {
                self.sync_runtime_changes();
            }
            View::Engine => {
                self.refresh_engine();
            }
            View::Settings => {
                // Re-detect monitors whenever the display settings page is
                // opened so docking/undocking a laptop works without restart.
                let _ = launch::refresh_displays();
            }
            _ => {}
        }
        self.view = view;
    }

    pub(crate) fn go_profile(&mut self, id: &str) {
        self.go(View::Profile(id.to_string()));
    }

    pub(crate) fn start_new_profile(&mut self) {
        self.prepare_profile_draft(None, None, None);
        self.go(View::Create);
    }

    /// Profile launched by Ctrl+Enter on the Library view: the explicit
    /// selection if it still exists, else the most recently played profile,
    /// else the first profile in the library.
    fn library_launch_target(&self) -> Option<String> {
        if let Some(id) = self.state.ui.selected_profile.as_deref()
            && self.state.profile(id).is_some()
        {
            return Some(id.to_string());
        }
        latest_played_index(&self.state.profiles)
            .or_else(|| (!self.state.profiles.is_empty()).then_some(0))
            .map(|index| self.state.profiles[index].id.clone())
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if self.ui.modal.is_some()
            || self.ui.options.keymap_capture.is_some()
            || !self.state.first_run_complete
        {
            return;
        }
        let text_focus = ctx.text_edit_focused();

        // Esc returns to the Library from any main view, unless a text field
        // or inline editor is handling Escape itself.
        if !text_focus
            && self.ui.mod_edit.is_none()
            && self.ui.map_playlist_edit.is_none()
            && !self.ui.options.keymap_custom_open
            && self.view != View::Library
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.go(View::Library);
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.go(View::Library);
            self.ui.focus_library_search = true;
            ctx.request_repaint();
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N)) {
            self.start_new_profile();
            return;
        }

        let digit_keys = [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
            egui::Key::Num6,
        ];
        for key in digit_keys {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, key))
                && let Some(view) = shortcut_view_for_digit(key)
            {
                self.go(view);
                return;
            }
        }

        if !text_focus && !matches!(self.view, View::Create) {
            let draft_dirty = self.ui.draft.as_ref().is_some_and(|draft| draft.dirty);
            if !draft_dirty {
                let target = match &self.view {
                    View::Profile(id) => Some(id.clone()),
                    View::Library => self.library_launch_target(),
                    _ => None,
                };
                if let Some(profile_id) = target
                    && !self.is_profile_running(&profile_id)
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
                {
                    self.play_profile(&profile_id);
                }
            }
        }
    }

    /// Highlight a missing-file row while an external file is dragged over it
    /// and remember it for the drop handler in the next frame's `logic()`.
    pub(crate) fn mark_relink_drop_target(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        target: RelinkTarget,
    ) {
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty())
            && ui
                .ctx()
                .pointer_latest_pos()
                .is_some_and(|pointer| rect.contains(pointer));
        if !hovering {
            return;
        }
        self.ui.relink_drop_target = Some((target, rect));
        let painter = ui.painter();
        painter.rect_stroke(
            rect.expand(1.0),
            CornerRadius::same(14),
            Stroke::new(2.0, ACCENT_HOVER),
            StrokeKind::Inside,
        );
        let text_rect = egui::Rect::from_min_size(
            pos2(rect.max.x - 146.0, rect.min.y + 6.0),
            vec2(136.0, 22.0),
        );
        painter.rect_filled(text_rect, CornerRadius::same(7), ACCENT);
        painter.text(
            text_rect.center(),
            Align2::CENTER_CENTER,
            "Drop to relink",
            theme::semibold(11.0),
            ON_ACCENT,
        );
    }

    // ── Profile title/description draft ────────────────────────────────────

    pub(crate) fn sync_profile_draft(&mut self, profile: &Profile) {
        let needs_new = self
            .ui
            .draft
            .as_ref()
            .map(|d| d.profile_id != profile.id)
            .unwrap_or(true);
        if needs_new {
            self.ui.draft = Some(ProfileDraft {
                profile_id: profile.id.clone(),
                title: profile.title.clone(),
                description: profile.description.clone(),
                tags: profile.tags.join(", "),
                dirty: false,
                dirty_at: None,
            });
        }
    }

    /// Save the draft for a profile. `explicit` controls validation feedback.
    pub(crate) fn save_profile_draft(&mut self, explicit: bool) -> bool {
        let Some(draft) = self.ui.draft.as_ref() else {
            return false;
        };
        let Some(draft_profile) = self.state.profile(&draft.profile_id).cloned() else {
            return false;
        };
        let id = draft.profile_id.clone();
        let title = draft.title.clone();
        let description = draft.description.clone();
        let tags = draft.tags.clone();
        let parsed_tags = library::parse_tags_input(&tags);
        let unchanged = title.trim() == draft_profile.title
            && description.trim() == draft_profile.description.trim()
            && parsed_tags == draft_profile.tags;
        if unchanged && !explicit {
            if let Some(d) = self.ui.draft.as_mut() {
                d.dirty = false;
                d.dirty_at = None;
            }
            return true;
        }
        if title.trim().is_empty() {
            if explicit {
                self.toast_error("A profile needs a title.");
            }
            return false;
        }
        let desktop_enabled = match self.state.profile_mut(&id) {
            Some(profile) => {
                match library::update_profile_details(profile, &title, &description, &tags) {
                    Ok(()) => Some(profile.desktop.enabled),
                    Err(err) => {
                        self.toast_error(format!("{err:#}"));
                        None
                    }
                }
            }
            None => None,
        };
        let Some(desktop_enabled) = desktop_enabled else {
            return false;
        };
        if let Some(d) = self.ui.draft.as_mut() {
            d.dirty = false;
            d.dirty_at = None;
            d.title = title.trim().to_string();
            d.description = description.trim().to_string();
            d.tags = parsed_tags.join(", ");
        }
        if desktop_enabled && let Err(err) = self.refresh_desktop_entry(&id) {
            let label = if cfg!(windows) {
                "Start Menu shortcut"
            } else {
                "desktop shortcut"
            };
            self.toast_error(format!("Couldn't refresh the {label}: {err:#}"));
        }
        self.dirty();
        self.save_now();
        if explicit {
            self.toast_success("Profile details saved.");
        }
        true
    }

    pub(crate) fn commit_draft_if_dirty(&mut self) {
        let dirty = self
            .ui
            .draft
            .as_ref()
            .map(|d| d.dirty && !d.title.trim().is_empty())
            .unwrap_or(false);
        if dirty {
            self.save_profile_draft(false);
        }
    }

    /// Auto-save the profile title/description/tags after a short pause, the
    /// same way other editable fields persist. Navigation still commits
    /// immediately, and an empty title waits for the user to finish typing.
    fn maybe_autosave_profile_draft(&mut self) {
        if profile_draft_autosave_due(self.ui.draft.as_ref(), Instant::now()) {
            self.save_profile_draft(false);
        }
    }

    fn finish_on_exit(&mut self) {
        self.discord = None;
        self.discord_activity = None;
        if self.suppress_save_on_exit {
            return;
        }
        self.commit_draft_if_dirty();
        if self.dirty {
            self.save_now();
        }
        // Wait for any in-flight snapshot, then synchronously write the latest
        // state if a newer save was queued while the writer was busy.
        let mut error = self.state_writer.wait_idle();
        if self.state_save_queued {
            self.state_save_queued = false;
            self.dirty = false;
            self.state.updated_at = util::now_unix();
            if let Err(err) = state::save_state(&self.paths, &mut self.state) {
                error = Some(format!("{err:#}"));
            }
        }
        if let Some(err) = error {
            eprintln!("Couldn't finish saving the library on exit: {err}");
        }
    }

    // ── Compatibility report cache ─────────────────────────────────────────

    /// Force report loadout keys to be recomputed (for metadata-only title/note
    /// edits that change the display-name component of the key).
    pub(crate) fn clear_report_keys(&mut self) {
        self.report_key_cache.clear();
    }

    /// Cached filesystem check for a Mod/Map Library path; avoids statting
    /// every entry on every frame. Expiry and invalidation are revalidated by
    /// the background `FileCheckWorker` so large libraries never block here.
    pub(crate) fn file_check(&mut self, path: &Path) -> CachedFileCheck {
        resolve_file_check(
            &mut self.file_checks,
            &self.file_check_worker,
            path,
            Instant::now(),
        )
    }

    /// Count Map Library files that need a map scan or a metadata refresh
    /// without cloning `state.mod_library` on every frame.
    pub(crate) fn library_scan_status(&mut self) -> (usize, usize) {
        let revision = self.state_revision;
        let generation = self.file_checks.generation;
        if let Some((cached_revision, cached_generation, counts)) = self.library_scan_cache
            && cached_revision == revision
            && cached_generation == generation
        {
            return counts;
        }
        let now = Instant::now();
        let mut unscanned = 0usize;
        let mut changed = 0usize;
        for entry in &self.state.mod_library {
            let check = resolve_file_check(
                &mut self.file_checks,
                &self.file_check_worker,
                &entry.path,
                now,
            );
            if !check.present() {
                continue;
            }
            if library::map_entry_needs_scan(entry) {
                unscanned += 1;
            } else if check.needs_refresh(entry) {
                changed += 1;
            }
        }
        let counts = (unscanned, changed);
        self.library_scan_cache = Some((revision, self.file_checks.generation, counts));
        counts
    }

    pub(crate) fn invalidate_file_check(&mut self, path: &Path) {
        self.file_checks.remove(path);
    }

    pub(crate) fn invalidate_file_checks(&mut self) {
        self.file_checks.clear();
    }

    /// Keep cached stamps visible but queue background revalidation for all of
    /// them (used when window focus returns).
    pub(crate) fn mark_file_checks_stale(&mut self) {
        self.file_checks.mark_all_stale();
    }

    /// Apply completed background file stats and wake the UI when a badge
    /// changes.
    fn poll_file_checks(&mut self) {
        let results = self.file_check_worker.drain();
        if results.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut changed_paths: HashSet<PathBuf> = HashSet::new();
        for result in results {
            if self
                .file_checks
                .apply_refresh(&result.path, result.token, result.check, now)
            {
                changed_paths.insert(result.path);
            }
        }
        if changed_paths.is_empty() {
            return;
        }
        let affected: Vec<String> = self
            .state
            .profiles
            .iter()
            .filter(|profile| {
                profile
                    .iwad_id
                    .as_deref()
                    .and_then(|id| self.state.iwad(id))
                    .is_some_and(|iwad| changed_paths.contains(&iwad.path))
                    || profile
                        .all_mods()
                        .any(|entry| changed_paths.contains(&entry.path))
            })
            .map(|profile| profile.id.clone())
            .collect();
        for id in affected {
            self.report_key_cache.remove(&id);
        }
        self.ctx.request_repaint();
    }

    /// Count changed Mod Library entries without statting oversized libraries
    /// every frame; reused until state or the file-check generation changes.
    /// Current cached report key for a profile, if a matching report is
    /// loaded in memory (used by views that cache report-derived data).
    pub(crate) fn current_report_key_for(&self, profile_id: &str) -> Option<u64> {
        self.report_cache
            .as_ref()
            .filter(|cache| cache.profile_id == profile_id)
            .map(|cache| cache.key)
    }

    /// Generation of the file-check cache, bumped whenever a check changes.
    pub(crate) fn file_check_generation(&self) -> u64 {
        self.file_checks.generation
    }

    pub(crate) fn mods_changed_status(&mut self) -> usize {
        let revision = self.state_revision;
        let generation = self.file_checks.generation;
        if let Some((cached_revision, cached_generation, count)) = self.mods_changed_cache
            && cached_revision == revision
            && cached_generation == generation
        {
            return count;
        }
        let now = Instant::now();
        let mut count = 0usize;
        for entry in &self.state.mod_library {
            if entry.map_only {
                continue;
            }
            let check = resolve_file_check(
                &mut self.file_checks,
                &self.file_check_worker,
                &entry.path,
                now,
            );
            if check.present() && check.needs_refresh(entry) {
                count += 1;
            }
        }
        self.mods_changed_cache = Some((revision, self.file_checks.generation, count));
        count
    }

    /// Every file path the Mod/Map Library and profile views care about.
    fn watchable_paths(&self) -> HashSet<PathBuf> {
        let mut paths = HashSet::new();
        for entry in &self.state.mod_library {
            paths.insert(entry.path.clone());
        }
        for playlist in &self.state.map_playlists {
            for entry in &playlist.entries {
                paths.insert(entry.path.clone());
            }
        }
        for profile in &self.state.profiles {
            for entry in profile.all_mods() {
                paths.insert(entry.path.clone());
            }
        }
        paths
    }

    /// Keep the filesystem watcher in sync with the currently tracked paths'
    /// parent directories. Called on startup, after library mutations and when
    /// window focus returns (so temporarily missing folders get retried).
    pub(crate) fn sync_file_watches(&mut self) {
        let paths = self.watchable_paths();
        let dirs = crate::watcher::parent_dirs(paths.iter().map(PathBuf::as_path));
        self.file_watcher.sync(dirs);
    }

    /// Drain debounced watcher events, invalidate affected cached checks/report
    /// keys and let the next frame repaint the badges.
    fn poll_file_watcher(&mut self) {
        let batch = self.file_watcher.drain();
        if batch.paths.is_empty() && !batch.rescan {
            return;
        }
        let tracked = self.watchable_paths();
        let tracked_dirs: HashSet<PathBuf> = tracked
            .iter()
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect();
        let mut changed = HashSet::new();
        let mut directory_event = false;
        for path in batch.paths {
            if tracked.contains(&path) {
                changed.insert(path);
            } else if tracked_dirs.contains(&path) {
                directory_event = true;
            } else if let Ok(canonical) = std::fs::canonicalize(&path)
                && tracked.contains(&canonical)
            {
                changed.insert(canonical);
            }
        }
        if batch.rescan || directory_event {
            self.invalidate_file_checks();
            self.report_key_cache.clear();
            self.sync_file_watches();
            return;
        }
        if changed.is_empty() {
            return;
        }
        for path in &changed {
            self.invalidate_file_check(path);
        }
        for profile in &self.state.profiles {
            if profile
                .all_mods()
                .any(|entry| changed.contains(&entry.path))
            {
                self.report_key_cache.remove(&profile.id);
            }
        }
        if self.state.auto_refresh_library && !changed.is_empty() {
            self.auto_refresh.queue(changed, Instant::now());
        }
    }

    /// Cancel any queued opt-in auto refresh (setting turned off).
    pub(crate) fn cancel_auto_refresh(&mut self) {
        self.auto_refresh.clear();
    }

    /// Optional background refresh after watcher events have been quiet for a
    /// moment. Runs only with the setting enabled, when no other job/game is
    /// using the slot, and only for files that still exist and differ from
    /// their stored metadata.
    fn poll_auto_refresh(&mut self) {
        if !self.state.auto_refresh_library {
            if self.auto_refresh.deadline().is_some() {
                self.auto_refresh.clear();
            }
            return;
        }
        let Some(deadline) = self.auto_refresh.deadline() else {
            return;
        };
        let now = Instant::now();
        if now < deadline {
            self.ctx.request_repaint_after(deadline - now);
            return;
        }
        if self.jobs.lane_active(JobLane::Library) || !self.active_games.is_empty() {
            let delay = Duration::from_millis(500);
            self.auto_refresh.defer(now, delay);
            self.ctx.request_repaint_after(delay);
            return;
        }
        let pending = self.auto_refresh.take_if_due(now);
        let mut targets = HashSet::new();
        for path in pending {
            let Some(entry) = self
                .state
                .mod_library
                .iter()
                .find(|entry| entry.path == path)
                .cloned()
            else {
                continue;
            };
            let check = self.file_check(&path);
            if check.present() && check.needs_refresh(&entry) {
                targets.insert(path);
            }
        }
        if !targets.is_empty() {
            self.start_library_refresh_many(targets);
        }
    }

    #[cfg(test)]
    fn compute_report_key(state: &AppState, profile: &Profile) -> u64 {
        report_key_fingerprint(state, profile, |path| Some(util::file_stamp(path)))
            .expect("synchronous test stamps")
    }

    fn report_key_from_state(
        state: &AppState,
        profile: &Profile,
        cache: &mut FileCheckCache,
        worker: &FileCheckWorker,
        now: Instant,
    ) -> ReportKeyState {
        let current = state.profile(&profile.id).unwrap_or(profile);
        let key = report_key_fingerprint(state, current, |path| {
            let (check, token) = cache.lookup_async(path, now);
            if let Some(token) = token
                && !worker.enqueue(path, token)
            {
                let sync = cache.get_at(path, Instant::now());
                return Some(sync.stamp);
            }
            if check.pending {
                None
            } else {
                Some(check.stamp)
            }
        });
        match key {
            Some(key) => ReportKeyState::Ready(key),
            None => ReportKeyState::Pending,
        }
    }

    fn report_key(&mut self, profile: &Profile) -> ReportKeyState {
        let now = Instant::now();
        if let Some(cached) = self.report_key_cache.get(&profile.id)
            && now.duration_since(cached.checked_at) < REPORT_KEY_TTL
        {
            return ReportKeyState::Ready(cached.key);
        }
        let key = Self::report_key_from_state(
            &self.state,
            profile,
            &mut self.file_checks,
            &self.file_check_worker,
            now,
        );
        let ReportKeyState::Ready(key) = key else {
            return ReportKeyState::Pending;
        };
        self.report_key_cache.insert(
            profile.id.clone(),
            CachedReportKey {
                key,
                checked_at: now,
            },
        );
        ReportKeyState::Ready(key)
    }

    /// Same loadout fingerprint as `report_key`, looked up by profile id so
    /// option views can avoid cloning the whole profile just to get it.
    fn report_key_by_id(&mut self, profile_id: &str) -> Option<ReportKeyState> {
        let now = Instant::now();
        if let Some(cached) = self.report_key_cache.get(profile_id)
            && now.duration_since(cached.checked_at) < REPORT_KEY_TTL
        {
            return Some(ReportKeyState::Ready(cached.key));
        }
        let profile = self.state.profile(profile_id)?;
        let key = Self::report_key_from_state(
            &self.state,
            profile,
            &mut self.file_checks,
            &self.file_check_worker,
            now,
        );
        let ReportKeyState::Ready(key) = key else {
            return Some(ReportKeyState::Pending);
        };
        self.report_key_cache.insert(
            profile_id.to_string(),
            CachedReportKey {
                key,
                checked_at: now,
            },
        );
        Some(ReportKeyState::Ready(key))
    }

    /// Force the next compatibility check to re-read every file, including
    /// removing the persisted on-disk cache for the affected profile.
    pub(crate) fn invalidate_report(&mut self) {
        self.options_scope_cache = None;
        self.report_key_cache.clear();
        if let Some(cache) = self.report_cache.take() {
            compat::remove_cached_report(&self.paths, &cache.profile_id);
        }
        if let Some(pending) = self.pending_report.take() {
            compat::remove_cached_report(&self.paths, &pending.profile_id);
        }
    }

    fn apply_mod_metadata_updates(
        &mut self,
        updates: &[library::ModMetadataUpdate],
    ) -> Vec<String> {
        for update in updates {
            self.invalidate_file_check(&update.path);
        }
        library::apply_mod_metadata_updates(&mut self.state, updates)
    }

    fn poll_report(&mut self) {
        let polled = self
            .pending_report
            .as_ref()
            .map(|pending| pending.receiver.try_recv());
        match polled {
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(Ok((
                report,
                mod_options,
                mod_keybinds,
                mod_updates,
                lump_overlaps,
                lump_overlap_count,
            ))) => {
                if let Some(pending) = self.pending_report.take() {
                    let content_changed = mod_updates.iter().any(|update| update.content_changed);
                    let changed_profiles = self.apply_mod_metadata_updates(&mod_updates);
                    let metadata_changed = !changed_profiles.is_empty();
                    let cached = compat::CachedReport {
                        version: compat::REPORT_CACHE_VERSION,
                        profile_id: pending.profile_id.clone(),
                        key: pending.key,
                        report: report.clone(),
                        mod_options: mod_options.clone(),
                        mod_keybinds: mod_keybinds.clone(),
                        lump_overlaps: lump_overlaps.clone(),
                        lump_overlap_count,
                    };
                    if let Err(err) = compat::save_cached_report(&self.paths, &cached) {
                        eprintln!("Couldn't write compatibility cache: {err:#}");
                    }
                    let title = self
                        .state
                        .profile(&pending.profile_id)
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| pending.profile_id.clone());
                    self.options_scope_cache = None;
                    self.report_cache = Some(ReportCache {
                        profile_id: pending.profile_id.clone(),
                        key: pending.key,
                        report: Arc::new(report),
                        mod_options: Arc::new(mod_options),
                        mod_keybinds: Arc::new(mod_keybinds),
                        lump_overlaps: Arc::new(lump_overlaps),
                        lump_overlap_count,
                    });
                    if metadata_changed {
                        // Persist refreshed hashes/size/timestamps.
                        self.dirty();
                        self.save_now();
                    }
                    if content_changed {
                        // The mod's contents changed: refresh artwork in every
                        // profile using it and let the user know the stored
                        // hash was updated.
                        for profile_id in &changed_profiles {
                            self.schedule_artwork_refresh(profile_id, false);
                        }
                        self.toast_info(format!(
                            "Refreshed modified mod files for \u{201c}{title}\u{201d}."
                        ));
                    }
                }
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.pending_report = None;
                self.toast_error(
                    "The background loadout check stopped unexpectedly. Press Recheck.",
                );
            }
        }
    }

    /// Compatibility report for a profile. Returns a cached report when it is
    /// current; otherwise starts inspecting mods on a worker thread and returns
    /// `Pending` immediately so opening a profile stays instant and responsive.
    pub(crate) fn report_for(&mut self, profile: &Profile) -> ReportState {
        let report_timing = Instant::now();
        let key = match self.report_key(profile) {
            ReportKeyState::Ready(key) => key,
            ReportKeyState::Pending => return ReportState::Pending,
        };
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile.id
            && cache.key == key
        {
            return ReportState::Ready(cache.report.clone());
        }
        // A matching background scan is already in flight; do not re-read and
        // deserialize the (potentially multi-megabyte) report cache every frame.
        if let Some(pending) = &self.pending_report
            && pending.profile_id == profile.id
            && pending.key == key
        {
            return ReportState::Pending;
        }
        // Load the persisted result for this exact loadout fingerprint so a
        // profile is only rescanned when its IWAD/mods/files change or the
        // user presses Recheck.
        if let Some(cached) = compat::load_cached_report(&self.paths, &profile.id, key) {
            let report = Arc::new(cached.report);
            self.options_scope_cache = None;
            self.report_cache = Some(ReportCache {
                profile_id: profile.id.clone(),
                key,
                report: report.clone(),
                mod_options: Arc::new(cached.mod_options),
                mod_keybinds: Arc::new(cached.mod_keybinds),
                lump_overlaps: Arc::new(cached.lump_overlaps),
                lump_overlap_count: cached.lump_overlap_count,
            });
            wadlock_core::util::log_timing(
                &format!("report cache hit {}", profile.id),
                report_timing,
            );
            return ReportState::Ready(report);
        }

        let mut profile_owned = profile.clone();
        let previous_report = self
            .report_cache
            .as_ref()
            .filter(|cache| cache.profile_id == profile.id)
            .map(|cache| cache.report.clone());
        let iwad = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .cloned();
        let ctx = self.ctx.clone();
        let previous_for_worker = previous_report.clone();
        let profile_id_for_log = profile.id.clone();
        let cache_dir = self.paths.cache_dir.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("wadlock-compat".into())
            .spawn(move || {
                let mod_game = iwad
                    .as_ref()
                    .map(|iwad| iwad.game)
                    .unwrap_or(GameFamily::Unknown);
                // Mod inspection and option discovery share one archive pass;
                // the IWAD inspection runs alongside it on its own thread.
                let (scan, iwad_info) = std::thread::scope(|scope| {
                    let iwad_handle = scope.spawn(|| iwad.as_ref().map(|w| inspect_mod(&w.path)));
                    let scan = refresh_and_inspect_profile(
                        &mut profile_owned,
                        previous_for_worker.as_deref(),
                        mod_game,
                        &cache_dir,
                    );
                    let iwad_info = match iwad_handle.join() {
                        Ok(info) => info,
                        Err(payload) => std::panic::resume_unwind(payload),
                    };
                    (scan, iwad_info)
                });
                let mod_updates = scan.metadata_updates;
                let checked = scan.checked;
                let mod_options = scan.mod_options;
                let mod_keybinds = scan.mod_keybinds;
                let compat_started = Instant::now();
                let report = compat::check_profile(
                    &profile_owned,
                    iwad.as_ref(),
                    iwad_info.as_ref(),
                    &checked,
                );
                wadlock_core::util::log_timing(
                    &format!("compat check profile {}", profile_owned.id),
                    compat_started,
                );
                let (lump_overlaps, lump_overlap_count) = compat::loadout_lump_overlaps_for_profile(
                    &profile_owned,
                    &report.checked,
                    compat::MAX_LUMP_OVERLAPS,
                );
                let _ = sender.send((
                    report,
                    mod_options,
                    mod_keybinds,
                    mod_updates,
                    lump_overlaps,
                    lump_overlap_count,
                ));
                wadlock_core::util::log_timing(
                    &format!("profile scan {}", profile_id_for_log),
                    report_timing,
                );
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.options_scope_cache = None;
                self.pending_report = Some(PendingReport {
                    profile_id: profile.id.clone(),
                    key,
                    receiver,
                });
                ReportState::Pending
            }
            Err(_) => {
                // Thread creation failed (extremely rare): fall back to an
                // inline scan rather than leaving the profile stuck checking.
                let mut profile_owned = profile.clone();
                let iwad = profile
                    .iwad_id
                    .as_deref()
                    .and_then(|id| self.state.iwad(id));
                let iwad_info = iwad.map(|w| inspect_mod(&w.path));
                let mod_game = iwad.map(|iwad| iwad.game).unwrap_or(GameFamily::Unknown);
                let scan = refresh_and_inspect_profile(
                    &mut profile_owned,
                    previous_report.as_deref(),
                    mod_game,
                    &self.paths.cache_dir,
                );
                let mod_updates = scan.metadata_updates;
                let checked = scan.checked;
                let mod_options = scan.mod_options;
                let mod_keybinds = scan.mod_keybinds;
                let compat_started = Instant::now();
                let report =
                    compat::check_profile(&profile_owned, iwad, iwad_info.as_ref(), &checked);
                wadlock_core::util::log_timing(
                    &format!("compat check profile {}", profile_owned.id),
                    compat_started,
                );
                let (lump_overlaps, lump_overlap_count) = compat::loadout_lump_overlaps_for_profile(
                    &profile_owned,
                    &report.checked,
                    compat::MAX_LUMP_OVERLAPS,
                );
                let cached = compat::CachedReport {
                    version: compat::REPORT_CACHE_VERSION,
                    profile_id: profile.id.clone(),
                    key,
                    report: report.clone(),
                    mod_options: mod_options.clone(),
                    mod_keybinds: mod_keybinds.clone(),
                    lump_overlaps: lump_overlaps.clone(),
                    lump_overlap_count,
                };
                let _ = compat::save_cached_report(&self.paths, &cached);
                let content_changed = mod_updates.iter().any(|update| update.content_changed);
                let changed_profiles = self.apply_mod_metadata_updates(&mod_updates);
                let metadata_changed = !changed_profiles.is_empty();
                let report = Arc::new(report);
                self.report_cache = Some(ReportCache {
                    profile_id: profile.id.clone(),
                    key,
                    report: report.clone(),
                    mod_options: Arc::new(mod_options),
                    mod_keybinds: Arc::new(mod_keybinds),
                    lump_overlaps: Arc::new(lump_overlaps),
                    lump_overlap_count,
                });
                if metadata_changed {
                    self.dirty();
                    self.save_now();
                }
                if content_changed {
                    for profile_id in &changed_profiles {
                        self.schedule_artwork_refresh(profile_id, false);
                    }
                }
                ReportState::Ready(report)
            }
        }
    }

    pub(crate) fn mod_options_for_id(
        &mut self,
        profile_id: &str,
    ) -> (Arc<Vec<ModOptionSource>>, bool) {
        let Some(key) = self.report_key_by_id(profile_id) else {
            return (Arc::new(Vec::new()), false);
        };
        match key {
            ReportKeyState::Ready(key) => self.mod_options_for_key(profile_id, key),
            ReportKeyState::Pending => (Arc::new(Vec::new()), true),
        }
    }

    fn mod_options_for_key(&self, profile_id: &str, key: u64) -> (Arc<Vec<ModOptionSource>>, bool) {
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile_id
            && cache.key == key
        {
            return (cache.mod_options.clone(), false);
        }
        let loading = self
            .pending_report
            .as_ref()
            .is_some_and(|pending| pending.profile_id == profile_id && pending.key == key);
        (Arc::new(Vec::new()), loading)
    }

    /// Mod-defined key actions from the profile's background scan, plus
    /// whether that scan is still running.
    pub(crate) fn mod_keybinds_for(
        &mut self,
        profile: &Profile,
    ) -> (Arc<Vec<ModKeybindSource>>, bool) {
        match self.report_key(profile) {
            ReportKeyState::Ready(key) => self.mod_keybinds_for_key(&profile.id, key),
            ReportKeyState::Pending => (Arc::new(Vec::new()), true),
        }
    }

    pub(crate) fn mod_keybinds_for_id(
        &mut self,
        profile_id: &str,
    ) -> (Arc<Vec<ModKeybindSource>>, bool) {
        let Some(key) = self.report_key_by_id(profile_id) else {
            return (Arc::new(Vec::new()), false);
        };
        match key {
            ReportKeyState::Ready(key) => self.mod_keybinds_for_key(profile_id, key),
            ReportKeyState::Pending => (Arc::new(Vec::new()), true),
        }
    }

    fn mod_keybinds_for_key(
        &self,
        profile_id: &str,
        key: u64,
    ) -> (Arc<Vec<ModKeybindSource>>, bool) {
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile_id
            && cache.key == key
        {
            return (cache.mod_keybinds.clone(), false);
        }
        let loading = self
            .pending_report
            .as_ref()
            .is_some_and(|pending| pending.profile_id == profile_id && pending.key == key);
        (Arc::new(Vec::new()), loading)
    }

    /// Shared-lump inspector data for the current cached report, plus the
    /// total overlap count (the vector itself may be capped).
    pub(crate) fn report_overlaps_for(
        &mut self,
        profile: &Profile,
    ) -> (Arc<Vec<compat::LumpOverlap>>, usize) {
        let ReportKeyState::Ready(key) = self.report_key(profile) else {
            return (Arc::new(Vec::new()), 0);
        };
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile.id
            && cache.key == key
        {
            return (cache.lump_overlaps.clone(), cache.lump_overlap_count);
        }
        (Arc::new(Vec::new()), 0)
    }

    // ── Launching & desktop shortcuts ──────────────────────────────────────

    pub(crate) fn is_profile_running(&self, profile_id: &str) -> bool {
        self.active_games
            .iter()
            .any(|game| game.profile_id == profile_id)
    }

    /// Fingerprint of which profiles currently have a tracked game process,
    /// used to invalidate the Library snapshot without bumping state_revision.
    pub(crate) fn active_games_running_key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for game in &self.active_games {
            game.profile_id.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn poll_games(&mut self) {
        if self.active_games.is_empty() {
            return;
        }
        let mut finished = false;
        let mut index = 0;
        while index < self.active_games.len() {
            let elapsed_secs = self.active_games[index].started_at.elapsed().as_secs();
            let completed = match &mut self.active_games[index].wait {
                GameWait::Thread(receiver) => match receiver.try_recv() {
                    Ok(secs) => Some(secs),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(elapsed_secs),
                },
                GameWait::Fallback(child) => match child.try_wait() {
                    Ok(None) => None,
                    Ok(Some(_)) | Err(_) => Some(elapsed_secs),
                },
            };
            if let Some(secs) = completed {
                let game = self.active_games.remove(index);
                if let Some(profile) = self.state.profile_mut(&game.profile_id) {
                    library::record_playtime(profile, secs);
                }
                finished = true;
            } else {
                index += 1;
            }
        }
        if finished {
            self.dirty();
            self.sync_runtime_changes();
            self.save_now();
        }
    }

    fn track_active_game(&mut self, profile_id: String, child: Child, started_at: Instant) {
        let wait = match spawn_game_waiter(child, started_at, self.ctx.clone()) {
            Ok(receiver) => GameWait::Thread(receiver),
            Err(child) => GameWait::Fallback(child),
        };
        self.active_games.push(ActiveGame {
            profile_id,
            started_at,
            wait,
        });
    }

    pub(crate) fn play_profile(&mut self, profile_id: &str) {
        self.play_profile_with_map(profile_id, None);
    }

    fn play_profile_with_map(&mut self, profile_id: &str, map_override: Option<String>) {
        self.sync_runtime_changes();
        let Some(mut profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if let Some(map) = map_override {
            profile.launch.map = map;
            // A one-shot play-at-map click bypasses an active playlist
            // campaign so the requested map starts immediately.
            profile.launch.map_playlist_id = None;
        }
        if self.jobs.lane_active(JobLane::Launch) {
            self.toast_info("A launch is already being prepared.");
            return;
        }
        let id = profile_id.to_owned();
        let title = profile.title.clone();
        // Only the fields build_plan reads; keeping this small avoids cloning
        // every profile just to prepare a launch off the UI thread.
        let launch_state = AppState {
            engine: self.state.engine.clone(),
            iwads: self.state.iwads.clone(),
            map_playlists: self.state.map_playlists.clone(),
            global_settings: self.state.global_settings.clone(),
            wayland_window_fix: self.state.wayland_window_fix,
            sdl_video_driver: self.state.sdl_video_driver,
            appimage_sandbox: self.state.appimage_sandbox,
            ..Default::default()
        };
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(&ctx, "Preparing launch", false, move |progress, _cancel| {
            progress.set_stage(format!("Preparing config and engine for {}", profile.title));
            let result = launch::build_plan(&launch_state, &profile, &paths)
                .map_err(|err| format!("{err:#}"));
            move |app: &mut WadlockApp| app.finish_launch_prepared(&id, title, result)
        });
        self.jobs.start(JobLane::Launch, handle);
    }

    fn finish_launch_prepared(
        &mut self,
        profile_id: &str,
        title: String,
        result: Result<wadlock_core::launch::LaunchPlan, String>,
    ) {
        let plan = match result {
            Ok(plan) => plan,
            Err(err) => {
                self.alert(
                    format!("Couldn't launch \u{201c}{title}\u{201d}"),
                    format!(
                        "{err}\n\nCheck the loadout and the engine in Engine & IWADs, then try again."
                    ),
                );
                return;
            }
        };
        match launch::spawn_plan(&plan) {
            Ok(child) => {
                let now = util::now_unix();
                if let Some(p) = self.state.profile_mut(profile_id) {
                    library::record_play_start(p, now);
                }
                self.track_active_game(profile_id.to_string(), child, Instant::now());
                self.dirty();
                self.save_now();
                self.toast_success(format!("Launched {title}."));
            }
            Err(err) => {
                self.alert(
                    format!("Couldn't launch \u{201c}{title}\u{201d}"),
                    format!("{err:#}"),
                );
            }
        }
    }

    /// Fingerprint of the inputs that determine a profile's automatic
    /// artwork. A background result is applied only if this still matches.
    fn artwork_key(&self, profile: &Profile) -> u64 {
        let mut hasher = DefaultHasher::new();
        profile.id.hash(&mut hasher);
        profile.selected_banner.hash(&mut hasher);
        profile.selected_background.hash(&mut hasher);
        profile.artwork_auto.hash(&mut hasher);
        profile.icon_auto.hash(&mut hasher);
        profile.icon_bg_header.hash(&mut hasher);
        profile.icon.hash(&mut hasher);
        profile.background_auto.hash(&mut hasher);
        profile.background.hash(&mut hasher);
        profile.iwad_id.hash(&mut hasher);
        if let Some(iwad) = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .filter(|iwad| iwad.path.is_file())
        {
            iwad.path.hash(&mut hasher);
            iwad.name.hash(&mut hasher);
        }
        for entry in profile.all_mods().filter(|entry| entry.enabled) {
            entry.path.hash(&mut hasher);
            entry.display_name().hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Queue a profile's detail header pair first (dedicated hero + wide-hero
    /// colour extension), then the faint page backdrop. `urgent` promotes
    /// hovered rows ahead of the idle startup queue.
    pub(crate) fn prefetch_profile_artwork(&mut self, profile_id: &str, urgent: bool) {
        self.queue_profile_prefetch(profile_id, urgent, true);
    }

    fn queue_profile_prefetch(
        &mut self,
        profile_id: &str,
        urgent: bool,
        include_page_backdrop: bool,
    ) {
        let Some((id, background)) = self.state.profile(profile_id).map(|profile| {
            (
                profile.id.clone(),
                profile
                    .background
                    .clone()
                    .or_else(|| profile.banner.clone()),
            )
        }) else {
            return;
        };
        let mut targets = Vec::with_capacity(3);
        targets.push(PrefetchArtwork::hero(
            &wadlock_core::artwork::profile_hero_path(&self.paths, &id),
        ));
        if let Some(background) = background {
            targets.push(PrefetchArtwork::banner(&background, 0.0));
            if include_page_backdrop {
                targets.push(PrefetchArtwork::background_banner(&background));
            }
        }
        let mut changed = false;
        if urgent {
            for target in targets.into_iter().rev() {
                changed |= self.enqueue_prefetch_target(target, true);
            }
        } else {
            for target in targets {
                changed |= self.enqueue_prefetch_target(target, false);
            }
        }
        if urgent && changed {
            // Hover prefetch is queued while painting; wake `logic()` so the
            // low-priority worker starts before the click arrives.
            self.ctx.request_repaint();
        }
    }

    /// Add a target once, or move an already queued target to the front when
    /// urgent. Returns whether the queue order/content changed.
    fn enqueue_prefetch_target(&mut self, target: PrefetchArtwork, urgent: bool) -> bool {
        if urgent
            && let Some(position) = self
                .prefetch_queue
                .iter()
                .position(|queued| queued == &target)
            && let Some(queued) = self.prefetch_queue.remove(position)
        {
            self.prefetch_queue.push_front(queued);
            return true;
        }
        if self.prefetch_attempted.insert(target.clone()) {
            if urgent {
                self.prefetch_queue.push_front(target);
            } else {
                self.prefetch_queue.push_back(target);
            }
            true
        } else {
            false
        }
    }

    /// Queue a small set of likely detail headers once after startup: the
    /// current/last-played profile first (including its page backdrop), then
    /// the first few library profiles. Remaining profiles warm from hover.
    fn start_artwork_prewarm(&mut self) {
        let front = match &self.view {
            View::Profile(id) => Some(id.clone()),
            _ => self.hero_banner().map(|(_, id)| id),
        };
        let mut ordered: Vec<String> = Vec::new();
        if let Some(id) = front {
            ordered.push(id);
        }
        for profile in &self.state.profiles {
            if !ordered.iter().any(|id| id == &profile.id) {
                ordered.push(profile.id.clone());
            }
        }
        for (index, id) in ordered.into_iter().take(PREFETCH_PROFILE_LIMIT).enumerate() {
            self.queue_profile_prefetch(&id, false, index == 0);
        }
    }

    fn artwork_prefetch_allowed(&self) -> bool {
        !self.jobs.is_some()
            && self.artwork_job.is_none()
            && self.pending_artwork.is_empty()
            && self.pending_report.is_none()
            && self.active_games.is_empty()
    }

    fn poll_artwork_prefetch(&mut self, ctx: &egui::Context) {
        if !self.artwork_prefetch_allowed()
            || !self.images.prefetch_has_capacity()
            || self.images.has_visible_pending()
        {
            return;
        }
        let mut inspected = 0usize;
        while self.images.prefetch_has_capacity() && inspected < PREFETCH_SKIP_PER_PUMP {
            let Some(target) = self.prefetch_queue.pop_front() else {
                break;
            };
            inspected += 1;
            self.images.prefetch(ctx, target);
        }
        if !self.prefetch_queue.is_empty()
            && inspected >= PREFETCH_SKIP_PER_PUMP
            && self.images.prefetch_has_capacity()
        {
            ctx.request_repaint();
        }
    }

    /// Keep the optional local Discord Rich Presence in sync with the current
    /// state. Nothing starts while the setting is off (the default), and IPC
    /// updates are only sent when the activity actually changes.
    pub(crate) fn set_discord_presence_enabled(&mut self, enabled: bool) {
        self.state.ui.discord_presence = enabled;
        self.discord_activity = None;
        if !enabled {
            self.discord = None;
        }
        self.dirty();
        self.sync_discord_presence();
    }

    fn sync_discord_presence(&mut self) {
        if !self.discord_allowed || !self.state.ui.discord_presence {
            self.discord = None;
            self.discord_activity = None;
            return;
        }
        if self.discord.is_none() {
            self.discord = Some(DiscordPresence::start());
            self.discord_activity = None;
        }
        let desired = self.current_discord_activity();
        if self.discord_activity.as_ref() != Some(&desired) {
            if let Some(presence) = &self.discord {
                presence.set(desired.clone());
            }
            self.discord_activity = Some(desired);
        }
    }

    fn current_discord_activity(&self) -> DiscordActivity {
        if let Some(profile) = self
            .active_games
            .iter()
            .rev()
            .find_map(|game| self.state.profile(&game.profile_id))
        {
            let game_name = profile
                .iwad_id
                .as_deref()
                .and_then(|id| self.state.iwad(id))
                .map(|iwad| iwad.name.clone());
            return DiscordActivity::playing(&profile.title, game_name.as_deref());
        }
        DiscordActivity::Browsing
    }

    pub(crate) fn schedule_artwork_refresh(&mut self, profile_id: &str, announce: bool) {
        if self.state.profile(profile_id).is_none_or(|profile| {
            !profile.artwork_auto && !profile.icon_auto && !profile.background_auto
        }) {
            return;
        }
        let entry = self
            .pending_artwork
            .entry(profile_id.to_string())
            .or_insert(false);
        *entry |= announce;
        self.artwork_ready_at = Some(Instant::now() + Duration::from_millis(180));
        self.ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn maybe_start_artwork_job(&mut self) {
        if self.artwork_job.is_some() || self.pending_artwork.is_empty() {
            return;
        }
        if self
            .artwork_ready_at
            .is_some_and(|ready| Instant::now() < ready)
        {
            return;
        }
        let id = self
            .pending_artwork
            .keys()
            .next()
            .cloned()
            .unwrap_or_default();
        let announce = self.pending_artwork.remove(&id).unwrap_or(false);
        let Some(profile) = self.state.profile(&id).cloned() else {
            return;
        };
        if !profile.artwork_auto && !profile.icon_auto && !profile.background_auto {
            return;
        }
        let iwad = profile
            .iwad_id
            .as_deref()
            .and_then(|iwad_id| self.state.iwad(iwad_id))
            .filter(|iwad| iwad.path.is_file())
            .cloned();
        let key = self.artwork_key(&profile);
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        // Normal loadout/content refresh only rescans the option galleries and
        // keeps the currently set artwork. Explicit Regenerate, stale artwork
        // migrations or profiles missing active files still do a full refresh.
        let scan_only = !announce
            && profile.banner_choices_scanned
            && profile.artwork_version >= wadlock_core::artwork::ARTWORK_VERSION
            && profile.banner.as_ref().is_some_and(|path| path.is_file())
            && profile
                .background
                .as_ref()
                .is_some_and(|path| path.is_file())
            && profile.icon.as_ref().is_some_and(|path| path.is_file());
        let (sender, receiver) = mpsc::channel();
        let (worker_profile, worker_iwad, worker_paths) =
            (profile.clone(), iwad.clone(), paths.clone());
        let spawned = std::thread::Builder::new()
            .name("wadlock-artwork".into())
            .spawn(move || {
                let artwork_started = Instant::now();
                let result = run_artwork_refresh(
                    &worker_profile,
                    worker_iwad.as_ref(),
                    &worker_paths,
                    scan_only,
                );
                wadlock_core::util::log_timing(
                    &format!("artwork refresh {}", worker_profile.id),
                    artwork_started,
                );
                let _ = sender.send(result);
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.artwork_job = Some(ArtworkJob {
                profile_id: id,
                key,
                announce,
                receiver,
            });
        } else {
            let result = run_artwork_refresh(&profile, iwad.as_ref(), &paths, scan_only);
            self.finish_artwork_result(id, key, announce, result);
        }
        if self.pending_artwork.is_empty() {
            self.artwork_ready_at = None;
        }
    }

    fn poll_artwork_job(&mut self) {
        let Some(job) = self.artwork_job.as_ref() else {
            return;
        };
        let received = match job.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                ArtworkJobResult::Full(Err("The artwork worker stopped unexpectedly.".to_string()))
            }
        };
        let job = self.artwork_job.take().expect("checked above");
        let current_key = self
            .state
            .profile(&job.profile_id)
            .map(|p| self.artwork_key(p));
        if current_key != Some(job.key) {
            return;
        }
        let Some(profile) = self.state.profile(&job.profile_id) else {
            return;
        };
        if !profile.artwork_auto && !profile.icon_auto && !profile.background_auto {
            return;
        }
        self.finish_artwork_result(job.profile_id, job.key, job.announce, received);
    }

    fn finish_artwork_result(
        &mut self,
        profile_id: String,
        key: u64,
        announce: bool,
        result: ArtworkJobResult,
    ) {
        let Some(profile) = self.state.profile(&profile_id) else {
            return;
        };
        if self.artwork_key(profile) != key
            || (!profile.artwork_auto && !profile.icon_auto && !profile.background_auto)
        {
            return;
        }
        let outcome = match result {
            ArtworkJobResult::Full(Ok(art)) => library::apply_profile_art(
                self.state.profile_mut(&profile_id).expect("checked above"),
                Ok(art),
            ),
            ArtworkJobResult::Full(Err(err)) => library::apply_profile_art(
                self.state.profile_mut(&profile_id).expect("checked above"),
                Err(anyhow::anyhow!(err)),
            ),
            ArtworkJobResult::Choices(Ok(choices)) => library::apply_profile_art_choices(
                self.state.profile_mut(&profile_id).expect("checked above"),
                Ok(choices),
            ),
            ArtworkJobResult::Choices(Err(err)) => library::apply_profile_art_choices(
                self.state.profile_mut(&profile_id).expect("checked above"),
                Err(anyhow::anyhow!(err)),
            ),
        };
        self.images.refresh_profile(&profile_id);
        self.dirty();
        match outcome {
            Ok(()) => {
                if announce {
                    self.toast_success("Artwork regenerated from the game and mod files.");
                }
            }
            Err(err) => {
                if announce {
                    self.toast_error(format!("Couldn't regenerate artwork: {err:#}"));
                } else {
                    eprintln!("Couldn't refresh artwork for {profile_id}: {err:#}");
                }
            }
        }
    }

    /// Install or refresh the desktop entry + icon for a profile
    /// synchronously. Used by flows that are already off the main interaction
    /// path or by background-independent setup actions.
    pub(crate) fn refresh_desktop_entry(&mut self, profile_id: &str) -> anyhow::Result<PathBuf> {
        let exe = std::env::current_exe().map_err(|err| {
            anyhow::anyhow!("Couldn't locate the running WADlock executable: {err}")
        })?;
        library::prepare_desktop_shortcut(&mut self.state, &self.paths, profile_id, &exe)
    }

    /// Remove the primary launcher shortcut and, on Windows, the optional
    /// Desktop-folder shortcut. A failure leaves the state untouched so the
    /// action can be retried.
    fn remove_profile_shortcuts(&self, profile: &Profile) -> anyhow::Result<()> {
        if let Some(file) = profile.desktop.desktop_file.as_ref() {
            desktop::remove_desktop(&self.paths, &profile.id, file)?;
        }
        if let Some(file) = profile.desktop.desktop_folder_file.as_ref() {
            desktop::remove_desktop_folder_shortcut(&self.paths, &profile.id, file)?;
        }
        Ok(())
    }

    pub(crate) fn create_or_update_desktop(&mut self, profile_id: &str) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        let iwad = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .cloned();
        let mut worker_state = AppState::default();
        worker_state.profiles.push(profile);
        if let Some(iwad) = iwad {
            worker_state.iwads.push(iwad);
        }
        let id = profile_id.to_owned();
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Preparing desktop shortcut",
            false,
            move |progress, _cancel| {
                progress.set_stage("Preparing shortcut icon");
                let result = match std::env::current_exe() {
                    Ok(exe) => {
                        library::prepare_desktop_shortcut(&mut worker_state, &paths, &id, &exe)
                            .map_err(|err| format!("{err:#}"))
                    }
                    Err(err) => Err(format!(
                        "Couldn't locate the running WADlock executable: {err}"
                    )),
                };
                let updated = worker_state.profile(&id).cloned();
                let apply_id = id.clone();
                move |app: &mut WadlockApp| app.finish_desktop_shortcut(apply_id, result, updated)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_desktop_shortcut(
        &mut self,
        profile_id: String,
        result: Result<PathBuf, String>,
        updated: Option<Profile>,
    ) {
        if self.state.profile(&profile_id).is_none() {
            return;
        }
        let succeeded = result.is_ok();
        let mut updated_applied = false;
        if let Some(updated) = updated
            && let Some(current) = self.state.profile_mut(&profile_id)
        {
            current.banner = updated.banner;
            current.icon = updated.icon;
            current.background = updated.background;
            current.artwork_auto = updated.artwork_auto;
            current.icon_auto = updated.icon_auto;
            current.background_auto = updated.background_auto;
            current.banner_choices = updated.banner_choices;
            current.selected_banner = updated.selected_banner;
            current.background_choices = updated.background_choices;
            current.selected_background = updated.selected_background;
            current.banner_choices_scanned = updated.banner_choices_scanned;
            current.artwork_version = updated.artwork_version;
            if succeeded {
                current.desktop = updated.desktop;
            }
            current.touch();
            updated_applied = true;
            // Creating a shortcut can lazily regenerate/replace artwork files
            // in place, so always re-check this profile's cached textures.
            self.images.refresh_profile(&profile_id);
        }
        match result {
            Ok(_) => {
                self.dirty();
                self.save_now();
                let label = self
                    .state
                    .profile(&profile_id)
                    .map(|p| p.title.clone())
                    .unwrap_or_default();
                let folder_ready = self
                    .state
                    .profile(&profile_id)
                    .is_some_and(|profile| profile.desktop.desktop_folder_file.is_some());
                let kind = if cfg!(windows) && folder_ready {
                    "Start Menu and Desktop shortcuts"
                } else if cfg!(windows) {
                    "Start Menu shortcut"
                } else {
                    "Desktop shortcut"
                };
                self.toast_success(format!("{kind} created for {label}."));
            }
            Err(err) => {
                if updated_applied {
                    self.dirty();
                    self.save_now();
                }
                let hint = if cfg!(target_os = "linux") {
                    "\n\nWADlock needs desktop-file-validate (desktop-file-utils) to check the entry before installing it."
                } else {
                    ""
                };
                self.alert("Couldn't create the shortcut", format!("{err}{hint}"));
            }
        }
    }

    pub(crate) fn remove_desktop_shortcut(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if let Err(err) = self.remove_profile_shortcuts(&profile) {
            self.alert("Couldn't remove the shortcut", format!("{err:#}"));
            return;
        }
        let had_folder_shortcut = profile.desktop.desktop_folder_file.is_some();
        if let Some(p) = self.state.profile_mut(profile_id) {
            p.desktop.enabled = false;
            p.desktop.desktop_file = None;
            p.desktop.desktop_folder_file = None;
            p.desktop.icon_file = None;
        }
        self.dirty();
        self.save_now();
        self.toast_info(if cfg!(windows) && had_folder_shortcut {
            "Start Menu and Desktop shortcuts removed."
        } else if cfg!(windows) {
            "Start Menu shortcut removed."
        } else {
            "Desktop shortcut removed."
        });
    }

    /// Toggle the optional Windows Desktop-folder shortcut. When a shortcut is
    /// already active, the change is applied immediately; otherwise it is saved
    /// as a preference for the next Create/Update.
    pub(crate) fn set_desktop_folder_shortcut(&mut self, profile_id: &str, enabled: bool) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        let primary_active = profile
            .desktop
            .desktop_file
            .as_ref()
            .is_some_and(|path| path.is_file());
        if enabled {
            if let Some(p) = self.state.profile_mut(profile_id) {
                p.desktop.desktop_folder = true;
            }
            if !primary_active {
                self.dirty();
                self.save_now();
                return;
            }
            match self.refresh_desktop_entry(profile_id) {
                Ok(_) => {
                    self.dirty();
                    self.save_now();
                    self.toast_success("Desktop shortcut added.");
                }
                Err(err) => {
                    if let Some(p) = self.state.profile_mut(profile_id) {
                        p.desktop.desktop_folder = false;
                    }
                    self.alert("Couldn't create the Desktop shortcut", format!("{err:#}"));
                }
            }
        } else {
            if let Some(file) = profile.desktop.desktop_folder_file.clone()
                && let Err(err) =
                    desktop::remove_desktop_folder_shortcut(&self.paths, profile_id, &file)
            {
                self.alert("Couldn't remove the Desktop shortcut", format!("{err:#}"));
                return;
            }
            if let Some(p) = self.state.profile_mut(profile_id) {
                p.desktop.desktop_folder = false;
                p.desktop.desktop_folder_file = None;
            }
            self.dirty();
            self.save_now();
            if profile.desktop.desktop_folder_file.is_some() {
                self.toast_info("Desktop shortcut removed.");
            }
        }
    }

    pub(crate) fn toggle_favorite(&mut self, profile_id: &str) {
        if let Some(p) = self.state.profile_mut(profile_id) {
            p.favorite = !p.favorite;
        }
        self.dirty();
    }

    // ── Local loadout mutations ────────────────────────────────────────────

    pub(crate) fn add_mods_dialog(&mut self, profile_id: &str) {
        let profile_id = profile_id.to_owned();
        self.start_dialog(move || {
            let files = rfd::FileDialog::new()
                .set_title("Add mods to this profile")
                .add_filter(
                    "Doom mods (WAD, PK3, PK7, DEH, BEX)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7", "deh", "bex"],
                )
                .pick_files();
            move |app: &mut WadlockApp| {
                if let Some(files) = files {
                    app.apply_added_mods(&profile_id, files);
                }
            }
        });
    }

    pub(crate) fn add_library_mods_dialog(&mut self) {
        self.start_dialog(|| {
            let files = rfd::FileDialog::new()
                .set_title("Add mods to the Mod Library")
                .add_filter(
                    "Doom mods (WAD, PK3, PK7, DEH, BEX)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7", "deh", "bex"],
                )
                .pick_files();
            move |app: &mut WadlockApp| {
                if let Some(files) = files {
                    app.apply_added_library_mods(files, LibraryAddTarget::Mods);
                }
            }
        });
    }

    pub(crate) fn add_map_library_mods_dialog(&mut self) {
        self.start_dialog(|| {
            let files = rfd::FileDialog::new()
                .set_title("Add map files to the Map Library")
                .add_filter(
                    "Doom map files (WAD, PK3, ZIP, PK7)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7"],
                )
                .pick_files();
            move |app: &mut WadlockApp| {
                if let Some(files) = files {
                    app.apply_added_library_mods(files, LibraryAddTarget::Maps);
                }
            }
        });
    }

    /// Open the bulk relink dialog for a pack's or playlist's missing files.
    /// `missing` holds each unique old path plus the map slots required by a
    /// playlist (empty for mod/map packs, where any matching file type works).
    pub(crate) fn start_bulk_relink(
        &mut self,
        kind: BulkRelinkKind,
        name: String,
        missing: Vec<(PathBuf, Vec<String>)>,
    ) {
        if missing.is_empty() {
            return;
        }
        let mut merged: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for (path, maps) in missing {
            if let Some((_, existing)) = merged.iter_mut().find(|(old, _)| old == &path) {
                for map in maps {
                    let upper = map.to_ascii_uppercase();
                    if !upper.is_empty()
                        && !existing
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(&upper))
                    {
                        existing.push(upper);
                    }
                }
            } else {
                let maps = maps
                    .into_iter()
                    .map(|map| map.to_ascii_uppercase())
                    .filter(|map| !map.is_empty())
                    .collect();
                merged.push((path, maps));
            }
        }
        self.ui.bulk_relink_seq = self.ui.bulk_relink_seq.wrapping_add(1);
        self.ui.modal = None;
        self.ui.bulk_relink = Some(BulkRelinkDraft {
            id: self.ui.bulk_relink_seq,
            kind,
            iwad_id: None,
            name,
            entries: merged
                .into_iter()
                .map(|(old_path, required_maps)| BulkRelinkEntry {
                    old_path,
                    required_maps,
                    replacement: None,
                    manual: false,
                    message: None,
                })
                .collect(),
            folder: None,
            busy: false,
            summary: None,
        });
        self.modal_last_frame = None;
    }

    fn choose_bulk_relink_folder(&mut self, draft_id: u64) {
        let Some(draft) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id)
        else {
            return;
        };
        let start = draft.folder.clone();
        let title = draft.kind.choose_folder_title().to_string();
        self.start_dialog(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_folder();
            move |app: &mut WadlockApp| {
                if let Some(folder) = picked {
                    app.start_bulk_relink_folder_scan(draft_id, folder);
                }
            }
        });
    }

    fn start_bulk_relink_folder_scan(&mut self, draft_id: u64, folder: PathBuf) {
        let Some(kind) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id && !draft.busy)
            .map(|draft| draft.kind)
        else {
            return;
        };
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let Some(old_paths) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id)
            .map(|draft| {
                draft
                    .entries
                    .iter()
                    .map(|entry| entry.old_path.clone())
                    .collect::<Vec<_>>()
            })
        else {
            return;
        };
        if let Some(draft) = self
            .ui
            .bulk_relink
            .as_mut()
            .filter(|draft| draft.id == draft_id)
        {
            draft.busy = true;
            draft.summary = None;
        }
        let ctx = self.ctx.clone();
        let folder_for_job = folder.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Matching replacement files",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Looking for files in {}", folder_for_job.display()));
                let result = library::find_relink_folder_matches(
                    &old_paths,
                    kind.file_kind(),
                    &folder_for_job,
                )
                .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| {
                    app.finish_bulk_relink_folder_scan(draft_id, folder, result)
                }
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_bulk_relink_folder_scan(
        &mut self,
        draft_id: u64,
        folder: PathBuf,
        result: Result<Vec<library::FolderRelinkMatch>, String>,
    ) {
        let Some(draft) = self
            .ui
            .bulk_relink
            .as_mut()
            .filter(|draft| draft.id == draft_id)
        else {
            return;
        };
        draft.busy = false;
        let matches = match result {
            Ok(matches) => matches,
            Err(err) => {
                draft.summary = Some(format!("Couldn't scan that folder: {err}"));
                return;
            }
        };
        draft.folder = Some(folder);
        let mut matched = 0usize;
        let mut ambiguous = 0usize;
        let mut not_found = 0usize;
        let mut already_chosen = 0usize;
        for entry in &mut draft.entries {
            if entry.manual && entry.replacement.is_some() {
                already_chosen += 1;
                continue;
            }
            entry.replacement = None;
            entry.message = None;
            let Some(found) = matches
                .iter()
                .find(|found| found.old_path == entry.old_path)
            else {
                continue;
            };
            match found.candidates.as_slice() {
                [single] => {
                    entry.replacement = Some(single.clone());
                    entry.message = None;
                    matched += 1;
                }
                [] => {
                    let name = entry
                        .old_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file");
                    entry.message = Some(format!("No file named {name} found in this folder."));
                    not_found += 1;
                }
                many => {
                    entry.message = Some(format!(
                        "{} files match this name — choose one manually.",
                        many.len()
                    ));
                    ambiguous += 1;
                }
            }
        }
        let mut parts = Vec::new();
        if matched > 0 {
            parts.push(format!(
                "matched {matched} file{}",
                if matched == 1 { "" } else { "s" }
            ));
        }
        if already_chosen > 0 {
            parts.push(format!("{already_chosen} already chosen"));
        }
        if ambiguous > 0 {
            parts.push(format!("{ambiguous} ambiguous"));
        }
        if not_found > 0 {
            parts.push(format!("{not_found} not found"));
        }
        if parts.is_empty() {
            parts.push("no matching files found".to_string());
        }
        draft.summary = Some(format!("Folder scan: {}.", parts.join(", ")));
    }

    fn choose_bulk_relink_file(&mut self, draft_id: u64, old_path: PathBuf) {
        let Some((kind, start_dir)) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id)
            .map(|draft| {
                (
                    draft.kind,
                    draft.folder.clone().or_else(|| {
                        old_path
                            .parent()
                            .filter(|parent| parent.is_dir())
                            .map(Path::to_path_buf)
                    }),
                )
            })
        else {
            return;
        };
        let old_for_dialog = old_path.clone();
        let title = kind.choose_file_title().to_string();
        self.start_dialog(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            if let Some(name) = old_for_dialog.file_name().and_then(|name| name.to_str()) {
                dialog = dialog.set_file_name(name);
            }
            dialog = match kind.file_kind() {
                library::RelinkFileKind::Map => dialog.add_filter(
                    "Doom map files (WAD, PK3, ZIP, PK7)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7"],
                ),
                library::RelinkFileKind::Iwad => dialog.add_filter(
                    "Game IWADs and standalone games (WAD, IPK3, IWAD)",
                    &["wad", "ipk3", "iwad"],
                ),
                library::RelinkFileKind::Mod => dialog.add_filter(
                    "Doom mods (WAD, PK3, PK7, DEH, BEX)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7", "deh", "bex"],
                ),
            };
            let picked = dialog.pick_file();
            move |app: &mut WadlockApp| {
                if let Some(new_path) = picked {
                    app.remember_relink_dir(kind.file_kind(), &new_path);
                    if let Some(entry) = app
                        .ui
                        .bulk_relink
                        .as_mut()
                        .filter(|draft| draft.id == draft_id)
                        .and_then(|draft| {
                            draft
                                .entries
                                .iter_mut()
                                .find(|entry| entry.old_path == old_path)
                        })
                    {
                        entry.replacement = Some(new_path);
                        entry.manual = true;
                        entry.message = None;
                    }
                    if let Some(draft) = app
                        .ui
                        .bulk_relink
                        .as_mut()
                        .filter(|draft| draft.id == draft_id)
                    {
                        draft.summary = None;
                    }
                }
            }
        });
    }

    fn apply_bulk_relink(&mut self, draft_id: u64) {
        let Some((kind, iwad_id, selected)) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id && !draft.busy)
            .map(|draft| {
                (
                    draft.kind,
                    draft.iwad_id.clone(),
                    draft
                        .entries
                        .iter()
                        .filter_map(|entry| {
                            entry
                                .replacement
                                .clone()
                                .map(|replacement| (entry.old_path.clone(), replacement))
                        })
                        .collect::<Vec<_>>(),
                )
            })
        else {
            return;
        };
        if selected.is_empty() || !self.can_start_job(JobLane::Library) {
            return;
        }
        let old_iwad = if kind == BulkRelinkKind::Iwad {
            let Some(iwad) = iwad_id
                .as_deref()
                .and_then(|id| self.state.iwad(id))
                .cloned()
            else {
                self.toast_error("That game IWAD is no longer in the library.");
                return;
            };
            Some(iwad)
        } else {
            None
        };
        if let Some(draft) = self
            .ui
            .bulk_relink
            .as_mut()
            .filter(|draft| draft.id == draft_id)
        {
            draft.busy = true;
            draft.summary = Some(format!(
                "Checking {} selected file{}…",
                selected.len(),
                if selected.len() == 1 { "" } else { "s" }
            ));
        }
        let total = selected.len();
        let ctx = self.ctx.clone();
        let paths = self.paths.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Relinking missing files",
            false,
            move |progress, _cancel| {
                let indexed: Vec<(usize, (PathBuf, PathBuf))> =
                    selected.into_iter().enumerate().collect();
                let results = wadlock_core::util::parallel_map(&indexed, |(index, (old, new))| {
                    let name = new
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file");
                    progress.set(*index as u64, Some(total as u64));
                    progress.set_stage(format!("Checking {} of {}: {}", index + 1, total, name));
                    match kind {
                        BulkRelinkKind::Iwad => {
                            let result = match old_iwad.as_ref() {
                                Some(old) => library::prepare_iwad(
                                    &paths,
                                    new,
                                    old.source,
                                    Some(&old.name),
                                    old.version.as_deref(),
                                )
                                .map_err(|err| format!("{err:#}")),
                                None => Err("The game IWAD is no longer in the library.".into()),
                            };
                            BulkRelinkPrepared::Iwad {
                                old_path: old.clone(),
                                result,
                            }
                        }
                        _ => {
                            let result =
                                library::prepare_mod_entry(new).map_err(|err| format!("{err:#}"));
                            BulkRelinkPrepared::Mod {
                                old_path: old.clone(),
                                result,
                            }
                        }
                    }
                });
                move |app: &mut WadlockApp| app.finish_bulk_relink_apply(draft_id, kind, results)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_bulk_relink_apply(
        &mut self,
        draft_id: u64,
        kind: BulkRelinkKind,
        results: Vec<BulkRelinkPrepared>,
    ) {
        if kind == BulkRelinkKind::Iwad {
            self.finish_bulk_relink_iwad_apply(draft_id, results);
            return;
        }
        let mut failures: HashMap<PathBuf, String> = HashMap::new();
        let mut successes = Vec::new();
        for prepared in results {
            let BulkRelinkPrepared::Mod { old_path, result } = prepared else {
                continue;
            };
            match result {
                Ok(entry) => match library::apply_relink_mod(
                    &mut self.state,
                    &old_path,
                    entry,
                    kind.require_maps(),
                ) {
                    Ok(outcome) => successes.push(outcome),
                    Err(err) => {
                        failures.insert(old_path, format!("{err:#}"));
                    }
                },
                Err(err) => {
                    failures.insert(old_path, err);
                }
            }
        }

        if !successes.is_empty() {
            self.report_key_cache.clear();
            self.invalidate_report();
            self.invalidate_file_checks();
            self.sync_file_watches();
            self.ui.launch_preview = None;
            let mut changed_profiles: HashSet<String> = HashSet::new();
            for outcome in &successes {
                for profile_id in &outcome.profiles {
                    changed_profiles.insert(profile_id.clone());
                }
                if let Some(draft) = self.ui.map_playlist_edit.as_mut() {
                    for entry in &mut draft.entries {
                        if entry.path == outcome.old_path {
                            entry.path = outcome.new_path.clone();
                        }
                    }
                }
            }
            for profile_id in &changed_profiles {
                self.schedule_artwork_refresh(profile_id, false);
            }
            self.dirty();
            self.save_now();
        }

        let relinked = successes.len();
        let changed_profiles_count = successes
            .iter()
            .flat_map(|outcome| outcome.profiles.iter())
            .collect::<HashSet<_>>()
            .len();
        let playlist_entries = successes
            .iter()
            .map(|outcome| outcome.playlist_entries)
            .sum::<usize>();
        if let Some(draft) = self
            .ui
            .bulk_relink
            .as_mut()
            .filter(|draft| draft.id == draft_id)
        {
            draft.busy = false;
            let success_paths: HashSet<&PathBuf> =
                successes.iter().map(|outcome| &outcome.old_path).collect();
            draft
                .entries
                .retain(|entry| !success_paths.contains(&entry.old_path));
            for entry in &mut draft.entries {
                if let Some(message) = failures.remove(&entry.old_path) {
                    entry.message = Some(message);
                    entry.replacement = None;
                    entry.manual = false;
                }
            }
            if !successes.is_empty() && !draft.entries.is_empty() {
                draft.summary = Some(format!(
                    "Relinked {relinked} file{}; {} still need attention.",
                    if relinked == 1 { "" } else { "s" },
                    draft.entries.len()
                ));
            } else if successes.is_empty() {
                draft.summary = Some(
                    "Couldn't relink the selected files. Check the messages and choose another file."
                        .to_string(),
                );
            }
        }
        let done = self
            .ui
            .bulk_relink
            .as_ref()
            .is_some_and(|draft| draft.entries.is_empty());
        if done {
            self.ui.bulk_relink = None;
            self.modal_last_frame = None;
        }
        if relinked > 0 {
            let mut notes = Vec::new();
            if changed_profiles_count > 0 {
                notes.push(format!(
                    "updated {changed_profiles_count} profile{}",
                    if changed_profiles_count == 1 { "" } else { "s" }
                ));
            }
            if playlist_entries > 0 {
                notes.push(format!(
                    "{playlist_entries} playlist entr{}",
                    if playlist_entries == 1 { "y" } else { "ies" }
                ));
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!(" {}", notes.join(" and "))
            };
            let remaining = if self
                .ui
                .bulk_relink
                .as_ref()
                .is_some_and(|draft| !draft.entries.is_empty())
            {
                " Remaining files are still listed."
            } else {
                ""
            };
            self.toast_success(format!(
                "Relinked {relinked} file{}{notes}.{remaining}",
                if relinked == 1 { "" } else { "s" }
            ));
        } else if !failures.is_empty() {
            self.toast_error(
                "Couldn't relink the selected files. Check the messages and choose another file.",
            );
        }
    }

    fn finish_bulk_relink_iwad_apply(&mut self, draft_id: u64, results: Vec<BulkRelinkPrepared>) {
        let Some(iwad_id) = self
            .ui
            .bulk_relink
            .as_ref()
            .filter(|draft| draft.id == draft_id)
            .and_then(|draft| draft.iwad_id.clone())
        else {
            return;
        };
        let mut failures: HashMap<PathBuf, String> = HashMap::new();
        let mut successes: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for prepared in results {
            let BulkRelinkPrepared::Iwad { old_path, result } = prepared else {
                continue;
            };
            match result {
                Ok(iwad) => match library::apply_relink_iwad(&mut self.state, &iwad_id, iwad) {
                    Ok(profiles) => successes.push((old_path, profiles)),
                    Err(err) => {
                        failures.insert(old_path, format!("{err:#}"));
                    }
                },
                Err(err) => {
                    failures.insert(old_path, err);
                }
            }
        }
        if !successes.is_empty() {
            self.report_key_cache.clear();
            self.invalidate_report();
            self.invalidate_file_checks();
            self.sync_file_watches();
            self.ui.launch_preview = None;
            for (_, profiles) in &successes {
                for profile_id in profiles {
                    self.schedule_artwork_refresh(profile_id, false);
                }
            }
            self.dirty();
            self.save_now();
        }
        let relinked = successes.len();
        if let Some(draft) = self
            .ui
            .bulk_relink
            .as_mut()
            .filter(|draft| draft.id == draft_id)
        {
            draft.busy = false;
            let success_paths: HashSet<&PathBuf> = successes.iter().map(|(path, _)| path).collect();
            draft
                .entries
                .retain(|entry| !success_paths.contains(&entry.old_path));
            for entry in &mut draft.entries {
                if let Some(message) = failures.remove(&entry.old_path) {
                    entry.message = Some(message);
                    entry.replacement = None;
                    entry.manual = false;
                }
            }
            if relinked > 0 && !draft.entries.is_empty() {
                draft.summary = Some(format!(
                    "Relinked {relinked} file{}; {} still need attention.",
                    if relinked == 1 { "" } else { "s" },
                    draft.entries.len()
                ));
            } else if relinked == 0 {
                draft.summary = Some(
                    "Couldn't relink the selected file. Check the message and choose another file."
                        .to_string(),
                );
            }
        }
        let done = self
            .ui
            .bulk_relink
            .as_ref()
            .is_some_and(|draft| draft.entries.is_empty());
        if done {
            self.ui.bulk_relink = None;
            self.modal_last_frame = None;
        }
        if relinked > 0 {
            let name = self
                .state
                .iwad(&iwad_id)
                .map(|iwad| iwad.name.clone())
                .unwrap_or_else(|| "game IWAD".to_string());
            let remaining = if self
                .ui
                .bulk_relink
                .as_ref()
                .is_some_and(|draft| !draft.entries.is_empty())
            {
                " Remaining files are still listed."
            } else {
                ""
            };
            self.toast_success(format!("Relinked {name}.{remaining}"));
        } else if !failures.is_empty() {
            self.toast_error(
                "Couldn't relink the game IWAD. Check the message and choose another file.",
            );
        }
    }

    fn remember_relink_dir(&mut self, kind: library::RelinkFileKind, path: &Path) {
        let Some(parent) = path.parent().filter(|parent| parent.is_dir()) else {
            return;
        };
        let parent = parent.to_path_buf();
        let slot = match kind {
            library::RelinkFileKind::Mod => &mut self.state.ui.relink_mod_dir,
            library::RelinkFileKind::Map => &mut self.state.ui.relink_map_dir,
            library::RelinkFileKind::Iwad => &mut self.state.ui.relink_iwad_dir,
        };
        if *slot != Some(parent.clone()) {
            *slot = Some(parent);
            self.dirty();
        }
    }

    fn choose_relink_file(&mut self, target: RelinkTarget, new_path: PathBuf) {
        self.remember_relink_dir(target.file_kind(), &new_path);
        match target {
            RelinkTarget::Mod {
                old_path,
                require_maps,
            } => self.start_relink_mod_job(old_path, new_path, require_maps),
            RelinkTarget::Iwad { iwad_id, .. } => self.start_relink_iwad_job(iwad_id, new_path),
        }
    }

    /// Pre-fill the single-file relink dialog when a same-name candidate is
    /// already visible in the known library folders.
    fn seed_single_relink_candidates(&mut self, kind: BulkRelinkKind, old_path: &Path) {
        let candidates = library::find_relink_candidates(&self.state, old_path, kind.file_kind());
        let mut matched = false;
        let Some(draft) = self.ui.bulk_relink.as_mut() else {
            return;
        };
        let Some(entry) = draft
            .entries
            .iter_mut()
            .find(|entry| entry.old_path == old_path)
        else {
            return;
        };
        match candidates.as_slice() {
            [single] => {
                entry.replacement = Some(single.clone());
                entry.message = None;
                matched = true;
            }
            [] => {}
            many => {
                entry.message = Some(format!(
                    "{} matching files were found in your library folders — choose one manually or scan a folder.",
                    many.len()
                ));
            }
        }
        if matched {
            draft.summary = Some(
                "Found a matching file in your library folders. Review it or choose another file."
                    .to_string(),
            );
        }
    }

    /// Open the shared relink dialog for a single missing mod or map file.
    /// Same-name files in the configured library roots are pre-filled; the
    /// dialog also offers folder matching and direct file selection.
    pub(crate) fn start_relink_mod_dialog(&mut self, old_path: PathBuf, require_maps: bool) {
        let kind = if require_maps {
            BulkRelinkKind::MapFile
        } else {
            BulkRelinkKind::ModFile
        };
        let name = old_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Missing file")
            .to_string();
        let mut required_maps = Vec::new();
        if require_maps {
            for playlist in &self.state.map_playlists {
                for entry in &playlist.entries {
                    if entry.path == old_path
                        && !required_maps
                            .iter()
                            .any(|map: &String| map.eq_ignore_ascii_case(&entry.map))
                    {
                        required_maps.push(entry.map.clone());
                    }
                }
            }
        }
        self.start_bulk_relink(kind, name, vec![(old_path.clone(), required_maps)]);
        self.seed_single_relink_candidates(kind, &old_path);
    }

    fn start_relink_mod_job(&mut self, old_path: PathBuf, new_path: PathBuf, require_maps: bool) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let ctx = self.ctx.clone();
        let old_for_job = old_path.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Relinking missing file",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Inspecting {}", new_path.display()));
                let result =
                    library::prepare_mod_entry(&new_path).map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| {
                    app.finish_relink_mod(old_for_job, result, require_maps);
                }
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_relink_mod(
        &mut self,
        old_path: PathBuf,
        result: Result<ModEntry, String>,
        require_maps: bool,
    ) {
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(err) => {
                self.toast_error(format!("Couldn't use that file: {err}"));
                return;
            }
        };
        match library::apply_relink_mod(&mut self.state, &old_path, prepared, require_maps) {
            Ok(outcome) => {
                self.report_key_cache.clear();
                self.invalidate_report();
                self.invalidate_file_checks();
                self.sync_file_watches();
                self.ui.launch_preview = None;
                if let Some(draft) = self.ui.map_playlist_edit.as_mut() {
                    for entry in &mut draft.entries {
                        if entry.path == old_path {
                            entry.path = outcome.new_path.clone();
                        }
                    }
                }
                for profile_id in &outcome.profiles {
                    self.schedule_artwork_refresh(profile_id, false);
                }
                self.dirty();
                self.save_now();
                let name = outcome
                    .new_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("the selected file");
                let mut notes = Vec::new();
                if !outcome.profiles.is_empty() {
                    notes.push(format!(
                        "{} profile{}",
                        outcome.profiles.len(),
                        if outcome.profiles.len() == 1 { "" } else { "s" }
                    ));
                }
                if outcome.playlist_entries > 0 {
                    notes.push(format!(
                        "{} playlist entr{}",
                        outcome.playlist_entries,
                        if outcome.playlist_entries == 1 {
                            "y"
                        } else {
                            "ies"
                        }
                    ));
                }
                let suffix = if notes.is_empty() {
                    String::new()
                } else {
                    format!(" Updated {}.", notes.join(" and "))
                };
                self.toast_success(format!("Relinked to {name}.{suffix}"));
            }
            Err(err) => self.toast_error(format!("Couldn't relink the file: {err:#}")),
        }
    }

    /// Open the shared relink dialog for a missing game IWAD, preserving the
    /// IWAD identity, artwork and every profile that uses it.
    pub(crate) fn start_relink_iwad_dialog(&mut self, iwad_id: String, old_path: PathBuf) {
        let Some(iwad) = self.state.iwad(&iwad_id).cloned() else {
            return;
        };
        self.start_bulk_relink(
            BulkRelinkKind::Iwad,
            iwad.name,
            vec![(old_path.clone(), Vec::new())],
        );
        if let Some(draft) = self.ui.bulk_relink.as_mut() {
            draft.iwad_id = Some(iwad_id);
        }
        self.seed_single_relink_candidates(BulkRelinkKind::Iwad, &old_path);
    }

    fn start_relink_iwad_job(&mut self, iwad_id: String, new_path: PathBuf) {
        let Some(old) = self.state.iwad(&iwad_id).cloned() else {
            return;
        };
        let paths = self.paths.clone();
        let prepare = move |new_path: &Path| {
            library::prepare_iwad(
                &paths,
                new_path,
                old.source,
                Some(&old.name),
                old.version.as_deref(),
            )
            .map_err(|err| format!("{err:#}"))
        };
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let ctx = self.ctx.clone();
        let id_for_job = iwad_id.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Relinking game IWAD",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Inspecting {}", new_path.display()));
                let result = prepare(&new_path);
                move |app: &mut WadlockApp| app.finish_relink_iwad(id_for_job, result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_relink_iwad(&mut self, iwad_id: String, result: Result<Iwad, String>) {
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(err) => {
                self.toast_error(format!("Couldn't use that game IWAD: {err}"));
                return;
            }
        };
        match library::apply_relink_iwad(&mut self.state, &iwad_id, prepared) {
            Ok(profiles) => {
                self.report_key_cache.clear();
                self.invalidate_report();
                self.invalidate_file_checks();
                self.sync_file_watches();
                self.ui.launch_preview = None;
                for profile_id in &profiles {
                    self.schedule_artwork_refresh(profile_id, false);
                }
                self.dirty();
                self.save_now();
                let name = self
                    .state
                    .iwad(&iwad_id)
                    .map(|iwad| iwad.name.clone())
                    .unwrap_or_else(|| "game IWAD".to_string());
                self.toast_success(format!("Relinked {name}."));
            }
            Err(err) => self.toast_error(format!("Couldn't relink the game IWAD: {err:#}")),
        }
    }

    fn apply_added_library_mods(&mut self, files: Vec<PathBuf>, target: LibraryAddTarget) {
        if files.is_empty() || !self.can_start_job(JobLane::Library) {
            return;
        }
        let mut results: Vec<(PathBuf, Result<ModEntry, String>)> = Vec::new();
        let mut to_prepare: Vec<PathBuf> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for file in files {
            let canonical = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
            if !seen.insert(canonical) {
                continue;
            }
            if let Some(entry) = library::reusable_library_entry(&self.state, &file)
                && (target == LibraryAddTarget::Mods || !library::map_entry_needs_scan(&entry))
            {
                results.push((file, Ok(entry)));
            } else {
                to_prepare.push(file);
            }
        }
        if to_prepare.is_empty() {
            self.finish_library_added_mods(results, target);
            return;
        }
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Adding mods to library",
            false,
            move |progress, _cancel| {
                let total = to_prepare.len();
                let indexed: Vec<(usize, PathBuf)> = to_prepare.into_iter().enumerate().collect();
                let prepared: Vec<(PathBuf, Result<ModEntry, String>)> =
                    wadlock_core::util::parallel_map(&indexed, |(index, file)| {
                        let name = file
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("mod");
                        progress.set_stage(format!(
                            "Inspecting {} of {}: {}",
                            index + 1,
                            total,
                            name
                        ));
                        let result = library::prepare_mod_entry(file.as_path())
                            .map_err(|err| format!("{err:#}"));
                        (file.clone(), result)
                    });
                move |app: &mut WadlockApp| {
                    let mut combined = results;
                    combined.extend(prepared);
                    app.finish_library_added_mods(combined, target);
                }
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_library_added_mods(
        &mut self,
        results: Vec<(PathBuf, Result<ModEntry, String>)>,
        target: LibraryAddTarget,
    ) {
        let mut added = 0usize;
        let mut refreshed = 0usize;
        let mut map_slots = 0usize;
        let mut errors: Vec<String> = Vec::new();
        for (file, result) in results {
            match result {
                Ok(entry) => {
                    if target == LibraryAddTarget::Maps && entry.maps.is_empty() {
                        errors.push(format!(
                            "{}: no map slots were found (maps are read from WAD, PK3, ZIP and PK7 files).",
                            file.display()
                        ));
                        continue;
                    }
                    let existed = self
                        .state
                        .mod_library
                        .iter()
                        .any(|known| known.path == entry.path);
                    let maps = entry.maps.len();
                    match library::add_prepared_library_mod(&mut self.state, entry) {
                        Ok(()) => {
                            if existed {
                                refreshed += 1;
                            } else {
                                added += 1;
                            }
                            if target == LibraryAddTarget::Maps && maps > 0 {
                                map_slots += maps;
                            }
                        }
                        Err(err) => errors.push(format!("{}: {err}", file.display())),
                    }
                }
                Err(err) => errors.push(format!("{}: {err}", file.display())),
            }
        }
        if added > 0 || refreshed > 0 {
            self.invalidate_file_checks();
            self.sync_file_watches();
            self.dirty();
            self.save_now();
            let is_maps = target == LibraryAddTarget::Maps;
            let library = if is_maps {
                "Map Library"
            } else {
                "Mod Library"
            };
            let noun = if is_maps { "map file" } else { "mod" };
            let plural = if is_maps { "map files" } else { "mods" };
            let slots = if is_maps && map_slots > 0 {
                format!(
                    " ({} map slot{})",
                    map_slots,
                    if map_slots == 1 { "" } else { "s" }
                )
            } else {
                String::new()
            };
            let added_noun = if added == 1 { noun } else { plural };
            let refreshed_noun = if refreshed == 1 { noun } else { plural };
            let message = match (added > 0, refreshed > 0) {
                (true, true) => format!(
                    "Added {added} new {added_noun} and refreshed {refreshed} existing {refreshed_noun} in the {library}{slots}."
                ),
                (true, false) => {
                    format!("Added {added} new {added_noun} to the {library}{slots}.")
                }
                (false, true) => format!(
                    "Refreshed {refreshed} existing {refreshed_noun} in the {library}{slots}."
                ),
                (false, false) => String::new(),
            };
            if !message.is_empty() {
                self.toast_success(message);
            }
        }
        if !errors.is_empty() {
            self.alert(
                if target == LibraryAddTarget::Maps {
                    "Some files couldn't be added to the Map Library"
                } else {
                    "Some mods couldn't be added to the Mod Library"
                },
                errors.join("\n"),
            );
        }
    }

    /// Rehash changed library entries (or one specific entry) on a background
    /// job and sync the refreshed metadata into profiles that use the same file.
    pub(crate) fn start_library_refresh(&mut self, only: Option<PathBuf>) {
        self.start_library_refresh_filtered(only.map(|path| HashSet::from([path])));
    }

    fn start_library_refresh_many(&mut self, paths: HashSet<PathBuf>) {
        self.start_library_refresh_filtered(Some(paths));
    }

    fn start_library_refresh_filtered(&mut self, only: Option<HashSet<PathBuf>>) {
        let targets: Vec<ModEntry> = self
            .state
            .mod_library
            .iter()
            .filter(|entry| {
                entry.path.is_file()
                    && if let Some(paths) = &only {
                        paths.contains(&entry.path)
                    } else {
                        library::library_entry_needs_refresh(entry)
                            || library::map_entry_needs_scan(entry)
                    }
            })
            .cloned()
            .collect();
        if targets.is_empty() {
            self.toast_info(if only.is_some() {
                "This mod is already up to date."
            } else {
                "No changed mods need refreshing; the Mod Library is up to date."
            });
            return;
        }
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Refreshing mod metadata",
            false,
            move |progress, _cancel| {
                let total = targets.len();
                let indexed: Vec<(usize, wadlock_core::model::ModEntry)> =
                    targets.into_iter().enumerate().collect();
                let results: Vec<(PathBuf, Result<library::ModMetadataUpdate, String>)> =
                    wadlock_core::util::parallel_map(&indexed, |(index, entry)| {
                        let name = entry
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("mod");
                        progress.set_stage(format!(
                            "Checking {} of {}: {}",
                            index + 1,
                            total,
                            name
                        ));
                        let result = library::refresh_library_mod_metadata(entry)
                            .map_err(|err| format!("{}: {err:#}", entry.path.display()));
                        (entry.path.clone(), result)
                    });
                let mut updates = Vec::new();
                let mut errors = Vec::new();
                for (_, result) in results {
                    match result {
                        Ok(update) => updates.push(update),
                        Err(err) => errors.push(err),
                    }
                }
                move |app: &mut WadlockApp| app.finish_library_refresh(updates, errors)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_library_refresh(
        &mut self,
        updates: Vec<library::ModMetadataUpdate>,
        errors: Vec<String>,
    ) {
        self.invalidate_file_checks();
        self.sync_file_watches();
        if updates.is_empty() && errors.is_empty() {
            self.toast_info("The Mod Library is already up to date.");
            return;
        }
        let changed_paths: Vec<PathBuf> = updates
            .iter()
            .filter(|update| update.content_changed)
            .map(|update| update.path.clone())
            .collect();
        let touched_profiles = self.apply_mod_metadata_updates(&updates);
        let mut art_profiles = 0usize;
        for id in &touched_profiles {
            self.report_key_cache.remove(id);
            let content_changed = self.state.profile(id).is_some_and(|profile| {
                profile
                    .all_mods()
                    .any(|entry| changed_paths.contains(&entry.path))
            });
            if content_changed {
                self.schedule_artwork_refresh(id, false);
                art_profiles += 1;
            }
        }
        if !touched_profiles.is_empty() {
            self.ui.launch_preview = None;
        }
        if !updates.is_empty() {
            self.dirty();
            self.save_now();
            let refreshed = updates.len();
            self.toast_success(format!(
                "Refreshed {} mod{} in the Mod Library{}{}",
                refreshed,
                if refreshed == 1 { "" } else { "s" },
                if touched_profiles.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; updated {} profile{}",
                        touched_profiles.len(),
                        if touched_profiles.len() == 1 { "" } else { "s" }
                    )
                },
                if art_profiles > 0 {
                    format!(
                        " and will refresh artwork for {} profile{}",
                        art_profiles,
                        if art_profiles == 1 { "" } else { "s" }
                    )
                } else {
                    String::new()
                }
            ));
        }
        if !errors.is_empty() {
            self.alert("Some mods couldn't be refreshed", errors.join("\n"));
        }
    }

    pub(crate) fn open_forget_dialog(
        &mut self,
        kind: LibraryItemKind,
        name: String,
        paths: Vec<PathBuf>,
    ) {
        if paths.is_empty() {
            return;
        }
        match library::preview_forget_library_files(&self.state, &paths) {
            Ok(preview) => {
                self.ui.bulk_relink = None;
                self.ui.modal = Some(ModalState::ForgetLibraryItem {
                    kind,
                    name,
                    paths,
                    preview,
                });
            }
            Err(err) => self.toast_error(format!("Couldn't forget {}: {err:#}", kind.noun())),
        }
    }

    fn forget_library_item(&mut self, kind: LibraryItemKind, name: &str, paths: &[PathBuf]) {
        match library::forget_library_files(&mut self.state, paths) {
            Ok(outcome) => {
                self.after_forget_outcome(&outcome);
                let mut parts = if kind.is_pack() {
                    vec![format!(
                        "Forgot {} \u{201c}{name}\u{201d} ({} file{}) from the library",
                        kind.noun(),
                        outcome.forgotten.len(),
                        if outcome.forgotten.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    )]
                } else {
                    vec![format!(
                        "Forgot {} \u{201c}{name}\u{201d} from the library",
                        kind.noun()
                    )]
                };
                if outcome.removed_loadout_entries > 0 {
                    parts.push(format!(
                        "removed {} loadout entr{}",
                        outcome.removed_loadout_entries,
                        if outcome.removed_loadout_entries == 1 {
                            "y"
                        } else {
                            "ies"
                        }
                    ));
                }
                if outcome.removed_profile_map_entries > 0 {
                    parts.push(format!(
                        "removed {} profile map file{}",
                        outcome.removed_profile_map_entries,
                        if outcome.removed_profile_map_entries == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ));
                }
                if !outcome.reset_profile_maps.is_empty() {
                    parts.push(format!(
                        "reset {} profile{} to Manual map selection and Default (menu)",
                        outcome.reset_profile_maps.len(),
                        if outcome.reset_profile_maps.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ));
                }
                if !outcome.changed_playlists.is_empty() {
                    parts.push(format!(
                        "updated {} playlist{}",
                        outcome.changed_playlists.len(),
                        if outcome.changed_playlists.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ));
                }
                self.toast_info(format!(
                    "{}. {} on disk.",
                    parts.join("; "),
                    if outcome.forgotten.len() == 1 {
                        "The file stays"
                    } else {
                        "Files stay"
                    }
                ));
            }
            Err(err) => self.toast_error(format!("Couldn't forget {}: {err:#}", kind.noun())),
        }
    }

    fn after_forget_outcome(&mut self, outcome: &library::ForgetFilesOutcome) {
        let forgotten: HashSet<&PathBuf> = outcome.forgotten.iter().collect();
        for path in &outcome.forgotten {
            self.invalidate_file_check(path);
        }
        if self
            .ui
            .mod_edit
            .as_ref()
            .is_some_and(|draft| forgotten.contains(&draft.path))
        {
            self.ui.mod_edit = None;
        }
        if let Some(draft) = self.ui.map_playlist_edit.as_mut() {
            draft
                .entries
                .retain(|entry| !forgotten.contains(&entry.path));
        }
        if self
            .ui
            .map_playlist_add_path
            .as_ref()
            .is_some_and(|path| forgotten.contains(path))
        {
            self.ui.map_playlist_add_path = None;
            self.ui.map_playlist_add_slot.clear();
        }
        let stale_map_pack = self
            .ui
            .map_pack_edit
            .as_ref()
            .map(|draft| draft.dir.clone())
            .filter(|dir| {
                !self.state.mod_library.iter().any(|entry| {
                    !entry.maps.is_empty() && entry.path.parent() == Some(dir.as_path())
                })
            });
        if stale_map_pack.is_some() {
            self.ui.map_pack_edit = None;
        }
        let stale_mod_pack = self
            .ui
            .mod_pack_edit
            .as_ref()
            .map(|draft| draft.dir.clone())
            .filter(|dir| {
                !self
                    .state
                    .mod_library
                    .iter()
                    .any(|entry| !entry.map_only && entry.path.parent() == Some(dir.as_path()))
            });
        if stale_mod_pack.is_some() {
            self.ui.mod_pack_edit = None;
        }
        self.report_key_cache.clear();
        self.invalidate_report();
        self.invalidate_file_checks();
        self.sync_file_watches();
        self.ui.launch_preview = None;
        self.ui.launch_custom_map = false;
        for profile_id in &outcome.changed_profiles {
            self.schedule_artwork_refresh(profile_id, false);
        }
        for playlist_id in &outcome.changed_playlists {
            wadlock_core::playlist::remove_cached_playlist_campaign(&self.paths, playlist_id);
        }
        self.dirty();
        self.save_now();
    }

    fn apply_added_mods(&mut self, profile_id: &str, files: Vec<PathBuf>) {
        if files.is_empty() || !self.can_start_job(JobLane::Library) {
            return;
        }
        // Reuse already-hashed metadata for unchanged files known to the
        // shared mod library; only new/changed files are inspected in a worker.
        let mut results: Vec<(PathBuf, Result<ModEntry, String>)> = Vec::new();
        let mut to_prepare: Vec<PathBuf> = Vec::new();
        for file in files {
            if let Some(entry) = library::reusable_library_entry(&self.state, &file) {
                results.push((file, Ok(entry)));
            } else {
                to_prepare.push(file);
            }
        }
        if to_prepare.is_empty() {
            self.finish_added_mods(profile_id, results);
            return;
        }
        let id = profile_id.to_owned();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(&ctx, "Preparing mods", false, move |progress, _cancel| {
            let total = to_prepare.len();
            let indexed: Vec<(usize, PathBuf)> = to_prepare.into_iter().enumerate().collect();
            let prepared: Vec<(PathBuf, Result<ModEntry, String>)> =
                wadlock_core::util::parallel_map(&indexed, |(index, file)| {
                    let name = file
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("mod");
                    progress.set_stage(format!("Inspecting {} of {}: {}", index + 1, total, name));
                    let result = library::prepare_mod_entry(file.as_path())
                        .map_err(|err| format!("{err:#}"));
                    (file.clone(), result)
                });
            move |app: &mut WadlockApp| {
                let mut combined = results;
                combined.extend(prepared);
                app.finish_added_mods(&id, combined);
            }
        });
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_added_mods(
        &mut self,
        profile_id: &str,
        results: Vec<(PathBuf, Result<ModEntry, String>)>,
    ) {
        if results.iter().any(|(_, result)| result.is_ok()) {
            self.maybe_auto_snapshot_saves(profile_id);
        }
        let mut added = 0usize;
        let mut errors: Vec<String> = Vec::new();
        let mut last_added: Option<String> = None;
        for (file, result) in results {
            match result {
                Ok(entry) => {
                    match library::add_prepared_mod_without_art(&mut self.state, profile_id, entry)
                    {
                        Ok(()) => {
                            added += 1;
                            last_added = Some(
                                file.file_name()
                                    .and_then(|name| name.to_str())
                                    .unwrap_or("mod")
                                    .to_string(),
                            );
                        }
                        Err(err) => errors.push(format!("{}: {err}", file.display())),
                    }
                }
                Err(err) => errors.push(format!("{}: {err}", file.display())),
            }
        }
        if added > 0 {
            self.report_key_cache.remove(profile_id);
            self.invalidate_file_checks();
            self.sync_file_watches();
            self.ui.launch_preview = None;
            self.schedule_artwork_refresh(profile_id, false);
            self.dirty();
            self.save_now();
            self.toast_success(format!(
                "Added {added} mod{} to the loadout{}.",
                if added == 1 { "" } else { "s" },
                last_added
                    .map(|n| format!(" (last: {n})"))
                    .unwrap_or_default()
            ));
        }
        if !errors.is_empty() {
            self.alert("Some files couldn't be added", errors.join("\n"));
        }
    }

    pub(crate) fn apply_loadout_action(&mut self, profile_id: &str, action: LoadoutAction) {
        let was_suggest = matches!(action, LoadoutAction::SuggestOrder);
        let was_regen = matches!(action, LoadoutAction::RegenerateArt);
        if !was_regen {
            self.maybe_auto_snapshot_saves(profile_id);
        }
        self.ui.launch_preview = None;
        let result = match action {
            LoadoutAction::Move(index, delta) => library::move_mod_without_art(
                &mut self.state,
                &self.paths,
                profile_id,
                index,
                delta,
            ),
            LoadoutAction::MoveTo(from, to) => {
                library::move_mod_to_without_art(&mut self.state, &self.paths, profile_id, from, to)
            }
            LoadoutAction::Toggle(index, enabled) => library::set_mod_enabled_without_art(
                &mut self.state,
                &self.paths,
                profile_id,
                index,
                enabled,
            ),
            LoadoutAction::Remove(index) => {
                library::remove_mod_without_art(&mut self.state, &self.paths, profile_id, index)
            }
            LoadoutAction::AddFromLibrary(path) => {
                library::add_library_mod_without_art(&mut self.state, profile_id, &path)
            }
            LoadoutAction::SuggestOrder => {
                library::apply_suggested_order_without_art(&mut self.state, &self.paths, profile_id)
            }
            LoadoutAction::SetIwad(iwad_id) => library::set_profile_iwad_without_art(
                &mut self.state,
                &self.paths,
                profile_id,
                &iwad_id,
            ),
            LoadoutAction::RegenerateArt => {
                library::regenerate_art_without_art(&mut self.state, &self.paths, profile_id)
            }
        };
        match result {
            Ok(()) => {
                self.report_key_cache.remove(profile_id);
                self.schedule_artwork_refresh(profile_id, was_regen);
                self.dirty();
                if was_suggest {
                    self.save_now();
                    self.toast_success("Load order updated: maps first, then resources, then gameplay, with DeHackEd last.");
                }
                if was_regen {
                    self.save_now();
                    self.toast_info("Regenerating artwork from the game and mod files…");
                }
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    pub(crate) fn regenerate_profile_art(&mut self, profile_id: &str) {
        self.apply_loadout_action(profile_id, LoadoutAction::RegenerateArt);
    }

    /// Lazily extract banner choices for profiles created before choice
    /// extraction existed (one-time scan when opening the Artwork tab). Runs in
    /// the Artwork lane so the detail view stays responsive while large mods
    /// are inspected.
    pub(crate) fn ensure_artwork_choices(&mut self, profile_id: &str) {
        let needs_scan = self.state.profile(profile_id).is_some_and(|profile| {
            !profile.banner_choices_scanned
                || profile.artwork_version < wadlock_core::artwork::ARTWORK_VERSION
        });
        if !needs_scan
            || self.pending_artwork_choice_scans.contains(profile_id)
            || self.jobs.lane_active(JobLane::Artwork)
        {
            return;
        }
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        let key = self.artwork_key(&profile);
        let iwad = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .cloned();
        let mut worker_state = AppState::default();
        worker_state.profiles.push(profile);
        if let Some(iwad) = iwad {
            worker_state.iwads.push(iwad);
        }
        let id = profile_id.to_owned();
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        self.pending_artwork_choice_scans.insert(id.clone());
        let handle = jobs::spawn_job(
            &ctx,
            "Scanning banner artwork",
            false,
            move |progress, _cancel| {
                progress.set_stage("Inspecting enabled mods and game IWAD");
                let result = library::ensure_profile_banner_choices(&mut worker_state, &paths, &id)
                    .map_err(|err| format!("{err:#}"));
                let updated = worker_state.profile(&id).cloned();
                let apply_id = id.clone();
                move |app: &mut WadlockApp| {
                    app.finish_artwork_choices(apply_id, key, result, updated)
                }
            },
        );
        self.jobs.start(JobLane::Artwork, handle);
    }

    fn finish_artwork_choices(
        &mut self,
        profile_id: String,
        key: u64,
        result: Result<(), String>,
        updated: Option<Profile>,
    ) {
        self.pending_artwork_choice_scans.remove(&profile_id);
        let current_key = self
            .state
            .profile(&profile_id)
            .map(|profile| self.artwork_key(profile));
        if current_key != Some(key) {
            return;
        }
        match result {
            Ok(()) => {
                if let Some(updated) = updated
                    && let Some(profile) = self.state.profile_mut(&profile_id)
                {
                    profile.banner = updated.banner;
                    profile.icon = updated.icon;
                    profile.background = updated.background;
                    profile.artwork_auto = updated.artwork_auto;
                    profile.icon_auto = updated.icon_auto;
                    profile.background_auto = updated.background_auto;
                    profile.banner_choices = updated.banner_choices;
                    profile.selected_banner = updated.selected_banner;
                    profile.background_choices = updated.background_choices;
                    profile.selected_background = updated.selected_background;
                    profile.banner_choices_scanned = updated.banner_choices_scanned;
                    profile.artwork_version = updated.artwork_version;
                    profile.touch();
                }
                self.images.refresh_profile(&profile_id);
                self.dirty();
                self.save_now();
            }
            Err(err) => {
                if let Some(profile) = self.state.profile_mut(&profile_id) {
                    profile.banner_choices_scanned = true;
                    profile.artwork_version = wadlock_core::artwork::ARTWORK_VERSION;
                    profile.touch();
                }
                self.images.refresh_profile(&profile_id);
                self.toast_error(format!("Couldn't scan banner artwork: {err}"));
                self.dirty();
                self.save_now();
            }
        }
    }

    pub(crate) fn select_profile_banner(&mut self, profile_id: &str, choice_id: &str) {
        match library::select_profile_banner(&mut self.state, &self.paths, profile_id, choice_id) {
            Ok(()) => {
                self.images.refresh_profile(profile_id);
                self.dirty();
                self.save_now();
                self.toast_success("Profile banner updated from mod and game artwork.");
            }
            Err(err) => self.toast_error(format!("Couldn't switch banner: {err:#}")),
        }
    }

    pub(crate) fn select_profile_background(&mut self, profile_id: &str, choice_id: &str) {
        match library::select_profile_background(
            &mut self.state,
            &self.paths,
            profile_id,
            choice_id,
        ) {
            Ok(()) => {
                self.images.refresh_profile(profile_id);
                self.dirty();
                self.save_now();
                self.toast_success("Profile background updated from mod and game artwork.");
            }
            Err(err) => self.toast_error(format!("Couldn't switch background: {err:#}")),
        }
    }

    pub(crate) fn update_profile_icon_background(
        &mut self,
        profile_id: &str,
        shortcut: Option<bool>,
        header: Option<bool>,
        quick_launch: Option<bool>,
        profile_card: Option<bool>,
    ) {
        let Some(profile) = self.state.profile_mut(profile_id) else {
            return;
        };
        let mut changed = false;
        let mut header_changed = false;
        let mut shortcut_changed = false;
        if let Some(value) = shortcut
            && profile.icon_bg_shortcut != value
        {
            profile.icon_bg_shortcut = value;
            changed = true;
            shortcut_changed = true;
        }
        if let Some(value) = header
            && profile.icon_bg_header != value
        {
            profile.icon_bg_header = value;
            changed = true;
            header_changed = true;
        }
        if let Some(value) = quick_launch
            && profile.icon_bg_quick_launch != value
        {
            profile.icon_bg_quick_launch = value;
            changed = true;
        }
        if let Some(value) = profile_card
            && profile.icon_bg_profile_card != value
        {
            profile.icon_bg_profile_card = value;
            changed = true;
        }
        if !changed {
            return;
        }
        profile.touch();
        let shortcut_exists = self.state.profile(profile_id).is_some_and(|profile| {
            profile
                .desktop
                .desktop_file
                .as_ref()
                .is_some_and(|path| path.is_file())
                || profile
                    .desktop
                    .desktop_folder_file
                    .as_ref()
                    .is_some_and(|path| path.is_file())
        });
        if header_changed
            && let Err(err) =
                library::refresh_profile_hero_for_profile(&self.state, &self.paths, profile_id)
        {
            self.toast_error(format!("Couldn't refresh the profile header icon: {err:#}"));
        }
        self.images.refresh_profile(profile_id);
        self.dirty();
        self.save_now();
        self.toast_success("Icon background preferences updated.");
        if shortcut_changed && shortcut_exists {
            self.create_or_update_desktop(profile_id);
        }
    }

    pub(crate) fn choose_custom_background(&mut self, profile_id: &str) {
        let profile_id = profile_id.to_owned();
        self.start_dialog(move || {
            let src = rfd::FileDialog::new()
                .set_title("Choose a background image (16:9 works best)")
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file();
            move |app: &mut WadlockApp| {
                if let Some(src) = src {
                    app.apply_custom_background_file(&profile_id, src);
                }
            }
        });
    }

    fn apply_custom_background_file(&mut self, profile_id: &str, src: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let id = profile_id.to_owned();
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Saving custom background",
            false,
            move |progress, _cancel| {
                progress.set_stage("Decoding and cropping to 1600×900 (16:9)");
                let result = library::prepare_custom_background(&paths, &id, &src)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_custom_background(&id, result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_custom_background(&mut self, profile_id: &str, result: Result<PathBuf, String>) {
        let background_path = match result {
            Ok(path) => path,
            Err(err) => {
                self.toast_error(format!("Couldn't save custom background: {err}"));
                return;
            }
        };
        match library::apply_prepared_custom_background(
            &mut self.state,
            &self.paths,
            profile_id,
            background_path,
        ) {
            Ok(()) => {
                self.images.refresh_profile(profile_id);
                self.dirty();
                self.save_now();
                self.toast_success("Custom background saved and cropped to 1600×900 (16:9).");
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    pub(crate) fn choose_custom_art(&mut self, profile_id: &str, banner: bool) {
        let profile_id = profile_id.to_owned();
        self.start_dialog(move || {
            let src = rfd::FileDialog::new()
                .set_title(if banner {
                    "Choose a banner image (8:5 works best)"
                } else {
                    "Choose an icon image (square works best)"
                })
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file();
            move |app: &mut WadlockApp| {
                if let Some(src) = src {
                    app.apply_custom_art_file(&profile_id, banner, src);
                }
            }
        });
    }

    fn apply_custom_art_file(&mut self, profile_id: &str, banner: bool, src: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let id = profile_id.to_owned();
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            if banner {
                "Saving custom banner"
            } else {
                "Saving custom icon"
            },
            false,
            move |progress, _cancel| {
                progress.set_stage(if banner {
                    "Decoding and cropping to 1280×800 (8:5)"
                } else {
                    "Decoding and cropping to 512×512"
                });
                let result = library::prepare_custom_art(
                    &paths,
                    &id,
                    if banner { Some(src.as_path()) } else { None },
                    if banner { None } else { Some(src.as_path()) },
                )
                .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_custom_art(&id, banner, result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_custom_art(
        &mut self,
        profile_id: &str,
        banner: bool,
        result: Result<(Option<PathBuf>, Option<PathBuf>), String>,
    ) {
        let (banner_path, icon_path) = match result {
            Ok(paths) => paths,
            Err(err) => {
                self.toast_error(format!("Couldn't save custom artwork: {err}"));
                return;
            }
        };
        match library::apply_prepared_custom_art(
            &mut self.state,
            &self.paths,
            profile_id,
            banner_path,
            icon_path,
        ) {
            Ok(()) => {
                self.images.refresh_profile(profile_id);
                self.dirty();
                self.save_now();
                self.toast_success(if banner {
                    "Custom banner saved and cropped to 1280×800 (8:5)."
                } else {
                    "Custom icon saved and cropped to 512×512."
                });
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    // ── Save-game snapshots, backups & restore ─────────────────────────────

    fn maybe_auto_snapshot_saves(&mut self, profile_id: &str) {
        if !self.state.auto_save_snapshots || !self.paths.profile_saves(profile_id).is_dir() {
            return;
        }
        if let Err(err) = saves::auto_snapshot_saves(&self.paths, profile_id) {
            self.toast_error(format!(
                "Couldn't take a safety snapshot of saves before this change: {err:#}"
            ));
        }
    }

    pub(crate) fn start_backup_saves_dialog(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let id = profile.id.clone();
        let title = profile.title.clone();
        let file_name = saves::suggested_save_backup_name(profile);
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(format!("Back up saves for {title}"))
                .add_filter("Save archive", &["zip"])
                .set_file_name(file_name)
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_extension(&path, "zip");
                    app.backup_saves_to_path(&id, path);
                }
            }
        });
    }

    fn backup_saves_to_path(&mut self, profile_id: &str, path: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let paths = self.paths.clone();
        let id = profile_id.to_owned();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(&ctx, "Backing up saves", false, move |progress, _cancel| {
            progress.set_stage("Packing saves into a portable ZIP");
            let result =
                saves::backup_saves_to_zip(&paths, &id, &path).map_err(|err| format!("{err:#}"));
            move |app: &mut WadlockApp| app.finish_backup_saves(path, result)
        });
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_backup_saves(&mut self, path: PathBuf, result: Result<usize, String>) {
        match result {
            Ok(count) => self.toast_success(format!(
                "Backed up {count} save file{} to {}.",
                if count == 1 { "" } else { "s" },
                path.display()
            )),
            Err(err) => self.toast_error(format!("Couldn't back up saves: {err}")),
        }
    }

    pub(crate) fn start_restore_saves_dialog(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let id = profile.id.clone();
        let title = profile.title.clone();
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(format!("Restore saves for {title}"))
                .add_filter("Save archive", &["zip"])
                .pick_file();
            let checked = path.map(|path| {
                let result = saves::inspect_saves_zip(&path).map_err(|err| format!("{err:#}"));
                (path, result)
            });
            let id = id.clone();
            let title = title.clone();
            move |app: &mut WadlockApp| {
                let Some((path, result)) = checked else {
                    return;
                };
                match result {
                    Ok(summary) => {
                        app.ui.modal = Some(ModalState::RestoreSaves {
                            profile_id: id.clone(),
                            profile_title: title.clone(),
                            path,
                            file_count: summary.file_count,
                            total_bytes: summary.total_bytes,
                            from_snapshot: false,
                        });
                    }
                    Err(err) => app.toast_error(format!("Couldn't restore saves: {err}")),
                }
            }
        });
    }

    pub(crate) fn request_restore_snapshot(&mut self, profile_id: &str, snapshot_path: &Path) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let profile_title = profile.title.clone();
        match saves::inspect_saves_zip(snapshot_path) {
            Ok(summary) => {
                self.ui.modal = Some(ModalState::RestoreSaves {
                    profile_id: profile_id.to_owned(),
                    profile_title,
                    path: snapshot_path.to_path_buf(),
                    file_count: summary.file_count,
                    total_bytes: summary.total_bytes,
                    from_snapshot: true,
                });
            }
            Err(err) => self.toast_error(format!("Couldn't restore that save snapshot: {err:#}")),
        }
    }

    pub(crate) fn snapshot_file_entries(
        &mut self,
        snapshot_path: &Path,
    ) -> Vec<saves::SaveArchiveEntry> {
        if let Some(entries) = self.snapshot_entries_cache.get(snapshot_path) {
            return entries.clone();
        }
        let entries = saves::list_save_archive_entries(snapshot_path).unwrap_or_default();
        self.snapshot_entries_cache
            .insert(snapshot_path.to_path_buf(), entries.clone());
        entries
    }

    pub(crate) fn request_restore_save_file(
        &mut self,
        profile_id: &str,
        archive: &Path,
        entry: &str,
        size: u64,
    ) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        self.ui.modal = Some(ModalState::RestoreSaveFile {
            profile_id: profile_id.to_owned(),
            profile_title: profile.title.clone(),
            archive: archive.to_path_buf(),
            entry: entry.to_owned(),
            size,
        });
    }

    pub(crate) fn request_delete_save_file(&mut self, profile_id: &str, relative: &str) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        self.ui.modal = Some(ModalState::DeleteSaveFile {
            profile_id: profile_id.to_owned(),
            profile_title: profile.title.clone(),
            relative: relative.to_owned(),
        });
    }

    pub(crate) fn request_delete_snapshot(&mut self, profile_id: &str, path: &Path) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("snapshot.zip")
            .to_owned();
        self.ui.modal = Some(ModalState::DeleteSnapshot {
            profile_id: profile_id.to_owned(),
            profile_title: profile.title.clone(),
            path: path.to_path_buf(),
            name,
        });
    }

    fn delete_save_file_execute(&mut self, profile_id: &str, relative: &str) {
        match saves::delete_save_file(&self.paths, profile_id, relative) {
            Ok(()) => {
                self.ctx.request_repaint();
                self.toast_success(format!("Deleted save file {relative}."));
            }
            Err(err) => self.toast_error(format!("Couldn't delete save file: {err:#}")),
        }
    }

    fn delete_snapshot_execute(&mut self, profile_id: &str, path: &Path) {
        match saves::delete_snapshot(&self.paths, profile_id, path) {
            Ok(()) => {
                self.snapshot_entries_cache.remove(path);
                self.ctx.request_repaint();
                self.toast_info("Deleted the automatic save snapshot.");
            }
            Err(err) => self.toast_error(format!("Couldn't delete snapshot: {err:#}")),
        }
    }

    fn restore_save_file_execute(&mut self, profile_id: &str, archive: PathBuf, entry: String) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let paths = self.paths.clone();
        let id = profile_id.to_owned();
        let entry_for_job = entry.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Restoring save file",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Restoring {entry_for_job}"));
                let result =
                    saves::restore_save_file_from_zip(&paths, &id, &archive, &entry_for_job)
                        .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_restore_save_file(entry, result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_restore_save_file(&mut self, entry: String, result: Result<u64, String>) {
        match result {
            Ok(_) => {
                self.ctx.request_repaint();
                self.toast_success(format!("Restored save file {entry}."));
            }
            Err(err) => self.toast_error(format!("Couldn't restore save file: {err}")),
        }
    }

    fn restore_saves_execute(&mut self, profile_id: &str, path: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let paths = self.paths.clone();
        let id = profile_id.to_owned();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(&ctx, "Restoring saves", false, move |progress, _cancel| {
            progress.set_stage("Validating and restoring the save archive");
            let result =
                saves::restore_saves_from_zip(&paths, &id, &path).map_err(|err| format!("{err:#}"));
            move |app: &mut WadlockApp| app.finish_restore_saves(result)
        });
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_restore_saves(&mut self, result: Result<usize, String>) {
        match result {
            Ok(count) => {
                self.ctx.request_repaint();
                self.toast_success(format!(
                    "Restored {count} save file{}. A snapshot of the previous saves was taken first.",
                    if count == 1 { "" } else { "s" }
                ));
            }
            Err(err) => self.alert("Couldn't restore saves", err),
        }
    }

    // ── Profile duplication & portable bundles ─────────────────────────────

    pub(crate) fn duplicate_profile(&mut self, profile_id: &str) {
        match library::duplicate_profile(&mut self.state, &self.paths, profile_id) {
            Ok(copy) => {
                let copy_id = copy.id.clone();
                let desktop_enabled = copy.desktop.enabled;
                self.report_key_cache.remove(&copy_id);
                self.ui.launch_preview = None;
                if desktop_enabled && let Err(err) = self.refresh_desktop_entry(&copy_id) {
                    self.toast_error(format!(
                        "Duplicated profile, but couldn't create its {}: {err:#}",
                        if cfg!(windows) {
                            "Start Menu shortcut"
                        } else {
                            "desktop shortcut"
                        }
                    ));
                }
                self.dirty();
                self.save_now();
                self.sync_file_watches();
                self.schedule_artwork_refresh(&copy_id, false);
                self.go_profile(&copy_id);
                self.toast_success(format!(
                    "Duplicated profile as \u{201c}{}\u{201d}.",
                    copy.title
                ));
            }
            Err(err) => self.toast_error(format!("Couldn't duplicate profile: {err:#}")),
        }
    }

    pub(crate) fn start_export_profile_bundle_dialog(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let bundle = match backup::create_profile_bundle(&self.state, profile) {
            Ok(bundle) => bundle,
            Err(err) => {
                self.toast_error(format!("Couldn't prepare profile bundle: {err:#}"));
                return;
            }
        };
        let title = profile.title.clone();
        let file_name = backup::suggested_bundle_file_name(profile);
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(format!("Export profile bundle for {title}"))
                .add_filter("WADlock profile bundle", &["json"])
                .set_file_name(file_name)
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_extension(&path, "json");
                    match backup::write_profile_bundle(&path, &bundle) {
                        Ok(()) => app.toast_success(format!(
                            "Exported profile bundle to {}.",
                            path.display()
                        )),
                        Err(err) => app.alert("Couldn't export profile bundle", format!("{err:#}")),
                    }
                }
            }
        });
    }

    pub(crate) fn start_import_profile_bundle_dialog(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id) else {
            return;
        };
        let id = profile.id.clone();
        let title = profile.title.clone();
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(format!("Import profile bundle into {title}"))
                .add_filter("WADlock profile bundle", &["json"])
                .pick_file();
            let checked = path.map(|path| {
                let result = backup::read_profile_bundle(&path).map_err(|err| format!("{err:#}"));
                (path, result)
            });
            let id = id.clone();
            let title = title.clone();
            move |app: &mut WadlockApp| {
                let Some((path, result)) = checked else {
                    return;
                };
                match result {
                    Ok(bundle) => {
                        let binding_warning = if bundle.loadout.is_some() {
                            None
                        } else {
                            app.bundle_binding_warning(&id, &bundle.settings.keymap)
                        };
                        app.ui.modal = Some(ModalState::ImportProfileBundle {
                            profile_id: id.clone(),
                            profile_title: title.clone(),
                            bundle: Box::new(bundle),
                            path,
                            binding_warning,
                        });
                    }
                    Err(err) => app.toast_error(format!("Couldn't import profile bundle: {err}")),
                }
            }
        });
    }

    /// Warn before importing a bundle when some key bindings point at commands
    /// that are neither UZDoom built-ins nor declared by currently enabled mods
    /// (usually a mod-action binding whose mod is not enabled in this profile).
    fn bundle_binding_warning(&mut self, profile_id: &str, keymap: &Keymap) -> Option<String> {
        let profile = self.state.profile(profile_id).cloned()?;
        let (mod_keybinds, loading) = self.mod_keybinds_for(&profile);
        if loading {
            return None;
        }
        let mut known: Vec<String> = keymap::builtin_key_actions()
            .iter()
            .map(|action| action.command.to_string())
            .collect();
        for source in mod_keybinds.iter() {
            for action in &source.actions {
                known.push(action.command.clone());
            }
        }
        if profile.inherit_global_settings {
            for (_, command) in self.state.global_settings.keymap.commands() {
                known.push(command);
            }
        }
        let mut unknown: Vec<String> = Vec::new();
        for (_, command) in keymap.commands() {
            if command.trim().is_empty()
                || known
                    .iter()
                    .any(|known| keymap::commands_equal(known, &command))
                || unknown
                    .iter()
                    .any(|seen| keymap::commands_equal(seen, &command))
            {
                continue;
            }
            unknown.push(command);
        }
        if unknown.is_empty() {
            return None;
        }
        let count = unknown.len();
        let list = unknown
            .iter()
            .take(5)
            .map(|command| util::truncate_chars(command, 28))
            .collect::<Vec<_>>()
            .join(", ");
        let more = if count > 5 {
            format!(" and {} more", count - 5)
        } else {
            String::new()
        };
        Some(format!(
            "{count} bound command{} in this bundle ({list}{more}) {} not a UZDoom built-in or declared by this profile's currently enabled mods. The binding{} will still be restored and appear under Custom bindings in Keymap until a matching mod is enabled.",
            if count == 1 { "" } else { "s" },
            if count == 1 { "is" } else { "are" },
            if count == 1 { "" } else { "s" },
        ))
    }

    fn import_profile_bundle_execute(
        &mut self,
        profile_id: &str,
        bundle: backup::ProfileBundle,
        path: PathBuf,
    ) {
        if bundle.loadout.is_some() {
            self.maybe_auto_snapshot_saves(profile_id);
        }
        let desktop_enabled = bundle.desktop_enabled;
        match backup::apply_profile_bundle(&mut self.state, &self.paths, profile_id, &bundle) {
            Ok(outcome) => {
                self.report_key_cache.remove(profile_id);
                self.ui.launch_preview = None;
                if outcome.loadout_applied {
                    self.invalidate_file_checks();
                    self.sync_file_watches();
                    self.schedule_artwork_refresh(profile_id, false);
                }
                let mut desktop_error: Option<String> = None;
                if desktop_enabled {
                    if let Err(err) = self.refresh_desktop_entry(profile_id) {
                        desktop_error = Some(format!("{err:#}"));
                    }
                } else {
                    if let Some(profile) = self.state.profile(profile_id).cloned()
                        && let Err(err) = self.remove_profile_shortcuts(&profile)
                    {
                        desktop_error = Some(format!("{err:#}"));
                    }
                    if desktop_error.is_none()
                        && let Some(profile) = self.state.profile_mut(profile_id)
                    {
                        profile.desktop.enabled = false;
                        profile.desktop.desktop_file = None;
                        profile.desktop.desktop_folder_file = None;
                        profile.desktop.icon_file = None;
                    }
                }
                self.dirty();
                self.save_now();
                let file = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("profile bundle");
                self.toast_success(format!(
                    "Imported profile bundle from {file} into \u{201c}{}\u{201d}{}.",
                    outcome.title,
                    if outcome.loadout_applied {
                        " including the loadout list"
                    } else {
                        ""
                    }
                ));
                if let Some(err) = desktop_error {
                    let label = if cfg!(windows) {
                        "Start Menu shortcut"
                    } else {
                        "desktop shortcut"
                    };
                    self.alert(format!("Bundle applied — {label} not updated"), err);
                }
                if outcome.missing_iwad.is_some() || !outcome.missing_mods.is_empty() {
                    let mut details = Vec::new();
                    if let Some(iwad) = outcome.missing_iwad {
                        details.push(format!(
                            "Game IWAD \u{201c}{iwad}\u{201d} wasn't found in this library, so the existing game IWAD was kept."
                        ));
                    }
                    if !outcome.missing_mods.is_empty() {
                        let count = outcome.missing_mods.len();
                        let names = outcome
                            .missing_mods
                            .iter()
                            .take(8)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ");
                        let more = if count > 8 {
                            format!(" and {} more", count - 8)
                        } else {
                            String::new()
                        };
                        details.push(format!(
                            "{count} mod file{} from the bundle {} found here and {} added as Missing. Relink {} from the Loadout tab: {names}{more}.",
                            if count == 1 { "" } else { "s" },
                            if count == 1 { "wasn't" } else { "weren't" },
                            if count == 1 { "was" } else { "were" },
                            if count == 1 { "it" } else { "them" }
                        ));
                    }
                    self.alert(
                        "Bundle imported with missing loadout files",
                        details.join("\n\n"),
                    );
                }
            }
            Err(err) => self.toast_error(format!("Couldn't import profile bundle: {err:#}")),
        }
    }

    pub(crate) fn request_launch_preview(&mut self, profile_id: &str, ctx: &egui::Context) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if !self.can_start_job(JobLane::Preview) {
            return;
        }
        let id = profile_id.to_owned();
        let launch_state = AppState {
            engine: self.state.engine.clone(),
            iwads: self.state.iwads.clone(),
            map_playlists: self.state.map_playlists.clone(),
            global_settings: self.state.global_settings.clone(),
            wayland_window_fix: self.state.wayland_window_fix,
            sdl_video_driver: self.state.sdl_video_driver,
            appimage_sandbox: self.state.appimage_sandbox,
            ..Default::default()
        };
        let paths = self.paths.clone();
        let ctx = ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Preparing launch command",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Building launch command for {}", profile.title));
                let result = launch::preview_plan(&launch_state, &profile, &paths)
                    .map(|plan| plan.display_command())
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_launch_preview(id, result)
            },
        );
        self.jobs.start(JobLane::Preview, handle);
    }

    fn finish_launch_preview(&mut self, profile_id: String, result: Result<String, String>) {
        self.ui.launch_preview = Some((profile_id, result));
    }

    // ── Full library archive ───────────────────────────────────────────────

    pub(crate) fn start_export_library_dialog(&mut self) {
        let file_name = library_backup::suggested_library_archive_name();
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title("Export full WADlock library")
                .add_filter("WADlock library archive", &["zip"])
                .set_file_name(file_name)
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_extension(&path, "zip");
                    app.export_library_to_path(path);
                }
            }
        });
    }

    fn export_library_to_path(&mut self, dest: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        let paths = self.paths.clone();
        let state = self.state.snapshot();
        let dest_for_job = dest.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Exporting full library",
            false,
            move |progress, _cancel| {
                progress.set_stage("Packing library metadata, saves and artwork");
                let result = library_backup::write_library_archive(&paths, &state, &dest_for_job)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_export_library(dest, result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_export_library(
        &mut self,
        dest: PathBuf,
        result: Result<LibraryArchiveSummary, String>,
    ) {
        match result {
            Ok(summary) => {
                self.toast_success(format!(
                    "Exported {} profile{} ({} file{}, {}) to {}.",
                    summary.profile_count(),
                    if summary.profile_count() == 1 {
                        ""
                    } else {
                        "s"
                    },
                    summary.file_count,
                    if summary.file_count == 1 { "" } else { "s" },
                    util::human_size(summary.total_bytes),
                    dest.display()
                ));
            }
            Err(err) => self.toast_error(format!("Couldn't export full library: {err}")),
        }
    }

    pub(crate) fn start_import_library_dialog(&mut self) {
        self.start_dialog(|| {
            let path = rfd::FileDialog::new()
                .set_title("Import full WADlock library")
                .add_filter("WADlock library archive", &["zip"])
                .pick_file();
            let checked = path.map(|path| {
                let result = library_backup::inspect_library_archive(&path)
                    .map_err(|err| format!("{err:#}"));
                (path, result)
            });
            move |app: &mut WadlockApp| match checked {
                Some((path, Ok(summary))) => {
                    app.ui.modal = Some(ModalState::ImportLibrary {
                        path,
                        summary: Box::new(summary),
                    });
                }
                Some((_, Err(err))) => app.alert("Couldn't import library archive", err),
                None => {}
            }
        });
    }

    fn import_library_execute(&mut self, src: PathBuf) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        if self.jobs.is_some() {
            self.toast_info(
                "Wait for active background tasks to finish before importing a library.",
            );
            return;
        }
        self.save_now();
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Importing full library",
            false,
            move |progress, _cancel| {
                progress.set_stage("Validating archive and replacing library data");
                let result = library_backup::import_library_archive(&paths, &src)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_import_library(result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_import_library(&mut self, result: Result<(AppState, LibraryArchiveSummary), String>) {
        match result {
            Ok((state, summary)) => {
                self.state.replace(state);
                self.report_cache = None;
                self.pending_report = None;
                self.report_key_cache.clear();
                self.file_checks = FileCheckCache::default();
                self.file_check_worker = FileCheckWorker::new(self.ctx.clone());
                self.library_scan_cache = None;
                self.mods_changed_cache = None;
                self.map_view_heights = Arc::new(crate::views::MapLibraryRowHeights::default());
                self.profile_maps_cache = None;
                self.pending_artwork.clear();
                self.artwork_job = None;
                self.ini_cache = None;
                self.runtime_seen.clear();
                self.snapshot_entries_cache.clear();
                self.detail_snapshot = None;
                self.options_scope_cache = None;
                self.pending_artwork_choice_scans.clear();
                self.images.clear();
                self.prefetch_queue.clear();
                self.prefetch_attempted.clear();
                self.prefetch_started = false;
                self.state_revision = self.state_revision.wrapping_add(32);
                self.sync_file_watches();
                self.view = View::Library;
                self.engine_probe = None;
                self.start_engine_probe();
                self.dirty();
                self.save_now();
                self.toast_success(format!(
                    "Imported {} profile{} ({} files, {}) from the full library archive.",
                    summary.profile_count(),
                    if summary.profile_count() == 1 {
                        ""
                    } else {
                        "s"
                    },
                    summary.file_count,
                    util::human_size(summary.total_bytes)
                ));
            }
            Err(err) => self.toast_error(format!("Couldn't import full library: {err}")),
        }
    }

    // ── Diagnostics ────────────────────────────────────────────────────────

    pub(crate) fn diagnostics_text(&self) -> String {
        wadlock_core::diagnostics::build(&self.paths, &self.state)
    }

    pub(crate) fn copy_diagnostics(&mut self) {
        let report = self.diagnostics_text();
        self.ctx.copy_text(report);
        self.toast_info(
            "Copied diagnostics to the clipboard. Review profile titles and paths before sharing.",
        );
    }

    pub(crate) fn start_export_diagnostics_dialog(&mut self) {
        let report = self.diagnostics_text();
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title("Save WADlock diagnostics")
                .add_filter("Text file", &["txt"])
                .set_file_name("wadlock-diagnostics.txt")
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_extension(&path, "txt");
                    match std::fs::write(&path, report.as_bytes()) {
                        Ok(()) => app.toast_success(format!(
                            "Saved diagnostics to {}. Review paths and titles before sharing.",
                            path.display()
                        )),
                        Err(err) => {
                            app.toast_error(format!("Couldn't save diagnostics: {err:#}"));
                        }
                    }
                }
            }
        });
    }

    // ── Settings backup & restore ─────────────────────────────────────────

    pub(crate) fn start_backup_settings_dialog(&mut self) {
        let backup = match backup::create_backup(&self.state) {
            Ok(backup) => backup,
            Err(err) => {
                self.alert("Couldn't back up Global defaults", format!("{err:#}"));
                return;
            }
        };
        let file_name = backup::suggested_file_name();
        let summary = backup::settings_summary(&backup.settings);
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title("Back up Global defaults")
                .add_filter("WADlock Global defaults backup", &["json"])
                .set_file_name(file_name)
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_json_extension(&path);
                    match backup::write_backup(&path, &backup) {
                        Ok(()) => app.toast_success(format!(
                            "Backed up Global defaults ({summary}) to {}.",
                            path.display()
                        )),
                        Err(err) => {
                            app.alert("Couldn't save Global defaults backup", format!("{err:#}"));
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn start_restore_settings_dialog(&mut self) {
        self.start_dialog(|| {
            let path = rfd::FileDialog::new()
                .set_title("Restore Global defaults from a backup")
                .add_filter("WADlock Global defaults backup", &["json"])
                .pick_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    match backup::read_backup(&path) {
                        Ok(backup) => {
                            app.ui.modal = Some(ModalState::RestoreSettings {
                                backup: Box::new(backup),
                                path,
                            });
                        }
                        Err(err) => {
                            app.alert("Couldn't restore Global defaults", format!("{err:#}"));
                        }
                    }
                }
            }
        });
    }

    fn restore_settings_execute(&mut self, backup: SettingsBackup, path: PathBuf) {
        match backup::restore_backup(&mut self.state, &self.paths, &backup) {
            Ok(label) => {
                let file = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("backup");
                self.dirty();
                self.save_now();
                self.toast_success(format!("Restored {label} from {file}."));
            }
            Err(err) => {
                self.alert("Couldn't restore Global defaults", format!("{err:#}"));
            }
        }
    }

    pub(crate) fn start_delete_all_data(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Library) {
            return;
        }
        if !self.active_games.is_empty() {
            self.toast_error("Close your running game before deleting all WADlock data.");
            self.ui.modal = Some(ModalState::DeleteAllData { confirmed: true });
            return;
        }
        // Wait for any in-flight state write before deleting the config folder,
        // and stop all future autosaves while the app closes.
        let _ = self.state_writer.wait_idle();
        self.state_save_queued = false;
        self.dirty = false;
        self.suppress_save_on_exit = true;
        let paths = self.paths.clone();
        let profiles = self.state.profiles.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Deleting all WADlock data",
            false,
            move |_progress, _cancel| {
                let result = wadlock_core::cleanup::delete_all_data(&paths, &profiles)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_delete_all_data(result)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_delete_all_data(
        &mut self,
        result: Result<wadlock_core::cleanup::DataDeletionSummary, String>,
    ) {
        self.suppress_save_on_exit = true;
        self.dirty = false;
        self.close_after_alert = true;
        match result {
            Ok(_) => {
                self.ui.modal = Some(ModalState::Alert {
                    title: "WADlock data deleted".to_string(),
                    body: "All WADlock data was permanently deleted from this PC. WADlock will close now — start it again to set up a fresh library.".to_string(),
                });
            }
            Err(err) => {
                self.ui.modal = Some(ModalState::Alert {
                    title: "Couldn't delete all WADlock data".to_string(),
                    body: format!(
                        "{err}\n\nWADlock will close now. Check the folders under WADlock Settings → Storage & logs if anything remains."
                    ),
                });
            }
        }
    }

    pub(crate) fn delete_profile_execute(&mut self, profile_id: &str, delete_files: bool) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if let Err(err) = self.remove_profile_shortcuts(&profile) {
            self.alert(
                "Couldn't remove the profile's shortcut",
                format!("{err:#}\n\nThe profile was kept so nothing is left inconsistent."),
            );
            return;
        }
        if delete_files && let Err(err) = library::delete_profile_files(&self.paths, profile_id) {
            self.alert(
                "Couldn't delete profile files",
                format!(
                    "{err:#}\n\nThe profile was kept so you can retry. Its shortcuts were already removed."
                ),
            );
            return;
        }
        match library::delete_profile(&mut self.state, profile_id) {
            Ok(removed) => {
                if self
                    .state
                    .ui
                    .selected_profile
                    .as_deref()
                    .is_some_and(|id| id == profile_id)
                {
                    self.state.ui.selected_profile = None;
                }
                if let Some(draft) = &self.ui.draft
                    && draft.profile_id == profile_id
                {
                    self.ui.draft = None;
                }
                self.invalidate_report();
                self.pending_artwork.remove(profile_id);
                self.images.invalidate_profile(profile_id);
                compat::remove_cached_report(&self.paths, profile_id);
                self.dirty();
                self.save_now();
                self.view = View::Library;
                self.toast_info(format!(
                    "Deleted \u{201c}{}\u{201d}. {}",
                    removed.title,
                    if delete_files {
                        "Its profile folder and artwork were permanently deleted."
                    } else {
                        "Its saves folder and artwork were kept on disk."
                    }
                ));
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    // ── IWAD operations ────────────────────────────────────────────────────

    pub(crate) fn import_iwads_dialog(&mut self, from_onboarding: bool) {
        self.start_dialog(move || {
            let files = rfd::FileDialog::new()
                .set_title("Import game IWADs or standalone games")
                .add_filter(
                    "Game IWADs and standalone games (WAD, IPK3, IWAD)",
                    &["wad", "ipk3", "iwad"],
                )
                .pick_files();
            move |app: &mut WadlockApp| {
                if let Some(files) = files {
                    app.import_iwad_paths(files, from_onboarding);
                }
            }
        });
    }

    pub(crate) fn import_iwad_paths(&mut self, files: Vec<PathBuf>, from_onboarding: bool) {
        if files.is_empty() || !self.can_start_job(JobLane::Library) {
            return;
        }
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let handle = jobs::spawn_job(
            &ctx,
            "Inspecting game IWADs",
            false,
            move |progress, _cancel| {
                let total = files.len();
                let results: Vec<(PathBuf, Result<Iwad, String>)> = files
                    .into_iter()
                    .enumerate()
                    .map(|(index, file)| {
                        let name = file
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("file");
                        progress.set_stage(format!(
                            "Inspecting {} of {}: {}",
                            index + 1,
                            total,
                            name
                        ));
                        let result =
                            library::prepare_iwad(&paths, &file, IwadSource::Imported, None, None)
                                .map_err(|err| format!("{err:#}"));
                        (file, result)
                    })
                    .collect();
                move |app: &mut WadlockApp| app.finish_imported_iwads(results, from_onboarding)
            },
        );
        self.jobs.start(JobLane::Library, handle);
    }

    fn finish_imported_iwads(
        &mut self,
        results: Vec<(PathBuf, Result<Iwad, String>)>,
        from_onboarding: bool,
    ) {
        let mut added: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut first_id: Option<String> = None;
        for (file, result) in results {
            match result {
                Ok(iwad) => {
                    let name = iwad.name.clone();
                    let id = iwad.id.clone();
                    match library::add_prepared_iwad(&mut self.state, iwad) {
                        Ok(()) => {
                            if first_id.is_none() {
                                first_id = Some(id);
                            }
                            added.push(name);
                        }
                        Err(err) => errors.push(format!("{}: {err}", file.display())),
                    }
                }
                Err(err) => errors.push(format!("{}: {err}", file.display())),
            }
        }
        if !added.is_empty() {
            self.dirty();
            self.save_now();
            self.toast_success(format!(
                "Added {} game IWAD{}: {}",
                added.len(),
                if added.len() == 1 { "" } else { "s" },
                added.join(", ")
            ));
            if from_onboarding && !self.state.first_run_complete {
                let title = self.state.iwads.first().map(|w| w.name.clone());
                let id = first_id.or_else(|| self.state.iwads.first().map(|w| w.id.clone()));
                self.prepare_profile_draft(id.as_deref(), title, None);
                self.ui.onboarding.step = OnboardingStep::Profile;
            }
        }
        if !errors.is_empty() {
            self.alert(
                "Some files aren't usable game IWADs",
                format!(
                    "{}\n\nA game IWAD is the core game file, such as freedoom2.wad, doom2.wad, doom.wad, heretic.wad or hexen.wad, or a standalone .ipk3/.iwad game with an IWADINFO lump such as Blade of Agony or Hedon. Mods and PWADs are added to a profile's loadout instead.",
                    errors.join("\n")
                ),
            );
        }
    }

    pub(crate) fn remove_iwad_execute(&mut self, iwad_id: &str) {
        match library::remove_iwad(&mut self.state, iwad_id) {
            Ok(()) => {
                self.dirty();
                self.save_now();
                self.toast_info("Game IWAD removed from the library.");
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    // ── Create profile flow ────────────────────────────────────────────────

    pub(crate) fn prepare_profile_draft(
        &mut self,
        iwad_id: Option<&str>,
        title: Option<String>,
        description: Option<String>,
    ) {
        let selected = iwad_id
            .map(str::to_string)
            .filter(|id| self.state.iwad(id).is_some())
            .or_else(|| {
                self.state
                    .ui
                    .selected_profile
                    .as_deref()
                    .and_then(|pid| self.state.profile(pid))
                    .and_then(|p| p.iwad_id.clone())
            })
            .or_else(|| self.state.iwads.first().map(|w| w.id.clone()));
        let iwad = selected
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .cloned();
        let title = title
            .or_else(|| iwad.as_ref().map(|w| w.name.clone()))
            .unwrap_or_default();
        let description = description.unwrap_or_else(|| {
            iwad.as_ref()
                .map(|w| format!("{} running on UZDoom.", w.name))
                .unwrap_or_default()
        });
        self.ui.create = CreateDraft {
            title,
            description,
            iwad_id: selected,
            mods: Vec::new(),
            bundle_warnings: Vec::new(),
            bundle: None,
            error: None,
        };
    }

    pub(crate) fn handle_create_draft(&mut self) {
        if self.ui.create.iwad_id.is_none()
            && let Some(first) = self.state.iwads.first()
        {
            self.ui.create.iwad_id = Some(first.id.clone());
        }
    }

    /// Pick a profile bundle and preload its configuration and loadout into the
    /// New profile draft. Matching local files are prefilled; the user can
    /// adjust the IWAD/mod list before creating the profile.
    pub(crate) fn start_new_profile_from_bundle_dialog(&mut self) {
        self.start_dialog(|| {
            let path = rfd::FileDialog::new()
                .set_title("Load a profile bundle for a new profile")
                .add_filter("WADlock profile bundle", &["json"])
                .pick_file();
            move |app: &mut WadlockApp| {
                let Some(path) = path else {
                    return;
                };
                match backup::read_profile_bundle(&path) {
                    Ok(bundle) => app.apply_bundle_to_create_draft(bundle, &path),
                    Err(err) => {
                        app.toast_error(format!("Couldn't load profile bundle: {err:#}"));
                    }
                }
            }
        });
    }

    fn apply_bundle_to_create_draft(&mut self, bundle: backup::ProfileBundle, path: &Path) {
        self.prepare_profile_draft(None, None, None);
        if !bundle.source_title.trim().is_empty() {
            self.ui.create.title = util::truncate_chars(bundle.source_title.trim(), 80);
        }
        if !bundle.description.trim().is_empty() {
            self.ui.create.description = util::truncate_chars(bundle.description.trim(), 600);
        }
        if let Some(loadout) = bundle.loadout.as_ref() {
            let resolved = backup::resolve_bundle_loadout(&self.state, loadout);
            if let Some(iwad_id) = resolved.iwad_id {
                self.ui.create.iwad_id = Some(iwad_id);
            }
            self.ui.create.mods = resolved.mods;
            if let Some(missing_iwad) = resolved.iwad_missing {
                self.ui.create.bundle_warnings.push(format!(
                    "Game IWAD \u{201c}{missing_iwad}\u{201d} wasn't found in this library. Choose one below."
                ));
            }
            if !resolved.missing_mods.is_empty() {
                let count = resolved.missing_mods.len();
                self.ui.create.bundle_warnings.push(format!(
                    "{count} mod file{} from the bundle {} found here and {} kept in the list for relinking.",
                    if count == 1 { "" } else { "s" },
                    if count == 1 { "wasn't" } else { "weren't" },
                    if count == 1 { "is" } else { "are" }
                ));
            }
        }
        self.ui.create.bundle = Some(Box::new(bundle));
        self.ui.create.error = None;
        self.go(View::Create);
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("profile bundle");
        self.toast_info(format!(
            "Loaded {file}. Review the prefilled loadout, then Create profile to apply the bundle."
        ));
    }

    /// Create the profile described by `ui.create`. Returns true on success.
    pub(crate) fn submit_create(&mut self) -> bool {
        let draft = self.ui.create.clone();
        let Some(iwad_id) = draft.iwad_id.clone() else {
            self.ui.create.error = Some(
                "Choose a game IWAD first, or install Freedoom from Engine & IWADs.".to_string(),
            );
            return false;
        };
        if draft.title.trim().is_empty() {
            self.ui.create.error = Some("Give the profile a title.".to_string());
            return false;
        }
        let enabled_paths: Vec<PathBuf> = draft
            .mods
            .iter()
            .filter(|entry| entry.enabled && entry.path.is_file())
            .map(|entry| entry.path.clone())
            .collect();
        let result = library::create_profile(
            &mut self.state,
            &self.paths,
            Some(&draft.title),
            Some(&draft.description),
            &iwad_id,
            &enabled_paths,
            ProfileSource::Custom,
        );
        match result {
            Ok(profile) => {
                let id = profile.id.clone();
                let title = profile.title.clone();
                let prepared_by_path: HashMap<PathBuf, ModEntry> = profile
                    .mods
                    .iter()
                    .cloned()
                    .map(|entry| (entry.path.clone(), entry))
                    .collect();
                let mut final_mods = Vec::with_capacity(draft.mods.len());
                for entry in &draft.mods {
                    if entry.enabled
                        && entry.path.is_file()
                        && let Some(mut prepared) = prepared_by_path.get(&entry.path).cloned()
                    {
                        prepared.enabled = true;
                        prepared.title = entry.title.clone();
                        prepared.note = entry.note.clone();
                        final_mods.push(prepared);
                    } else {
                        final_mods.push(entry.clone());
                    }
                }
                if final_mods != profile.mods {
                    if let Some(current) = self.state.profile_mut(&id) {
                        current.mods = final_mods;
                        current.touch();
                    }
                    library::populate_mod_library(&mut self.state);
                }
                let mut desktop_error: Option<String> = None;
                if let Some(bundle) = draft.bundle.as_deref() {
                    let desktop_pref = bundle.desktop_enabled;
                    if let Err(err) = backup::apply_profile_bundle_without_loadout(
                        &mut self.state,
                        &self.paths,
                        &id,
                        bundle,
                    ) {
                        let _ = library::delete_profile(&mut self.state, &id);
                        self.ui.create.error =
                            Some(format!("Couldn't apply the profile bundle: {err:#}"));
                        return false;
                    }
                    if desktop_pref && let Err(err) = self.refresh_desktop_entry(&id) {
                        desktop_error = Some(format!("{err:#}"));
                    }
                }
                let imported = draft.bundle.is_some();
                self.state.first_run_complete = true;
                self.state.ui.selected_profile = Some(id.clone());
                self.ui.create = CreateDraft::default();
                self.ui.draft = None;
                self.ui.detail_tab = DetailTab::Loadout;
                self.ui.onboarding.step = OnboardingStep::Welcome;
                self.invalidate_report();
                self.sync_file_watches();
                self.view = View::Profile(id);
                self.dirty();
                self.save_now();
                self.toast_success(if imported {
                    format!(
                        "Created \u{201c}{title}\u{201d} and applied the profile bundle configuration and loadout. Banner, background and icon were generated automatically."
                    )
                } else {
                    format!(
                        "Created \u{201c}{title}\u{201d}. Banner, background and icon were generated automatically."
                    )
                });
                if let Some(err) = desktop_error {
                    self.alert(
                        format!(
                            "Bundle applied — {} not created",
                            if cfg!(windows) {
                                "Start Menu shortcut"
                            } else {
                                "desktop shortcut"
                            }
                        ),
                        format!(
                            "{err}\n\nYou can create the shortcut later from the profile's Launch & desktop tab."
                        ),
                    );
                }
                true
            }
            Err(err) => {
                self.ui.create.error = Some(format!("{err:#}"));
                false
            }
        }
    }

    // ── Onboarding ─────────────────────────────────────────────────────────

    pub(crate) fn skip_onboarding(&mut self) {
        self.commit_draft_if_dirty();
        self.state.first_run_complete = true;
        self.dirty();
        self.save_now();
        self.view = View::Library;
    }

    // ── Background jobs ────────────────────────────────────────────────────

    /// True while an engine/install task is running. Engine cards use this to
    /// disable overlapping actions; unrelated jobs run in other lanes.
    pub(crate) fn job_active(&self) -> bool {
        self.jobs.lane_active(JobLane::Engine)
    }

    fn can_start_job(&mut self, lane: JobLane) -> bool {
        if self.jobs.lane_active(lane) {
            self.toast_info(format!(
                "Another {} task is already running. Wait for it to finish first.",
                lane.label()
            ));
            false
        } else {
            true
        }
    }

    /// Open a native file dialog on a worker thread so the window event loop
    /// keeps running while the dialog is open.
    pub(crate) fn start_dialog<W, A>(&mut self, work: W)
    where
        W: FnOnce() -> A + Send + 'static,
        A: FnOnce(&mut WadlockApp) + Send + 'static,
    {
        if self.dialog.is_some() {
            self.toast_info("A file dialog is already open. Finish it first.");
            return;
        }
        self.dialog = Some(dialogs::spawn_dialog(&self.ctx, work));
    }

    fn poll_dialog(&mut self) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        match dialog.poll() {
            DialogPoll::Pending => {}
            DialogPoll::Done(apply) => {
                self.dialog = None;
                apply(self);
            }
            DialogPoll::Lost => {
                self.dialog = None;
                self.toast_error("The file dialog closed unexpectedly. Try again.");
            }
        }
    }

    fn poll_jobs(&mut self) {
        let mut still_running = Vec::new();
        let mut finished = Vec::new();
        for job in self.jobs.take() {
            match job.handle.poll() {
                JobPoll::Pending => still_running.push(job),
                JobPoll::Done(apply) => finished.push(apply),
                JobPoll::Lost => {
                    if job.lane == JobLane::Artwork {
                        self.pending_artwork_choice_scans.clear();
                    }
                    if job.handle.label == WADLOCK_UPDATE_JOB_LABEL {
                        self.wadlock_update_checking = false;
                        self.wadlock_update_error = Some(
                            "The WADlock update check stopped unexpectedly. Try again.".to_string(),
                        );
                    }
                    if job.handle.label == UPDATE_INSTALL_JOB_LABEL {
                        self.update_install_error =
                            Some("The WADlock update stopped unexpectedly. Try again.".to_string());
                    }
                    self.toast_error(format!(
                        "The {} task stopped unexpectedly. Try again.",
                        job.handle.label
                    ));
                }
            }
        }
        self.jobs.extend(still_running);
        for apply in finished {
            apply(self);
        }
    }

    /// The cached WADlock update, if it is still newer than this build (for
    /// example after self-updating from a release).
    pub(crate) fn available_wadlock_update(&self) -> Option<&WadlockUpdateInfo> {
        self.state
            .wadlock_update_cache
            .latest
            .as_ref()
            .filter(|update| {
                updates::is_trusted_release_url(&update.html_url)
                    && updates::is_newer_version(&update.version, env!("CARGO_PKG_VERSION"))
                    && self.update_installed.as_deref() != Some(update.version.as_str())
            })
    }

    pub(crate) fn update_install_in_progress(&self) -> bool {
        self.jobs.lane_active(JobLane::Update)
    }

    pub(crate) fn start_update_install(&mut self, ctx: &egui::Context, version: &str) {
        if !self.can_start_job(JobLane::Update) {
            return;
        }
        let Some(update) = self.available_wadlock_update().cloned() else {
            self.toast_error(
                "That WADlock update is no longer available. Check for updates again.",
            );
            return;
        };
        if update.version != version {
            self.toast_error(
                "The available WADlock update changed. Check for updates again before installing.",
            );
            return;
        }
        let install = self.install_kind.clone();
        if install.package().is_none() {
            self.toast_error(install.explanation());
            return;
        }
        let paths = self.paths.clone();
        self.update_install_error = None;
        let handle = jobs::spawn_job(
            ctx,
            UPDATE_INSTALL_JOB_LABEL,
            true,
            move |progress, cancel| {
                progress.set_stage("Downloading and verifying the update from GitHub");
                let mut report = |done, total| progress.set(done, total);
                let cancelled = || cancel.load(Ordering::Relaxed);
                let result =
                    updater::install_update(&paths, &install, &update, &mut report, &cancelled)
                        .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_update_install(result)
            },
        );
        self.jobs.start(JobLane::Update, handle);
    }

    fn finish_update_install(&mut self, result: Result<updater::InstallOutcome, String>) {
        match result {
            Ok(updater::InstallOutcome::RestartRequired { version, .. }) => {
                self.update_installed = Some(version.clone());
                self.update_install_error = None;
                self.toast_success(format!(
                    "WADlock {version} is installed. Close and reopen WADlock to use it."
                ));
            }
            Ok(updater::InstallOutcome::Restarting { version, package }) => {
                self.update_installed = Some(version.clone());
                self.update_install_error = None;
                self.dirty();
                self.save_now();
                self.toast_info(match package {
                    wadlock_core::updates::UpdatePackage::AppImage
                    | wadlock_core::updates::UpdatePackage::LinuxTarGz => {
                        format!("WADlock {version} is installed. Restarting now.")
                    }
                    wadlock_core::updates::UpdatePackage::WindowsZip
                    | wadlock_core::updates::UpdatePackage::WindowsMsi => {
                        format!("WADlock {version} will finish installing and restart now.")
                    }
                });
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(err) => {
                if err.contains("Download cancelled") {
                    self.toast_info("Update download cancelled.");
                } else {
                    self.update_install_error = Some(err.clone());
                    self.toast_error(format!("Couldn't install the WADlock update: {err}"));
                }
            }
        }
    }

    pub(crate) fn maybe_check_wadlock_update(&mut self, ctx: &egui::Context) {
        if self.wadlock_update_checked && !self.wadlock_update_check_requested {
            return;
        }
        if self.jobs.lane_active(JobLane::Network) {
            return;
        }
        let requested = self.wadlock_update_check_requested;
        if !requested {
            if !self.state.ui.wadlock_update_check {
                self.wadlock_update_checked = true;
                return;
            }
            let now = util::now_unix();
            if let Some(last) = self.state.wadlock_update_cache.last_checked
                && now.saturating_sub(last) < RELEASE_CHECK_TTL_SECS
            {
                self.wadlock_update_checked = true;
                return;
            }
        }
        self.wadlock_update_check_requested = false;
        self.wadlock_update_checked = true;
        self.start_wadlock_update_check(ctx);
    }

    pub(crate) fn request_wadlock_update_check(&mut self, ctx: &egui::Context) {
        if self.jobs.lane_active(JobLane::Network) {
            self.toast_info("Another network check is already running. Try again in a moment.");
            return;
        }
        self.wadlock_update_check_requested = true;
        self.maybe_check_wadlock_update(ctx);
    }

    pub(crate) fn set_wadlock_update_auto(&mut self, enabled: bool, ctx: &egui::Context) {
        self.state.ui.wadlock_update_check = enabled;
        self.wadlock_update_error = None;
        self.wadlock_update_checked = false;
        self.wadlock_update_check_requested = false;
        self.dirty();
        if enabled {
            self.maybe_check_wadlock_update(ctx);
        }
    }

    pub(crate) fn set_wadlock_update_channel(
        &mut self,
        channel: UpdateChannel,
        ctx: &egui::Context,
    ) {
        if self.state.ui.wadlock_update_channel == channel {
            return;
        }
        self.state.ui.wadlock_update_channel = channel;
        self.state.wadlock_update_cache = Default::default();
        self.wadlock_update_error = None;
        self.wadlock_update_checked = false;
        self.wadlock_update_check_requested = true;
        self.dirty();
        self.maybe_check_wadlock_update(ctx);
    }

    fn start_wadlock_update_check(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Network) {
            return;
        }
        self.wadlock_update_checking = true;
        self.wadlock_update_error = None;
        let channel = self.state.ui.wadlock_update_channel;
        let current = env!("CARGO_PKG_VERSION").to_string();
        let handle = jobs::spawn_silent_job(
            ctx,
            WADLOCK_UPDATE_JOB_LABEL,
            false,
            move |progress, _cancel| {
                progress.set_stage("Contacting GitHub");
                let result = updates::fetch_wadlock_releases()
                    .map(|releases| updates::select_update(&current, &releases, channel))
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_wadlock_update_check(channel, result)
            },
        );
        self.jobs.start(JobLane::Network, handle);
    }

    fn finish_wadlock_update_check(
        &mut self,
        channel: UpdateChannel,
        result: Result<Option<WadlockUpdateInfo>, String>,
    ) {
        self.wadlock_update_checking = false;
        if self.state.ui.wadlock_update_channel != channel {
            // The user switched channels while this check was in flight; the
            // requested check for the new channel runs next.
            return;
        }
        match result {
            Ok(latest) => {
                self.wadlock_update_error = None;
                self.state.wadlock_update_cache.last_checked = Some(util::now_unix());
                self.state.wadlock_update_cache.latest = latest;
                self.dirty();
            }
            Err(err) => {
                self.wadlock_update_error = Some(err);
            }
        }
    }

    /// Kick off the GitHub release check when the user allows automatic
    /// checks and no fresh cached version exists.
    pub(crate) fn maybe_check_release(&mut self, ctx: &egui::Context) {
        if self.release_checked || self.jobs.lane_active(JobLane::Network) {
            return;
        }
        if !self.state.engine.auto_update_check {
            self.release_checked = true;
            return;
        }
        let now = util::now_unix();
        if let Some(last) = self.state.engine.last_update_check
            && now.saturating_sub(last) < RELEASE_CHECK_TTL_SECS
            && self.state.engine.latest_uzdoom_version.is_some()
        {
            self.release_checked = true;
            return;
        }
        self.start_release_check(ctx);
    }

    pub(crate) fn start_release_check(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Network) {
            return;
        }
        self.release_checked = false;
        self.release_error = None;
        let handle = jobs::spawn_job(
            ctx,
            "Checking for the latest UZDoom",
            false,
            |progress, _cancel| {
                progress.set_stage("Contacting GitHub");
                let result = download::fetch_latest_uzdoom().map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_release_check(result)
            },
        );
        self.jobs.start(JobLane::Network, handle);
    }

    fn finish_release_check(&mut self, result: Result<UzdoomRelease, String>) {
        self.release_checked = true;
        match result {
            Ok(release) => {
                self.state.engine.latest_uzdoom_version = Some(release.version());
                self.release = Some(release);
                self.release_error = None;
                self.state.engine.last_update_check = Some(util::now_unix());
                self.dirty();
            }
            Err(err) => {
                self.release_error = Some(err);
            }
        }
    }

    pub(crate) fn maybe_refresh_freedoom_catalog(&mut self, ctx: &egui::Context) {
        if !self.freedoom_refreshed && !self.jobs.lane_active(JobLane::Network) {
            self.start_freedoom_catalog_refresh(ctx);
        }
    }

    pub(crate) fn start_freedoom_catalog_refresh(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Network) {
            return;
        }
        let handle = jobs::spawn_job(
            ctx,
            "Refreshing the Freedoom catalogue",
            false,
            |progress, _cancel| {
                progress.set_stage("Contacting the Freedoom project");
                let result = download::fetch_freedoom_catalog().map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_freedoom_catalog(result)
            },
        );
        self.jobs.start(JobLane::Network, handle);
    }

    fn finish_freedoom_catalog(&mut self, result: Result<Vec<FreedoomWad>, String>) {
        self.freedoom_refreshed = true;
        match result {
            Ok(list) => {
                self.freedoom = list;
                self.freedoom_error = None;
            }
            Err(err) => {
                self.freedoom_error = Some(err);
            }
        }
    }

    pub(crate) fn start_flatpak_install(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let id = self.state.engine.flatpak_id.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Installing UZDoom from Flathub",
            false,
            move |progress, _cancel| {
                progress.set_stage("Installing UZDoom from Flathub (this can take a few minutes)");
                let result = engine::install_flatpak(&id).map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_flatpak(result, false)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    pub(crate) fn start_flatpak_update(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let id = self.state.engine.flatpak_id.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Updating the UZDoom Flatpak",
            false,
            move |progress, _cancel| {
                progress.set_stage("Asking Flathub for updates");
                let result = engine::update_flatpak(&id).map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_flatpak(result, true)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_flatpak(&mut self, result: Result<String, String>, was_update: bool) {
        match result {
            Ok(log) => {
                self.last_engine_log = Some(log);
                self.state.engine.kind = EngineKind::Flatpak;
                self.refresh_engine();
                self.dirty();
                self.save_now();
                if was_update {
                    self.toast_success("UZDoom Flatpak update finished.");
                } else {
                    self.toast_success("UZDoom Flatpak installed and selected as your engine.");
                }
                self.after_engine_job(true);
            }
            Err(err) => {
                self.toast_error(if was_update {
                    format!("Couldn't update the UZDoom Flatpak: {err}")
                } else {
                    format!("Couldn't install UZDoom from Flathub: {err}")
                });
                self.after_engine_job(false);
            }
        }
    }

    pub(crate) fn start_appimage_download(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let paths = self.paths.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Downloading UZDoom AppImage",
            true,
            move |progress, cancel| {
                let is_cancelled = || cancel.load(Ordering::Relaxed);
                let result = (|| -> Result<(PathBuf, String), String> {
                    progress.set_stage("Checking the latest UZDoom release on GitHub");
                    let release =
                        download::fetch_latest_uzdoom().map_err(|err| format!("{err:#}"))?;
                    let asset = download::linux_appimage_asset(&release).ok_or_else(|| {
                        "The latest UZDoom release has no Linux x86_64 AppImage.".to_string()
                    })?;
                    if asset.sha256().is_none() {
                        return Err("GitHub published no SHA-256 digest for this AppImage, so WADlock refuses to download and run it.".to_string());
                    }
                    let version = release.version();
                    progress.set_stage(format!("Downloading UZDoom {version} AppImage"));
                    let path = download::install_uzdoom_appimage(
                        &paths,
                        &release,
                        asset,
                        &mut |done, total| progress.set(done, total),
                        &is_cancelled,
                    )
                    .map_err(|err| format!("{err:#}"))?;
                    Ok((path, version))
                })();
                move |app: &mut WadlockApp| app.finish_appimage(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_appimage(&mut self, result: Result<(PathBuf, String), String>) {
        match result {
            Ok((path, version)) => {
                self.state.engine.appimage_path = Some(path);
                self.state.engine.appimage_version = Some(version.clone());
                self.state.engine.kind = EngineKind::AppImage;
                self.refresh_engine();
                self.dirty();
                self.save_now();
                self.toast_success(format!(
                    "UZDoom {version} AppImage downloaded, checksum verified and selected as your engine."
                ));
                self.after_engine_job(true);
            }
            Err(err) => {
                if err.to_ascii_lowercase().contains("cancel") {
                    self.toast_info("Download cancelled. Nothing was installed.");
                } else {
                    self.toast_error(format!("Couldn't download the UZDoom AppImage: {err}"));
                }
                self.after_engine_job(false);
            }
        }
    }

    pub(crate) fn start_windows_download(&mut self, ctx: &egui::Context) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let paths = self.paths.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Downloading UZDoom for Windows",
            true,
            move |progress, cancel| {
                let is_cancelled = || cancel.load(Ordering::Relaxed);
                let result = (|| -> Result<(PathBuf, String), String> {
                    progress.set_stage("Checking the latest UZDoom release on GitHub");
                    let release =
                        download::fetch_latest_uzdoom().map_err(|err| format!("{err:#}"))?;
                    let asset = download::windows_zip_asset(&release).ok_or_else(|| {
                        "The latest UZDoom release has no Windows x86_64 zip.".to_string()
                    })?;
                    if asset.sha256().is_none() {
                        return Err("GitHub published no SHA-256 digest for this Windows build, so WADlock refuses to download and extract it.".to_string());
                    }
                    let version = release.version();
                    progress.set_stage(format!(
                        "Downloading and extracting UZDoom {version} for Windows"
                    ));
                    let path = download::install_uzdoom_windows_zip(
                        &paths,
                        &release,
                        asset,
                        &mut |done, total| progress.set(done, total),
                        &is_cancelled,
                    )
                    .map_err(|err| format!("{err:#}"))?;
                    Ok((path, version))
                })();
                move |app: &mut WadlockApp| app.finish_windows_download(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_windows_download(&mut self, result: Result<(PathBuf, String), String>) {
        match result {
            Ok((path, version)) => {
                if let Some(old) = self.state.engine.windows_path.clone()
                    && old != path
                    && let Err(err) = download::uninstall_uzdoom_windows(&self.paths, &old)
                {
                    eprintln!(
                        "WADlock: couldn't remove the previous Windows engine build: {err:#}"
                    );
                }
                self.state.engine.windows_path = Some(path);
                self.state.engine.windows_version = Some(version.clone());
                self.state.engine.kind = EngineKind::WindowsZip;
                self.refresh_engine();
                self.dirty();
                self.save_now();
                self.toast_success(format!(
                    "UZDoom {version} for Windows downloaded, checksum verified, extracted and selected as your engine."
                ));
                self.after_engine_job(true);
            }
            Err(err) => {
                if err.to_ascii_lowercase().contains("cancel") {
                    self.toast_info("Download cancelled. Nothing was installed.");
                } else {
                    self.toast_error(format!("Couldn't download the Windows UZDoom build: {err}"));
                }
                self.after_engine_job(false);
            }
        }
    }

    pub(crate) fn start_windows_uninstall(&mut self, path: &Path) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let paths = self.paths.clone();
        let path = path.to_path_buf();
        let handle = jobs::spawn_job(
            &self.ctx,
            "Uninstalling the UZDoom Windows build",
            false,
            move |progress, _cancel| {
                progress.set_stage("Removing WADlock's extracted UZDoom Windows build");
                let result = download::uninstall_uzdoom_windows(&paths, &path)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_windows_uninstall(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_windows_uninstall(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                let was_selected = self.state.engine.kind == EngineKind::WindowsZip;
                self.state.engine.windows_path = None;
                self.state.engine.windows_version = None;
                if was_selected {
                    self.state.engine.kind = EngineKind::Auto;
                }
                self.refresh_engine();
                self.dirty();
                self.save_now();
                self.toast_success(if was_selected {
                    "Official Windows build uninstalled. Engine strategy is now Auto; profiles, saves and library data stay untouched."
                } else {
                    "Official Windows build uninstalled. Profiles, saves and library data stay untouched."
                });
            }
            Err(err) => self.toast_error(format!(
                "Couldn't uninstall the UZDoom Windows build: {err}"
            )),
        }
    }

    /// When onboarding is on its engine step, a successful install moves on.
    pub(crate) fn start_flatpak_reset(&mut self, id: &str) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let id = id.to_owned();
        let managed_file = self.paths.flatpak_overrides_file();
        let handle = jobs::spawn_job(
            &self.ctx,
            "Resetting UZDoom Flatpak access",
            false,
            move |progress, _cancel| {
                progress.set_stage("Resetting sandbox access for UZDoom");
                let result = engine::flatpak_reset_overrides(&id, &managed_file)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_flatpak_reset(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_flatpak_reset(&mut self, result: Result<String, String>) {
        match result {
            Ok(_) => self.toast_success(
                "Flatpak sandbox access reset. The next launch grants only the paths it needs.",
            ),
            Err(err) => self.toast_error(format!("Couldn't reset Flatpak access: {err}")),
        }
    }

    pub(crate) fn start_flatpak_uninstall(&mut self, id: &str) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let id = id.to_owned();
        let handle = jobs::spawn_job(
            &self.ctx,
            "Uninstalling UZDoom Flatpak",
            false,
            move |progress, _cancel| {
                progress.set_stage(format!("Uninstalling the per-user Flatpak {id}"));
                let result = engine::uninstall_flatpak(&id).map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_flatpak_uninstall(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_flatpak_uninstall(&mut self, result: Result<String, String>) {
        match result {
            Ok(log) => {
                self.last_engine_log = Some(log);
                let was_selected = self.state.engine.kind == EngineKind::Flatpak;
                if was_selected {
                    self.state.engine.kind = EngineKind::Auto;
                }
                self.refresh_engine();
                self.dirty();
                self.save_now();
                self.toast_success(if was_selected {
                    "UZDoom Flatpak uninstalled. Engine strategy is now Auto; profiles, saves and library data stay untouched."
                } else {
                    "UZDoom Flatpak uninstalled. Profiles, saves and library data stay untouched."
                });
            }
            Err(err) => self.toast_error(format!("Couldn't uninstall the UZDoom Flatpak: {err}")),
        }
    }

    pub(crate) fn start_appimage_uninstall(&mut self, path: &Path) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let paths = self.paths.clone();
        let path = path.to_path_buf();
        let handle = jobs::spawn_job(
            &self.ctx,
            "Uninstalling UZDoom AppImage",
            false,
            move |progress, _cancel| {
                progress.set_stage("Removing the downloaded UZDoom AppImage");
                let result = download::uninstall_uzdoom_appimage(&paths, &path)
                    .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_appimage_uninstall(result)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_appimage_uninstall(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                let was_selected = self.state.engine.kind == EngineKind::AppImage;
                self.state.engine.appimage_path = None;
                self.state.engine.appimage_version = None;
                if was_selected {
                    self.state.engine.kind = EngineKind::Auto;
                }
                self.refresh_engine();
                self.dirty();
                self.save_now();
                self.toast_success(if was_selected {
                    "UZDoom AppImage uninstalled. Engine strategy is now Auto; profiles, saves and library data stay untouched."
                } else {
                    "UZDoom AppImage uninstalled. Profiles, saves and library data stay untouched."
                });
            }
            Err(err) => self.toast_error(format!("Couldn't uninstall the UZDoom AppImage: {err}")),
        }
    }

    fn after_engine_job(&mut self, success: bool) {
        if success
            && !self.state.first_run_complete
            && self.ui.onboarding.step == OnboardingStep::Engine
        {
            self.ui.onboarding.step = OnboardingStep::Display;
        }
    }

    pub(crate) fn start_freedoom_install(&mut self, ctx: &egui::Context, wad: FreedoomWad) {
        if !self.can_start_job(JobLane::Engine) {
            return;
        }
        let paths = self.paths.clone();
        let name = wad.name.clone();
        let version = wad.version.clone();
        let handle = jobs::spawn_job(
            ctx,
            &format!("Downloading {}", wad.name),
            true,
            move |progress, cancel| {
                let is_cancelled = || cancel.load(Ordering::Relaxed);
                progress.set_stage(format!("Downloading {} {}", wad.name, wad.version));
                let result = download::install_freedoom(
                    &paths,
                    &wad,
                    &mut |done, total| progress.set(done, total),
                    &is_cancelled,
                )
                .map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_freedoom_install(result, name, version)
            },
        );
        self.jobs.start(JobLane::Engine, handle);
    }

    fn finish_freedoom_install(
        &mut self,
        result: Result<PathBuf, String>,
        name: String,
        version: String,
    ) {
        match result {
            Ok(path) => {
                let existing = self
                    .state
                    .iwads
                    .iter()
                    .find(|w| w.path == path || w.name == name)
                    .map(|w| w.id.clone());
                let added: Result<String, String> = if let Some(id) = existing {
                    let _ = library::regenerate_iwad_art(&mut self.state, &self.paths, &id);
                    self.images.refresh_iwad(&id);
                    Ok(id)
                } else {
                    library::add_iwad(
                        &mut self.state,
                        &self.paths,
                        &path,
                        IwadSource::Freedoom,
                        Some(&name),
                        Some(&version),
                    )
                    .map(|iwad| iwad.id)
                    .map_err(|err| format!("{err:#}"))
                };
                match added {
                    Ok(iwad_id) => {
                        self.dirty();
                        self.save_now();
                        self.toast_success(format!(
                            "Installed {name} {version} and verified its checksum."
                        ));
                        if !self.state.first_run_complete
                            && self.ui.onboarding.step == OnboardingStep::GameWad
                        {
                            self.prepare_profile_draft(
                                Some(&iwad_id),
                                Some(name.clone()),
                                Some(format!("{name} running on UZDoom.")),
                            );
                            self.ui.onboarding.step = OnboardingStep::Profile;
                        }
                    }
                    Err(err) => self.toast_error(format!("Couldn't register {name}: {err}")),
                }
            }
            Err(err) => {
                if err.to_ascii_lowercase().contains("cancel") {
                    self.toast_info("Download cancelled. Nothing was installed.");
                } else {
                    self.toast_error(format!("Couldn't download {name}: {err}"));
                }
            }
        }
    }

    pub(crate) fn cancel_job(&mut self, lane: JobLane) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.lane == lane) {
            job.handle.request_cancel();
        }
    }

    /// Background artwork path + seed for the active hero profile (last played
    /// profile, then selected profile, then the first one in the active sort
    /// order) without cloning all profiles. Falls back to the banner artwork
    /// for legacy profiles without a background file.
    pub(crate) fn detail_profile_snapshot(&mut self, profile_id: &str) -> Option<Arc<Profile>> {
        let revision = self.state_revision;
        let matches = matches!(
            &self.detail_snapshot,
            Some((id, rev, _)) if id == profile_id && *rev == revision
        );
        if !matches {
            let profile = self.state.profile(profile_id)?.clone();
            self.detail_snapshot = Some((profile_id.to_owned(), revision, Arc::new(profile)));
        }
        self.detail_snapshot
            .as_ref()
            .map(|(_, _, profile)| Arc::clone(profile))
    }

    pub(crate) fn hero_banner(&self) -> Option<(Option<PathBuf>, String)> {
        let played =
            latest_played_index(&self.state.profiles).map(|index| &self.state.profiles[index]);
        let selected = self
            .state
            .ui
            .selected_profile
            .as_deref()
            .and_then(|id| self.state.profile(id));
        let profile = played.or(selected).or_else(|| {
            self.state
                .profiles
                .iter()
                .min_by(|a, b| compare_profiles(a, b, self.state.ui.sort))
        })?;
        Some((
            profile
                .background
                .clone()
                .or_else(|| profile.banner.clone()),
            profile.id.clone(),
        ))
    }

    /// Refresh artwork rendered by an older WADlock layout (for example the
    /// old 16:9 blurred-edge banners) once per profile. Runs as a background
    /// Artwork-lane job on normal startup; this synchronous variant is kept for
    /// deterministic screenshot captures.
    pub(crate) fn ensure_current_artwork_sync(&mut self) {
        let version = wadlock_core::artwork::ARTWORK_VERSION;
        let stale_profiles: Vec<String> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.artwork_version < version)
            .map(|profile| profile.id.clone())
            .collect();
        let stale_iwads: Vec<(String, String)> = self
            .state
            .iwads
            .iter()
            .filter(|iwad| iwad.artwork_version < version)
            .map(|iwad| (iwad.id.clone(), iwad.name.clone()))
            .collect();
        if stale_profiles.is_empty() && stale_iwads.is_empty() {
            return;
        }
        for id in stale_profiles {
            if let Err(err) =
                library::ensure_profile_banner_choices(&mut self.state, &self.paths, &id)
            {
                if let Some(profile) = self.state.profile_mut(&id) {
                    profile.artwork_version = version;
                }
                self.toast_error(format!("Couldn't refresh profile artwork: {err:#}"));
            }
        }
        for (id, name) in stale_iwads {
            if let Err(err) = library::regenerate_iwad_art(&mut self.state, &self.paths, &id) {
                if let Some(iwad) = self.state.iwad_mut(&id) {
                    iwad.artwork_version = version;
                }
                self.toast_error(format!("Couldn't refresh artwork for {name}: {err:#}"));
            }
        }
        self.dirty();
        self.save_now();
    }

    /// Refresh stale profile/IWAD artwork on a background Artwork-lane job.
    /// The worker renders files from snapshots and the UI merges the results
    /// only when the profile still matches the artwork inputs it started with.
    fn start_startup_artwork_refresh(&mut self) {
        if self.jobs.lane_active(JobLane::Artwork) {
            return;
        }
        let version = wadlock_core::artwork::ARTWORK_VERSION;
        let stale_profiles: Vec<Profile> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.artwork_version < version)
            .cloned()
            .collect();
        let stale_iwads: Vec<Iwad> = self
            .state
            .iwads
            .iter()
            .filter(|iwad| iwad.artwork_version < version)
            .cloned()
            .collect();
        if stale_profiles.is_empty() && stale_iwads.is_empty() {
            return;
        }
        let profile_keys: HashMap<String, u64> = stale_profiles
            .iter()
            .map(|profile| (profile.id.clone(), self.artwork_key(profile)))
            .collect();
        let profile_ids: Vec<String> = stale_profiles
            .iter()
            .map(|profile| profile.id.clone())
            .collect();
        let iwad_ids: Vec<String> = stale_iwads.iter().map(|iwad| iwad.id.clone()).collect();
        let mut worker_state = AppState {
            profiles: stale_profiles,
            iwads: self.state.iwads.clone(),
            ..Default::default()
        };
        let paths = self.paths.clone();
        let ctx = self.ctx.clone();
        let total = profile_ids.len() + iwad_ids.len();
        let handle = jobs::spawn_job(
            &ctx,
            "Refreshing artwork",
            false,
            move |progress, _cancel| {
                let mut index = 0usize;
                let mut profile_results = Vec::new();
                for id in profile_ids {
                    index += 1;
                    progress.set_stage(format!("Refreshing artwork {index} of {total}"));
                    let result =
                        library::ensure_profile_banner_choices(&mut worker_state, &paths, &id)
                            .map_err(|err| format!("{err:#}"));
                    let updated = worker_state.profile(&id).cloned();
                    profile_results.push((id, result, updated));
                }
                let mut iwad_results = Vec::new();
                for id in iwad_ids {
                    index += 1;
                    progress.set_stage(format!("Refreshing artwork {index} of {total}"));
                    let result = library::regenerate_iwad_art(&mut worker_state, &paths, &id)
                        .map_err(|err| format!("{err:#}"));
                    let updated = worker_state.iwad(&id).cloned();
                    iwad_results.push((id, result, updated));
                }
                move |app: &mut WadlockApp| {
                    app.finish_startup_artwork_refresh(profile_results, iwad_results, profile_keys)
                }
            },
        );
        self.jobs.start(JobLane::Artwork, handle);
    }

    fn finish_startup_artwork_refresh(
        &mut self,
        profile_results: Vec<(String, Result<(), String>, Option<Profile>)>,
        iwad_results: Vec<(String, Result<(), String>, Option<Iwad>)>,
        profile_keys: HashMap<String, u64>,
    ) {
        let version = wadlock_core::artwork::ARTWORK_VERSION;
        let mut changed = false;
        for (id, result, updated) in profile_results {
            let current_key = self.state.profile(&id).map(|p| self.artwork_key(p));
            if current_key != profile_keys.get(&id).copied() {
                continue;
            }
            let Some(profile) = self.state.profile_mut(&id) else {
                continue;
            };
            match result {
                Ok(()) => {
                    let Some(mut updated) = updated else {
                        continue;
                    };
                    let mut merged = false;
                    if profile.banner != updated.banner {
                        profile.banner = updated.banner.take();
                        merged = true;
                    }
                    if profile.icon != updated.icon {
                        profile.icon = updated.icon.take();
                        merged = true;
                    }
                    if profile.background != updated.background {
                        profile.background = updated.background.take();
                        merged = true;
                    }
                    if profile.artwork_auto != updated.artwork_auto {
                        profile.artwork_auto = updated.artwork_auto;
                        merged = true;
                    }
                    if profile.icon_auto != updated.icon_auto {
                        profile.icon_auto = updated.icon_auto;
                        merged = true;
                    }
                    if profile.background_auto != updated.background_auto {
                        profile.background_auto = updated.background_auto;
                        merged = true;
                    }
                    if profile.banner_choices != updated.banner_choices {
                        profile.banner_choices = std::mem::take(&mut updated.banner_choices);
                        merged = true;
                    }
                    if profile.selected_banner != updated.selected_banner {
                        profile.selected_banner = updated.selected_banner.take();
                        merged = true;
                    }
                    if profile.background_choices != updated.background_choices {
                        profile.background_choices =
                            std::mem::take(&mut updated.background_choices);
                        merged = true;
                    }
                    if profile.selected_background != updated.selected_background {
                        profile.selected_background = updated.selected_background.take();
                        merged = true;
                    }
                    if !profile.banner_choices_scanned && updated.banner_choices_scanned {
                        profile.banner_choices_scanned = true;
                        merged = true;
                    }
                    if profile.artwork_version != updated.artwork_version {
                        profile.artwork_version = updated.artwork_version;
                        merged = true;
                    }
                    if merged {
                        profile.touch();
                        changed = true;
                        self.images.refresh_profile(&id);
                    }
                }
                Err(err) => {
                    profile.artwork_version = version;
                    profile.touch();
                    changed = true;
                    self.images.refresh_profile(&id);
                    self.toast_error(format!("Couldn't refresh profile artwork: {err}"));
                }
            }
        }
        for (id, result, updated) in iwad_results {
            let Some(current) = self.state.iwad(&id).cloned() else {
                continue;
            };
            let Some(updated) = updated else {
                continue;
            };
            if current.path != updated.path {
                continue;
            }
            match result {
                Ok(()) => {
                    let mut merged = false;
                    if let Some(iwad) = self.state.iwad_mut(&id) {
                        if iwad.banner != updated.banner {
                            iwad.banner = updated.banner.clone();
                            merged = true;
                        }
                        if iwad.icon != updated.icon {
                            iwad.icon = updated.icon.clone();
                            merged = true;
                        }
                        if iwad.artwork_version != updated.artwork_version {
                            iwad.artwork_version = updated.artwork_version;
                            merged = true;
                        }
                    }
                    if merged {
                        changed = true;
                        self.images.refresh_iwad(&id);
                    }
                }
                Err(err) => {
                    if let Some(iwad) = self.state.iwad_mut(&id) {
                        iwad.artwork_version = version;
                    }
                    changed = true;
                    self.images.refresh_iwad(&id);
                    self.toast_error(format!(
                        "Couldn't refresh artwork for {}: {err}",
                        current.name
                    ));
                }
            }
        }
        if changed {
            self.dirty();
            self.save_now();
        }
    }

    /// Faint monochrome, softly blurred background-artwork backdrop behind the
    /// active full-content view. The image is center-cropped like CSS
    /// `background-size: cover` and spans the entire central content panel,
    /// painted once and fixed while the view scrolls so cards and text stay
    /// readable. The profile view uses its own background (falling back to its
    /// banner); every other content view uses the hero profile's background.
    fn paint_view_background(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let banner = match &self.view {
            View::Profile(id) => self.state.profile(id).map(|profile| {
                (
                    profile
                        .background
                        .clone()
                        .or_else(|| profile.banner.clone()),
                    profile.id.clone(),
                )
            }),
            _ => self.hero_banner(),
        };
        let Some((path, seed)) = banner else {
            return;
        };
        let target = path.as_deref().map(PrefetchArtwork::background_banner);
        let texture = self.images.background_banner(&ctx, path.as_deref(), &seed);
        // While a brand-new page backdrop decodes for the first time, don't
        // paint the generated placeholder behind the content: a brief blank
        // base colour is much less distracting than a circle-emblem flash.
        // Previously shown backdrops stay visible via the last-texture cache.
        if let Some(target) = target.as_ref()
            && self.images.is_pending(target)
            && !self.images.has_texture(target)
            && !self.images.has_last_background(&seed)
        {
            return;
        }
        let rect = ui.max_rect();
        // Neutral near-transparent tint: the texture is desaturated already,
        // so this stays monochrome and almost invisible behind cards and text.
        paint_cover_tinted(
            ui,
            rect,
            &texture,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(225, 238, 244, 22),
        );
    }

    // ── Main layout: sidebar + central view + overlays ─────────────────────
    // ── Main layout: sidebar + central view + overlays ─────────────────────

    fn main_view(&mut self, ui: &mut egui::Ui) {
        let progress = ui.ctx().animate_bool_with_time_and_easing(
            Id::unique("wadlock-sidebar-expanded"),
            self.state.ui.sidebar_expanded,
            SIDEBAR_ANIMATION_SECS,
            sidebar_animation_ease,
        );
        let sidebar_width = sidebar_width_for_progress(progress);
        Panel::left("wadlock-sidebar")
            .exact_size(sidebar_width)
            .resizable(false)
            .frame(Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| self.sidebar(ui, progress));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                self.paint_view_background(ui);
                let view = self.view.clone();
                match view {
                    View::Library => self.library_view(ui),
                    View::Profile(id) => self.detail_view(ui, &id),
                    View::Engine => self.engine_view(ui),
                    View::Mods => self.mods_view(ui),
                    View::Maps => self.maps_view(ui),
                    View::Options => self.options_view(ui),
                    View::Settings => self.settings_view(ui),
                    View::Create => self.create_view(ui),
                }
            });
    }

    fn sidebar(&mut self, ui: &mut Ui, progress: f32) {
        let t = progress.clamp(0.0, 1.0);
        let expanded = self.state.ui.sidebar_expanded;
        let panel = ui.max_rect();
        let width = sidebar_width_for_progress(t);
        let height = panel.height();
        let panel_rect = egui::Rect::from_min_size(panel.min, vec2(width, height));
        let origin = panel_rect.min;
        let pos = |x: f32, y: f32| pos2(origin.x + x, origin.y + y);
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        let fade_in = |alpha: u8| (alpha as f32 * t).round() as u8;
        let fade_out = |alpha: u8| (alpha as f32 * (1.0 - t)).round() as u8;
        let painter = ui.painter().with_clip_rect(panel_rect);
        let ctx = ui.ctx().clone();
        let mut url_click: Option<&'static str> = None;
        let mut open_update_settings = false;
        let version_full = format!("v{}", env!("CARGO_PKG_VERSION"));
        let wadlock_update = self
            .available_wadlock_update()
            .map(|update| update.version.clone());

        // Subtle sidebar edge line, like the mockup's hairline border.
        painter.line_segment(
            [pos(width - 0.5, 0.0), pos(width - 0.5, height)],
            Stroke::new(1.0, alpha(BORDER, 180)),
        );

        // ── Brand mark ───────────────────────────────────────────────────
        let logo_rect = egui::Rect::from_min_size(pos(14.0, 16.0), Vec2::splat(48.0));
        paint_logo(&painter, logo_rect);
        let brand_rect =
            egui::Rect::from_min_size(pos(0.0, 10.0), vec2((width - 46.0).max(70.0), 60.0));
        let brand_resp = ui.interact(
            brand_rect,
            Id::unique("wadlock-sidebar-brand"),
            Sense::click(),
        );
        if brand_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        brand_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, "WADlock — open Profile Library")
        });
        if brand_resp.has_focus() {
            paint_focus_ring(&painter, brand_rect.shrink(4.0), 10);
        }
        if t > 0.01 {
            let word_alpha = fade_in(255);
            let text_x = 14.0 + 48.0 + 9.0 + (1.0 - t) * 4.0;
            let subtitle = ctx.fonts_mut(|fonts| {
                fonts.layout_delayed_color(
                    "UZDOOM LIBRARY & LAUNCHER".to_string(),
                    theme::semibold(10.0),
                    f32::INFINITY,
                )
            });
            let probe = ctx.fonts_mut(|fonts| {
                fonts.layout_delayed_color(
                    "WADlock".to_string(),
                    theme::display_bold(10.0),
                    f32::INFINITY,
                )
            });
            let title_size = 10.0 * subtitle.size().x / probe.size().x;
            let title = ctx.fonts_mut(|fonts| {
                fonts.layout_delayed_color(
                    "WADlock".to_string(),
                    theme::display_bold(title_size),
                    f32::INFINITY,
                )
            });
            let visual_gap = 5.0;
            let title_bounds = title.mesh_bounds;
            let subtitle_bounds = subtitle.mesh_bounds;
            let block_height = title_bounds.height() + visual_gap + subtitle_bounds.height();
            let block_top = 16.0 + 24.0 - block_height / 2.0;
            painter.galley_with_override_text_color(
                pos(text_x, block_top - title_bounds.min.y),
                title,
                alpha(TEXT, word_alpha),
            );
            painter.galley_with_override_text_color(
                pos(
                    text_x,
                    block_top + title_bounds.height() + visual_gap - subtitle_bounds.min.y,
                ),
                subtitle,
                alpha(TEXT_FAINT, word_alpha),
            );
        }
        if brand_resp.clicked() {
            self.go(View::Library);
        }

        // ── Sidebar expand/collapse button ───────────────────────────────
        let toggle_size = 30.0;
        let collapsed_toggle_x = (width - toggle_size) / 2.0;
        let expanded_toggle_x = width - 14.0 - toggle_size;
        let toggle_x = collapsed_toggle_x + (expanded_toggle_x - collapsed_toggle_x) * t;
        let toggle_y = lerp(74.0, 25.0);
        let toggle_rect =
            egui::Rect::from_min_size(pos(toggle_x, toggle_y), Vec2::splat(toggle_size));
        let toggle_action = if expanded {
            "Collapse sidebar"
        } else {
            "Expand sidebar"
        };
        let toggle_resp = ui.interact(
            toggle_rect,
            Id::unique("wadlock-sidebar-toggle"),
            Sense::click(),
        );
        let toggle_hovered = toggle_resp.hovered() || toggle_resp.has_focus();
        let toggle_pressed = toggle_resp.is_pointer_button_down_on();
        if toggle_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        // Match the app's standard secondary button chrome.
        let toggle_fill = if toggle_pressed {
            CARD
        } else if toggle_hovered {
            CARD_HOVER
        } else {
            ELEVATED
        };
        let toggle_stroke = if toggle_hovered {
            BORDER_STRONG
        } else {
            BORDER
        };
        painter.rect_filled(toggle_rect, CornerRadius::same(8), toggle_fill);
        painter.rect_stroke(
            toggle_rect,
            CornerRadius::same(8),
            Stroke::new(1.0, toggle_stroke),
            StrokeKind::Inside,
        );
        paint_sidebar_chevron(
            &painter,
            egui::Rect::from_center_size(toggle_rect.center(), Vec2::splat(17.0)),
            !expanded,
            if toggle_hovered { ACCENT_HOVER } else { ACCENT },
            toggle_resp.hovered(),
        );
        if toggle_resp.has_focus() {
            paint_focus_ring(&painter, toggle_rect, 8);
        }
        toggle_resp
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, toggle_action));
        let toggle_clicked = toggle_resp.clicked();
        let _ = toggle_resp.on_hover_text(toggle_action);
        if toggle_clicked {
            self.state.ui.sidebar_expanded = !self.state.ui.sidebar_expanded;
            self.dirty_ui_only();
        }

        // ── Primary navigation ───────────────────────────────────────────
        let profiles_len = self.state.profiles.len();
        let library_selected = matches!(self.view, View::Library | View::Profile(_) | View::Create);
        let library_badge = (profiles_len > 60)
            .then(|| "60+".to_string())
            .or_else(|| (profiles_len > 0).then(|| profiles_len.to_string()));
        let nav_items = [
            (
                Icon::Library,
                "Profile Library",
                library_selected,
                library_badge,
                View::Library,
            ),
            (
                Icon::Engine,
                "Engine & IWADs",
                self.view == View::Engine,
                None,
                View::Engine,
            ),
            (
                Icon::Mods,
                "Mod Library",
                self.view == View::Mods,
                None,
                View::Mods,
            ),
            (
                Icon::Map,
                "Map Library",
                self.view == View::Maps,
                None,
                View::Maps,
            ),
            (
                Icon::Options,
                "UZDoom Options",
                self.view == View::Options,
                None,
                View::Options,
            ),
            (
                Icon::Settings,
                "WADlock Settings",
                self.view == View::Settings,
                None,
                View::Settings,
            ),
        ];
        let collapsed_tops = [120.0, 169.0, 218.0, 267.0, 316.0, 365.0];
        let expanded_tops = [112.0, 150.0, 188.0, 226.0, 290.0, 328.0];
        if t > 0.01 {
            let label_alpha = fade_in(255);
            sidebar_text(
                &ctx,
                &painter,
                pos(22.0, 90.0),
                Align2::LEFT_TOP,
                "MAIN",
                theme::semibold(10.0),
                alpha(TEXT_FAINT, label_alpha),
            );
            sidebar_text(
                &ctx,
                &painter,
                pos(22.0, 274.0),
                Align2::LEFT_TOP,
                "OPTIONS",
                theme::semibold(10.0),
                alpha(TEXT_FAINT, label_alpha),
            );
        }
        for (index, (icon, label, selected, badge, target)) in nav_items.iter().enumerate() {
            let top = lerp(collapsed_tops[index], expanded_tops[index]);
            let left = lerp(17.0, 12.0);
            let item_w = lerp(42.0, 240.0);
            let item_h = lerp(42.0, 36.0);
            let rect = egui::Rect::from_min_size(pos(left, top), vec2(item_w, item_h));
            let resp = ui.interact(
                rect,
                Id::unique(("wadlock-sidebar-nav", *label)),
                Sense::click(),
            );
            let hovered = resp.hovered() || resp.has_focus();
            if resp.hovered() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            let corner_r = lerp(12.0, 7.0).round() as u8;
            let corner = CornerRadius::same(corner_r);
            if *selected {
                painter.rect_filled(rect, corner, alpha(ACCENT, 30));
                let bar_h = lerp(18.0, 18.0);
                let bar = egui::Rect::from_min_size(
                    pos(
                        rect.min.x - origin.x + 1.0,
                        rect.center().y - origin.y - bar_h / 2.0,
                    ),
                    vec2(3.0, bar_h),
                );
                painter.rect_filled(bar, CornerRadius::same(2), ACCENT);
            } else if hovered {
                painter.rect_filled(rect, corner, alpha(TEXT, 12));
            }
            if resp.has_focus() {
                paint_focus_ring(&painter, rect, corner_r);
            }
            let icon_size = lerp(20.0, 18.0);
            let icon_center_x = lerp(38.0, 31.0);
            let icon_rect = egui::Rect::from_center_size(
                pos(icon_center_x, rect.center().y - origin.y),
                Vec2::splat(icon_size),
            );
            paint_icon(
                &painter,
                icon_rect,
                *icon,
                if *selected {
                    ACCENT_HOVER
                } else if hovered {
                    TEXT
                } else {
                    TEXT_MUTED
                },
            );
            if t > 0.01 {
                let label_color = if *selected || hovered {
                    TEXT
                } else {
                    TEXT_MUTED
                };
                sidebar_text(
                    &ctx,
                    &painter,
                    pos(50.0, rect.center().y - origin.y),
                    Align2::LEFT_CENTER,
                    *label,
                    if *selected {
                        theme::semibold(14.5)
                    } else {
                        theme::medium(14.5)
                    },
                    alpha(label_color, fade_in(255)),
                );
                if let Some(badge) = badge {
                    sidebar_text(
                        &ctx,
                        &painter,
                        pos(rect.max.x - origin.x - 14.0, rect.center().y - origin.y),
                        Align2::RIGHT_CENTER,
                        badge,
                        theme::semibold(11.5),
                        alpha(
                            if *selected { ACCENT_HOVER } else { TEXT_FAINT },
                            fade_in(if *selected { 220 } else { 255 }),
                        ),
                    );
                }
            }
            let accessible = match badge {
                Some(badge) => format!("{label} ({badge})"),
                None => (*label).to_owned(),
            };
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, *selected, &accessible)
            });
            let clicked = resp.clicked();
            let _ = resp.on_hover_text(*label);
            if clicked {
                self.go(target.clone());
            }
        }

        // Collapsed divider and "PLAY" kicker fade out as the sidebar opens.
        if t < 0.99 {
            let divider_alpha = fade_out(150);
            painter.line_segment(
                [pos(23.0, 423.0), pos(53.0, 423.0)],
                Stroke::new(1.0, alpha(BORDER, divider_alpha)),
            );
            sidebar_text(
                &ctx,
                &painter,
                pos(38.0, 438.0),
                Align2::CENTER_TOP,
                "PLAY",
                theme::semibold(8.0),
                alpha(TEXT_FAINT, fade_out(255)),
            );
        }
        if t > 0.01 {
            sidebar_text(
                &ctx,
                &painter,
                pos(22.0, 382.0),
                Align2::LEFT_TOP,
                "QUICK LAUNCH",
                theme::semibold(10.0),
                alpha(TEXT_FAINT, fade_in(255)),
            );
        }

        // ── Quick Launch (morphs between avatar rail and titled rows) ────
        let total_profiles = self.state.profiles.len();
        if total_profiles > 0 {
            let expanded_visible = quick_launch_visible_count(
                total_profiles,
                (height - 400.0).max(0.0),
                ui.spacing().item_spacing.y,
            );
            let collapsed_avail = ((height - 140.0) - 8.0 - 454.0).max(0.0);
            let collapsed_fit = ((collapsed_avail + 6.0) / 38.0).floor().max(0.0) as usize;
            let visible = expanded_visible
                .min(collapsed_fit)
                .max(1)
                .min(total_profiles);
            let cache_hit = self.ui.quick_launch_rows.as_ref().is_some_and(|cache| {
                cache.revision == self.state_revision && cache.visible == visible
            });
            if !cache_hit {
                let entries = quick_launch_order(&self.state.profiles, visible)
                    .into_iter()
                    .map(|index| {
                        let profile = &self.state.profiles[index];
                        QuickLaunchEntry {
                            id: profile.id.clone(),
                            title: profile.title.clone(),
                            icon: library::profile_icon_path(
                                &self.paths,
                                profile,
                                profile.icon_bg_quick_launch,
                            ),
                        }
                    })
                    .collect();
                self.ui.quick_launch_rows = Some(QuickLaunchCache {
                    revision: self.state_revision,
                    visible,
                    entries,
                });
            }
            let rows = &self
                .ui
                .quick_launch_rows
                .as_ref()
                .expect("quick launch cache populated above")
                .entries;
            let mut quick_action: Option<(SidebarQuickAction, String)> = None;
            let mut prefetch_hover: Option<String> = None;
            for (index, row) in rows.iter().enumerate() {
                let id = &row.id;
                let title = &row.title;
                let icon = &row.icon;
                let selected = matches!(&self.view, View::Profile(profile_id) if profile_id == id);
                let collapsed_top = 454.0 + index as f32 * 38.0;
                let expanded_top = 400.0 + index as f32 * 39.0;
                let hit_left = lerp(19.0, 12.0);
                let hit_top = lerp(collapsed_top - 2.0, expanded_top);
                let hit_w = lerp(38.0, 240.0);
                let hit_rect = egui::Rect::from_min_size(pos(hit_left, hit_top), vec2(hit_w, 36.0));
                let resp = ui.interact(
                    hit_rect,
                    Id::unique(("wadlock-sidebar-quick", id.as_str())),
                    Sense::click(),
                );
                let hovered = resp.hovered() || resp.has_focus();
                if hovered {
                    prefetch_hover = Some(id.clone());
                }
                if resp.hovered() {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let row_rect =
                    egui::Rect::from_min_size(pos(12.0, expanded_top), vec2(240.0, 36.0));
                if t > 0.01 {
                    if selected {
                        painter.rect_filled(
                            row_rect,
                            CornerRadius::same(9),
                            alpha(ACCENT, (24.0 * t).round() as u8),
                        );
                    } else if hovered {
                        painter.rect_filled(
                            row_rect,
                            CornerRadius::same(9),
                            alpha(TEXT, (10.0 * t).round() as u8),
                        );
                    }
                }
                let icon_size = lerp(32.0, 28.0);
                let icon_x = lerp(22.0, 18.0);
                let icon_y = lerp(collapsed_top, expanded_top + 4.0);
                let icon_rect =
                    egui::Rect::from_min_size(pos(icon_x, icon_y), Vec2::splat(icon_size));
                let texture = self.images.sidebar_icon(&ctx, icon.as_deref(), id, 32.0);
                widgets::paint_cover(ui, icon_rect, &texture, 8);
                if selected {
                    painter.rect_stroke(
                        icon_rect.expand(1.0),
                        CornerRadius::same(9),
                        Stroke::new(1.5, alpha(ACCENT, 200)),
                        StrokeKind::Middle,
                    );
                }
                if t > 0.01 {
                    let label_font = if selected {
                        theme::semibold(12.5)
                    } else {
                        theme::medium(12.5)
                    };
                    let shown =
                        widgets::truncate_to_width(&painter, title, label_font.clone(), 156.0);
                    sidebar_text(
                        &ctx,
                        &painter,
                        pos(55.0, row_rect.center().y - origin.y),
                        Align2::LEFT_CENTER,
                        shown,
                        label_font,
                        alpha(
                            if selected || hovered {
                                TEXT
                            } else {
                                TEXT_MUTED
                            },
                            fade_in(255),
                        ),
                    );
                }
                if resp.has_focus() {
                    paint_focus_ring(&painter, hit_rect, 9);
                }
                resp.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Button, true, selected, title)
                });
                let row_clicked = resp.clicked();
                let secondary_clicked = resp.secondary_clicked();
                let collapsed_rail = t < 0.5;
                let _ = resp.on_hover_text(if collapsed_rail {
                    format!("{title}\nRight-click to play")
                } else {
                    title.clone()
                });
                let play_rect =
                    egui::Rect::from_min_size(pos(220.0, expanded_top + 6.0), Vec2::splat(24.0));
                let play_resp = (t > 0.5).then(|| {
                    ui.interact(
                        play_rect,
                        Id::unique(("wadlock-sidebar-quick-play", id.as_str())),
                        Sense::click(),
                    )
                });
                let play_hovered = play_resp
                    .as_ref()
                    .is_some_and(|r| r.hovered() || r.has_focus());
                if play_hovered {
                    prefetch_hover = Some(id.clone());
                }
                if play_resp.as_ref().is_some_and(|r| r.hovered()) {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                if t > 0.01 {
                    let play_fade = fade_in(255);
                    let fill = if play_hovered {
                        alpha(ACCENT, play_fade)
                    } else if selected {
                        alpha(ACCENT, (54.0 * t).round() as u8)
                    } else {
                        alpha(ACCENT, (30.0 * t).round() as u8)
                    };
                    painter.circle_filled(play_rect.center(), 12.0, fill);
                    paint_icon(
                        &painter,
                        egui::Rect::from_center_size(play_rect.center(), Vec2::splat(11.5)),
                        Icon::Play,
                        if play_hovered {
                            alpha(ON_ACCENT, play_fade)
                        } else {
                            alpha(ACCENT, play_fade)
                        },
                    );
                }
                let play_clicked = if let Some(play_resp) = play_resp {
                    if play_resp.has_focus() {
                        paint_focus_ring(&painter, play_rect, 12);
                    }
                    play_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Play {title}"))
                    });
                    let clicked = play_resp.clicked();
                    let _ = play_resp.on_hover_text(format!("Play {title}"));
                    clicked
                } else {
                    false
                };
                if play_clicked {
                    quick_action = Some((SidebarQuickAction::Play, id.clone()));
                } else {
                    match sidebar_quick_action(row_clicked, secondary_clicked, collapsed_rail) {
                        SidebarQuickAction::Play => {
                            quick_action = Some((SidebarQuickAction::Play, id.clone()));
                        }
                        SidebarQuickAction::Open => {
                            quick_action = Some((SidebarQuickAction::Open, id.clone()));
                        }
                        SidebarQuickAction::None => {}
                    }
                }
            }
            if let Some(id) = prefetch_hover {
                self.prefetch_profile_artwork(&id, true);
            }
            if let Some((action, id)) = quick_action {
                match action {
                    SidebarQuickAction::Play => self.play_profile(&id),
                    SidebarQuickAction::Open => self.go_profile(&id),
                    SidebarQuickAction::None => {}
                }
            }
            if total_profiles > visible {
                let more = total_profiles - visible;
                let overflow_rect = egui::Rect::from_min_size(
                    pos(22.0, 400.0 + visible as f32 * 39.0 + 4.0),
                    vec2(220.0, 24.0),
                );
                if t > 0.45 {
                    let resp = ui.interact(
                        overflow_rect,
                        Id::unique("wadlock-sidebar-quick-more"),
                        Sense::click(),
                    );
                    let hovered = resp.hovered() || resp.has_focus();
                    if resp.hovered() {
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.has_focus() {
                        paint_focus_ring(&painter, overflow_rect, 6);
                    }
                    sidebar_text(
                        &ctx,
                        &painter,
                        pos(26.0, overflow_rect.center().y - origin.y),
                        Align2::LEFT_CENTER,
                        format!("+{more} in Profile Library"),
                        theme::semibold(11.5),
                        alpha(if hovered { ACCENT_HOVER } else { ACCENT }, fade_in(255)),
                    );
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Button,
                            true,
                            format!("Show all {total_profiles} profiles in the Profile Library"),
                        )
                    });
                    let clicked = resp.clicked();
                    let _ = resp.on_hover_text(format!(
                        "Show all {total_profiles} profiles in the Profile Library"
                    ));
                    if clicked {
                        self.go(View::Library);
                    }
                } else if t > 0.01 {
                    sidebar_text(
                        &ctx,
                        &painter,
                        pos(26.0, overflow_rect.center().y - origin.y),
                        Align2::LEFT_CENTER,
                        format!("+{more} in Profile Library"),
                        theme::semibold(11.5),
                        alpha(ACCENT, fade_in(255)),
                    );
                }
            }
        }

        // ── Engine card (morphs from status tile to full card) ───────────
        let ready = self.engine.ready();
        let dot_color = if self.engine_probing {
            TEXT_FAINT
        } else if ready {
            SUCCESS
        } else {
            WARNING
        };
        let engine_collapsed = egui::Rect::from_min_size(
            pos((SIDEBAR_COLLAPSED_W - 34.0) / 2.0, height - 140.0),
            Vec2::splat(34.0),
        );
        let engine_expanded =
            egui::Rect::from_min_size(pos(12.0, height - 92.0), vec2(240.0, 52.0));
        let engine_rect = egui::Rect::from_min_size(
            pos(
                lerp(
                    engine_collapsed.min.x - origin.x,
                    engine_expanded.min.x - origin.x,
                ),
                lerp(
                    engine_collapsed.min.y - origin.y,
                    engine_expanded.min.y - origin.y,
                ),
            ),
            vec2(
                lerp(engine_collapsed.width(), engine_expanded.width()),
                lerp(engine_collapsed.height(), engine_expanded.height()),
            ),
        );
        let engine_resp = ui.interact(
            engine_rect,
            Id::unique("wadlock-sidebar-engine"),
            Sense::click(),
        );
        let engine_hovered = engine_resp.hovered() || engine_resp.has_focus();
        if engine_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        painter.rect_filled(
            engine_rect,
            CornerRadius::same(10),
            if engine_hovered { CARD_HOVER } else { CARD },
        );
        painter.rect_stroke(
            engine_rect,
            CornerRadius::same(10),
            Stroke::new(
                1.0,
                if engine_hovered {
                    BORDER_STRONG
                } else {
                    BORDER
                },
            ),
            StrokeKind::Inside,
        );
        let collapsed_dot = engine_collapsed.center() - origin.to_vec2();
        let expanded_dot = pos2(
            engine_expanded.min.x + 14.0 - origin.x,
            engine_expanded.center().y - origin.y,
        );
        let dot_local = pos(
            lerp(collapsed_dot.x, expanded_dot.x),
            lerp(collapsed_dot.y, expanded_dot.y),
        );
        status_dot(&painter, dot_local, dot_color);
        let pill_label = match self.state.engine.kind {
            EngineKind::Auto => "AUTO",
            EngineKind::Flatpak => "FLATPAK",
            EngineKind::AppImage => "APPIMAGE",
            EngineKind::WindowsZip => "WINDOWS",
            EngineKind::System => "SYSTEM",
        };
        let pill_font = theme::semibold(8.5);
        let pill_w = (sidebar_text_width(&ctx, pill_label, pill_font.clone()) + 12.0).max(34.0);
        let pill_rect = egui::Rect::from_min_size(
            pos(
                engine_expanded.max.x - origin.x - 10.0 - pill_w,
                engine_expanded.center().y - origin.y - 9.0,
            ),
            vec2(pill_w, 18.0),
        );
        if t > 0.01 {
            let card_alpha = fade_in(255);
            painter.rect_stroke(
                pill_rect,
                CornerRadius::same(9),
                Stroke::new(1.0, alpha(ACCENT, (72.0 * t) as u8)),
                StrokeKind::Inside,
            );
            sidebar_text(
                &ctx,
                &painter,
                pill_rect.center(),
                Align2::CENTER_CENTER,
                pill_label,
                pill_font,
                alpha(ACCENT, card_alpha),
            );
            let title = if self.engine_probing {
                "Checking engine…".to_string()
            } else {
                self.engine.summary.clone()
            };
            let meta = if self.engine_probing {
                "Looking for installed engines…"
            } else if ready {
                "Ready to launch"
            } else {
                "Not set up yet"
            };
            let title_font = theme::semibold(11.5);
            let title_avail = (pill_rect.min.x - origin.x - 8.0 - 39.0).max(24.0);
            let title =
                widgets::truncate_to_width(&painter, &title, title_font.clone(), title_avail);
            sidebar_text(
                &ctx,
                &painter,
                pos(39.0, engine_expanded.min.y - origin.y + 12.0),
                Align2::LEFT_TOP,
                title,
                title_font,
                alpha(TEXT, card_alpha),
            );
            sidebar_text(
                &ctx,
                &painter,
                pos(39.0, engine_expanded.min.y - origin.y + 28.0),
                Align2::LEFT_TOP,
                meta,
                theme::body(9.5),
                alpha(TEXT_FAINT, card_alpha),
            );
        }
        if engine_resp.has_focus() {
            paint_focus_ring(&painter, engine_rect, 10);
        }
        let engine_accessible = format!("Engine: {}", self.engine.summary);
        engine_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, &engine_accessible)
        });
        let engine_clicked = engine_resp.clicked();
        let _ = engine_resp.on_hover_text(format!(
            "Engine: {}\nClick to open Engine & IWADs",
            self.engine.summary
        ));
        if engine_clicked {
            self.go(View::Engine);
        }

        // ── Footer links + version (compact icons ↔ labelled row) ────────
        if t < 0.99 {
            let compact_alpha = fade_out(255);
            let links: [(egui::Rect, Icon, &'static str, &'static str); 2] = [
                (
                    egui::Rect::from_min_size(pos(22.0, height - 96.0), Vec2::splat(32.0)),
                    Icon::GitHub,
                    REPO_URL,
                    "GitHub repository",
                ),
                (
                    egui::Rect::from_min_size(pos(22.0, height - 58.0), Vec2::splat(32.0)),
                    Icon::Globe,
                    SITE_URL,
                    "WADlock website",
                ),
            ];
            for (rect, icon, url, accessible) in links {
                let interactive = t <= 0.5;
                let resp = interactive.then(|| {
                    ui.interact(
                        rect,
                        Id::unique(("wadlock-sidebar-foot-icon", accessible)),
                        Sense::click(),
                    )
                });
                let hovered = resp.as_ref().is_some_and(|r| r.hovered() || r.has_focus());
                if resp.as_ref().is_some_and(|r| r.hovered()) {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                if hovered {
                    painter.rect_filled(rect, CornerRadius::same(8), alpha(TEXT, 12));
                }
                paint_icon(
                    &painter,
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
                    icon,
                    alpha(
                        if hovered { ACCENT_HOVER } else { TEXT_FAINT },
                        compact_alpha,
                    ),
                );
                if let Some(resp) = resp {
                    if resp.has_focus() {
                        paint_focus_ring(&painter, rect, 6);
                    }
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Link, true, accessible)
                    });
                    let clicked = resp.clicked();
                    let _ = resp.on_hover_text(if url == SITE_URL {
                        "Visit WADlock website"
                    } else {
                        "WADlock on GitHub"
                    });
                    if clicked {
                        url_click = Some(url);
                    }
                }
            }
            let version_font = theme::semibold(8.0);
            if let Some(version) = &wadlock_update {
                let version_w = sidebar_text_width(&ctx, &version_full, version_font.clone());
                let text_center = pos(38.0, height - 16.0);
                let hit = egui::Rect::from_center_size(
                    text_center,
                    vec2((version_w + 20.0).min(width - 4.0), 30.0),
                );
                let resp = (t < 0.5).then(|| {
                    ui.interact(hit, Id::unique("wadlock-sidebar-update"), Sense::click())
                });
                let hovered = resp.as_ref().is_some_and(|r| r.hovered() || r.has_focus());
                if resp.as_ref().is_some_and(|r| r.hovered()) {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let color = if hovered { ACCENT_HOVER } else { ACCENT };
                painter.circle_filled(pos(38.0, height - 27.0), 2.2, alpha(color, compact_alpha));
                sidebar_text(
                    &ctx,
                    &painter,
                    text_center,
                    Align2::CENTER_CENTER,
                    &version_full,
                    version_font,
                    alpha(color, compact_alpha),
                );
                if let Some(resp) = resp {
                    if resp.has_focus() {
                        paint_focus_ring(&painter, hit, 5);
                    }
                    let accessible =
                        format!("Update available: WADlock {version}. Open WADlock Settings.");
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, &accessible)
                    });
                    let clicked = resp.clicked();
                    let _ = resp.on_hover_text(format!(
                        "WADlock {version} is available — click to open WADlock Settings → Updates"
                    ));
                    if clicked {
                        open_update_settings = true;
                    }
                }
            } else {
                sidebar_text(
                    &ctx,
                    &painter,
                    pos(38.0, height - 16.0),
                    Align2::CENTER_CENTER,
                    &version_full,
                    version_font,
                    alpha(TEXT_FAINT, compact_alpha),
                );
            }
        }
        if t > 0.01 {
            let full_alpha = fade_in(255);
            let footer_y = height - 30.0;
            let label_font = theme::semibold(10.0);
            let links: [(Icon, &str, &'static str, &'static str); 2] = [
                (Icon::GitHub, "GitHub", REPO_URL, "GitHub repository"),
                (Icon::Globe, "Website", SITE_URL, "WADlock website"),
            ];
            let mut x = 14.0;
            for (icon, label, url, accessible) in links {
                let link_w = 13.0 + 5.0 + sidebar_text_width(&ctx, label, label_font.clone());
                let rect = egui::Rect::from_min_size(pos(x, footer_y - 2.0), vec2(link_w, 20.0));
                let interactive = t > 0.5;
                let resp = interactive.then(|| {
                    ui.interact(
                        rect,
                        Id::unique(("wadlock-sidebar-foot-link", label)),
                        Sense::click(),
                    )
                });
                let hovered = resp.as_ref().is_some_and(|r| r.hovered() || r.has_focus());
                if resp.as_ref().is_some_and(|r| r.hovered()) {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let color = if hovered { ACCENT_HOVER } else { TEXT_FAINT };
                paint_icon(
                    &painter,
                    egui::Rect::from_center_size(pos(x + 6.5, footer_y + 8.0), Vec2::splat(13.0)),
                    icon,
                    alpha(color, full_alpha),
                );
                sidebar_text(
                    &ctx,
                    &painter,
                    pos(x + 18.0, footer_y + 8.0),
                    Align2::LEFT_CENTER,
                    label,
                    label_font.clone(),
                    alpha(color, full_alpha),
                );
                if let Some(resp) = resp {
                    if resp.has_focus() {
                        paint_focus_ring(&painter, rect, 5);
                    }
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Link, true, accessible)
                    });
                    let clicked = resp.clicked();
                    let _ = resp.on_hover_text(if url == SITE_URL {
                        "Visit WADlock website"
                    } else {
                        "WADlock on GitHub"
                    });
                    if clicked {
                        url_click = Some(url);
                    }
                }
                x += link_w + 12.0;
            }
            let version_font = theme::body(8.5);
            let version_w = sidebar_text_width(&ctx, &version_full, version_font.clone());
            if let Some(version) = &wadlock_update {
                let text_anchor = pos(width - 14.0, footer_y + 8.0);
                let hit = egui::Rect::from_min_max(
                    pos(width - 14.0 - version_w - 15.0, footer_y - 2.0),
                    pos(width - 8.0, footer_y + 18.0),
                );
                let resp = (t > 0.5).then(|| {
                    ui.interact(hit, Id::unique("wadlock-sidebar-update"), Sense::click())
                });
                let hovered = resp.as_ref().is_some_and(|r| r.hovered() || r.has_focus());
                if resp.as_ref().is_some_and(|r| r.hovered()) {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let color = if hovered { ACCENT_HOVER } else { ACCENT };
                painter.circle_filled(
                    pos(width - 14.0 - version_w - 7.0, footer_y + 8.0),
                    2.2,
                    alpha(color, full_alpha),
                );
                sidebar_text(
                    &ctx,
                    &painter,
                    text_anchor,
                    Align2::RIGHT_CENTER,
                    &version_full,
                    version_font,
                    alpha(color, full_alpha),
                );
                if let Some(resp) = resp {
                    if resp.has_focus() {
                        paint_focus_ring(&painter, hit, 5);
                    }
                    let accessible =
                        format!("Update available: WADlock {version}. Open WADlock Settings.");
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, &accessible)
                    });
                    let clicked = resp.clicked();
                    let _ = resp.on_hover_text(format!(
                        "WADlock {version} is available — click to open WADlock Settings → Updates"
                    ));
                    if clicked {
                        open_update_settings = true;
                    }
                }
            } else {
                sidebar_text(
                    &ctx,
                    &painter,
                    pos(width - 14.0, footer_y + 8.0),
                    Align2::RIGHT_CENTER,
                    version_full,
                    version_font,
                    alpha(TEXT_FAINT, full_alpha),
                );
            }
        }

        if open_update_settings {
            self.ui.reset_scroll = false;
            self.ui.scroll_to_updates = true;
            self.ui.updates_attention_started = Some(Instant::now());
            self.go(View::Settings);
            self.ctx.request_repaint();
        }
        if let Some(url) = url_click {
            self.open_url_or_toast(url);
        }
    }

    // ── Overlays: modal, job card, toasts ──────────────────────────────────

    fn overlays(&mut self, ctx: &egui::Context) {
        self.modal_overlay(ctx);
        self.bulk_relink_overlay(ctx);
        self.job_overlay(ctx);
        self.toast_overlay(ctx);
    }

    fn modal_overlay(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.ui.modal.clone() else {
            self.modal_last_frame = None;
            return;
        };
        let frame = ctx.cumulative_frame_nr();
        let fresh_modal = self.modal_last_frame != Some(frame.wrapping_sub(1));
        self.modal_last_frame = Some(frame);
        let enter_pressed = ctx.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.any());
        let escape_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut decision: Option<bool> = None;
        let mut delete_files = match &modal {
            ModalState::DeleteProfile { delete_files, .. } => *delete_files,
            _ => false,
        };
        let mut delete_all_confirmed = match &modal {
            ModalState::DeleteAllData { confirmed } => *confirmed,
            _ => false,
        };
        let mut suppress_enter = false;
        let response = egui::Modal::new(Id::unique("wadlock-modal"))
            .frame(
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.3, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(22)),
            )
            .show(ctx, |ui| {
                ui.set_width(420.0);
                match &modal {
                    ModalState::Alert { title, body } => {
                        ui.label(RichText::new(title).font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(body).font(theme::body(14.0)).color(TEXT_MUTED),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("OK").width(96.0),
                            false,
                            false,
                        );
                    }
                    ModalState::RestoreSettings { backup, path } => {
                        let source = backup::source_label(backup.source.as_ref());
                        let created = if backup.created_at == 0 {
                            "unknown time".to_string()
                        } else {
                            util::relative_time(Some(backup.created_at))
                        };
                        let file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("backup");
                        ui.label(
                            RichText::new("Restore Global defaults?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Replace the Global defaults with the backup from \u{201c}{source}\u{201d}?"
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "{} · created {} · {}",
                                    backup::settings_summary(&backup.settings),
                                    created,
                                    file
                                ))
                                .font(theme::body(12.5))
                                .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "Only Global defaults are replaced: UZDoom options, overrides and key bindings. Profiles keep their own settings, launch options, tags, saves and shortcuts; profiles that inherit Global defaults will use the restored values. Game IWADs, mod files and artwork stay untouched.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Restore Global defaults").icon(Icon::Restore),
                            true,
                            true,
                        );
                    }
                    ModalState::DeleteProfile { title, .. } => {
                        ui.label(RichText::new("Delete profile?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(if delete_files {
                                    format!(
                                        "\u{201c}{title}\u{201d} will be removed from your library, along with any shortcuts it has. Its profile folder — saves, snapshots and runtime config — and artwork will be permanently deleted."
                                    )
                                } else {
                                    format!(
                                        "\u{201c}{title}\u{201d} will be removed from your library, along with any shortcuts it has. Its saves folder and artwork stay on disk — nothing else is deleted."
                                    )
                                })
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(12.0);
                        let next = widgets::check_row(
                            ui,
                            delete_files,
                            "Also delete its saves, snapshots, artwork and profile folder",
                            "Permanently deletes the profile folder (saves, snapshots and config) and its WADlock artwork. Cannot be undone — shared WAD, mod, map and game IWAD files are never deleted.",
                        );
                        if next != delete_files {
                            delete_files = next;
                            suppress_enter = true;
                        }
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid(if delete_files {
                                "Delete profile and files"
                            } else {
                                "Delete profile"
                            })
                            .icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::DeleteAllData { .. } => {
                        ui.label(
                            RichText::new("Delete all WADlock data?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "This permanently deletes everything WADlock stores on this PC: settings, profiles, save games and snapshots, artwork, logs, caches, downloaded engines and game IWADs, and WADlock profile shortcuts.",
                                )
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "Mod, map and game files you added from elsewhere are never deleted. This cannot be undone.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(12.0);
                        let next = widgets::check_row(
                            ui,
                            delete_all_confirmed,
                            "Also delete all WADlock data on this PC",
                            "I understand this permanently deletes WADlock's profiles, saves, settings, artwork, downloads and caches, and can't be undone.",
                        );
                        if next != delete_all_confirmed {
                            delete_all_confirmed = next;
                            suppress_enter = true;
                        }
                        ui.add_space(16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    delete_all_confirmed,
                                    Btn::danger_solid("Delete all data").icon(Icon::Trash),
                                )
                                .clicked()
                            {
                                decision = Some(true);
                            }
                            if ui.add(Btn::new("Cancel")).clicked() {
                                decision = Some(false);
                            }
                            if fresh_modal {
                                if !delete_all_confirmed {
                                    suppress_enter = true;
                                }
                                ui.ctx().request_repaint();
                            }
                        });
                    }
                    ModalState::RemoveIwad { name, .. } => {
                        ui.label(RichText::new("Remove game IWAD?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "\u{201c}{name}\u{201d} will be removed from WADlock's IWAD list; the file stays on disk. Switch or delete any profile still using it first."
                            ))
                            .font(theme::body(14.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Remove").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::RemoveFreedoomFile { name, path, .. } => {
                        ui.label(RichText::new("Delete downloaded game IWAD?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "\u{201c}{name}\u{201d} was downloaded by WADlock. Deleting it removes {} from disk, and any profile using it stops working until you reinstall it.",
                                path.display()
                            ))
                            .font(theme::body(14.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Delete file").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::RestoreSaveFile {
                        profile_title,
                        archive,
                        entry,
                        size,
                        ..
                    } => {
                        let archive_name = archive
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("save archive");
                        ui.label(
                            RichText::new("Restore save file?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Restore \u{201c}{entry}\u{201d} ({}) from {archive_name} into \u{201c}{profile_title}\u{201d}? A snapshot of existing saves is taken first when the folder isn't empty; other files stay untouched.",
                                    util::human_size(*size)
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Restore file").icon(Icon::Restore),
                            true,
                            true,
                        );
                    }
                    ModalState::DeleteSaveFile {
                        profile_title,
                        relative,
                        ..
                    } => {
                        ui.label(
                            RichText::new("Delete save file?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "\u{201c}{relative}\u{201d} will be deleted from \u{201c}{profile_title}\u{201d}'s saves folder. Existing automatic snapshots stay available."
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Delete save file").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::DeleteSnapshot {
                        profile_title,
                        name,
                        ..
                    } => {
                        ui.label(
                            RichText::new("Delete automatic snapshot?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Remove {name} from \u{201c}{profile_title}\u{201d}'s snapshot history? The current saves folder is untouched; other snapshots stay available."
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Delete snapshot").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::ImportLibrary { path, summary } => {
                        let file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("library.zip");
                        ui.label(
                            RichText::new("Import full library?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Replace this WADlock library with {} profile{}, {} game IWAD{}, {} map playlist{} and {} file{} ({}) from {file}?",
                                    summary.profile_count(),
                                    if summary.profile_count() == 1 { "" } else { "s" },
                                    summary.iwad_count(),
                                    if summary.iwad_count() == 1 { "" } else { "s" },
                                    summary.map_playlist_count(),
                                    if summary.map_playlist_count() == 1 { "" } else { "s" },
                                    summary.file_count,
                                    if summary.file_count == 1 { "" } else { "s" },
                                    util::human_size(summary.total_bytes)
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        if !summary.profile_titles.is_empty() {
                            ui.add_space(6.0);
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "Profiles: {}",
                                        summary
                                            .profile_titles
                                            .iter()
                                            .take(6)
                                            .cloned()
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    ))
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "WADlock saves a safety copy of the current state first. Existing profile folders with the same IDs are moved to a hidden backup folder inside the library. Game IWADs, mods and engine files stay on disk; paths from another machine may need relinking.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Import library").icon(Icon::Restore),
                            true,
                            true,
                        );
                    }
                    ModalState::RestoreSaves {
                        profile_title,
                        path,
                        file_count,
                        total_bytes,
                        from_snapshot,
                        ..
                    } => {
                        let file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("saves.zip");
                        let source = if *from_snapshot {
                            format!("the automatic snapshot {file}")
                        } else {
                            format!("the archive {file}")
                        };
                        ui.label(
                            RichText::new("Restore save files?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Replace the saves for \u{201c}{profile_title}\u{201d} with {file_count} file{} ({}) from {source}?",
                                    if *file_count == 1 { "" } else { "s" },
                                    util::human_size(*total_bytes)
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "A snapshot of current saves is taken first as a safety copy. Game IWADs, mods, settings and artwork stay untouched.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Restore saves").icon(Icon::Restore),
                            true,
                            true,
                        );
                    }
                    ModalState::ImportProfileBundle {
                        profile_title,
                        bundle,
                        path,
                        binding_warning,
                        ..
                    } => {
                        let source = if bundle.source_title.trim().is_empty() {
                            "the selected file".to_string()
                        } else {
                            format!("\u{201c}{}\u{201d}", bundle.source_title.trim())
                        };
                        let file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("profile-bundle.json");
                        ui.label(
                            RichText::new("Import profile bundle?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Apply the bundle from {source} ({file}) to \u{201c}{profile_title}\u{201d}?"
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(backup::profile_bundle_summary(bundle))
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                        ui.add_space(8.0);
                        let replace_note = if bundle.loadout.is_some() {
                            "This replaces this profile's UZDoom settings, key bindings, launch options, tags, shortcut preference and loadout list (game IWAD and ordered mods), including in-game overrides. A snapshot of current saves is taken first, but the saves themselves, artwork and Global defaults stay untouched. Local files are matched by path or hash, and missing mods stay listed for relinking."
                        } else {
                            "This replaces this profile's UZDoom settings, key bindings, launch options, tags and shortcut preference, including in-game overrides. This older bundle has no loadout list, so the game IWAD, mods, artwork and saves stay untouched. Global defaults are never changed."
                        };
                        ui.add(
                            Label::new(
                                RichText::new(replace_note)
                                    .font(theme::body(13.0))
                                    .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        if let Some(warning) = binding_warning {
                            ui.add_space(8.0);
                            ui.add(
                                Label::new(
                                    RichText::new(warning)
                                        .font(theme::body(12.5))
                                        .color(WARNING),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Import bundle").icon(Icon::Restore),
                            true,
                            true,
                        );
                    }
                    ModalState::DeleteMapPlaylist {
                        name,
                        entry_count,
                        linked_profiles,
                        ..
                    } => {
                        ui.label(
                            RichText::new("Remove playlist?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "\u{201c}{name}\u{201d} ({entry_count} map{}) will be removed from the Map Library. Its map files stay in the Map Library and can still be selected individually.",
                                    if *entry_count == 1 { "" } else { "s" }
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        if *linked_profiles > 0 {
                            ui.add_space(6.0);
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "{} profile{} currently use{} this playlist. {} switch{} back to Manual map selection, the start map returns to Default (menu), and playlist-applied map files are removed. Manually added mods and map files stay.",
                                        linked_profiles,
                                        if *linked_profiles == 1 { "" } else { "s" },
                                        if *linked_profiles == 1 { "s" } else { "" },
                                        if *linked_profiles == 1 { "It" } else { "They" },
                                        if *linked_profiles == 1 { "es" } else { "" },
                                    ))
                                    .font(theme::body(13.0))
                                    .color(WARNING),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Remove playlist").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::ForgetLibraryItem {
                        kind,
                        name,
                        preview,
                        ..
                    } => {
                        let what = kind.noun();
                        ui.label(
                            RichText::new(format!("Forget {what}?"))
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        let intro = if kind.is_pack() {
                            format!(
                                "\u{201c}{name}\u{201d} and its {} file{} will be removed from WADlock\u{2019}s library and from every profile and playlist that uses them. Files on disk are never deleted.",
                                preview.forgotten.len(),
                                if preview.forgotten.len() == 1 { "" } else { "s" },
                            )
                        } else {
                            format!(
                                "\u{201c}{name}\u{201d} will be removed from WADlock\u{2019}s library and from every profile and playlist that uses it. The file on disk is never deleted."
                            )
                        };
                        ui.add(
                            Label::new(
                                RichText::new(intro)
                                    .font(theme::body(14.0))
                                    .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        let mut lines: Vec<String> = Vec::new();
                        lines.push(format!(
                            "{} file{} removed from the shared library",
                            preview.forgotten.len(),
                            if preview.forgotten.len() == 1 { "" } else { "s" }
                        ));
                        if preview.removed_loadout_entries > 0 {
                            lines.push(format!(
                                "{} loadout entr{} removed from profiles",
                                preview.removed_loadout_entries,
                                if preview.removed_loadout_entries == 1 {
                                    "y"
                                } else {
                                    "ies"
                                }
                            ));
                        }
                        if preview.removed_profile_map_entries > 0 {
                            lines.push(format!(
                                "{} profile map file{} removed",
                                preview.removed_profile_map_entries,
                                if preview.removed_profile_map_entries == 1 { "" } else { "s" }
                            ));
                        }
                        if !preview.reset_profile_maps.is_empty() {
                            lines.push(format!(
                                "{} profile{} reset to Manual map selection and Default (menu)",
                                preview.reset_profile_maps.len(),
                                if preview.reset_profile_maps.len() == 1 { "" } else { "s" }
                            ));
                        }
                        if !preview.changed_playlists.is_empty() {
                            lines.push(format!(
                                "{} playlist{} updated ({} entr{} removed); playlists stay",
                                preview.changed_playlists.len(),
                                if preview.changed_playlists.len() == 1 { "" } else { "s" },
                                preview.removed_playlist_entries,
                                if preview.removed_playlist_entries == 1 {
                                    "y"
                                } else {
                                    "ies"
                                }
                            ));
                        }
                        if !preview.changed_profiles.is_empty() && preview.reset_profile_maps.is_empty()
                            && preview.removed_loadout_entries == 0
                            && preview.removed_profile_map_entries == 0
                        {
                            lines.push(format!(
                                "{} profile{} affected",
                                preview.changed_profiles.len(),
                                if preview.changed_profiles.len() == 1 { "" } else { "s" }
                            ));
                        }
                        widgets::inset_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for line in lines {
                                ui.horizontal(|ui| {
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(13.0),
                                        Sense::hover(),
                                    );
                                    paint_icon(
                                        ui.painter(),
                                        rect,
                                        Icon::Check,
                                        ACCENT_HOVER,
                                    );
                                    ui.add(
                                        Label::new(
                                            RichText::new(line)
                                                .font(theme::body(12.5))
                                                .color(TEXT_MUTED),
                                        )
                                        .wrap(),
                                    );
                                });
                            }
                        });
                        if preview.hybrid_files > 0 {
                            ui.add_space(8.0);
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "{} hybrid mod/map file{} also live{} in the other library and will be removed from both.",
                                        preview.hybrid_files,
                                        if preview.hybrid_files == 1 { "" } else { "s" },
                                        if preview.hybrid_files == 1 { "s" } else { "" },
                                    ))
                                    .font(theme::body(12.5))
                                    .color(WARNING),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid(format!("Forget {what}")).icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::UninstallFlatpak { id } => {
                        ui.label(
                            RichText::new("Uninstall UZDoom Flatpak?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Removes the per-user Flathub application \u{201c}{id}\u{201d} from your account and frees its disk space. Your profiles, game IWADs, mods, saves and settings stay untouched. If it was your selected engine, engine strategy switches to Auto."
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Uninstall Flatpak").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::UninstallAppImage { path, version } => {
                        let file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("UZDoom.AppImage");
                        ui.label(
                            RichText::new("Uninstall UZDoom AppImage?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(if let Some(version) = version {
                                    format!(
                                        "Deletes WADlock's downloaded UZDoom {version} AppImage from its engines folder ({}). Your profiles, game IWADs, mods, saves and settings stay untouched. If it was your selected engine, engine strategy switches to Auto.",
                                        path.display()
                                    )
                                } else {
                                    format!(
                                        "Deletes WADlock's downloaded {file} from its engines folder ({}). Your profiles, game IWADs, mods, saves and settings stay untouched. If it was your selected engine, engine strategy switches to Auto.",
                                        path.display()
                                    )
                                })
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Uninstall AppImage").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::UninstallWindowsBuild { path, version } => {
                        let shown = path.parent().unwrap_or(path.as_path());
                        ui.label(
                            RichText::new("Uninstall the official Windows build?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(if let Some(version) = version {
                                    format!(
                                        "Deletes WADlock's downloaded UZDoom {version} Windows build and its extracted files from WADlock's engines folder ({}). Your profiles, game IWADs, mods, saves and settings stay untouched. If it was your selected engine, engine strategy switches to Auto.",
                                        shown.display()
                                    )
                                } else {
                                    format!(
                                        "Deletes WADlock's downloaded UZDoom Windows build and its extracted files from WADlock's engines folder ({}). Your profiles, game IWADs, mods, saves and settings stay untouched. If it was your selected engine, engine strategy switches to Auto.",
                                        shown.display()
                                    )
                                })
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Uninstall Windows build").icon(Icon::Trash),
                            true,
                            true,
                        );
                    }
                    ModalState::ResetFlatpakOverrides { id } => {
                        ui.label(RichText::new("Reset Flatpak sandbox access?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Clears every sandbox access rule for the UZDoom Flatpak ({id}), including any you added by hand. Your files, saves and configs stay untouched; the next launch grants only the paths the profile needs."
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(18.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::danger_solid("Reset access").icon(Icon::Refresh),
                            true,
                            true,
                        );
                    }
                    ModalState::InstallUpdate { version, package } => {
                        ui.label(
                            RichText::new(format!("Install WADlock {version}?"))
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "WADlock will download the {} package from GitHub, verify its SHA-256 digest against the published GitHub asset digest, and install it for this WADlock installation.",
                                    package.label()
                                ))
                                .font(theme::body(14.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "Only the WADlock program files are updated. Your profiles, mods, saves, artwork, settings and library data are never touched.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            Label::new(
                                RichText::new(match package {
                                    updates::UpdatePackage::AppImage
                                    | updates::UpdatePackage::LinuxTarGz => {
                                        "WADlock will close automatically, restart, and reopen the new version."
                                    }
                                    updates::UpdatePackage::WindowsZip
                                    | updates::UpdatePackage::WindowsMsi => {
                                        "WADlock will close automatically, finish the installation and restart."
                                    }
                                })
                                .font(theme::body(13.0))
                                .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        modal_actions(
                            ui,
                            fresh_modal,
                            &mut decision,
                            Btn::primary("Install update").icon(Icon::Download),
                            true,
                            true,
                        );
                    }
                }
            });
        if decision.is_none() {
            if matches!(modal, ModalState::DeleteAllData { .. }) && !delete_all_confirmed {
                suppress_enter = true;
            }
            decision = modal_keyboard_decision(
                fresh_modal,
                enter_pressed && !suppress_enter,
                escape_pressed,
                response.should_close(),
            );
            if decision.is_none()
                && let ModalState::DeleteProfile {
                    id,
                    title,
                    delete_files: stored,
                } = &modal
                && *stored != delete_files
            {
                self.ui.modal = Some(ModalState::DeleteProfile {
                    id: id.clone(),
                    title: title.clone(),
                    delete_files,
                });
            }
            if decision.is_none()
                && let ModalState::DeleteAllData { confirmed: stored } = &modal
                && *stored != delete_all_confirmed
            {
                self.ui.modal = Some(ModalState::DeleteAllData {
                    confirmed: delete_all_confirmed,
                });
            }
        }
        if let Some(confirmed) = decision {
            self.ui.modal = None;
            self.modal_last_frame = None;
            if confirmed {
                match modal {
                    ModalState::DeleteProfile { id, .. } => {
                        self.delete_profile_execute(&id, delete_files)
                    }
                    ModalState::RemoveIwad { id, .. } => self.remove_iwad_execute(&id),
                    ModalState::RemoveFreedoomFile { id, name, path } => {
                        match self.release_downloaded_wad(&id, &path) {
                            Ok(()) => {
                                self.toast_info(format!("Deleted {name} from disk."));
                            }
                            Err(err) => {
                                self.toast_error(format!("Couldn't delete {name}: {err:#}"))
                            }
                        }
                    }
                    ModalState::Alert { .. } => {}
                    ModalState::DeleteAllData { confirmed: true } => {
                        self.start_delete_all_data(ctx)
                    }
                    ModalState::DeleteAllData { confirmed: false } => {
                        self.ui.modal = Some(ModalState::DeleteAllData { confirmed: false });
                    }
                    ModalState::RestoreSettings { backup, path } => {
                        self.restore_settings_execute(*backup, path)
                    }
                    ModalState::RestoreSaves {
                        profile_id, path, ..
                    } => self.restore_saves_execute(&profile_id, path),
                    ModalState::RestoreSaveFile {
                        profile_id,
                        archive,
                        entry,
                        ..
                    } => self.restore_save_file_execute(&profile_id, archive, entry),
                    ModalState::DeleteSaveFile {
                        profile_id,
                        relative,
                        ..
                    } => self.delete_save_file_execute(&profile_id, &relative),
                    ModalState::DeleteSnapshot {
                        profile_id, path, ..
                    } => self.delete_snapshot_execute(&profile_id, &path),
                    ModalState::ImportLibrary { path, .. } => self.import_library_execute(path),
                    ModalState::ImportProfileBundle {
                        profile_id,
                        bundle,
                        path,
                        ..
                    } => self.import_profile_bundle_execute(&profile_id, *bundle, path),
                    ModalState::ResetFlatpakOverrides { id } => self.start_flatpak_reset(&id),
                    ModalState::UninstallFlatpak { id } => self.start_flatpak_uninstall(&id),
                    ModalState::UninstallAppImage { path, .. } => {
                        self.start_appimage_uninstall(&path)
                    }
                    ModalState::UninstallWindowsBuild { path, .. } => {
                        self.start_windows_uninstall(&path)
                    }
                    ModalState::DeleteMapPlaylist { id, .. } => {
                        self.remove_map_playlist(&id);
                    }
                    ModalState::ForgetLibraryItem {
                        kind, name, paths, ..
                    } => self.forget_library_item(kind, &name, &paths),
                    ModalState::InstallUpdate { version, .. } => {
                        self.start_update_install(ctx, &version)
                    }
                }
                if self.close_after_alert {
                    self.close_after_alert = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn bulk_relink_overlay(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.ui.bulk_relink.clone() else {
            return;
        };
        let mut close_clicked = false;
        let mut folder_clicked = false;
        let mut apply_clicked = false;
        let mut manual_old: Option<PathBuf> = None;
        let ready = draft
            .entries
            .iter()
            .filter(|entry| entry.replacement.is_some())
            .count();
        let escape_pressed = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let enter_pressed =
            ctx.input(|input| input.key_pressed(egui::Key::Enter) && !input.modifiers.any());
        let response = egui::Modal::new(Id::unique("wadlock-bulk-relink-modal"))
            .frame(
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.3, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(22)),
            )
            .show(ctx, |ui| {
                ui.set_width(600.0);
                ui.label(
                    RichText::new(draft.kind.title())
                        .font(theme::display(23.0))
                        .color(TEXT),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!(
                        "{}  \u{00b7}  {} missing file{}",
                        draft.name,
                        draft.entries.len(),
                        if draft.entries.len() == 1 { "" } else { "s" }
                    ))
                    .font(theme::semibold(13.5))
                    .color(HIGHLIGHT),
                );
                ui.add_space(6.0);
                ui.add(
                    Label::new(
                        RichText::new(draft.kind.subtitle())
                            .font(theme::body(13.0))
                            .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    let folder_btn = ui.add_enabled(
                        !draft.busy,
                        Btn::new("Choose folder…")
                            .icon(Icon::Folder)
                            .small()
                            .height(32.0),
                    );
                    if folder_btn.clicked() {
                        folder_clicked = true;
                    }
                    let folder_text = draft
                        .folder
                        .as_ref()
                        .map(|folder| pretty_path(folder))
                        .unwrap_or_else(|| {
                            if draft.entries.len() == 1 {
                                "Match the missing file by name in a folder".to_string()
                            } else {
                                "Auto-match missing files by name in one folder".to_string()
                            }
                        });
                    ui.add(
                        Label::new(
                            RichText::new(folder_text)
                                .font(theme::mono(11.0))
                                .color(if draft.folder.is_some() {
                                    TEXT_MUTED
                                } else {
                                    TEXT_FAINT
                                }),
                        )
                        .truncate(),
                    );
                });
                if let Some(summary) = draft.summary.as_deref() {
                    ui.add_space(6.0);
                    ui.add(
                        Label::new(
                            RichText::new(summary)
                                .font(theme::body(12.0))
                                .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(10.0);
                crate::options::row_divider(ui);
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("wadlock-bulk-relink-files")
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for entry in &draft.entries {
                            egui::Frame::new()
                                .fill(INPUT)
                                .stroke(Stroke::new(1.0, alpha(BORDER, 210)))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(12, 9))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let text_w = (ui.available_width() - 112.0).max(180.0);
                                        ui.vertical(|ui| {
                                            ui.set_width(text_w);
                                            let old_name = entry
                                                .old_path
                                                .file_name()
                                                .and_then(|name| name.to_str())
                                                .unwrap_or("file");
                                            ui.add(
                                                Label::new(
                                                    RichText::new(old_name)
                                                        .font(theme::semibold(13.5))
                                                        .color(TEXT),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(entry.old_path.display().to_string());
                                            if !entry.required_maps.is_empty() {
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(format!(
                                                            "Playlist slots: {}",
                                                            entry.required_maps.join(", ")
                                                        ))
                                                        .font(theme::body(11.5))
                                                        .color(TEXT_FAINT),
                                                    )
                                                    .truncate(),
                                                );
                                            }
                                            let old_parent = pretty_path(
                                                entry.old_path.parent().unwrap_or(Path::new("")),
                                            );
                                            ui.add(
                                                Label::new(
                                                    RichText::new(format!(
                                                        "From {old_parent}"
                                                    ))
                                                    .font(theme::mono(10.5))
                                                    .color(TEXT_FAINT),
                                                )
                                                .truncate(),
                                            );
                                            if let Some(replacement) = &entry.replacement {
                                                let new_name = replacement
                                                    .file_name()
                                                    .and_then(|name| name.to_str())
                                                    .unwrap_or("file");
                                                let new_parent = pretty_path(
                                                    replacement.parent().unwrap_or(Path::new("")),
                                                );
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(format!(
                                                            "\u{2192} {new_name}  \u{00b7}  {new_parent}"
                                                        ))
                                                        .font(theme::body(12.0))
                                                        .color(HIGHLIGHT),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(replacement.display().to_string());
                                            } else {
                                                ui.label(
                                                    RichText::new("Not matched yet")
                                                        .font(theme::body(12.0))
                                                        .color(TEXT_FAINT),
                                                );
                                            }
                                            if let Some(message) = entry.message.as_deref() {
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(message)
                                                            .font(theme::body(11.5))
                                                            .color(WARNING),
                                                    )
                                                    .wrap(),
                                                );
                                            }
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                let label = if entry.replacement.is_some() {
                                                    "Change file…"
                                                } else {
                                                    "Choose file…"
                                                };
                                                if ui
                                                    .add_enabled(
                                                        !draft.busy,
                                                        Btn::new(label).small().height(28.0),
                                                    )
                                                    .clicked()
                                                {
                                                    manual_old = Some(entry.old_path.clone());
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    });

                ui.add_space(8.0);
                crate::options::row_divider(ui);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let ready_text = if ready == 0 {
                        if draft.entries.len() == 1 {
                            "Choose a folder or pick a file to relink.".to_string()
                        } else {
                            "Choose a folder or pick files to relink.".to_string()
                        }
                    } else if draft.entries.len() == ready {
                        format!(
                            "{} file{} ready",
                            ready,
                            if ready == 1 { "" } else { "s" }
                        )
                    } else {
                        format!(
                            "{} of {} files ready",
                            ready,
                            draft.entries.len()
                        )
                    };
                    ui.label(
                        RichText::new(ready_text)
                            .font(theme::body(12.0))
                            .color(TEXT_FAINT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let primary_label = if ready == 0 {
                            "Relink files".to_string()
                        } else if ready == draft.entries.len() {
                            format!(
                                "Relink {ready} file{}",
                                if ready == 1 { "" } else { "s" }
                            )
                        } else {
                            format!("Relink {ready} of {} files", draft.entries.len())
                        };
                        if ui
                            .add_enabled(
                                !draft.busy && ready > 0,
                                Btn::primary(primary_label)
                                    .icon(Icon::Link)
                                    .small()
                                    .height(32.0),
                            )
                            .clicked()
                        {
                            apply_clicked = true;
                        }
                        if ui
                            .add_enabled(
                                !draft.busy,
                                Btn::new("Cancel").small().height(32.0),
                            )
                            .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });
            });
        if (response.should_close() || escape_pressed) && !draft.busy {
            close_clicked = true;
        }
        if enter_pressed && ready > 0 && !draft.busy {
            apply_clicked = true;
        }
        if close_clicked {
            self.ui.bulk_relink = None;
            self.modal_last_frame = None;
            return;
        }
        if folder_clicked {
            self.choose_bulk_relink_folder(draft.id);
        }
        if let Some(old_path) = manual_old {
            self.choose_bulk_relink_file(draft.id, old_path);
        }
        if apply_clicked {
            self.apply_bulk_relink(draft.id);
        }
    }

    /// Delete an IWAD file that lives in WADlock's own WAD folder.
    fn release_downloaded_wad(&mut self, iwad_id: &str, path: &Path) -> anyhow::Result<()> {
        let wads_dir = std::fs::canonicalize(&self.paths.wads_dir)
            .unwrap_or_else(|_| self.paths.wads_dir.clone());
        let file_dir = path
            .parent()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        if file_dir.as_deref() != Some(wads_dir.as_path()) {
            anyhow::bail!("Refusing to delete a file outside WADlock's WAD folder.");
        }
        let used = self
            .state
            .profiles
            .iter()
            .any(|p| p.iwad_id.as_deref() == Some(iwad_id));
        if used {
            anyhow::bail!(
                "A profile still uses this game IWAD. Switch or delete that profile first."
            );
        }
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        self.state.iwads.retain(|w| w.id != iwad_id);
        self.dirty();
        self.save_now();
        Ok(())
    }

    fn job_overlay(&mut self, ctx: &egui::Context) {
        let cards: Vec<JobCardSnapshot> = self
            .jobs
            .iter()
            .filter(|active| !active.handle.silent)
            .map(|active| {
                let job = &active.handle;
                JobCardSnapshot {
                    lane: active.lane,
                    label: job.label.clone(),
                    stage: job.progress.stage(),
                    fraction: job.progress.fraction(),
                    done: job.progress.done(),
                    total: job.progress.total(),
                    cancellable: job.cancellable,
                    cancelling: job.cancel.load(Ordering::Relaxed),
                }
            })
            .collect();
        if cards.is_empty() {
            return;
        }

        let mut cancel_lane: Option<JobLane> = None;
        Area::new(Id::unique("wadlock-job"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -18.0))
            .interactable(true)
            .movable(false)
            .show(ctx, |ui| {
                ui.with_layout(Layout::bottom_up(egui::Align::Max), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for card in cards.iter().rev() {
                        Frame::new()
                            .fill(ELEVATED)
                            .stroke(Stroke::new(1.0, BORDER_STRONG))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin::same(16))
                            .show(ui, |ui| {
                                ui.set_width(340.0);
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(17.0).color(ACCENT));
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(&card.label)
                                            .font(theme::semibold(14.5))
                                            .color(TEXT),
                                    );
                                });
                                if !card.stage.is_empty() {
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(&card.stage)
                                            .font(theme::body(12.5))
                                            .color(TEXT_MUTED),
                                    );
                                }
                                ui.add_space(8.0);
                                widgets::progress_bar(
                                    ui,
                                    if card.cancellable {
                                        card.fraction
                                    } else {
                                        None
                                    },
                                    340.0,
                                    7.0,
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    let detail = match (card.total, card.fraction) {
                                        (Some(total), Some(f)) => format!(
                                            "{} of {}  ·  {:.0}%",
                                            util::human_size(card.done),
                                            util::human_size(total),
                                            f * 100.0
                                        ),
                                        _ => {
                                            if card.cancellable {
                                                "Downloading…".to_string()
                                            } else {
                                                "Working…".to_string()
                                            }
                                        }
                                    };
                                    ui.label(
                                        RichText::new(detail)
                                            .font(theme::body(12.0))
                                            .color(TEXT_FAINT),
                                    );
                                    ui.with_layout(
                                        Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if card.cancellable {
                                                let text = if card.cancelling {
                                                    "Cancelling…"
                                                } else {
                                                    "Cancel"
                                                };
                                                if ui
                                                    .add_enabled(
                                                        !card.cancelling,
                                                        Btn::new(text).small(),
                                                    )
                                                    .clicked()
                                                {
                                                    cancel_lane = Some(card.lane);
                                                }
                                            }
                                        },
                                    );
                                });
                            });
                    }
                });
            });
        if let Some(lane) = cancel_lane {
            self.cancel_job(lane);
        }
    }

    fn toast_overlay(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let toasts = self.toasts.clone();
        Area::new(Id::unique("wadlock-toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_TOP, vec2(-20.0, 18.0))
            .interactable(true)
            .movable(false)
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                ui.with_layout(Layout::top_down(egui::Align::Min), |ui| {
                    for toast in &toasts {
                        let (color, icon) = match toast.kind {
                            ToastKind::Success => (SUCCESS, Icon::Check),
                            ToastKind::Error => (DANGER, Icon::Warning),
                            ToastKind::Info => (INFO, Icon::Info),
                        };
                        Frame::new()
                            .fill(ELEVATED)
                            .stroke(Stroke::new(1.0, alpha(color, 120)))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(14, 11))
                            .show(ui, |ui| {
                                ui.set_max_width(360.0);
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                                    paint_icon(ui.painter(), r, icon, color);
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&toast.text)
                                                .font(theme::body(13.5))
                                                .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                        ui.add_space(6.0);
                    }
                });
            });
    }
}

impl WadlockApp {
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let relink_target = self
            .ui
            .relink_drop_target
            .take()
            .and_then(|(target, rect)| {
                let pointer = ctx.input(|i| i.pointer.latest_pos());
                pointer
                    .is_some_and(|pointer| rect.contains(pointer))
                    .then_some(target)
            });
        let dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        if dropped.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = dropped
            .into_iter()
            .map(|file| file.path().to_path_buf())
            .collect();
        if paths.is_empty() {
            return;
        }
        if let Some(target) = relink_target
            && let Some(path) = paths.iter().find(|path| path.is_file()).cloned()
        {
            self.choose_relink_file(target, path);
            return;
        }
        match self.view.clone() {
            View::Profile(profile_id) => {
                let mods = library::collect_mod_drop_paths(&paths);
                if mods.is_empty() {
                    self.toast_info(
                        "No supported mod files (WAD, PK3/ZIP, PK7, DeHackEd) were found in the dropped items.",
                    );
                } else {
                    self.toast_info(format!(
                        "Adding {} dropped mod file{}…",
                        mods.len(),
                        if mods.len() == 1 { "" } else { "s" }
                    ));
                    self.apply_added_mods(&profile_id, mods);
                }
            }
            View::Mods => {
                let mods = library::collect_mod_drop_paths(&paths);
                if mods.is_empty() {
                    self.toast_info(
                        "No supported mod files (WAD, PK3/ZIP, PK7, DeHackEd) were found in the dropped items.",
                    );
                } else {
                    self.toast_info(format!(
                        "Adding {} dropped mod file{} to the Mod Library…",
                        mods.len(),
                        if mods.len() == 1 { "" } else { "s" }
                    ));
                    self.apply_added_library_mods(mods, LibraryAddTarget::Mods);
                }
            }
            View::Maps => {
                let mods = library::collect_mod_drop_paths(&paths);
                if mods.is_empty() {
                    self.toast_info(
                        "No supported map files (WAD, PK3/ZIP, PK7) were found in the dropped items.",
                    );
                } else {
                    self.toast_info(format!(
                        "Adding {} dropped file{} to the Map Library…",
                        mods.len(),
                        if mods.len() == 1 { "" } else { "s" }
                    ));
                    self.apply_added_library_mods(mods, LibraryAddTarget::Maps);
                }
            }
            _ => {
                self.toast_info(
                    "Open a profile to add mods to its loadout, or open Mod Library or Map Library to register files.",
                );
            }
        }
    }
}

// ── eframe entry points ────────────────────────────────────────────────────

/// Re-render every demo profile hero from the fixture's background and logo
/// files with this build's current hero composition. Screenshot mode runs this
/// before painting so capture never reuses a stale pre-rendered header from the
/// checked-in fixture (for example an older ringed hero from a previous beta).
fn refresh_screenshot_heroes(state: &AppState, paths: &AppPaths) {
    for profile in &state.profiles {
        if let Err(err) = library::refresh_profile_hero_for_profile(state, paths, &profile.id) {
            eprintln!(
                "WADlock: couldn't refresh screenshot hero for {}: {err:#}",
                profile.id
            );
        }
    }
}

/// Collapse runs of consecutive pointer-move events into the latest position.
/// A 1-2 kHz mouse can leave several `WM_MOUSEMOVE` events in egui's input
/// before one frame is painted; only the final pointer position matters for
/// hit-testing and hover, while button events (which carry their own position)
/// keep their place in the event stream.
fn coalesce_pointer_moves(events: &mut Vec<egui::Event>) {
    if events.len() < 2 {
        return;
    }
    let mut coalesced = Vec::with_capacity(events.len());
    for event in events.drain(..) {
        if let egui::Event::PointerMoved(pos) = event {
            if let Some(egui::Event::PointerMoved(previous)) = coalesced.last_mut() {
                *previous = pos;
            } else {
                coalesced.push(egui::Event::PointerMoved(pos));
            }
        } else {
            coalesced.push(event);
        }
    }
    *events = coalesced;
}

impl eframe::App for WadlockApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        coalesce_pointer_moves(&mut raw_input.events);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.startup_ui_housekeeping_delay > 0 {
            self.startup_ui_housekeeping_delay -= 1;
            if self.startup_ui_housekeeping_delay == 0 {
                self.sync_file_watches();
                self.prewarm_sidebar_text_cache();
                ctx.request_repaint();
            }
        }
        if self.ui.options.keymap_capture.is_some() {
            if self.ui.options.keymap_capture_gamepad.is_none()
                && let Some(id) = self.gamepad.pop_press()
            {
                self.ui.options.keymap_capture_gamepad = Some(id);
                ctx.request_repaint();
            }
        } else {
            self.ui.options.keymap_capture_gamepad = None;
            self.gamepad.set_active(false);
        }
        self.poll_engine_probe();
        self.poll_dialog();
        self.poll_report();
        self.poll_jobs();
        self.poll_games();
        self.poll_file_watcher();
        self.poll_file_checks();
        self.poll_auto_refresh();
        self.poll_artwork_job();
        self.maybe_start_artwork_job();
        self.images.poll(ctx);
        if !self.prefetch_started && self.startup_ui_housekeeping_delay == 0 {
            self.prefetch_started = true;
            self.start_artwork_prewarm();
        }
        self.poll_artwork_prefetch(ctx);
        self.maybe_check_wadlock_update(ctx);
        self.expire_toasts();
        let onboarding_step = self.ui.onboarding.step;
        if self.ui.last_onboarding_step != Some(onboarding_step) {
            if onboarding_step == OnboardingStep::Display {
                let _ = launch::refresh_displays();
            }
            self.ui.last_onboarding_step = Some(onboarding_step);
        }
        self.handle_keyboard_shortcuts(ctx);
        self.maybe_autosave_profile_draft();
        self.handle_dropped_files(ctx);
        self.sync_discord_presence();
        let focused = ctx.input(|i| i.focused);
        if focused && !self.window_focused {
            self.window_focused = true;
            self.mark_file_checks_stale();
            self.report_key_cache.clear();
            self.sync_file_watches();
            self.sync_runtime_changes();
            if self.merge_external_play_stats() {
                self.dirty();
            }
        } else {
            self.window_focused = focused;
        }
        if let Some(delay) = focused_repaint_delay(focused) {
            ctx.request_repaint_after(delay);
        }
        self.poll_state_writer();
        self.flush_save();
        if self
            .active_games
            .iter()
            .any(|game| matches!(game.wait, GameWait::Fallback(_)))
        {
            // Only the rare fallback path uses a timer; normal game exits wake
            // the UI from the `wadlock-game-wait` thread.
            ctx.request_repaint_after(Duration::from_millis(350));
        }
        if self.artwork_job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        } else if !self.pending_artwork.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        if self.jobs.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if self.pending_report.is_some() {
            // Normally the worker wakes us via request_repaint; this also
            // notices a worker that died without sending a result.
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// Only native window geometry is persisted by eframe (`window.ron`);
    /// WADlock keeps its own library/UI state in `state.json`.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    #[cfg(not(target_os = "windows"))]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.finish_on_exit();
    }

    #[cfg(target_os = "windows")]
    fn on_exit(&mut self) {
        self.finish_on_exit();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.state.first_run_complete {
            self.onboarding_view(ui);
        } else {
            self.main_view(ui);
        }
        self.overlays(&ctx);
        self.gamepad
            .set_active(self.ui.options.keymap_capture.is_some());
        if self.dirty {
            // Make sure `logic` wakes up to flush the debounced save even if
            // no further input or animation would repaint the window.
            ctx.request_repaint_after(Duration::from_millis(280));
        }
        if self
            .ui
            .draft
            .as_ref()
            .is_some_and(|draft| draft.dirty && !draft.title.trim().is_empty())
        {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

/// Cached sidebar text painting: layouts are keyed by placeholder color so
/// expanding/collapsing can fade text by overriding only the painted color.
fn sidebar_text(
    ctx: &egui::Context,
    painter: &egui::Painter,
    anchor: egui::Pos2,
    align: Align2,
    text: impl ToString,
    font: egui::FontId,
    color: Color32,
) {
    let galley =
        ctx.fonts_mut(|fonts| fonts.layout_delayed_color(text.to_string(), font, f32::INFINITY));
    let size = galley.size();
    let sign = align.to_sign();
    let x = anchor.x
        - if sign.x > 0.0 {
            size.x
        } else if sign.x == 0.0 {
            size.x / 2.0
        } else {
            0.0
        };
    let y = anchor.y
        - if sign.y > 0.0 {
            size.y
        } else if sign.y == 0.0 {
            size.y / 2.0
        } else {
            0.0
        };
    painter.galley_with_override_text_color(pos2(x, y), galley, color);
}

fn sidebar_text_width(ctx: &egui::Context, text: &str, font: egui::FontId) -> f32 {
    ctx.fonts_mut(|fonts| fonts.layout_delayed_color(text.to_owned(), font, f32::INFINITY))
        .size()
        .x
}

// ── Loadout actions dispatched from the detail view ────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadoutAction {
    Move(usize, isize),
    MoveTo(usize, usize),
    Toggle(usize, bool),
    Remove(usize),
    AddFromLibrary(PathBuf),
    SuggestOrder,
    SetIwad(String),
    RegenerateArt,
}

// ── Sidebar helper widgets ─────────────────────────────────────────────────

/// Scrollable, padded page wrapper used by every full-screen view.
pub fn page_scroll<R>(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    page_scroll_opts(ui, id_salt, false, add)
}

/// Like `page_scroll`, optionally jumping back to the top for this frame.
pub fn page_scroll_opts<R>(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    reset: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let mut area = ScrollArea::vertical()
        .id_salt(id_salt)
        .auto_shrink([false, false]);
    if reset {
        area = area.vertical_scroll_offset(0.0);
    }
    if let Some(y) = crate::screenshots::page_scroll_y() {
        area = area.vertical_scroll_offset(y);
    }
    theme::accent_scroll_area(ui, area, |ui| {
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                right: 24,
                top: 22,
                bottom: 26,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui)
            })
            .inner
    })
}

/// Index of the most recently played profile, if any profile has been played.
/// Ties fall back to the profile id so the Library and Quick Launch always
/// agree on which profile is the last played one.
pub(crate) fn latest_played_index(profiles: &[Profile]) -> Option<usize> {
    profiles
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            a.last_played
                .cmp(&b.last_played)
                .then_with(|| b.id.cmp(&a.id))
        })
        .filter(|(_, profile)| profile.last_played.is_some())
        .map(|(index, _)| index)
}

/// Sidebar Quick Launch row limits. The last played profile is always pinned
/// to the first visible row (even when favourites fill the sidebar or the
/// window is short), then the remaining slots follow favourites, recency and
/// title.
fn quick_launch_order(profiles: &[Profile], visible: usize) -> Vec<usize> {
    if visible == 0 || profiles.is_empty() {
        return Vec::new();
    }
    let pinned = latest_played_index(profiles);
    let mut order: Vec<usize> = (0..profiles.len())
        .filter(|&index| Some(index) != pinned)
        .collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&profiles[a], &profiles[b]);
        b.favorite
            .cmp(&a.favorite)
            .then_with(|| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    if let Some(pinned) = pinned {
        order.insert(0, pinned);
    }
    order.truncate(visible);
    order
}

/// Stable comparator for all library sorts (shared by sorting and hero lookup).
pub(crate) fn compare_profiles(a: &Profile, b: &Profile, sort: LibrarySort) -> std::cmp::Ordering {
    match sort {
        LibrarySort::Title => a
            .title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.id.cmp(&b.id)),
        LibrarySort::RecentlyAdded => b
            .created_at
            .cmp(&a.created_at)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
        LibrarySort::RecentlyPlayed => b
            .last_played
            .unwrap_or(0)
            .cmp(&a.last_played.unwrap_or(0))
            .then_with(|| b.favorite.cmp(&a.favorite))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
    }
}

fn modal_keyboard_decision(
    fresh_modal: bool,
    enter_pressed: bool,
    escape_pressed: bool,
    should_close: bool,
) -> Option<bool> {
    if should_close {
        return Some(false);
    }
    if fresh_modal {
        return None;
    }
    if enter_pressed {
        Some(true)
    } else if escape_pressed {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_profile(id: &str, title: &str, favorite: bool, last_played: Option<u64>) -> Profile {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": title,
            "favorite": favorite,
            "last_played": last_played,
            "created_at": 0,
            "updated_at": 0,
        }))
        .unwrap()
    }

    #[test]
    fn quick_launch_keeps_the_last_played_profile_visible() {
        let profiles = vec![
            test_profile("fav-a", "Favourite A", true, None),
            test_profile("fav-b", "Favourite B", true, Some(10)),
            test_profile("recent", "Last Played", false, Some(50)),
            test_profile("older", "Older", false, Some(20)),
        ];

        assert_eq!(latest_played_index(&profiles), Some(2));
        // The last played profile stays first even though there are favourites
        // and only one sidebar row fits.
        assert_eq!(quick_launch_order(&profiles, 1), vec![2]);
        assert_eq!(quick_launch_order(&profiles, 3), vec![2, 1, 0]);
        assert!(quick_launch_order(&profiles, 0).is_empty());

        let unplayed = vec![
            test_profile("b", "Bravo", false, None),
            test_profile("a", "Alpha", true, None),
        ];
        assert_eq!(latest_played_index(&unplayed), None);
        assert_eq!(quick_launch_order(&unplayed, 2), vec![1, 0]);
    }

    #[test]
    fn sidebar_quick_action_right_click_plays_only_when_collapsed() {
        assert_eq!(
            sidebar_quick_action(false, true, true),
            SidebarQuickAction::Play
        );
        assert_eq!(
            sidebar_quick_action(false, true, false),
            SidebarQuickAction::None
        );
        assert_eq!(
            sidebar_quick_action(true, false, true),
            SidebarQuickAction::Open
        );
        assert_eq!(
            sidebar_quick_action(true, false, false),
            SidebarQuickAction::Open
        );
        assert_eq!(
            sidebar_quick_action(false, false, false),
            SidebarQuickAction::None
        );
    }

    #[test]
    fn sidebar_width_animates_between_rail_and_expanded() {
        assert_eq!(sidebar_width_for_progress(-1.0), SIDEBAR_COLLAPSED_W);
        assert_eq!(sidebar_width_for_progress(0.0), SIDEBAR_COLLAPSED_W);
        let mid = sidebar_width_for_progress(0.5);
        assert!(mid > SIDEBAR_COLLAPSED_W && mid < SIDEBAR_EXPANDED_W);
        assert_eq!(sidebar_width_for_progress(1.0), SIDEBAR_EXPANDED_W);
        assert_eq!(sidebar_width_for_progress(2.0), SIDEBAR_EXPANDED_W);
        assert_eq!(sidebar_animation_ease(0.0), 0.0);
        assert_eq!(sidebar_animation_ease(1.0), 1.0);
        assert!((sidebar_animation_ease(0.5) - 0.5).abs() < 1e-6);
        // Smoothstep starts slower than quadratic_out, avoiding a first-frame kick.
        assert!(sidebar_animation_ease(0.1) < 0.1);
    }

    #[test]
    fn quick_launch_grows_to_fit_sidebar_height() {
        // Six profiles fit in a default-height window with no overflow button.
        assert_eq!(quick_launch_visible_count(6, 620.0, 8.0), 6);
        // With many profiles, show as many rows as fit plus room for +N in Library.
        let many = quick_launch_visible_count(30, 620.0, 8.0);
        assert!((8..30).contains(&many));
        assert_eq!(quick_launch_visible_count(30, 420.0, 8.0), 5);
        // Short windows still show one row and use the overflow link.
        assert_eq!(quick_launch_visible_count(6, 80.0, 8.0), 1);
        assert_eq!(quick_launch_visible_count(0, 620.0, 8.0), 0);
        // Unexpectedly L-shaped available height never drops below one row.
        assert_eq!(quick_launch_visible_count(6, -100.0, 8.0), 1);
    }

    #[cfg(windows)]
    #[test]
    fn probe_engine_resolves_extracted_windows_build() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("uzdoom.exe");
        std::fs::write(&exe, b"").unwrap();
        let mut state = AppState::default();
        state.engine.kind = EngineKind::WindowsZip;
        state.engine.windows_path = Some(exe);
        state.engine.windows_version = Some("5.0.4".into());
        let status = probe_engine(&state);
        assert!(status.ready());
        assert!(status.windows_ok);
        assert_eq!(status.summary, "Official Windows build 5.0.4");
    }

    #[test]
    fn game_wait_thread_reports_exit_without_polling() {
        let exe = std::env::current_exe().unwrap();
        let child = std::process::Command::new(exe)
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let receiver = spawn_game_waiter(child, Instant::now(), egui::Context::default()).unwrap();
        let secs = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("wait thread should report exit");
        assert!(secs <= 10);
    }

    #[test]
    fn auto_refresh_queue_debounces_and_resets_quiet_window() {
        let t0 = Instant::now();
        let mut queue = AutoRefreshQueue::default();
        let a = PathBuf::from("/tmp/a.pk3");
        let b = PathBuf::from("/tmp/b.pk3");
        queue.queue([a.clone()], t0);
        assert_eq!(queue.deadline(), Some(t0 + AUTO_REFRESH_QUIET));
        queue.queue([b.clone()], t0 + Duration::from_millis(500));
        assert_eq!(
            queue.deadline(),
            Some(t0 + Duration::from_millis(500) + AUTO_REFRESH_QUIET)
        );
        assert!(queue.take_if_due(t0 + AUTO_REFRESH_QUIET).is_empty());
        let due = queue.take_if_due(t0 + Duration::from_millis(500) + AUTO_REFRESH_QUIET);
        assert_eq!(due, vec![a, b]);
        assert!(queue.deadline().is_none());
        assert!(queue.take_if_due(t0 + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn file_check_cache_reuses_fresh_checks_until_ttl_and_revalidates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.pk3");
        std::fs::write(&path, b"abc").unwrap();
        let stamp = util::file_stamp(&path).unwrap();
        let entry: ModEntry = serde_json::from_value(serde_json::json!({
            "path": path,
            "size": stamp.len,
            "file_mtime": stamp.modified,
            "file_ctime": stamp.changed,
            "sha256": "abc123",
        }))
        .unwrap();
        let mut cache = FileCheckCache::default();
        let t0 = Instant::now();
        let first = cache.get_at(&path, t0);
        assert!(first.present());
        assert!(first.parent_exists());
        assert!(!first.needs_refresh(&entry));

        // The file changes, but a check inside the TTL reuses the cached stamp.
        std::fs::write(&path, b"abcdef").unwrap();
        let cached = cache.get_at(&path, t0 + Duration::from_millis(500));
        assert!(!cached.needs_refresh(&entry));

        // After the TTL the cached entry is re-stat'ed and sees the new size.
        let fresh = cache.get_at(&path, t0 + FILE_CHECK_TTL + Duration::from_millis(1));
        assert!(fresh.present());
        assert!(fresh.needs_refresh(&entry));
        assert_eq!(fresh.stamp.unwrap().len, 6);

        // Explicit invalidation (used by add/forget/refresh/focus events)
        // re-stats immediately instead of waiting for the TTL.
        std::fs::write(&path, b"abcdefghi").unwrap();
        cache.remove(&path);
        let invalidated = cache.get_at(&path, t0 + FILE_CHECK_TTL + Duration::from_millis(2));
        assert_eq!(invalidated.stamp.unwrap().len, 9);

        let missing_path = dir.path().join("gone.pk3");
        let missing = cache.get_at(&missing_path, t0);
        assert!(!missing.present());
        assert!(missing.parent_exists());
    }

    #[test]
    fn async_file_checks_optimistically_return_and_ignore_stale_results() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.pk3");
        std::fs::write(&path, b"abc").unwrap();
        let mut cache = FileCheckCache::default();
        let t0 = Instant::now();

        let (first, token) = cache.lookup_async(&path, t0);
        assert!(token.is_some());
        assert!(first.present());
        let (pending, duplicate) = cache.lookup_async(&path, t0);
        assert!(pending.present());
        assert!(duplicate.is_none(), "a pending path is not queued twice");

        let real = stat_file_check(&path);
        let token = token.unwrap();
        assert!(cache.apply_refresh(&path, token, real, t0));
        assert!(!cache.apply_refresh(&path, token, real, t0));

        let (stale, refresh) =
            cache.lookup_async(&path, t0 + FILE_CHECK_TTL + Duration::from_millis(1));
        assert!(stale.present());
        let refresh = refresh.unwrap();
        cache.remove(&path);
        assert!(!cache.apply_refresh(&path, refresh, real, t0));

        let missing_path = dir.path().join("gone.pk3");
        let (optimistic, missing_token) = cache.lookup_async(&missing_path, t0);
        assert!(optimistic.present());
        let missing_token = missing_token.unwrap();
        let real_missing = stat_file_check(&missing_path);
        assert!(cache.apply_refresh(&missing_path, missing_token, real_missing, t0));
        assert!(!cache.lookup_async(&missing_path, t0).0.present());

        cache.mark_all_stale();
        let (still_missing, requeued) =
            cache.lookup_async(&missing_path, t0 + Duration::from_millis(1));
        assert!(!still_missing.present());
        assert!(requeued.is_some());
    }

    #[test]
    fn state_writer_serializes_snapshots_and_writes_latest_state() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        let mut writer = StateWriter::new(egui::Context::default());
        let state = Arc::new(AppState::default());
        assert!(writer.dispatch(&paths, Arc::clone(&state)));
        assert!(writer.wait_idle().is_none());
        let loaded = state::load_state(&paths).unwrap();
        assert!(!loaded.state.first_run_complete);

        let mut updated = (*state).clone();
        updated.first_run_complete = true;
        updated.ui.sidebar_expanded = false;
        assert!(writer.dispatch(&paths, Arc::new(updated)));
        assert!(writer.wait_idle().is_none());
        let loaded = state::load_state(&paths).unwrap();
        assert!(loaded.state.first_run_complete);
        assert!(!loaded.state.ui.sidebar_expanded);
    }

    #[test]
    fn shared_state_snapshots_are_copy_on_write() {
        let mut state = SharedState::new(AppState::default());
        let snapshot = state.snapshot();
        assert_eq!(Arc::strong_count(&state.0), 2);
        // Mutating while a background snapshot is alive clones once and leaves
        // the snapshot untouched.
        state.first_run_complete = true;
        assert!(state.first_run_complete);
        assert!(!snapshot.first_run_complete);
        assert_eq!(Arc::strong_count(&state.0), 1);
        // With no other owner, later mutations edit in place.
        state.first_run_complete = false;
        assert_eq!(Arc::strong_count(&state.0), 1);
    }

    #[test]
    fn report_key_uses_current_state_order_not_stale_snapshot() {
        let mod_a = PathBuf::from("/tmp/wadlock-key-test-a.pk3");
        let mod_b = PathBuf::from("/tmp/wadlock-key-test-b.pk3");
        let profile_json = |mods: serde_json::Value| {
            serde_json::from_value::<Profile>(serde_json::json!({
                "id": "p",
                "title": "P",
                "created_at": 0,
                "updated_at": 0,
                "mods": mods,
            }))
            .unwrap()
        };
        let stale = profile_json(serde_json::json!([{"path": mod_a}, {"path": mod_b}]));
        let current = profile_json(serde_json::json!([{"path": mod_b}, {"path": mod_a}]));
        let mut state = AppState::default();
        state.profiles.push(current.clone());

        let stale_key = WadlockApp::compute_report_key(&state, &stale);
        let current_key = WadlockApp::compute_report_key(&state, &current);
        assert_ne!(stale_key, current_key);
        let authoritative = report_key_fingerprint(&state, state.profile("p").unwrap(), |path| {
            Some(util::file_stamp(path))
        })
        .unwrap();
        assert_eq!(authoritative, current_key);
    }

    #[test]
    fn report_key_queries_every_path_while_pending() {
        let mod_a = PathBuf::from("/tmp/wadlock-key-pending-a.pk3");
        let mod_b = PathBuf::from("/tmp/wadlock-key-pending-b.pk3");
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "id": "p",
            "title": "P",
            "created_at": 0,
            "updated_at": 0,
            "mods": [{"path": mod_a}, {"path": mod_b}],
        }))
        .unwrap();
        let state = AppState::default();
        let mut queried = Vec::new();
        let key = report_key_fingerprint(&state, &profile, |path| {
            queried.push(path.to_path_buf());
            None
        });
        assert!(key.is_none());
        assert_eq!(queried, vec![mod_a, mod_b]);
    }

    #[test]
    fn modal_actions_focus_cancel_and_keyboard_activates_it() {
        let ctx = egui::Context::default();
        let mut decision: Option<bool> = None;
        let mut run = |fresh: bool, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::Modal::new(egui::Id::unique("modal-actions-test")).show(ui.ctx(), |ui| {
                    modal_actions(
                        ui,
                        fresh,
                        &mut decision,
                        Btn::primary("Confirm"),
                        true,
                        true,
                    );
                });
            });
            output.textures_delta.clear();
        };
        run(true, Vec::new());
        // Initial focus moved to Cancel; Enter/Space then activate it rather
        // than triggering the primary action.
        run(
            false,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(decision, Some(false));

        // Without Cancel (e.g. an alert), initial focus goes to the primary OK.
        decision = None;
        let mut run_alert = |fresh: bool, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::Modal::new(egui::Id::unique("modal-alert-test")).show(ui.ctx(), |ui| {
                    modal_actions(ui, fresh, &mut decision, Btn::primary("OK"), false, false);
                });
            });
            output.textures_delta.clear();
        };
        run_alert(true, Vec::new());
        run_alert(
            false,
            vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(decision, Some(false));
    }

    #[test]
    fn modal_keyboard_confirm_cancel_and_fresh_frame_guard() {
        // Opening a modal with Enter must not immediately confirm it.
        assert_eq!(modal_keyboard_decision(true, true, false, false), None);
        // Subsequent Enter confirms; Escape or a close request cancels.
        assert_eq!(
            modal_keyboard_decision(false, true, false, false),
            Some(true)
        );
        assert_eq!(
            modal_keyboard_decision(false, false, true, false),
            Some(false)
        );
        assert_eq!(
            modal_keyboard_decision(false, true, false, true),
            Some(false)
        );
        assert_eq!(modal_keyboard_decision(false, false, false, false), None);
    }
    #[test]
    fn shortcut_digits_map_to_main_views() {
        assert_eq!(
            shortcut_view_for_digit(egui::Key::Num1),
            Some(View::Library)
        );
        assert_eq!(shortcut_view_for_digit(egui::Key::Num2), Some(View::Engine));
        assert_eq!(shortcut_view_for_digit(egui::Key::Num3), Some(View::Mods));
        assert_eq!(shortcut_view_for_digit(egui::Key::Num4), Some(View::Maps));
        assert_eq!(
            shortcut_view_for_digit(egui::Key::Num5),
            Some(View::Options)
        );
        assert_eq!(
            shortcut_view_for_digit(egui::Key::Num6),
            Some(View::Settings)
        );
        assert_eq!(shortcut_view_for_digit(egui::Key::Num7), None);
    }

    #[test]
    fn profile_draft_waits_for_debounce_and_nonempty_title() {
        let t0 = Instant::now();
        let mut draft = ProfileDraft {
            profile_id: "p".into(),
            title: "Project Brutality".into(),
            description: String::new(),
            tags: String::new(),
            dirty: true,
            dirty_at: Some(t0),
        };
        assert!(!profile_draft_autosave_due(
            Some(&draft),
            t0 + Duration::from_millis(200)
        ));
        assert!(profile_draft_autosave_due(
            Some(&draft),
            t0 + Duration::from_millis(500)
        ));
        draft.title = "   ".into();
        assert!(!profile_draft_autosave_due(
            Some(&draft),
            t0 + Duration::from_millis(500)
        ));
        draft.title = "Name".into();
        draft.dirty = false;
        assert!(!profile_draft_autosave_due(
            Some(&draft),
            t0 + Duration::from_millis(500)
        ));
        assert!(!profile_draft_autosave_due(None, t0));
    }

    #[test]
    fn bulk_relink_kinds_map_to_file_kinds_and_required_maps() {
        assert_eq!(
            BulkRelinkKind::ModFile.file_kind(),
            library::RelinkFileKind::Mod
        );
        assert!(!BulkRelinkKind::ModFile.require_maps());
        assert_eq!(
            BulkRelinkKind::MapFile.file_kind(),
            library::RelinkFileKind::Map
        );
        assert!(BulkRelinkKind::MapFile.require_maps());
        assert_eq!(
            BulkRelinkKind::ModPack.file_kind(),
            library::RelinkFileKind::Mod
        );
        assert_eq!(
            BulkRelinkKind::MapPack.file_kind(),
            library::RelinkFileKind::Map
        );
        assert!(BulkRelinkKind::Playlist.require_maps());
        assert_eq!(
            BulkRelinkKind::Iwad.file_kind(),
            library::RelinkFileKind::Iwad
        );
        assert!(!BulkRelinkKind::Iwad.require_maps());
        assert!(BulkRelinkKind::ModFile.title().contains("mod file"));
        assert!(BulkRelinkKind::MapFile.title().contains("map file"));
        assert!(BulkRelinkKind::Iwad.title().contains("game IWAD"));
    }

    #[test]
    fn relink_targets_map_to_file_kinds() {
        let mod_target = RelinkTarget::Mod {
            old_path: PathBuf::from("/tmp/a.pk3"),
            require_maps: false,
        };
        assert_eq!(mod_target.file_kind(), library::RelinkFileKind::Mod);
        let map_target = RelinkTarget::Mod {
            old_path: PathBuf::from("/tmp/map.wad"),
            require_maps: true,
        };
        assert_eq!(map_target.file_kind(), library::RelinkFileKind::Map);
        let iwad_target = RelinkTarget::Iwad {
            iwad_id: "w".into(),
            old_path: PathBuf::from("/tmp/doom2.wad"),
        };
        assert_eq!(iwad_target.file_kind(), library::RelinkFileKind::Iwad);
    }
    #[test]
    fn focused_window_requests_continuous_repaints_only_on_windows() {
        assert_eq!(
            focused_repaint_delay(true),
            if cfg!(windows) {
                Some(FOCUSED_REPAINT_INTERVAL)
            } else {
                None
            }
        );
        assert_eq!(focused_repaint_delay(false), None);
    }

    #[test]
    fn coalesce_pointer_moves_keeps_latest_position_and_button_order() {
        use egui::{Event, Modifiers, PointerButton, Pos2, pos2};
        let mut events = vec![
            Event::PointerMoved(pos2(1.0, 2.0)),
            Event::PointerMoved(pos2(3.0, 4.0)),
            Event::PointerButton {
                pos: Pos2::new(3.0, 4.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerMoved(pos2(5.0, 6.0)),
            Event::PointerMoved(pos2(7.0, 8.0)),
        ];
        coalesce_pointer_moves(&mut events);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], Event::PointerMoved(pos2(3.0, 4.0)));
        assert!(matches!(
            events[1],
            Event::PointerButton { pressed: true, .. }
        ));
        assert_eq!(events[2], Event::PointerMoved(pos2(7.0, 8.0)));
    }
    #[test]
    fn screenshot_hero_refresh_uses_current_composer() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        std::fs::create_dir_all(&paths.artwork_dir).unwrap();
        let background = paths.artwork_dir.join("demo-background.png");
        let icon = paths.artwork_dir.join("demo-icon.png");
        let logo = wadlock_core::artwork::profile_logo_path(&paths, "p1");
        let hero = wadlock_core::artwork::profile_hero_path(&paths, "p1");
        image::RgbaImage::from_pixel(160, 90, image::Rgba([30, 60, 90, 255]))
            .save(&background)
            .unwrap();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 40, 40, 255]))
            .save(&icon)
            .unwrap();
        image::RgbaImage::from_pixel(32, 32, image::Rgba([46, 237, 252, 255]))
            .save(&logo)
            .unwrap();
        // Stale fixture hero that must be replaced by the current composer.
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 255]))
            .save(&hero)
            .unwrap();
        let mut state = AppState::default();
        state.profiles.push(
            serde_json::from_value(serde_json::json!({
                "id": "p1",
                "title": "Demo",
                "created_at": 0,
                "updated_at": 0,
                "background": background,
                "icon": icon,
            }))
            .unwrap(),
        );
        refresh_screenshot_heroes(&state, &paths);
        let rendered = image::open(&hero).unwrap();
        assert_eq!((rendered.width(), rendered.height()), (1440, 387));
        assert!(wadlock_core::artwork::profile_hero_palette(&paths, "p1").is_some());
    }
}
