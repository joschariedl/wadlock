//! Persistent data model. Everything here is plain serde data so it can be
//! inspected, exported, tested and later shared with the Windows front end.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::download::ReleaseAsset;
use crate::keymap::Keymap;
use crate::util::now_unix;

pub const STATE_VERSION: u32 = 2;
pub const FLATPAK_APP_ID: &str = "org.zdoom.UZDoom";
pub const APP_NAME: &str = "WADlock";

/// SDL video driver forced for UZDoom launches on Linux. `Auto` inherits the
/// normal SDL selection (or an inherited SDL_VIDEODRIVER environment value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SdlVideoDriver {
    #[default]
    Auto,
    Wayland,
    X11,
}

impl SdlVideoDriver {
    pub const ALL: [SdlVideoDriver; 3] = [
        SdlVideoDriver::Auto,
        SdlVideoDriver::Wayland,
        SdlVideoDriver::X11,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (default)",
            Self::Wayland => "Wayland",
            Self::X11 => "X11 / XWayland",
        }
    }

    pub fn env_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Wayland => Some("wayland"),
            Self::X11 => Some("x11"),
        }
    }
}

/// Optional bubblewrap filesystem sandbox for AppImage engine launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppImageSandbox {
    #[default]
    Off,
    Bubblewrap,
}

impl AppImageSandbox {
    pub const ALL: [AppImageSandbox; 2] = [AppImageSandbox::Off, AppImageSandbox::Bubblewrap];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (default)",
            Self::Bubblewrap => "Bubblewrap (bwrap)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    pub version: u32,
    #[serde(default)]
    pub engine: EngineConfig,
    #[serde(default)]
    pub iwads: Vec<Iwad>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub global_settings: GameSettings,
    /// Optional extra roots the user wants to remember for WAD/mod imports.
    #[serde(default)]
    pub library_roots: Vec<PathBuf>,
    #[serde(default)]
    pub first_run_complete: bool,
    /// Named ordered map playlists managed from the Map Library.
    #[serde(default)]
    pub map_playlists: Vec<MapPlaylist>,
    /// Custom display names for folder-based Map Packs (keyed by parent path).
    #[serde(default)]
    pub map_pack_names: Vec<MapPackName>,
    /// Custom display names for folder-based Mod Packs (keyed by parent path).
    #[serde(default)]
    pub mod_pack_names: Vec<ModPackName>,
    /// One-time migration marker moving legacy playlist map files out of the
    /// visible profile loadout into `Profile::map_files`.
    #[serde(default)]
    pub map_files_migrated: bool,
    /// One-time migration marker from the legacy shared global.ini model to
    /// per-profile layered runtime configs.
    #[serde(default)]
    pub layered_configs_migrated: bool,
    /// Global workaround for UZDoom's SDL window being clipped on Wayland with
    /// fractional scaling: when enabled (default), launches pass window size /
    /// position cvars derived from the profile resolution or the detected
    /// single display. Can be turned off in Global settings.
    #[serde(default = "default_true")]
    pub wayland_window_fix: bool,
    /// Optional Linux SDL video driver override for launching UZDoom
    /// (`SDL_VIDEODRIVER=wayland|x11`); Auto leaves SDL's choice untouched.
    #[serde(default)]
    pub sdl_video_driver: SdlVideoDriver,
    /// Optional bubblewrap filesystem sandbox for AppImage launches.
    #[serde(default)]
    pub appimage_sandbox: AppImageSandbox,
    /// Automatically save a timestamped zip of a profile's saves before its
    /// loadout (mods/IWAD) changes. Manual save backup/restore is always available.
    #[serde(default = "default_true")]
    pub auto_save_snapshots: bool,
    /// Rehash changed Mod/Map Library files automatically after a quiet period.
    /// Off by default so large archives are only rehashed on request or when a
    /// profile is opened.
    #[serde(default)]
    pub auto_refresh_library: bool,
    /// Cached WADlock release check result (separate from the UZDoom update
    /// check in `engine`).
    #[serde(default)]
    pub wadlock_update_cache: WadlockUpdateCache,
    /// Shared metadata library of known mod files. Profile mod entries reuse
    /// this metadata/hash when the same file is added again and refresh it
    /// together when an external edit is detected.
    #[serde(default)]
    pub mod_library: Vec<ModEntry>,
    #[serde(default)]
    pub ui: UiPrefs,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Default for AppState {
    fn default() -> Self {
        let now = now_unix();
        Self {
            version: STATE_VERSION,
            engine: EngineConfig::default(),
            iwads: Vec::new(),
            profiles: Vec::new(),
            global_settings: GameSettings::default(),
            library_roots: Vec::new(),
            first_run_complete: false,
            map_playlists: Vec::new(),
            map_pack_names: Vec::new(),
            mod_pack_names: Vec::new(),
            map_files_migrated: false,
            layered_configs_migrated: false,
            wayland_window_fix: true,
            sdl_video_driver: SdlVideoDriver::Auto,
            appimage_sandbox: AppImageSandbox::Off,
            auto_save_snapshots: true,
            auto_refresh_library: false,
            wadlock_update_cache: WadlockUpdateCache::default(),
            mod_library: Vec::new(),
            ui: UiPrefs::default(),
            created_at: now,
            updated_at: now,
        }
    }
}

impl AppState {
    pub fn iwad(&self, id: &str) -> Option<&Iwad> {
        self.iwads.iter().find(|w| w.id == id)
    }

    pub fn iwad_mut(&mut self, id: &str) -> Option<&mut Iwad> {
        self.iwads.iter_mut().find(|w| w.id == id)
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_mut(&mut self, id: &str) -> Option<&mut Profile> {
        self.profiles.iter_mut().find(|p| p.id == id)
    }

    pub fn remove_profile(&mut self, id: &str) -> Option<Profile> {
        let index = self.profiles.iter().position(|p| p.id == id)?;
        Some(self.profiles.remove(index))
    }

    /// Is an IWAD with the same canonical path already registered?
    pub fn iwad_by_path(&self, path: &std::path::Path) -> Option<&Iwad> {
        self.iwads.iter().find(|w| w.path == path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    #[serde(default)]
    pub kind: EngineKind,
    #[serde(default = "default_flatpak_id")]
    pub flatpak_id: String,
    #[serde(default)]
    pub appimage_path: Option<PathBuf>,
    #[serde(default)]
    pub appimage_version: Option<String>,
    /// Extracted `uzdoom.exe` of WADlock's official Windows build.
    #[serde(default)]
    pub windows_path: Option<PathBuf>,
    #[serde(default)]
    pub windows_version: Option<String>,
    #[serde(default)]
    pub system_path: Option<PathBuf>,
    #[serde(default)]
    pub last_update_check: Option<u64>,
    #[serde(default)]
    pub latest_uzdoom_version: Option<String>,
    #[serde(default)]
    pub auto_update_check: bool,
}

fn default_flatpak_id() -> String {
    FLATPAK_APP_ID.to_string()
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            kind: EngineKind::Auto,
            flatpak_id: default_flatpak_id(),
            appimage_path: None,
            appimage_version: None,
            windows_path: None,
            windows_version: None,
            system_path: None,
            last_update_check: None,
            latest_uzdoom_version: None,
            auto_update_check: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    /// Pick the best available engine at launch time.
    #[default]
    Auto,
    Flatpak,
    AppImage,
    /// WADlock's official Windows build extracted into the engines folder.
    WindowsZip,
    System,
}

impl EngineKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Flatpak => "Flatpak",
            Self::AppImage => "AppImage",
            Self::WindowsZip => "Windows build",
            Self::System => "System",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iwad {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub game: GameFamily,
    /// True for standalone `.ipk3`/`.iwad` games recognized through IWADINFO.
    #[serde(default)]
    pub standalone: bool,
    #[serde(default)]
    pub source: IwadSource,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub banner: Option<PathBuf>,
    #[serde(default)]
    pub icon: Option<PathBuf>,
    /// Version of the rendered IWAD banner/icon output (see
    /// `artwork::ARTWORK_VERSION`). Older IWAD artwork is regenerated once on
    /// startup so stale letterboxed renders are replaced.
    #[serde(default)]
    pub artwork_version: u32,
    #[serde(default)]
    pub added_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IwadSource {
    Freedoom,
    Imported,
    Steam,
    Scanned,
    #[default]
    Unknown,
}

impl IwadSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Freedoom => "Freedoom",
            Self::Imported => "Imported",
            Self::Steam => "Steam",
            Self::Scanned => "Scanned",
            Self::Unknown => "Unknown",
        }
    }
}

/// Which Doom-engine game an IWAD or map set targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GameFamily {
    Doom1,
    Doom2,
    Heretic,
    Hexen,
    Strife,
    Chex,
    #[default]
    Unknown,
}

impl GameFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::Doom1 => "Doom 1 / Ultimate Doom",
            Self::Doom2 => "Doom 2 / Final Doom",
            Self::Heretic => "Heretic",
            Self::Hexen => "Hexen",
            Self::Strife => "Strife",
            Self::Chex => "Chex Quest",
            Self::Unknown => "Unknown game",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Doom1 => "Doom 1",
            Self::Doom2 => "Doom 2",
            Self::Heretic => "Heretic",
            Self::Hexen => "Hexen",
            Self::Strife => "Strife",
            Self::Chex => "Chex",
            Self::Unknown => "Unknown",
        }
    }

    pub fn from_filename(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "doom.wad" | "doom1.wad" | "doomu.wad" | "freedoom1.wad" => Self::Doom1,
            "doom2.wad" | "freedoom2.wad" | "freedm.wad" | "tnt.wad" | "plutonia.wad" => {
                Self::Doom2
            }
            "heretic.wad" | "heretic1.wad" => Self::Heretic,
            "hexen.wad" => Self::Hexen,
            "strife1.wad" | "strife0.wad" => Self::Strife,
            "chex.wad" => Self::Chex,
            _ => Self::Unknown,
        }
    }

    /// Do maps named E#M# match this family?
    pub fn accepts_episode_maps(self) -> bool {
        matches!(
            self,
            Self::Doom1 | Self::Heretic | Self::Chex | Self::Unknown
        )
    }

    /// Do maps named MAP## match this family?
    pub fn accepts_numeric_maps(self) -> bool {
        matches!(
            self,
            Self::Doom2 | Self::Hexen | Self::Strife | Self::Unknown
        )
    }
}

/// A game launch that has started but not yet been finalized into playtime.
/// Persisted so a crash or force-quit can be reconciled on the next startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePlay {
    pub started_at: u64,
    /// Process id of the WADlock instance that owns the active game process.
    #[serde(default)]
    pub owner_pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub iwad_id: Option<String>,
    #[serde(default)]
    pub mods: Vec<ModEntry>,
    /// Map files selected through the profile Maps tab or applied by a map
    /// playlist. They load after the visible loadout mods but are not shown in
    /// the Loadout listing.
    #[serde(default)]
    pub map_files: Vec<ModEntry>,
    /// Active banner PNG (8:5) shown on cards and in the spotlight artwork card.
    /// Kept up to date with auto-art or custom art.
    #[serde(default)]
    pub banner: Option<PathBuf>,
    /// Active icon PNG, also used for the .desktop entry.
    #[serde(default)]
    pub icon: Option<PathBuf>,
    /// Active wide background PNG (16:9) behind profile headers, the Library
    /// spotlight backdrop and page backdrops. Decoupled from `banner`.
    #[serde(default)]
    pub background: Option<PathBuf>,
    /// If true, auto-generated banner artwork is refreshed when the loadout
    /// changes.
    #[serde(default = "default_true")]
    pub artwork_auto: bool,
    /// If true, automatic icon artwork is refreshed when the loadout changes
    /// (independent from `artwork_auto`, so a custom icon survives banner
    /// changes and automatic banner refreshes).
    #[serde(default = "default_true")]
    pub icon_auto: bool,
    /// Draw the generated-background icon on Linux `.desktop` / Windows `.lnk`
    /// shortcuts (default true).
    #[serde(default = "default_true")]
    pub icon_bg_shortcut: bool,
    /// Draw the generated-background icon in the profile header/hero (default
    /// false: use the transparent logo like extracted WAD logos).
    #[serde(default)]
    pub icon_bg_header: bool,
    /// Draw the generated-background icon in the Quick Launch bar (default true).
    #[serde(default = "default_true")]
    pub icon_bg_quick_launch: bool,
    /// Draw the generated-background icon on Library profile cards (default true).
    #[serde(default = "default_true")]
    pub icon_bg_profile_card: bool,
    /// If true, automatic background artwork is refreshed when the loadout
    /// changes (independent from `artwork_auto` and `icon_auto`).
    #[serde(default = "default_true")]
    pub background_auto: bool,
    /// Banner options extracted from the enabled mods and IWAD.
    #[serde(default)]
    pub banner_choices: Vec<BannerChoice>,
    /// Explicitly selected extracted banner option (None = automatic best).
    #[serde(default)]
    pub selected_banner: Option<String>,
    /// Background options extracted from the enabled mods and IWAD.
    #[serde(default)]
    pub background_choices: Vec<BannerChoice>,
    /// Explicitly selected extracted background option (None = automatic best).
    #[serde(default)]
    pub selected_background: Option<String>,
    /// Whether `banner_choices`/`background_choices` have been scanned at least
    /// once (legacy profiles are lazily scanned when Artwork is opened).
    #[serde(default)]
    pub banner_choices_scanned: bool,
    /// Version of the rendered banner/icon output (see `artwork::ARTWORK_VERSION`).
    /// Older profiles are refreshed once on startup.
    #[serde(default)]
    pub artwork_version: u32,
    /// When false, per-profile settings are used on their own instead of being
    /// layered on top of the global settings.
    #[serde(default = "default_true")]
    pub inherit_global_settings: bool,
    /// Per-profile launch setting overrides. Unset values inherit global.
    #[serde(default)]
    pub settings: GameSettings,
    #[serde(default)]
    pub launch: LaunchOptions,
    #[serde(default)]
    pub desktop: DesktopIntegration,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source: ProfileSource,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub last_played: Option<u64>,
    #[serde(default)]
    pub playtime_secs: u64,
    /// Persisted start timestamp for a game that is currently running. Cleared
    /// when the game exits cleanly; reconciled on the next startup after a
    /// crash or force-quit.
    #[serde(default)]
    pub active_play: Option<ActivePlay>,
    /// Cvars whose current profile value came from an in-game change (shown
    /// as the In-game badge in the options browser). Editing or resetting the
    /// cvar in WADlock clears its marker.
    #[serde(default)]
    pub ingame_cvars: BTreeSet<String>,
    /// Key bindings captured from in-game changes, keyed as
    /// `<section>:<key-id>` (see `keymap::binding_marker`).
    #[serde(default)]
    pub ingame_bindings: BTreeSet<String>,
}

fn default_true() -> bool {
    true
}

impl Profile {
    /// Visible loadout mods followed by profile map files in effective load order.
    pub fn all_mods(&self) -> impl Iterator<Item = &ModEntry> {
        self.mods.iter().chain(self.map_files.iter())
    }

    pub fn all_mods_mut(&mut self) -> impl Iterator<Item = &mut ModEntry> {
        self.mods.iter_mut().chain(self.map_files.iter_mut())
    }

    pub fn all_mods_len(&self) -> usize {
        self.mods.len() + self.map_files.len()
    }

    pub fn all_mod_at(&self, index: usize) -> Option<&ModEntry> {
        if index < self.mods.len() {
            self.mods.get(index)
        } else {
            self.map_files.get(index - self.mods.len())
        }
    }

    pub fn all_mod_at_mut(&mut self, index: usize) -> Option<&mut ModEntry> {
        if index < self.mods.len() {
            self.mods.get_mut(index)
        } else {
            self.map_files.get_mut(index - self.mods.len())
        }
    }

    pub fn contains_mod_path(&self, path: &Path) -> bool {
        self.mods
            .iter()
            .chain(self.map_files.iter())
            .any(|entry| entry.path == path)
    }

    /// Drop map files that were applied implicitly by a playlist, keeping
    /// manually selected profile map files intact.
    pub fn clear_playlist_map_files(&mut self) {
        self.map_files.retain(|entry| !entry.playlist_managed);
    }

    pub fn touch(&mut self) {
        self.updated_at = now_unix();
    }
}

/// One WAD/mod artwork candidate rendered to a clean banner (8:5) or
/// background (16:9) image. Used by both choice lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BannerChoice {
    /// Stable content-derived id used to remember the selection.
    pub id: String,
    /// Friendly type label, for example "Title screen" or "Logo".
    pub label: String,
    /// Source lump / archive entry basename, for example "TITLEPIC".
    pub asset: String,
    /// Mod display name or IWAD name the asset came from.
    pub source: String,
    /// Rendered banner PNG in the profile artwork folder.
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSource {
    #[default]
    Custom,
    IwadOnly,
    Freedoom,
    Imported,
}

/// One ordered entry in a Map Library playlist: a map file plus a map slot.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MapPlaylistEntry {
    pub path: PathBuf,
    pub map: String,
}

/// Custom display name for one folder-based Map Pack. The path is the exact
/// parent folder key used by the Map Library grouping; empty names are not stored.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MapPackName {
    pub path: PathBuf,
    pub name: String,
}

/// Custom display name for one folder-based Mod Pack. The path is the exact
/// parent folder key used by the Mod Library grouping; empty names are not stored.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ModPackName {
    pub path: PathBuf,
    pub name: String,
}

/// A named ordered map playlist stored in the Map Library and selectable on
/// profiles. Applying one loads its map files with the profile in order (outside
/// the visible Loadout) and sets the start map to the first entry's map slot.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MapPlaylist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub entries: Vec<MapPlaylistEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModEntry {
    pub path: PathBuf,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub kind: ModKind,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size: u64,
    /// Filesystem mtime/ctime (nanoseconds since Unix epoch) captured when
    /// `sha256` and `size` were last computed, used to detect external edits.
    #[serde(default)]
    pub file_mtime: Option<u64>,
    #[serde(default)]
    pub file_ctime: Option<u64>,
    #[serde(default)]
    pub note: String,
    /// Map slots detected in this mod file (for example MAP01, E1M1).
    #[serde(default)]
    pub maps: Vec<String>,
    /// Game family inferred from the detected maps / file metadata.
    #[serde(default)]
    pub map_family: GameFamily,
    /// True when the file contains maps without gameplay/mod behaviour content
    /// (scripts, actors, DEHACKED, menu/options declarations, KEYCONF, etc.).
    /// Embedded map resources such as skies, textures and flats are still map
    /// content. Map-only files live in the Map Library and are hidden from Mod
    /// Library.
    #[serde(default)]
    pub map_only: bool,
    /// Version of map-slot scanning applied to this entry. Entries saved
    /// before the Map Library or before PK7 map discovery have version 0 and
    /// are lazily rescanned.
    #[serde(default)]
    pub map_scan_version: u8,
    /// True when this profile map entry was added implicitly by the currently
    /// applied map playlist. Playlist-managed entries are removed when the
    /// playlist changes or is cleared.
    #[serde(default)]
    pub playlist_managed: bool,
}

/// Current map-slot inspection version stored on [`ModEntry`].
pub const MAP_SCAN_VERSION: u8 = 2;

impl ModEntry {
    pub fn display_name(&self) -> String {
        self.title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| {
                self.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string()
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModKind {
    Wad,
    /// .pk3, .ipk3, .pke, .zip — zip-based GZDoom archives.
    Archive,
    /// .pk7 — 7z-based archive. UZDoom can load it; WADlock reads its entry
    /// paths for maps and bounded option/key-binding text entries.
    Pk7,
    /// .deh / .bex DeHackEd patches. Loaded with `-deh` instead of `-file`.
    Dehacked,
    #[default]
    Other,
}

impl ModKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wad => "WAD",
            Self::Archive => "PK3",
            Self::Pk7 => "PK7",
            Self::Dehacked => "DeHackEd",
            Self::Other => "Other",
        }
    }

    pub fn from_path(path: &std::path::Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "wad" => Self::Wad,
            "pk3" | "ipk3" | "pke" | "zip" => Self::Archive,
            "pk7" => Self::Pk7,
            "deh" | "bex" => Self::Dehacked,
            _ => Self::Other,
        }
    }

    pub fn extension_allowed(self) -> bool {
        !matches!(self, Self::Other)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// 1 (too young to die) .. 5 (nightmare). None = game default / menu.
    #[serde(default)]
    pub skill: Option<u8>,
    /// Optional map lump to jump to on start, e.g. MAP01 or E1M1.
    #[serde(default)]
    pub map: String,
    /// Extra command-line parameters, split shell-style but never run via a shell.
    #[serde(default)]
    pub extra_args: String,
    #[serde(default)]
    pub no_music: bool,
    #[serde(default)]
    pub no_sfx: bool,
    /// Optional Map Library playlist selected for this profile.
    #[serde(default)]
    pub map_playlist_id: Option<String>,
}

impl LaunchOptions {
    pub fn skill_label(skill: Option<u8>) -> &'static str {
        match skill {
            Some(1) => "I'm too young to die",
            Some(2) => "Hey, not too rough",
            Some(3) => "Hurt me plenty",
            Some(4) => "Ultra-Violence",
            Some(5) => "Nightmare!",
            _ => "Default (menu)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesktopIntegration {
    /// Whether the user asked for a launcher entry for this profile.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub desktop_file: Option<PathBuf>,
    #[serde(default)]
    pub icon_file: Option<PathBuf>,
    /// Also place a shortcut on the user's Desktop (Windows).
    #[serde(default)]
    pub desktop_folder: bool,
    #[serde(default)]
    pub desktop_folder_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GameSettings {
    #[serde(default)]
    pub fullscreen: Option<bool>,
    /// UZDoom video adapter / monitor selection (`vid_adapter`). `None` uses
    /// the engine default (0 = primary display).
    #[serde(default)]
    pub video_adapter: Option<u32>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub vsync: Option<bool>,
    #[serde(default)]
    pub max_fps: Option<u32>,
    #[serde(default)]
    pub music_volume: Option<f32>,
    #[serde(default)]
    pub sfx_volume: Option<f32>,
    #[serde(default)]
    pub mouse_sensitivity: Option<f32>,
    #[serde(default)]
    pub always_run: Option<bool>,
    #[serde(default)]
    pub crosshair: Option<bool>,
    #[serde(default)]
    pub dynamic_lights: Option<bool>,
    /// Texture filter mode (gl_texture_filter): 0 none, 1 nearest mipmap,
    /// 2 linear, 3 bilinear, 4 trilinear, 5 linear mipmap, 6 trilinear mipmap.
    #[serde(default)]
    pub texture_filter: Option<u8>,
    /// Generic cvar overrides from the full UZDoom options browser, keyed by
    /// lower-case cvar name. Laid out after the curated fields above as launch
    /// overrides (`+name value`); profile overrides replace global entries with
    /// the same key when settings are layered.
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
    /// Layered key bindings (gameplay / automap / double-tap), stored in the
    /// same vanilla < Global < profile hierarchy as cvars.
    #[serde(default)]
    pub keymap: Keymap,
    /// Legacy free-form cvar list from versions before the full options
    /// browser. Migrated into `overrides` when state is loaded.
    #[serde(default, skip_serializing)]
    pub extra_cvars: Vec<CvarSetting>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CvarSetting {
    pub name: String,
    pub value: String,
}

impl GameSettings {
    /// Merge `override_values` on top of `self`; set fields win, extra cvars
    /// are appended in order so later ones override earlier ones.
    pub fn overlay(&self, override_values: &GameSettings) -> GameSettings {
        let mut out = self.clone();
        if override_values.fullscreen.is_some() {
            out.fullscreen = override_values.fullscreen;
        }
        if override_values.video_adapter.is_some() {
            out.video_adapter = override_values.video_adapter;
        }
        if override_values.width.is_some() {
            out.width = override_values.width;
        }
        if override_values.height.is_some() {
            out.height = override_values.height;
        }
        if override_values.vsync.is_some() {
            out.vsync = override_values.vsync;
        }
        if override_values.max_fps.is_some() {
            out.max_fps = override_values.max_fps;
        }
        if override_values.music_volume.is_some() {
            out.music_volume = override_values.music_volume;
        }
        if override_values.sfx_volume.is_some() {
            out.sfx_volume = override_values.sfx_volume;
        }
        if override_values.mouse_sensitivity.is_some() {
            out.mouse_sensitivity = override_values.mouse_sensitivity;
        }
        if override_values.always_run.is_some() {
            out.always_run = override_values.always_run;
        }
        if override_values.crosshair.is_some() {
            out.crosshair = override_values.crosshair;
        }
        if override_values.dynamic_lights.is_some() {
            out.dynamic_lights = override_values.dynamic_lights;
        }
        if override_values.texture_filter.is_some() {
            out.texture_filter = override_values.texture_filter;
        }
        for (name, value) in &override_values.overrides {
            out.overrides.insert(name.clone(), value.clone());
        }
        out.keymap = self.keymap.overlaid(&override_values.keymap);
        out.extra_cvars
            .extend(override_values.extra_cvars.iter().cloned());
        out
    }

    pub fn is_empty(&self) -> bool {
        self == &GameSettings::default()
    }
}

fn default_card_width() -> f32 {
    272.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

impl UpdateChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Beta => "Beta",
        }
    }
}

/// New and existing state files follow the build's own channel: beta builds
/// default to Beta (beta + release candidates), stable builds to Stable.
pub fn default_update_channel() -> UpdateChannel {
    if env!("CARGO_PKG_VERSION").contains('-') {
        UpdateChannel::Beta
    } else {
        UpdateChannel::Stable
    }
}

/// Cached result of the latest WADlock release check, including enough release
/// metadata to show the update card after a restart without another request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WadlockUpdateInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    /// Release package assets (name, download URL, size, GitHub SHA-256 digest).
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WadlockUpdateCache {
    #[serde(default)]
    pub last_checked: Option<u64>,
    #[serde(default)]
    pub latest: Option<WadlockUpdateInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default)]
    pub sort: LibrarySort,
    #[serde(default)]
    pub selected_profile: Option<String>,
    /// Minimum profile-card width in logical pixels for the Library grid.
    /// Columns stretch to fill each row; the slider adjusts this target.
    #[serde(default = "default_card_width")]
    pub card_width: f32,
    /// Whether the main sidebar is expanded to the full navigation layout.
    /// New and older state files default to expanded.
    #[serde(default = "default_true")]
    pub sidebar_expanded: bool,
    /// Opt-in local Discord Rich Presence while WADlock is running. Defaults
    /// to off for new and existing state files.
    #[serde(default)]
    pub discord_presence: bool,
    /// Automatically check GitHub for newer WADlock releases. The manual
    /// "Check now" button still works when this is off.
    #[serde(default = "default_true")]
    pub wadlock_update_check: bool,
    /// Stable receives only final releases; Beta also receives beta/RC builds.
    #[serde(default = "default_update_channel")]
    pub wadlock_update_channel: UpdateChannel,
    /// Last folder used by each kind of missing-file relink browser. Separate
    /// per file type so mod, map and IWAD relinks each reopen where the user
    /// last found a replacement.
    #[serde(default)]
    pub relink_mod_dir: Option<PathBuf>,
    #[serde(default)]
    pub relink_map_dir: Option<PathBuf>,
    #[serde(default)]
    pub relink_iwad_dir: Option<PathBuf>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sort: LibrarySort::RecentlyPlayed,
            selected_profile: None,
            card_width: default_card_width(),
            sidebar_expanded: true,
            discord_presence: false,
            wadlock_update_check: true,
            wadlock_update_channel: default_update_channel(),
            relink_mod_dir: None,
            relink_map_dir: None,
            relink_iwad_dir: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LibrarySort {
    #[default]
    RecentlyPlayed,
    Title,
    RecentlyAdded,
}

impl LibrarySort {
    pub fn label(self) -> &'static str {
        match self {
            Self::RecentlyPlayed => "Recently played",
            Self::Title => "Title A–Z",
            Self::RecentlyAdded => "Recently added",
        }
    }
}
