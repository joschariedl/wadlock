//! Application state, navigation, background-job orchestration and the
//! top-level eframe wiring. Individual screens live in `crate::views`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Area, Color32, CornerRadius, CursorIcon, Frame, Id, Label, Layout, Margin, Order,
    Panel, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use wadlock_core::backup::{self, SettingsBackup, SettingsScope};
use wadlock_core::compat::{self, CompatibilityReport};
use wadlock_core::desktop;
use wadlock_core::download::{self, FreedoomWad, UzdoomRelease};
use wadlock_core::engine::{self, ResolvedEngine};
use wadlock_core::keymap::{BindingKind, ModKeybindSource};
use wadlock_core::launch;
use wadlock_core::library;
use wadlock_core::mod_options::{self, ModOptionSource};
use wadlock_core::model::{AppState, EngineKind, IwadSource, LibrarySort, Profile, ProfileSource};
use wadlock_core::paths::AppPaths;
use wadlock_core::state::{self, LoadedState};
use wadlock_core::util;
use wadlock_core::wad::inspect_mod;

use crate::dialogs::{self, DialogHandle, DialogPoll};
use crate::images::ImageCache;
use crate::jobs::{self, JobHandle, JobPoll};
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, Icon, paint_cover_tinted, paint_focus_ring, paint_icon, paint_logo, status_dot,
};

const REPO_URL: &str = "https://github.com/joschariedl/wadlock";

// Sidebar Quick Launch layout constants (logical px).
const QUICK_LAUNCH_ROW_H: f32 = 36.0;
const QUICK_LAUNCH_ROW_GAP: f32 = 2.0;
const QUICK_LAUNCH_OVERFLOW_H: f32 = 30.0;
const QUICK_LAUNCH_FOOTER_RESERVE: f32 = 24.0 + 8.0 + 62.0 + 16.0;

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

// ── Views & UI-only state ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Library,
    Profile(String),
    Engine,
    Options,
    Settings,
    Create,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Loadout,
    Launch,
    Keymap,
    Options,
    Artwork,
}

impl DetailTab {
    pub const ALL: [DetailTab; 5] = [
        DetailTab::Loadout,
        DetailTab::Launch,
        DetailTab::Keymap,
        DetailTab::Options,
        DetailTab::Artwork,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Loadout => "Loadout",
            Self::Launch => "Launch & desktop",
            Self::Keymap => "Keymap",
            Self::Options => "All options",
            Self::Artwork => "Artwork",
        }
    }
    pub fn icon(self) -> Icon {
        match self {
            Self::Loadout => Icon::Library,
            Self::Launch => Icon::Desktop,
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

#[derive(Debug, Clone)]
pub enum ModalState {
    DeleteProfile {
        id: String,
        title: String,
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
    Alert {
        title: String,
        body: String,
    },
    RestoreSettings {
        scope: SettingsScope,
        backup: Box<SettingsBackup>,
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct ProfileDraft {
    pub profile_id: String,
    pub title: String,
    pub description: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CreateDraft {
    pub title: String,
    pub description: String,
    pub iwad_id: Option<String>,
    pub mod_paths: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Welcome,
    Engine,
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
    pub keymap_custom_open: bool,
    pub keymap_custom_kind: BindingKind,
    pub keymap_custom_key: String,
    pub keymap_custom_command: String,
    pub keymap_custom_error: Option<String>,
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
            keymap_custom_open: false,
            keymap_custom_kind: BindingKind::Game,
            keymap_custom_key: String::new(),
            keymap_custom_command: String::new(),
            keymap_custom_error: None,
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
    /// Scope selected in App settings → Backup & restore.
    pub backup_scope: SettingsScope,
    /// Ask the detail page to jump back to the top (profile or tab change).
    pub reset_scroll: bool,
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
            backup_scope: SettingsScope::Global,
            reset_scroll: true,
        }
    }
}

// ── Cached engine probe & reports ──────────────────────────────────────────

#[derive(Clone)]
pub struct EngineStatus {
    pub resolved: Result<ResolvedEngine, String>,
    pub flatpak_version: Option<String>,
    pub flatpak_bin: bool,
    pub system_engine: Option<PathBuf>,
    pub appimage_ok: bool,
    pub summary: String,
}

impl EngineStatus {
    pub fn ready(&self) -> bool {
        self.resolved.is_ok()
    }
}

pub fn probe_engine(state: &AppState) -> EngineStatus {
    let cfg = &state.engine;
    let resolved = engine::resolve_engine(cfg).map_err(|err| format!("{err:#}"));
    let flatpak_bin = engine::flatpak_binary_available();
    let flatpak_version = if flatpak_bin {
        engine::flatpak_version(&cfg.flatpak_id)
    } else {
        None
    };
    let system_engine = engine::find_system_engine(cfg.system_path.as_deref());
    let appimage_ok = cfg.appimage_path.as_ref().is_some_and(|p| p.is_file());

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
            EngineKind::System => "System UZDoom".to_string(),
            EngineKind::Auto => "Auto".to_string(),
        },
        Err(_) => "Not set up yet".to_string(),
    };

    EngineStatus {
        resolved,
        flatpak_version,
        flatpak_bin,
        system_engine,
        appimage_ok,
        summary,
    }
}

struct ReportCache {
    profile_id: String,
    key: u64,
    report: CompatibilityReport,
    /// Mod-defined options discovered from the enabled mods in the same
    /// background scan (CVARINFO/MENUDEF/LANGUAGE).
    mod_options: Vec<ModOptionSource>,
    /// Mod-defined key actions discovered from enabled mods' KEYCONF lumps.
    mod_keybinds: Vec<ModKeybindSource>,
}

/// A background profile scan (compatibility + mod options). Reading large mod
/// archives (for example a several-hundred-MB PK3) must never block the UI
/// thread that just opened a profile.
struct PendingReport {
    profile_id: String,
    key: u64,
    receiver: mpsc::Receiver<(
        CompatibilityReport,
        Vec<ModOptionSource>,
        Vec<ModKeybindSource>,
    )>,
}

/// Result of asking for a profile's compatibility report.
pub(crate) enum ReportState {
    Ready(CompatibilityReport),
    Pending,
}

// ── The app ────────────────────────────────────────────────────────────────

pub struct WadlockApp {
    pub paths: AppPaths,
    pub state: AppState,
    pub view: View,
    pub images: ImageCache,
    pub engine: EngineStatus,
    pub freedoom: Vec<FreedoomWad>,
    pub freedoom_refreshed: bool,
    pub freedoom_error: Option<String>,
    pub release: Option<UzdoomRelease>,
    pub release_error: Option<String>,
    pub release_checked: bool,
    pub last_engine_log: Option<String>,
    report_cache: Option<ReportCache>,
    pending_report: Option<PendingReport>,
    pub ctx: egui::Context,
    pub ui: UiState,
    pub job: Option<JobHandle>,
    pub dialog: Option<DialogHandle>,
    pub toasts: Vec<Toast>,
    dirty: bool,
    dirty_at: Instant,
    runtime_sync_at: Instant,
}

impl WadlockApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: AppPaths,
        loaded: LoadedState,
        initial_profile: Option<String>,
    ) -> Self {
        theme::install(&cc.egui_ctx);
        let state = loaded.state;
        let engine = probe_engine(&state);
        let mut app = Self {
            paths,
            state,
            view: View::Library,
            images: ImageCache::new(),
            engine,
            freedoom: download::bundled_freedoom_catalog(),
            freedoom_refreshed: false,
            freedoom_error: None,
            release: None,
            release_error: None,
            release_checked: false,
            last_engine_log: None,
            report_cache: None,
            pending_report: None,
            ctx: cc.egui_ctx.clone(),
            ui: UiState::default(),
            job: None,
            dialog: None,
            toasts: Vec::new(),
            dirty: false,
            dirty_at: Instant::now(),
            runtime_sync_at: Instant::now() - Duration::from_secs(2),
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
        app.sync_runtime_changes();
        app
    }

    // ── Saving & small utilities ───────────────────────────────────────────

    /// Fold runtime-config changes written by UZDoom back into profile settings.
    /// Called on startup, periodically, and before launching/opening a profile.
    pub(crate) fn sync_runtime_changes(&mut self) {
        let paths = self.paths.clone();
        let mut changed_titles = Vec::new();
        for profile in &mut self.state.profiles {
            match wadlock_core::sync::extract_profile_changes(profile, &paths) {
                Ok(true) => {
                    profile.touch();
                    changed_titles.push(profile.title.clone());
                }
                Ok(false) => {}
                Err(err) => {
                    eprintln!(
                        "Could not sync runtime config for {}: {err:#}",
                        profile.title
                    );
                }
            }
        }
        if !changed_titles.is_empty() {
            self.dirty();
            for title in changed_titles {
                self.toast_info(format!("Synced in-game changes for {title}"));
            }
        }
    }

    pub(crate) fn dirty(&mut self) {
        self.dirty = true;
        self.dirty_at = Instant::now();
    }

    pub(crate) fn save_now(&mut self) {
        match state::save_state(&self.paths, &mut self.state) {
            Ok(()) => {
                self.dirty = false;
            }
            Err(err) => {
                self.dirty = false;
                self.toast_error(format!("Could not save the library: {err:#}"));
            }
        }
    }

    fn flush_save(&mut self) {
        if self.dirty && self.dirty_at.elapsed() >= Duration::from_millis(220) {
            self.save_now();
        }
    }

    pub(crate) fn refresh_engine(&mut self) {
        self.engine = probe_engine(&self.state);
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
            self.toast_error(format!("Could not open {}: {err:#}", path.display()));
        }
    }

    pub(crate) fn open_url_or_toast(&mut self, url: &str) {
        if let Err(err) = util::open_url(url) {
            self.toast_error(format!("Could not open {url}: {err:#}"));
        }
    }

    // ── Navigation ─────────────────────────────────────────────────────────

    pub(crate) fn go(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.commit_draft_if_dirty();
        match &view {
            View::Profile(id) => {
                self.sync_runtime_changes();
                self.ui.detail_tab = DetailTab::Loadout;
                self.ui.reset_scroll = true;
                self.state.ui.selected_profile = Some(id.clone());
                self.dirty();
            }
            View::Options => {
                self.sync_runtime_changes();
            }
            View::Engine => {
                self.refresh_engine();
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
                dirty: false,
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
        let unchanged = title.trim() == draft_profile.title
            && description.trim() == draft_profile.description.trim();
        if unchanged && !explicit {
            if let Some(d) = self.ui.draft.as_mut() {
                d.dirty = false;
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
            Some(profile) => match library::update_profile_text(profile, &title, &description) {
                Ok(()) => Some(profile.desktop.enabled),
                Err(err) => {
                    self.toast_error(format!("{err:#}"));
                    None
                }
            },
            None => None,
        };
        let Some(desktop_enabled) = desktop_enabled else {
            return false;
        };
        if let Some(d) = self.ui.draft.as_mut() {
            d.dirty = false;
            d.title = title.trim().to_string();
            d.description = description.trim().to_string();
        }
        if desktop_enabled && let Err(err) = self.refresh_desktop_entry(&id) {
            self.toast_error(format!("Couldn't refresh the desktop shortcut: {err:#}"));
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

    // ── Compatibility report cache ─────────────────────────────────────────

    fn report_key(&self, profile: &Profile) -> u64 {
        let mut hasher = DefaultHasher::new();
        profile.iwad_id.hash(&mut hasher);
        if let Some(iwad) = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
        {
            iwad.path.hash(&mut hasher);
            (iwad.game as u8).hash(&mut hasher);
            iwad.path.is_file().hash(&mut hasher);
            let meta = std::fs::metadata(&iwad.path)
                .ok()
                .map(|md| (md.len(), md.modified().ok()));
            meta.hash(&mut hasher);
        }
        for m in &profile.mods {
            m.path.hash(&mut hasher);
            m.enabled.hash(&mut hasher);
            m.title.hash(&mut hasher);
            m.sha256.hash(&mut hasher);
            let meta = std::fs::metadata(&m.path)
                .ok()
                .map(|md| (md.len(), md.modified().ok()));
            meta.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Force the next compatibility check to re-read every file, including
    /// removing the persisted on-disk cache for the affected profile.
    pub(crate) fn invalidate_report(&mut self) {
        if let Some(cache) = self.report_cache.take() {
            compat::remove_cached_report(&self.paths, &cache.profile_id);
        }
        if let Some(pending) = self.pending_report.take() {
            compat::remove_cached_report(&self.paths, &pending.profile_id);
        }
    }

    fn poll_report(&mut self) {
        let polled = self
            .pending_report
            .as_ref()
            .map(|pending| pending.receiver.try_recv());
        match polled {
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(Ok((report, mod_options, mod_keybinds))) => {
                if let Some(pending) = self.pending_report.take() {
                    let cached = compat::CachedReport {
                        version: compat::REPORT_CACHE_VERSION,
                        profile_id: pending.profile_id.clone(),
                        key: pending.key,
                        report: report.clone(),
                        mod_options: mod_options.clone(),
                        mod_keybinds: mod_keybinds.clone(),
                    };
                    if let Err(err) = compat::save_cached_report(&self.paths, &cached) {
                        eprintln!("Could not write compatibility cache: {err:#}");
                    }
                    self.report_cache = Some(ReportCache {
                        profile_id: pending.profile_id,
                        key: pending.key,
                        report,
                        mod_options,
                        mod_keybinds,
                    });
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
        let key = self.report_key(profile);
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile.id
            && cache.key == key
        {
            return ReportState::Ready(cache.report.clone());
        }
        // Load the persisted result for this exact loadout fingerprint so a
        // profile is only rescanned when its IWAD/mods/files change or the
        // user presses Recheck.
        if let Some(cached) = compat::load_cached_report(&self.paths, &profile.id, key) {
            let report = cached.report.clone();
            self.report_cache = Some(ReportCache {
                profile_id: profile.id.clone(),
                key,
                report: cached.report,
                mod_options: cached.mod_options,
                mod_keybinds: cached.mod_keybinds,
            });
            return ReportState::Ready(report);
        }
        if let Some(pending) = &self.pending_report
            && pending.profile_id == profile.id
            && pending.key == key
        {
            return ReportState::Pending;
        }

        let profile_owned = profile.clone();
        let iwad = profile
            .iwad_id
            .as_deref()
            .and_then(|id| self.state.iwad(id))
            .cloned();
        let ctx = self.ctx.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("wadlock-compat".into())
            .spawn(move || {
                let checked = compat::inspect_profile(&profile_owned);
                let iwad_info = iwad.as_ref().map(|w| inspect_mod(&w.path));
                let report = compat::check_profile(
                    &profile_owned,
                    iwad.as_ref(),
                    iwad_info.as_ref(),
                    &checked,
                );
                let (mod_options, mod_keybinds) =
                    mod_options::discover_mod_configuration(&profile_owned.mods);
                let _ = sender.send((report, mod_options, mod_keybinds));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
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
                let checked = compat::inspect_profile(profile);
                let iwad = profile
                    .iwad_id
                    .as_deref()
                    .and_then(|id| self.state.iwad(id));
                let iwad_info = iwad.map(|w| inspect_mod(&w.path));
                let report = compat::check_profile(profile, iwad, iwad_info.as_ref(), &checked);
                let (mod_options, mod_keybinds) =
                    mod_options::discover_mod_configuration(&profile.mods);
                let cached = compat::CachedReport {
                    version: compat::REPORT_CACHE_VERSION,
                    profile_id: profile.id.clone(),
                    key,
                    report: report.clone(),
                    mod_options: mod_options.clone(),
                    mod_keybinds: mod_keybinds.clone(),
                };
                let _ = compat::save_cached_report(&self.paths, &cached);
                self.report_cache = Some(ReportCache {
                    profile_id: profile.id.clone(),
                    key,
                    report: report.clone(),
                    mod_options,
                    mod_keybinds,
                });
                ReportState::Ready(report)
            }
        }
    }

    /// Mod-defined options from the profile's background scan, plus whether
    /// that scan is still running.
    pub(crate) fn mod_options_for(&self, profile: &Profile) -> (Vec<ModOptionSource>, bool) {
        let key = self.report_key(profile);
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile.id
            && cache.key == key
        {
            return (cache.mod_options.clone(), false);
        }
        let loading = self
            .pending_report
            .as_ref()
            .is_some_and(|pending| pending.profile_id == profile.id && pending.key == key);
        (Vec::new(), loading)
    }

    /// Mod-defined key actions from the profile's background scan, plus
    /// whether that scan is still running.
    pub(crate) fn mod_keybinds_for(&self, profile: &Profile) -> (Vec<ModKeybindSource>, bool) {
        let key = self.report_key(profile);
        if let Some(cache) = &self.report_cache
            && cache.profile_id == profile.id
            && cache.key == key
        {
            return (cache.mod_keybinds.clone(), false);
        }
        let loading = self
            .pending_report
            .as_ref()
            .is_some_and(|pending| pending.profile_id == profile.id && pending.key == key);
        (Vec::new(), loading)
    }

    // ── Launching & desktop shortcuts ──────────────────────────────────────

    pub(crate) fn play_profile(&mut self, profile_id: &str) {
        self.sync_runtime_changes();
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        let plan = match launch::build_plan(&self.state, &profile, &self.paths) {
            Ok(plan) => plan,
            Err(err) => {
                self.alert(
                    format!("Couldn't launch \u{201c}{}\u{201d}", profile.title),
                    format!(
                        "{err:#}\n\nCheck the loadout and the engine in Settings, then try again."
                    ),
                );
                return;
            }
        };
        match launch::spawn_plan(&plan) {
            Ok(_child) => {
                if let Some(p) = self.state.profile_mut(profile_id) {
                    p.last_played = Some(util::now_unix());
                }
                self.dirty();
                self.save_now();
                self.toast_success(format!("Launched {}", profile.title));
            }
            Err(err) => {
                self.alert(
                    format!("Couldn't launch \u{201c}{}\u{201d}", profile.title),
                    format!("{err:#}"),
                );
            }
        }
    }

    /// Install or refresh the desktop entry + icon for a profile.
    pub(crate) fn refresh_desktop_entry(&mut self, profile_id: &str) -> anyhow::Result<PathBuf> {
        let icon = library::ensure_profile_icon(&mut self.state, &self.paths, profile_id)?;
        let exe = std::env::current_exe().map_err(|err| {
            anyhow::anyhow!("Cannot locate the running WADlock executable: {err}")
        })?;
        let profile = self
            .state
            .profile(profile_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Profile not found."))?;
        let installed = desktop::install_desktop(&profile, &exe, &icon, &self.paths)?;
        if let Some(p) = self.state.profile_mut(profile_id) {
            p.desktop.enabled = true;
            p.desktop.desktop_file = Some(installed.clone());
            p.desktop.icon_file = Some(icon);
        }
        Ok(installed)
    }

    pub(crate) fn create_or_update_desktop(&mut self, profile_id: &str) {
        match self.refresh_desktop_entry(profile_id) {
            Ok(path) => {
                self.dirty();
                self.save_now();
                let label = self
                    .state
                    .profile(profile_id)
                    .map(|p| p.title.clone())
                    .unwrap_or_default();
                self.toast_success(format!(
                    "Desktop shortcut ready for {label}. It opens from your app launcher ({}).",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("wadlock.desktop")
                ));
            }
            Err(err) => {
                self.alert(
                    "Couldn't create the desktop shortcut",
                    format!(
                        "{err:#}\n\nWADlock needs desktop-file-validate (desktop-file-utils) to check the entry before installing it."
                    ),
                );
            }
        }
    }

    pub(crate) fn remove_desktop_shortcut(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if let Some(file) = profile.desktop.desktop_file.clone()
            && let Err(err) = desktop::remove_desktop(&self.paths, &file)
        {
            self.alert("Couldn't remove the desktop shortcut", format!("{err:#}"));
            return;
        }
        if let Some(p) = self.state.profile_mut(profile_id) {
            p.desktop.enabled = false;
            p.desktop.desktop_file = None;
            p.desktop.icon_file = None;
        }
        self.dirty();
        self.save_now();
        self.toast_info("Desktop shortcut removed.");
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

    fn apply_added_mods(&mut self, profile_id: &str, files: Vec<PathBuf>) {
        let mut added = 0usize;
        let mut errors: Vec<String> = Vec::new();
        let mut last_added: Option<String> = None;
        for file in files {
            match library::add_mod(&mut self.state, &self.paths, profile_id, &file) {
                Ok(()) => {
                    added += 1;
                    last_added = Some(
                        file.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("mod")
                            .to_string(),
                    );
                }
                Err(err) => errors.push(format!("{}: {err}", file.display())),
            }
        }
        if added > 0 {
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
            self.alert("Some files could not be added", errors.join("\n"));
        }
    }

    pub(crate) fn apply_loadout_action(&mut self, profile_id: &str, action: LoadoutAction) {
        let was_suggest = matches!(action, LoadoutAction::SuggestOrder);
        let was_regen = matches!(action, LoadoutAction::RegenerateArt);
        let result = match action {
            LoadoutAction::Move(index, delta) => {
                library::move_mod(&mut self.state, &self.paths, profile_id, index, delta)
            }
            LoadoutAction::Toggle(index, enabled) => {
                library::set_mod_enabled(&mut self.state, &self.paths, profile_id, index, enabled)
            }
            LoadoutAction::Remove(index) => {
                library::remove_mod(&mut self.state, &self.paths, profile_id, index)
            }
            LoadoutAction::SuggestOrder => {
                library::apply_suggested_order(&mut self.state, &self.paths, profile_id)
            }
            LoadoutAction::SetIwad(iwad_id) => {
                library::set_profile_iwad(&mut self.state, &self.paths, profile_id, &iwad_id)
            }
            LoadoutAction::RegenerateArt => {
                library::regenerate_art(&mut self.state, &self.paths, profile_id)
            }
        };
        match result {
            Ok(()) => {
                self.dirty();
                if was_suggest {
                    self.save_now();
                    self.toast_success("Load order reordered: maps, then resources, then gameplay, with DeHackEd last.");
                }
                if was_regen {
                    self.save_now();
                    self.toast_success("Artwork regenerated from the game and mod files.");
                }
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    pub(crate) fn regenerate_profile_art(&mut self, profile_id: &str) {
        self.apply_loadout_action(profile_id, LoadoutAction::RegenerateArt);
    }

    /// Lazily extract banner choices for profiles created before choice
    /// extraction existed (one-time scan when opening the Artwork tab).
    pub(crate) fn ensure_artwork_choices(&mut self, profile_id: &str) {
        let needs_scan = self
            .state
            .profile(profile_id)
            .is_some_and(|profile| !profile.banner_choices_scanned);
        if !needs_scan {
            return;
        }
        match library::ensure_profile_banner_choices(&mut self.state, &self.paths, profile_id) {
            Ok(()) => {
                self.dirty();
                self.save_now();
            }
            Err(err) => self.toast_error(format!("Couldn't scan banner artwork: {err:#}")),
        }
    }

    pub(crate) fn select_profile_banner(&mut self, profile_id: &str, choice_id: &str) {
        match library::select_profile_banner(&mut self.state, &self.paths, profile_id, choice_id) {
            Ok(()) => {
                self.dirty();
                self.save_now();
                self.toast_success("Profile banner updated from WAD artwork.");
            }
            Err(err) => self.toast_error(format!("Couldn't switch banner: {err:#}")),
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
        let result = library::apply_custom_art(
            &mut self.state,
            &self.paths,
            profile_id,
            if banner { Some(src.as_path()) } else { None },
            if banner { None } else { Some(src.as_path()) },
        );
        match result {
            Ok(()) => {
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

    // ── Settings backup & restore ─────────────────────────────────────────

    pub(crate) fn start_backup_settings_dialog(&mut self, scope: SettingsScope) {
        let backup = match backup::create_backup(&self.state, &scope) {
            Ok(backup) => backup,
            Err(err) => {
                self.alert("Couldn't back up settings", format!("{err:#}"));
                return;
            }
        };
        let target = backup::scope_label(&self.state, &scope);
        let file_name = backup::suggested_file_name(&self.state, &scope);
        let summary = backup::settings_summary(&backup.settings);
        let dialog_title = format!("Back up {target} settings");
        let toast_target = target.clone();
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(dialog_title)
                .add_filter("WADlock settings backup", &["json"])
                .set_file_name(file_name)
                .save_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    let path = backup::with_json_extension(&path);
                    match backup::write_backup(&path, &backup) {
                        Ok(()) => app.toast_success(format!(
                            "Backed up {toast_target} settings ({summary}) to {}",
                            path.display()
                        )),
                        Err(err) => {
                            app.alert("Couldn't save backup", format!("{err:#}"));
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn start_restore_settings_dialog(&mut self, scope: SettingsScope) {
        let target = backup::scope_label(&self.state, &scope);
        let dialog_title = format!("Restore settings into {target}");
        self.start_dialog(move || {
            let path = rfd::FileDialog::new()
                .set_title(dialog_title)
                .add_filter("WADlock settings backup", &["json"])
                .pick_file();
            move |app: &mut WadlockApp| {
                if let Some(path) = path {
                    match backup::read_backup(&path) {
                        Ok(backup) => {
                            app.ui.modal = Some(ModalState::RestoreSettings {
                                scope,
                                backup: Box::new(backup),
                                path,
                            });
                        }
                        Err(err) => {
                            app.alert("Couldn't restore settings", format!("{err:#}"));
                        }
                    }
                }
            }
        });
    }

    fn restore_settings_execute(
        &mut self,
        scope: SettingsScope,
        backup: SettingsBackup,
        path: PathBuf,
    ) {
        match backup::restore_backup(&mut self.state, &self.paths, &scope, &backup) {
            Ok(label) => {
                let file = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("backup");
                self.dirty();
                self.save_now();
                self.toast_success(format!("Restored settings for {label} from {file}."));
            }
            Err(err) => {
                self.alert("Couldn't restore settings", format!("{err:#}"));
            }
        }
    }

    pub(crate) fn delete_profile_execute(&mut self, profile_id: &str) {
        let Some(profile) = self.state.profile(profile_id).cloned() else {
            return;
        };
        if let Some(file) = profile.desktop.desktop_file.as_ref()
            && let Err(err) = desktop::remove_desktop(&self.paths, file)
        {
            self.alert(
                "Couldn't remove the profile's desktop shortcut",
                format!("{err:#}\n\nThe profile was kept so nothing is left inconsistent."),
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
                compat::remove_cached_report(&self.paths, profile_id);
                self.dirty();
                self.save_now();
                self.view = View::Library;
                self.toast_info(format!(
                    "Deleted \u{201c}{}\u{201d}. Its saves folder and artwork were kept on disk.",
                    removed.title
                ));
            }
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    // ── IWAD operations ────────────────────────────────────────────────────

    pub(crate) fn import_iwads_dialog(&mut self, from_onboarding: bool) {
        self.start_dialog(move || {
            let files = rfd::FileDialog::new()
                .set_title("Import game WADs (IWADs)")
                .add_filter("Doom engine IWADs", &["wad"])
                .pick_files();
            move |app: &mut WadlockApp| {
                if let Some(files) = files {
                    app.import_iwad_paths(files, from_onboarding);
                }
            }
        });
    }

    pub(crate) fn import_iwad_paths(&mut self, files: Vec<PathBuf>, from_onboarding: bool) {
        let mut added: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut first_id: Option<String> = None;
        for file in files {
            match library::add_iwad(
                &mut self.state,
                &self.paths,
                &file,
                IwadSource::Imported,
                None,
                None,
            ) {
                Ok(iwad) => {
                    if first_id.is_none() {
                        first_id = Some(iwad.id.clone());
                    }
                    added.push(iwad.name);
                }
                Err(err) => errors.push(format!("{}: {err}", file.display())),
            }
        }
        if !added.is_empty() {
            self.dirty();
            self.save_now();
            self.toast_success(format!(
                "Added {} game WAD{}: {}",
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
                "Some files are not usable IWADs",
                format!(
                    "{}\n\nAn IWAD is a core game file such as freedoom2.wad, doom2.wad, doom.wad, heretic.wad or hexen.wad. Mods (PWADs) are added to a profile's loadout instead.",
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
                self.toast_info("Game WAD removed from the library.");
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
            mod_paths: Vec::new(),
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

    /// Create the profile described by `ui.create`. Returns true on success.
    pub(crate) fn submit_create(&mut self) -> bool {
        let draft = self.ui.create.clone();
        let Some(iwad_id) = draft.iwad_id.clone() else {
            self.ui.create.error = Some(
                "Choose a game WAD (IWAD) first, or install Freedoom from Engine & WADs."
                    .to_string(),
            );
            return false;
        };
        if draft.title.trim().is_empty() {
            self.ui.create.error = Some("Give the profile a title.".to_string());
            return false;
        }
        let result = library::create_profile(
            &mut self.state,
            &self.paths,
            Some(&draft.title),
            Some(&draft.description),
            &iwad_id,
            &draft.mod_paths,
            ProfileSource::Custom,
        );
        match result {
            Ok(profile) => {
                let id = profile.id.clone();
                self.state.first_run_complete = true;
                self.state.ui.selected_profile = Some(id.clone());
                self.ui.create = CreateDraft::default();
                self.ui.draft = None;
                self.ui.detail_tab = DetailTab::Loadout;
                self.ui.onboarding.step = OnboardingStep::Welcome;
                self.invalidate_report();
                self.view = View::Profile(id);
                self.dirty();
                self.save_now();
                self.toast_success(format!(
                    "Created \u{201c}{}\u{201d}. Banner and icon were generated automatically.",
                    profile.title
                ));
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

    pub(crate) fn job_active(&self) -> bool {
        self.job.is_some()
    }

    fn can_start_job(&mut self) -> bool {
        if self.job.is_some() {
            self.toast_info("A task is already running. Wait for it to finish first.");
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
                self.toast_error("The file dialog closed unexpectedly. Please try again.");
            }
        }
    }

    fn poll_job(&mut self) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        match job.poll() {
            JobPoll::Pending => {}
            JobPoll::Done(apply) => {
                self.job = None;
                apply(self);
            }
            JobPoll::Lost => {
                self.job = None;
                self.toast_error("The background task stopped unexpectedly. Please try again.");
            }
        }
    }

    /// Kick off the one-time GitHub release check if it has not run yet.
    pub(crate) fn maybe_check_release(&mut self, ctx: &egui::Context) {
        if !self.release_checked && self.job.is_none() {
            self.start_release_check(ctx);
        }
    }

    pub(crate) fn start_release_check(&mut self, ctx: &egui::Context) {
        if !self.can_start_job() {
            return;
        }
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
        self.job = Some(handle);
    }

    fn finish_release_check(&mut self, result: Result<UzdoomRelease, String>) {
        self.release_checked = true;
        match result {
            Ok(release) => {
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
        if !self.freedoom_refreshed && self.job.is_none() {
            self.start_freedoom_catalog_refresh(ctx);
        }
    }

    pub(crate) fn start_freedoom_catalog_refresh(&mut self, ctx: &egui::Context) {
        if !self.can_start_job() {
            return;
        }
        let handle = jobs::spawn_job(
            ctx,
            "Refreshing the Freedoom catalogue",
            false,
            |progress, _cancel| {
                progress.set_stage("Contacting freedoom.github.io");
                let result = download::fetch_freedoom_catalog().map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_freedoom_catalog(result)
            },
        );
        self.job = Some(handle);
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
        if !self.can_start_job() {
            return;
        }
        let id = self.state.engine.flatpak_id.clone();
        let handle = jobs::spawn_job(
            ctx,
            "Installing UZDoom from Flathub",
            false,
            move |progress, _cancel| {
                progress
                    .set_stage("Installing the Flathub application (this can take a few minutes)");
                let result = engine::install_flatpak(&id).map_err(|err| format!("{err:#}"));
                move |app: &mut WadlockApp| app.finish_flatpak(result, false)
            },
        );
        self.job = Some(handle);
    }

    pub(crate) fn start_flatpak_update(&mut self, ctx: &egui::Context) {
        if !self.can_start_job() {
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
        self.job = Some(handle);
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
                    self.toast_success(
                        "UZDoom is installed from Flathub and selected as your engine.",
                    );
                }
                self.after_engine_job(true);
            }
            Err(err) => {
                self.toast_error(format!(
                    "{} failed: {err}",
                    if was_update {
                        "Flatpak update"
                    } else {
                        "Flatpak install"
                    }
                ));
                self.after_engine_job(false);
            }
        }
    }

    pub(crate) fn start_appimage_download(&mut self, ctx: &egui::Context) {
        if !self.can_start_job() {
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
        self.job = Some(handle);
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
                    self.toast_error(format!("UZDoom AppImage download failed: {err}"));
                }
                self.after_engine_job(false);
            }
        }
    }

    /// When onboarding is on its engine step, a successful install moves on.
    fn after_engine_job(&mut self, success: bool) {
        if success
            && !self.state.first_run_complete
            && self.ui.onboarding.step == OnboardingStep::Engine
        {
            self.ui.onboarding.step = OnboardingStep::GameWad;
        }
    }

    pub(crate) fn start_freedoom_install(&mut self, ctx: &egui::Context, wad: FreedoomWad) {
        if !self.can_start_job() {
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
        self.job = Some(handle);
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
                            "{name} {version} installed and its checksum verified."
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
                    Err(err) => self.toast_error(format!("Could not register {name}: {err}")),
                }
            }
            Err(err) => {
                if err.to_ascii_lowercase().contains("cancel") {
                    self.toast_info("Download cancelled. Nothing was installed.");
                } else {
                    self.toast_error(format!("{name} download failed: {err}"));
                }
            }
        }
    }

    pub(crate) fn cancel_job(&mut self) {
        if let Some(job) = &self.job {
            job.request_cancel();
        }
    }

    /// Profile shown as the Library hero: the selected profile, or the first
    /// one in the active sort order.
    pub(crate) fn library_hero_profile(&self) -> Option<Profile> {
        let mut profiles = self.state.profiles.clone();
        sort_profiles(&mut profiles, self.state.ui.sort);
        self.state
            .ui
            .selected_profile
            .as_deref()
            .and_then(|id| profiles.iter().find(|p| p.id == id).cloned())
            .or_else(|| profiles.first().cloned())
    }

    /// Refresh artwork rendered by an older WADlock layout (for example the
    /// old 16:9 blurred-edge banners) once per profile on startup. Runs before
    /// the first view paints so library cards immediately use clean 8:5
    /// title pictures.
    pub(crate) fn ensure_current_artwork(&mut self) {
        let stale: Vec<String> = self
            .state
            .profiles
            .iter()
            .filter(|profile| profile.artwork_version < wadlock_core::artwork::ARTWORK_VERSION)
            .map(|profile| profile.id.clone())
            .collect();
        if stale.is_empty() {
            return;
        }
        for id in stale {
            if let Err(err) =
                library::ensure_profile_banner_choices(&mut self.state, &self.paths, &id)
            {
                if let Some(profile) = self.state.profile_mut(&id) {
                    profile.artwork_version = wadlock_core::artwork::ARTWORK_VERSION;
                }
                self.toast_error(format!("Couldn't refresh profile artwork: {err:#}"));
            }
        }
        self.dirty();
        self.save_now();
    }

    /// Faint monochrome, softly blurred banner backdrop behind the active
    /// full-content view. The banner is center-cropped like CSS
    /// `background-size: cover` and spans the entire central content panel,
    /// painted once and fixed while the view scrolls so cards and text stay
    /// readable. The profile view uses its own banner; every other content
    /// view uses the hero profile's banner.
    fn paint_view_background(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let banner = match &self.view {
            View::Profile(id) => self
                .state
                .profile(id)
                .map(|profile| (profile.banner.clone(), profile.id.clone())),
            _ => self
                .library_hero_profile()
                .map(|profile| (profile.banner.clone(), profile.id)),
        };
        let Some((path, seed)) = banner else {
            return;
        };
        let texture = self.images.background_banner(&ctx, path.as_deref(), &seed);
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
        self.ensure_current_artwork();
        Panel::left("wadlock-sidebar")
            .exact_size(236.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::symmetric(14, 16)),
            )
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                self.paint_view_background(ui);
                let view = self.view.clone();
                match view {
                    View::Library => self.library_view(ui),
                    View::Profile(id) => self.detail_view(ui, &id),
                    View::Engine => self.engine_view(ui),
                    View::Options => self.options_view(ui),
                    View::Settings => self.settings_view(ui),
                    View::Create => self.create_view(ui),
                }
            });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.set_width(ui.available_width());

        // Brand ────────────────────────────────────────────────────────────
        let (brand_rect, brand_resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
        if brand_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let logo_size = 48.0;
        let logo_rect = egui::Rect::from_min_size(
            pos2(brand_rect.min.x, brand_rect.center().y - logo_size / 2.0),
            Vec2::splat(logo_size),
        );
        paint_logo(ui.painter(), logo_rect);
        let subtitle = ui.painter().layout_no_wrap(
            "UZDOOM LIBRARY & LAUNCHER".to_string(),
            theme::semibold(10.0),
            TEXT_FAINT,
        );
        let probe =
            ui.painter()
                .layout_no_wrap("WADlock".to_string(), theme::display_bold(10.0), TEXT);
        // Scale the "WADlock" wordmark so its width matches the subtitle
        // line exactly.
        let title_size = 10.0 * subtitle.size().x / probe.size().x;
        let title = ui.painter().layout_no_wrap(
            "WADlock".to_string(),
            theme::display_bold(title_size),
            TEXT,
        );
        // Center the visible glyph bounds (not line boxes) of the stacked
        // title + subtitle against the logo tile, with a small visual gap.
        let visual_gap = 5.0;
        let title_bounds = title.mesh_bounds;
        let subtitle_bounds = subtitle.mesh_bounds;
        let block_height = title_bounds.height() + visual_gap + subtitle_bounds.height();
        let block_top = brand_rect.center().y - block_height / 2.0;
        let text_x = brand_rect.min.x + logo_size + 9.0;
        ui.painter()
            .galley(pos2(text_x, block_top - title_bounds.min.y), title, TEXT);
        ui.painter().galley(
            pos2(
                text_x,
                block_top + title_bounds.height() + visual_gap - subtitle_bounds.min.y,
            ),
            subtitle,
            TEXT_FAINT,
        );
        if brand_resp.clicked() {
            self.go(View::Library);
        }

        ui.add_space(22.0);

        // Primary navigation ───────────────────────────────────────────────
        let profiles_len = self.state.profiles.len();
        let library_selected = matches!(self.view, View::Library | View::Profile(_) | View::Create);
        if nav_item(
            ui,
            Icon::Library,
            "Library",
            library_selected,
            (profiles_len > 60)
                .then(|| "60+".to_string())
                .or_else(|| (profiles_len > 0).then(|| profiles_len.to_string())),
        )
        .clicked()
        {
            self.go(View::Library);
        }
        ui.add_space(2.0);
        if nav_item(
            ui,
            Icon::Engine,
            "Engine & WADs",
            self.view == View::Engine,
            None,
        )
        .clicked()
        {
            self.go(View::Engine);
        }
        ui.add_space(2.0);
        if nav_item(
            ui,
            Icon::Options,
            "UZDoom Options",
            self.view == View::Options,
            None,
        )
        .clicked()
        {
            self.go(View::Options);
        }
        ui.add_space(2.0);
        if nav_item(
            ui,
            Icon::Settings,
            "App settings",
            self.view == View::Settings,
            None,
        )
        .clicked()
        {
            self.go(View::Settings);
        }

        ui.add_space(20.0);
        let (line_rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(line_rect, 0, alpha(BORDER, 150));
        ui.add_space(14.0);

        // Quick launch list ───────────────────────────────────────────────
        if !self.state.profiles.is_empty() {
            ui.painter().text(
                pos2(ui.cursor().min.x + 4.0, ui.cursor().min.y),
                Align2::LEFT_TOP,
                "QUICK LAUNCH",
                theme::semibold(10.5),
                TEXT_FAINT,
            );
            ui.add_space(22.0);

            let total_profiles = self.state.profiles.len();
            let visible = quick_launch_visible_count(
                total_profiles,
                ui.available_height(),
                ui.spacing().item_spacing.y,
            );
            let mut profiles: Vec<Profile> = self.state.profiles.clone();
            profiles.sort_by(|a, b| {
                b.favorite
                    .cmp(&a.favorite)
                    .then_with(|| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)))
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            });
            profiles.truncate(visible);
            for profile in profiles {
                let selected = self.view == View::Profile(profile.id.clone());
                let ctx = ui.ctx().clone();
                let texture = self.images.icon(&ctx, profile.icon.as_deref(), &profile.id);
                if sidebar_profile_row(ui, &profile, selected, Some(&texture)).clicked() {
                    self.go_profile(&profile.id);
                }
                ui.add_space(QUICK_LAUNCH_ROW_GAP);
            }
            if total_profiles > visible {
                ui.add_space(4.0);
                let more = total_profiles - visible;
                let resp = ui
                    .add(
                        Btn::ghost(format!("+{more} in Library"))
                            .small()
                            .font_size(12.5),
                    )
                    .on_hover_text(format!("Show all {total_profiles} profiles in the Library"));
                if resp.clicked() {
                    self.go(View::Library);
                }
            }
        }

        // Footer: version + repository link, then the engine card above it ──
        ui.with_layout(Layout::bottom_up(egui::Align::Min), |ui| {
            ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .font(theme::medium(11.0))
                        .color(TEXT_FAINT),
                );
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    let icon_size = 13.0;
                    let gap = 4.0;
                    let galley = ui.painter().layout_no_wrap(
                        "GitHub Repo".to_string(),
                        theme::semibold(11.5),
                        HIGHLIGHT,
                    );
                    let link_width = icon_size + gap + galley.size().x;
                    let (rect, link) =
                        ui.allocate_exact_size(vec2(link_width, 24.0), Sense::click());
                    let hovered = link.hovered();
                    let color = if hovered { ACCENT_HOVER } else { HIGHLIGHT };
                    let icon_rect = egui::Rect::from_center_size(
                        pos2(rect.min.x + icon_size / 2.0, rect.center().y),
                        Vec2::splat(icon_size),
                    );
                    paint_icon(ui.painter(), icon_rect, Icon::Link, color);
                    let text_pos = pos2(
                        rect.min.x + icon_size + gap,
                        rect.center().y - galley.size().y / 2.0,
                    );
                    let text_rect = egui::Rect::from_min_size(text_pos, galley.size());
                    ui.painter().galley(text_pos, galley, color);
                    if hovered {
                        ui.painter().line_segment(
                            [
                                pos2(text_rect.left(), text_rect.bottom() - 1.0),
                                pos2(text_rect.right(), text_rect.bottom() - 1.0),
                            ],
                            Stroke::new(1.0, color),
                        );
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let link = link.on_hover_text(format!("Open {REPO_URL}"));
                    if link.clicked() {
                        self.open_url_or_toast(REPO_URL);
                    }
                });
            });
            ui.add_space(8.0);

            let ready = self.engine.ready();
            let dot_color = if ready { SUCCESS } else { WARNING };
            let summary = util::truncate_chars(&self.engine.summary, 24);
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let painter = ui.painter();
            let corner = CornerRadius::same(12);
            painter.rect_filled(rect, corner, if hovered { CARD_HOVER } else { CARD });
            painter.rect_stroke(
                rect,
                corner,
                Stroke::new(1.0, if hovered { BORDER_STRONG } else { BORDER }),
                StrokeKind::Inside,
            );
            status_dot(painter, pos2(rect.min.x + 20.0, rect.center().y), dot_color);
            painter.text(
                pos2(rect.min.x + 36.0, rect.min.y + 12.0),
                Align2::LEFT_TOP,
                "ENGINE",
                theme::semibold(10.5),
                TEXT_FAINT,
            );
            painter.text(
                pos2(rect.min.x + 36.0, rect.min.y + 28.0),
                Align2::LEFT_TOP,
                summary,
                theme::medium(13.5),
                if ready { TEXT } else { TEXT_MUTED },
            );
            paint_icon(
                painter,
                egui::Rect::from_center_size(
                    pos2(rect.max.x - 19.0, rect.center().y),
                    Vec2::splat(14.0),
                ),
                Icon::ArrowRight,
                TEXT_FAINT,
            );
            if resp.clicked() {
                self.go(View::Engine);
            }
        });
    }

    // ── Overlays: modal, job card, toasts ──────────────────────────────────

    fn overlays(&mut self, ctx: &egui::Context) {
        self.modal_overlay(ctx);
        self.job_overlay(ctx);
        self.toast_overlay(ctx);
    }

    fn modal_overlay(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.ui.modal.clone() else {
            return;
        };
        let restore_target_label = match &modal {
            ModalState::RestoreSettings { scope, .. } => {
                Some(backup::scope_label(&self.state, scope))
            }
            _ => None,
        };
        let mut decision: Option<bool> = None;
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
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(Btn::primary("OK").width(96.0)).clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                    ModalState::RestoreSettings { backup, path, .. } => {
                        let target = restore_target_label.as_deref().unwrap_or("this scope");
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
                            RichText::new("Restore settings?")
                                .font(theme::display(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "Replace the settings for \u{201c}{target}\u{201d} with the backup from \u{201c}{source}\u{201d}?"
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
                                    "Only WADlock settings for the selected scope are replaced. Mod and WAD files, profiles, artwork and desktop shortcuts stay untouched.",
                                )
                                .font(theme::body(13.0))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(16.0);
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(Btn::primary("Restore settings").icon(Icon::Restore))
                                .clicked()
                            {
                                decision = Some(true);
                            }
                            if ui.add(Btn::new("Cancel")).clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                    ModalState::DeleteProfile { title, .. } => {
                        ui.label(RichText::new("Delete profile?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "\u{201c}{title}\u{201d} will be removed from your library, along with its desktop shortcut if it has one. Its saves folder and artwork stay on disk, so nothing is destroyed."
                            ))
                            .font(theme::body(14.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(18.0);
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(Btn::danger_solid("Delete profile").icon(Icon::Trash)).clicked() {
                                decision = Some(true);
                            }
                            if ui.add(Btn::new("Cancel")).clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                    ModalState::RemoveIwad { name, .. } => {
                        ui.label(RichText::new("Remove game WAD?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "\u{201c}{name}\u{201d} will be unregistered from WADlock. The file stays exactly where it is on disk. Profiles that still use it must be changed or deleted first."
                            ))
                            .font(theme::body(14.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(18.0);
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(Btn::danger_solid("Remove").icon(Icon::Trash)).clicked() {
                                decision = Some(true);
                            }
                            if ui.add(Btn::new("Cancel")).clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                    ModalState::RemoveFreedoomFile { name, path, .. } => {
                        ui.label(RichText::new("Delete downloaded WAD?").font(theme::display(23.0)).color(TEXT));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "\u{201c}{name}\u{201d} was downloaded by WADlock. Deleting it removes {} from disk. Any profile using it will stop working until you reinstall it.",
                                path.display()
                            ))
                            .font(theme::body(14.0))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(18.0);
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(Btn::danger_solid("Delete file").icon(Icon::Trash)).clicked() {
                                decision = Some(true);
                            }
                            if ui.add(Btn::new("Cancel")).clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                }
            });
        if response.should_close() && decision.is_none() {
            decision = Some(false);
        }
        if let Some(confirmed) = decision {
            self.ui.modal = None;
            if confirmed {
                match modal {
                    ModalState::DeleteProfile { id, .. } => self.delete_profile_execute(&id),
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
                    ModalState::RestoreSettings {
                        scope,
                        backup,
                        path,
                    } => self.restore_settings_execute(scope, *backup, path),
                }
            }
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
                "A profile still uses this game WAD. Change or delete that profile first."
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
        let Some(job) = self.job.as_ref() else {
            return;
        };
        let label = job.label.clone();
        let stage = job.progress.stage();
        let fraction = job.progress.fraction();
        let done = job.progress.done();
        let total = job.progress.total();
        let cancellable = job.cancellable;
        let cancelling = job.cancel.load(Ordering::Relaxed);

        let mut cancel_clicked = false;
        Area::new(Id::unique("wadlock-job"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -18.0))
            .interactable(true)
            .movable(false)
            .show(ctx, |ui| {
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
                                RichText::new(&label)
                                    .font(theme::semibold(14.5))
                                    .color(TEXT),
                            );
                        });
                        if !stage.is_empty() {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(stage)
                                    .font(theme::body(12.5))
                                    .color(TEXT_MUTED),
                            );
                        }
                        ui.add_space(8.0);
                        widgets::progress_bar(
                            ui,
                            if cancellable { fraction } else { None },
                            340.0,
                            7.0,
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let detail = match (total, fraction) {
                                (Some(total), Some(f)) => format!(
                                    "{} of {}  ·  {:.0}%",
                                    util::human_size(done),
                                    util::human_size(total),
                                    f * 100.0
                                ),
                                _ => {
                                    if cancellable {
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
                            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                                if cancellable {
                                    let text = if cancelling {
                                        "Cancelling…"
                                    } else {
                                        "Cancel"
                                    };
                                    if ui
                                        .add_enabled(!cancelling, Btn::new(text).small())
                                        .clicked()
                                    {
                                        cancel_clicked = true;
                                    }
                                }
                            });
                        });
                    });
            });
        if cancel_clicked {
            self.cancel_job();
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

// ── eframe entry points ────────────────────────────────────────────────────

impl eframe::App for WadlockApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_dialog();
        self.poll_report();
        self.poll_job();
        self.expire_toasts();
        if self.runtime_sync_at.elapsed() >= Duration::from_millis(800) {
            self.runtime_sync_at = Instant::now();
            self.sync_runtime_changes();
        }
        self.flush_save();
        if self
            .state
            .profiles
            .iter()
            .any(|p| self.paths.profile_snapshot(&p.id).exists())
        {
            ctx.request_repaint_after(Duration::from_millis(800));
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if self.pending_report.is_some() {
            // Normally the worker wakes us via request_repaint; this also
            // notices a worker that died without sending a result.
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if self.dialog.is_some() {
            // Safety net for a worker that dies before send()ing its result;
            // normally the worker wakes us with request_repaint().
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.state.first_run_complete {
            self.onboarding_view(ui);
        } else {
            self.main_view(ui);
        }
        self.overlays(&ctx);
        if self.dirty {
            // Make sure `logic` wakes up to flush the debounced save even if
            // no further input or animation would repaint the window.
            ctx.request_repaint_after(Duration::from_millis(280));
        }
    }
}

// ── Loadout actions dispatched from the detail view ────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadoutAction {
    Move(usize, isize),
    Toggle(usize, bool),
    Remove(usize),
    SuggestOrder,
    SetIwad(String),
    RegenerateArt,
}

// ── Sidebar helper widgets ─────────────────────────────────────────────────

fn nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    selected: bool,
    badge: Option<String>,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    let corner = CornerRadius::same(11);
    if selected {
        painter.rect_filled(rect, corner, alpha(ACCENT, 30));
        let bar = egui::Rect::from_min_size(
            pos2(rect.min.x + 1.0, rect.center().y - 9.0),
            vec2(3.0, 18.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), ACCENT);
    } else if response.hovered() || response.has_focus() {
        painter.rect_filled(rect, corner, alpha(TEXT, 12));
    }
    if response.has_focus() {
        paint_focus_ring(painter, rect, 11);
    }
    let icon_rect =
        egui::Rect::from_center_size(pos2(rect.min.x + 24.5, rect.center().y), Vec2::splat(17.0));
    paint_icon(
        painter,
        icon_rect,
        icon,
        if selected {
            ACCENT_HOVER
        } else if response.hovered() {
            TEXT
        } else {
            TEXT_MUTED
        },
    );
    painter.text(
        pos2(rect.min.x + 42.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        if selected {
            theme::semibold(14.5)
        } else {
            theme::medium(14.5)
        },
        if selected || response.hovered() {
            TEXT
        } else {
            TEXT_MUTED
        },
    );
    if let Some(badge) = badge {
        painter.text(
            pos2(rect.max.x - 16.0, rect.center().y),
            Align2::RIGHT_CENTER,
            badge,
            theme::semibold(11.5),
            if selected {
                alpha(ACCENT_HOVER, 220)
            } else {
                TEXT_FAINT
            },
        );
    }
    response
}

/// Painted profile row. If a texture is available it is drawn as a 24px icon,
/// otherwise a small generated glyph fills the slot.
fn sidebar_profile_row(
    ui: &mut Ui,
    profile: &Profile,
    selected: bool,
    texture: Option<&eframe::egui::TextureHandle>,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    let corner = CornerRadius::same(9);
    if selected {
        painter.rect_filled(rect, corner, CARD);
    } else if response.hovered() {
        painter.rect_filled(rect, corner, alpha(TEXT, 10));
    }
    let icon_rect = egui::Rect::from_min_size(
        pos2(rect.min.x + 4.0, rect.center().y - 11.0),
        vec2(22.0, 22.0),
    );
    match texture {
        Some(tex) => widgets::paint_cover(ui, icon_rect, tex, 6),
        None => {
            painter.rect_filled(icon_rect, CornerRadius::same(6), ACCENT);
            paint_icon(
                painter,
                egui::Rect::from_center_size(icon_rect.center(), Vec2::splat(12.0)),
                Icon::Play,
                ON_ACCENT,
            );
        }
    }
    let title = util::truncate_chars(&profile.title, 23);
    painter.text(
        pos2(rect.min.x + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        if selected {
            theme::semibold(13.5)
        } else {
            theme::medium(13.5)
        },
        if selected || response.hovered() {
            TEXT
        } else {
            TEXT_MUTED
        },
    );
    response
}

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

pub(crate) fn sort_profiles(profiles: &mut [Profile], sort: LibrarySort) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
