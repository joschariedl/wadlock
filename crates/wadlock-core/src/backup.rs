//! Portable backup and restore of WADlock Global defaults.
//!
//! A settings backup is a small JSON file containing the Global defaults
//! [`GameSettings`]: curated fields, generic option overrides and global key
//! bindings. Profiles use separate profile bundles and save-game ZIPs (see the
//! profile Backup/Restore tab). Restoring replaces only Global defaults; WADs,
//! mods, profiles, saves, artwork, launch options and desktop shortcuts are
//! never touched. Older profile-sourced backup files remain readable and are
//! applied to Global defaults after confirmation.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::catalog;
use crate::launch;
use crate::library;
use crate::model::{AppState, GameFamily, GameSettings, LaunchOptions, ModEntry, ModKind, Profile};
use crate::paths::AppPaths;
use crate::settings;
use crate::sync;
use crate::util::{atomic_write_json, file_stamp, now_unix, single_line, slugify, valid_map_name};

pub const BACKUP_FORMAT: &str = "wadlock-settings-backup";
pub const BACKUP_VERSION: u32 = 1;
const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
pub const PROFILE_BUNDLE_FORMAT: &str = "wadlock-profile-bundle";
pub const PROFILE_BUNDLE_VERSION: u32 = 1;
const MAX_PROFILE_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BUNDLE_TAGS: usize = 16;
const MAX_BUNDLE_TAG_CHARS: usize = 32;
const MAX_BUNDLE_LOADOUT_MODS: usize = 1024;
const MAX_BUNDLE_PATH_CHARS: usize = 4096;

/// The scope a backup was originally created from (informational metadata for
/// the restore confirmation; restoring into another scope is allowed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackupSource {
    Global,
    Profile { id: String, title: String },
}

/// Contents of a `wadlock-*-settings-backup.json` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsBackup {
    pub format: String,
    pub format_version: u32,
    #[serde(default)]
    pub app_version: String,
    pub created_at: u64,
    #[serde(default)]
    pub source: Option<BackupSource>,
    pub settings: GameSettings,
}

fn default_true() -> bool {
    true
}

/// Portable game IWAD reference inside a profile bundle. It identifies the
/// game without copying the IWAD file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BundleIwad {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: PathBuf,
    #[serde(default)]
    pub game: GameFamily,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size: u64,
}

/// Portable mod reference inside a profile bundle, preserving load order,
/// enabled state, display title/note and file identity for local matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BundleMod {
    #[serde(default)]
    pub path: PathBuf,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub kind: ModKind,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size: u64,
}

/// Ordered loadout list carried by a profile bundle. Actual WAD/mod files are
/// never included; imports resolve these references against the local library
/// and keep unmatched entries as missing for relinking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BundleLoadout {
    #[serde(default)]
    pub iwad: Option<BundleIwad>,
    #[serde(default)]
    pub mods: Vec<BundleMod>,
}

/// Result of resolving a bundle loadout against the current library.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedBundleLoadout {
    pub iwad_id: Option<String>,
    pub iwad_missing: Option<String>,
    pub mods: Vec<ModEntry>,
    pub missing_mods: Vec<String>,
}

/// Result of applying a profile bundle to an existing profile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfileBundleApplyOutcome {
    pub title: String,
    pub loadout_applied: bool,
    pub missing_iwad: Option<String>,
    pub missing_mods: Vec<String>,
}

/// Portable profile bundle: settings, launch options, tags, desktop-shortcut
/// preference and optional loadout references (game IWAD + ordered mods). It
/// deliberately excludes profile ids, actual files, artwork and saves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileBundle {
    pub format: String,
    pub format_version: u32,
    #[serde(default)]
    pub app_version: String,
    pub created_at: u64,
    #[serde(default)]
    pub source_title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub settings: GameSettings,
    #[serde(default)]
    pub launch: LaunchOptions,
    #[serde(default)]
    pub desktop_enabled: bool,
    /// Also place a shortcut on the Desktop on Windows.
    #[serde(default)]
    pub desktop_folder: bool,
    /// Ordered game IWAD/mod references. Older bundles omit this field and
    /// leave the target profile's loadout untouched.
    #[serde(default)]
    pub loadout: Option<BundleLoadout>,
}

/// Display label for the scope recorded in a backup file.
pub fn source_label(source: Option<&BackupSource>) -> String {
    match source {
        Some(BackupSource::Global) => "Global defaults".to_string(),
        Some(BackupSource::Profile { title, .. }) => title.clone(),
        None => "Unknown source".to_string(),
    }
}

/// Short human summary of how many explicit settings a backup carries.
pub fn settings_summary(settings: &GameSettings) -> String {
    let cvars = sync::explicit_cvars(settings).len();
    let bindings: usize = settings.keymap.sections.values().map(|m| m.len()).sum();
    let mut parts = Vec::new();
    if cvars > 0 {
        parts.push(format!(
            "{cvars} option override{}",
            if cvars == 1 { "" } else { "s" }
        ));
    }
    if bindings > 0 {
        parts.push(format!(
            "{bindings} key binding{}",
            if bindings == 1 { "" } else { "s" }
        ));
    }
    if parts.is_empty() {
        "No explicit overrides (uses defaults)".to_string()
    } else {
        parts.join(" · ")
    }
}

/// Default filename offered in the Global defaults save dialog.
pub fn suggested_file_name() -> String {
    "wadlock-global-defaults-settings-backup.json".to_string()
}

/// Append `.json` if the chosen path has no extension.
pub fn with_json_extension(path: &Path) -> PathBuf {
    if path.extension().is_some() {
        path.to_path_buf()
    } else {
        let mut name = path.as_os_str().to_os_string();
        name.push(".json");
        PathBuf::from(name)
    }
}

fn normalize_settings(mut settings: GameSettings) -> GameSettings {
    // Legacy pre-options-browser entries should never travel separately.
    for cvar in std::mem::take(&mut settings.extra_cvars) {
        let name = cvar.name.trim().to_ascii_lowercase();
        let value = cvar.value.trim().to_string();
        if !name.is_empty() && !value.is_empty() {
            settings.overrides.entry(name).or_insert(value);
        }
    }
    settings.overrides = settings
        .overrides
        .into_iter()
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    settings
}

/// Build a validated backup of the Global defaults.
pub fn create_backup(state: &AppState) -> Result<SettingsBackup> {
    let settings = normalize_settings(state.global_settings.clone());
    let errors = settings::validate_settings(&settings);
    if let Some(first) = errors.first() {
        bail!("Couldn't back up these settings: {first}");
    }
    Ok(SettingsBackup {
        format: BACKUP_FORMAT.to_string(),
        format_version: BACKUP_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: now_unix(),
        source: Some(BackupSource::Global),
        settings,
    })
}

/// Validate format metadata and settings before applying a backup.
pub fn validate_backup(backup: &SettingsBackup) -> Result<()> {
    if backup.format != BACKUP_FORMAT {
        bail!("This file isn't a WADlock Settings backup.");
    }
    if backup.format_version != BACKUP_VERSION {
        bail!(
            "Unsupported backup format version {} (this WADlock supports version {}).",
            backup.format_version,
            BACKUP_VERSION
        );
    }
    if backup.app_version.len() > 64 || backup.app_version.chars().any(char::is_control) {
        bail!("The backup contains an invalid version.");
    }
    if let Some(BackupSource::Profile { id, title }) = &backup.source
        && (id.is_empty()
            || id.len() > 128
            || title.trim().is_empty()
            || title.len() > 512
            || id.chars().chain(title.chars()).any(char::is_control))
    {
        bail!("The backup contains an invalid source.");
    }
    let errors = settings::validate_settings(&backup.settings);
    if !errors.is_empty() {
        bail!("The backup contains invalid settings: {}", errors.join(" "));
    }
    Ok(())
}

/// Write a backup JSON file atomically.
pub fn write_backup(path: &Path, backup: &SettingsBackup) -> Result<()> {
    validate_backup(backup)?;
    atomic_write_json(path, backup)
}

/// Read, normalize and validate a backup JSON file.
pub fn read_backup(path: &Path) -> Result<SettingsBackup> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Couldn't read backup file {}", path.display()))?;
    if !meta.is_file() {
        bail!("The selected backup path isn't a file.");
    }
    if meta.len() > MAX_BACKUP_BYTES {
        bail!("The backup file is larger than 16 MB and wasn't opened.");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .with_context(|| format!("Couldn't read backup file {}", path.display()))?
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Couldn't read backup file {}", path.display()))?;
    if bytes.len() as u64 > MAX_BACKUP_BYTES {
        bail!("The backup file is larger than 16 MB and wasn't opened.");
    }
    let mut backup: SettingsBackup = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} isn't a valid WADlock Settings backup", path.display()))?;
    backup.settings = normalize_settings(backup.settings);
    validate_backup(&backup)?;
    Ok(backup)
}

fn clean_bundle_text(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .take(max_chars)
        .collect();
    cleaned.trim().to_string()
}

fn normalize_bundle_sha256(sha256: Option<String>) -> Option<String> {
    sha256
        .map(|sha| sha.trim().to_ascii_lowercase())
        .filter(|sha| sha.len() == 64 && sha.chars().all(|ch| ch.is_ascii_hexdigit()))
}

fn bundle_path_is_valid(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy();
    !text.trim().is_empty()
        && text.chars().count() <= MAX_BUNDLE_PATH_CHARS
        && !text.chars().any(char::is_control)
}

fn normalize_bundle_loadout(mut loadout: BundleLoadout) -> BundleLoadout {
    if let Some(iwad) = loadout.iwad.as_mut() {
        iwad.name = clean_bundle_text(&iwad.name, 80);
        iwad.sha256 = normalize_bundle_sha256(iwad.sha256.take());
    }
    let mut seen = HashSet::new();
    let mut mods = Vec::with_capacity(loadout.mods.len().min(MAX_BUNDLE_LOADOUT_MODS));
    for mut entry in std::mem::take(&mut loadout.mods) {
        if !bundle_path_is_valid(&entry.path) || !seen.insert(entry.path.clone()) {
            continue;
        }
        entry.title = entry
            .title
            .map(|title| single_line(&title, 80))
            .filter(|title| !title.is_empty());
        entry.note = single_line(&entry.note, 300);
        entry.sha256 = normalize_bundle_sha256(entry.sha256.take());
        if entry.kind == ModKind::Other {
            entry.kind = ModKind::from_path(&entry.path);
        }
        mods.push(entry);
        if mods.len() >= MAX_BUNDLE_LOADOUT_MODS {
            break;
        }
    }
    loadout.mods = mods;
    loadout
}

fn normalize_bundle(mut bundle: ProfileBundle) -> ProfileBundle {
    bundle.source_title = clean_bundle_text(&bundle.source_title, 80);
    bundle.description = clean_bundle_text(&bundle.description, 600);
    let mut tags = Vec::new();
    for tag in std::mem::take(&mut bundle.tags) {
        let tag = clean_bundle_text(&tag, MAX_BUNDLE_TAG_CHARS);
        if !tag.is_empty()
            && tags.len() < MAX_BUNDLE_TAGS
            && !tags
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&tag))
        {
            tags.push(tag);
        }
    }
    bundle.tags = tags;
    bundle.settings = normalize_settings(bundle.settings);
    bundle.launch.map = bundle.launch.map.trim().to_string();
    bundle.launch.extra_args = bundle.launch.extra_args.trim().to_string();
    bundle.loadout = bundle.loadout.map(normalize_bundle_loadout);
    bundle
}

/// Validate format, lengths, settings and launch options of a profile bundle.
pub fn validate_profile_bundle(bundle: &ProfileBundle) -> Result<()> {
    if bundle.format != PROFILE_BUNDLE_FORMAT {
        bail!("This file isn't a WADlock profile bundle.");
    }
    if bundle.format_version != PROFILE_BUNDLE_VERSION {
        bail!(
            "Unsupported profile bundle version {} (this WADlock supports version {}).",
            bundle.format_version,
            PROFILE_BUNDLE_VERSION
        );
    }
    if bundle.app_version.len() > 64 || bundle.app_version.chars().any(char::is_control) {
        bail!("The profile bundle contains an invalid version.");
    }
    if bundle.source_title.chars().count() > 80
        || bundle.source_title.chars().any(char::is_control)
        || bundle.description.chars().count() > 600
        || bundle
            .description
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        || bundle.tags.len() > MAX_BUNDLE_TAGS
        || bundle.tags.iter().any(|tag| {
            tag.trim().is_empty()
                || tag.chars().count() > MAX_BUNDLE_TAG_CHARS
                || tag.chars().any(char::is_control)
        })
    {
        bail!("The profile bundle contains an invalid title, description or tag.");
    }
    let errors = settings::validate_settings(&bundle.settings);
    if !errors.is_empty() {
        bail!(
            "The profile bundle contains invalid settings: {}",
            errors.join(" ")
        );
    }
    if let Some(skill) = bundle.launch.skill
        && !(1..=5).contains(&skill)
    {
        bail!("The profile bundle contains an invalid starting skill.");
    }
    if !bundle.launch.map.trim().is_empty() && !valid_map_name(&bundle.launch.map) {
        bail!("The profile bundle contains an invalid start map.");
    }
    launch::validate_extra_args(&bundle.launch.extra_args)
        .with_context(|| "The profile bundle contains invalid extra arguments")?;
    if let Some(loadout) = &bundle.loadout {
        if loadout.mods.len() > MAX_BUNDLE_LOADOUT_MODS {
            bail!("The profile bundle contains too many loadout entries.");
        }
        if let Some(iwad) = &loadout.iwad
            && (iwad.name.chars().count() > 80
                || iwad.name.chars().any(char::is_control)
                || !bundle_path_is_valid(&iwad.path))
        {
            bail!("The profile bundle contains an invalid game IWAD reference.");
        }
        if loadout.mods.iter().any(|entry| {
            !bundle_path_is_valid(&entry.path)
                || entry.title.as_deref().is_some_and(|title| {
                    title.chars().count() > 80 || title.chars().any(char::is_control)
                })
                || entry.note.chars().count() > 300
                || entry.note.chars().any(char::is_control)
        }) {
            bail!("The profile bundle contains an invalid loadout entry.");
        }
    }
    Ok(())
}

/// Build a validated profile configuration bundle, including the ordered
/// loadout references from `profile` and its game IWAD from `state`.
pub fn create_profile_bundle(state: &AppState, profile: &Profile) -> Result<ProfileBundle> {
    let loadout = BundleLoadout {
        iwad: profile
            .iwad_id
            .as_deref()
            .and_then(|id| state.iwad(id))
            .map(|iwad| BundleIwad {
                name: iwad.name.clone(),
                path: iwad.path.clone(),
                game: iwad.game,
                sha256: iwad.sha256.clone(),
                size: iwad.size,
            }),
        mods: profile
            .mods
            .iter()
            .map(|entry| BundleMod {
                path: entry.path.clone(),
                enabled: entry.enabled,
                kind: entry.kind,
                title: entry.title.clone(),
                note: entry.note.clone(),
                sha256: entry.sha256.clone(),
                size: entry.size,
            })
            .collect(),
    };
    let bundle = normalize_bundle(ProfileBundle {
        format: PROFILE_BUNDLE_FORMAT.to_string(),
        format_version: PROFILE_BUNDLE_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: now_unix(),
        source_title: profile.title.clone(),
        description: profile.description.clone(),
        tags: profile.tags.clone(),
        settings: profile.settings.clone(),
        launch: profile.launch.clone(),
        desktop_enabled: profile.desktop.enabled,
        desktop_folder: profile.desktop.desktop_folder,
        loadout: Some(loadout),
    });
    validate_profile_bundle(&bundle)?;
    Ok(bundle)
}

/// Short human summary of a profile bundle for dialogs/toasts.
pub fn profile_bundle_summary(bundle: &ProfileBundle) -> String {
    let launch = &bundle.launch;
    let mut launch_parts = Vec::new();
    if let Some(skill) = launch.skill {
        launch_parts.push(LaunchOptions::skill_label(Some(skill)).to_string());
    }
    if !launch.map.trim().is_empty() {
        launch_parts.push(format!("map {}", launch.map.trim().to_ascii_uppercase()));
    }
    if launch.no_music {
        launch_parts.push("mute music".to_string());
    }
    if launch.no_sfx {
        launch_parts.push("mute sound effects".to_string());
    }
    if !launch.extra_args.trim().is_empty() {
        launch_parts.push("extra args".to_string());
    }
    let launch_label = if launch_parts.is_empty() {
        "defaults".to_string()
    } else {
        launch_parts.join(", ")
    };
    let mut summary = format!(
        "{}  ·  launch: {}  ·  {} tag{}  ·  desktop shortcut {}",
        settings_summary(&bundle.settings),
        launch_label,
        bundle.tags.len(),
        if bundle.tags.len() == 1 { "" } else { "s" },
        if bundle.desktop_enabled && bundle.desktop_folder {
            "on (Start Menu + Desktop)"
        } else if bundle.desktop_enabled {
            "on"
        } else {
            "off"
        }
    );
    if let Some(loadout) = &bundle.loadout {
        let total = loadout.mods.len();
        let enabled = loadout.mods.iter().filter(|entry| entry.enabled).count();
        let iwad = loadout
            .iwad
            .as_ref()
            .map(|iwad| {
                let label = if iwad.name.trim().is_empty() {
                    iwad.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("game IWAD")
                } else {
                    iwad.name.trim()
                };
                if label.chars().count() > 28 {
                    crate::util::truncate_chars(label, 28)
                } else {
                    label.to_string()
                }
            })
            .unwrap_or_else(|| "no game IWAD".to_string());
        summary.push_str(&format!(
            "  ·  loadout: {iwad} + {total} mod{} ({enabled} enabled)",
            if total == 1 { "" } else { "s" }
        ));
    }
    summary
}

/// Append `.json` if the chosen path has no extension (shared with bundles).
pub fn with_extension(path: &Path, extension: &str) -> PathBuf {
    if path.extension().is_some() {
        path.to_path_buf()
    } else {
        let mut name = path.as_os_str().to_os_string();
        name.push(".");
        name.push(extension);
        PathBuf::from(name)
    }
}

pub fn suggested_bundle_file_name(profile: &Profile) -> String {
    format!("wadlock-{}-profile-bundle.json", slugify(&profile.title))
}

/// Write a profile bundle atomically as pretty JSON.
pub fn write_profile_bundle(path: &Path, bundle: &ProfileBundle) -> Result<()> {
    validate_profile_bundle(bundle)?;
    atomic_write_json(path, bundle)
}

/// Read, normalize and validate a profile bundle file.
pub fn read_profile_bundle(path: &Path) -> Result<ProfileBundle> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Couldn't read profile bundle {}", path.display()))?;
    if !meta.is_file() {
        bail!("The selected profile bundle path isn't a file.");
    }
    if meta.len() > MAX_PROFILE_BUNDLE_BYTES {
        bail!("The profile bundle is larger than 4 MB and wasn't opened.");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .with_context(|| format!("Couldn't read profile bundle {}", path.display()))?
        .take(MAX_PROFILE_BUNDLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Couldn't read profile bundle {}", path.display()))?;
    if bytes.len() as u64 > MAX_PROFILE_BUNDLE_BYTES {
        bail!("The profile bundle is larger than 4 MB and wasn't opened.");
    }
    let bundle: ProfileBundle = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} isn't a valid WADlock profile bundle", path.display()))?;
    let bundle = normalize_bundle(bundle);
    validate_profile_bundle(&bundle)?;
    Ok(bundle)
}

/// Replace one profile's UZDoom settings, clearing removed explicit cvars from
/// its runtime config/snapshot and clearing in-game provenance markers.
pub fn apply_profile_settings(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    settings: GameSettings,
) -> Result<()> {
    let new_settings = normalize_settings(settings);
    let errors = settings::validate_settings(&new_settings);
    if !errors.is_empty() {
        bail!("Couldn't apply these settings: {}", errors.join(" "));
    }
    let index = state
        .profiles
        .iter()
        .position(|profile| profile.id == profile_id)
        .with_context(|| "The selected profile no longer exists.")?;
    let old_cvars = explicit_set(&state.profiles[index].settings);
    let mut effective_new = explicit_set(&new_settings);
    if state.profiles[index].inherit_global_settings {
        effective_new.extend(explicit_set(&state.global_settings));
    }
    let removed: Vec<String> = old_cvars.difference(&effective_new).cloned().collect();
    let prefix = profile_prefix(state, &state.profiles[index]);
    let id = state.profiles[index].id.clone();
    for cvar in removed {
        sync::clear_runtime_cvar(
            &paths.profile_runtime_config(&id),
            &paths.profile_snapshot(&id),
            &prefix,
            &cvar,
        );
    }
    let profile = &mut state.profiles[index];
    profile.settings = new_settings;
    // Imported/restored values are explicit profile settings now, not
    // captured in-game provenance from whatever profile was active before.
    profile.ingame_cvars.clear();
    profile.ingame_bindings.clear();
    profile.touch();
    Ok(())
}

fn bundle_iwad_label(iwad: &BundleIwad) -> String {
    let name = iwad.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    iwad.path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| iwad.path.display().to_string())
}

fn bundle_mod_label(entry: &BundleMod) -> String {
    entry
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or_else(|| {
            entry
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| entry.path.display().to_string())
}

fn resolve_bundle_iwad(state: &AppState, iwad: &BundleIwad) -> Option<String> {
    if let Some(found) = state.iwads.iter().find(|known| known.path == iwad.path) {
        return Some(found.id.clone());
    }
    if let Ok(canonical) = fs::canonicalize(&iwad.path)
        && let Some(found) = state.iwads.iter().find(|known| known.path == canonical)
    {
        return Some(found.id.clone());
    }
    if let Some(wanted_hash) = iwad.sha256.as_deref()
        && let Some(found) = state.iwads.iter().find(|known| {
            known
                .sha256
                .as_deref()
                .is_some_and(|hash| hash.eq_ignore_ascii_case(wanted_hash))
                && (iwad.size == 0 || known.size == iwad.size)
        })
    {
        return Some(found.id.clone());
    }
    let wanted_name = iwad.path.file_name()?;
    state
        .iwads
        .iter()
        .find(|known| {
            known
                .path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted_name))
                && (iwad.game == GameFamily::Unknown || known.game == iwad.game)
                && (iwad.size == 0 || known.size == iwad.size)
        })
        .map(|known| known.id.clone())
}

fn mod_candidates(state: &AppState) -> impl Iterator<Item = &ModEntry> {
    state
        .mod_library
        .iter()
        .chain(state.profiles.iter().flat_map(|profile| profile.all_mods()))
}

fn resolve_bundle_mod(state: &AppState, entry: &BundleMod) -> (ModEntry, bool) {
    let exact = mod_candidates(state)
        .find(|known| known.path == entry.path && known.path.is_file())
        .cloned();
    let by_hash = exact.is_none().then(|| {
        let wanted_hash = entry.sha256.as_deref()?;
        mod_candidates(state).find(|known| {
            known.path.is_file()
                && known.size == entry.size
                && known
                    .sha256
                    .as_deref()
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(wanted_hash))
        })
    });
    let (mut resolved, found) = if let Some(known) = exact {
        (known, true)
    } else if let Some(known) = by_hash.flatten() {
        (known.clone(), true)
    } else if entry.path.is_file() {
        let canonical = fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
        let stamp = file_stamp(&canonical);
        (
            ModEntry {
                path: canonical,
                enabled: true,
                kind: if entry.kind == ModKind::Other {
                    ModKind::from_path(&entry.path)
                } else {
                    entry.kind
                },
                title: None,
                sha256: None,
                size: stamp.map(|stamp| stamp.len).unwrap_or(entry.size),
                file_mtime: stamp.and_then(|stamp| stamp.modified),
                file_ctime: stamp.and_then(|stamp| stamp.changed),
                note: String::new(),
                maps: Vec::new(),
                map_family: GameFamily::Unknown,
                map_only: false,
                map_scan_version: 0,
                playlist_managed: false,
            },
            true,
        )
    } else {
        (
            ModEntry {
                path: entry.path.clone(),
                enabled: true,
                kind: if entry.kind == ModKind::Other {
                    ModKind::from_path(&entry.path)
                } else {
                    entry.kind
                },
                title: None,
                sha256: entry.sha256.clone(),
                size: entry.size,
                file_mtime: None,
                file_ctime: None,
                note: String::new(),
                maps: Vec::new(),
                map_family: GameFamily::Unknown,
                map_only: false,
                map_scan_version: 0,
                playlist_managed: false,
            },
            false,
        )
    };
    resolved.enabled = entry.enabled;
    resolved.title = entry.title.clone();
    resolved.note = entry.note.clone();
    (resolved, found)
}

/// Resolve a bundle's loadout references against the current library. Matching
/// uses local registered IWADs and library files by path or SHA-256 + size;
/// unmatched mods stay in the returned list with their bundle metadata so they
/// appear as Missing and can be relinked later.
pub fn resolve_bundle_loadout(state: &AppState, loadout: &BundleLoadout) -> ResolvedBundleLoadout {
    let mut resolved = ResolvedBundleLoadout::default();
    if let Some(iwad) = &loadout.iwad {
        resolved.iwad_id = resolve_bundle_iwad(state, iwad);
        if resolved.iwad_id.is_none() {
            resolved.iwad_missing = Some(bundle_iwad_label(iwad));
        }
    }
    for entry in &loadout.mods {
        let (mod_entry, found) = resolve_bundle_mod(state, entry);
        if !found {
            resolved.missing_mods.push(bundle_mod_label(entry));
        }
        resolved.mods.push(mod_entry);
    }
    resolved
}

fn apply_profile_bundle_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    bundle: &ProfileBundle,
    apply_loadout: bool,
) -> Result<ProfileBundleApplyOutcome> {
    let bundle = normalize_bundle(bundle.clone());
    validate_profile_bundle(&bundle)?;
    apply_profile_settings(state, paths, profile_id, bundle.settings.clone())?;
    let playlist_known = bundle
        .launch
        .map_playlist_id
        .as_deref()
        .is_none_or(|id| state.map_playlists.iter().any(|playlist| playlist.id == id));
    let mut outcome = ProfileBundleApplyOutcome::default();
    if apply_loadout && let Some(loadout) = bundle.loadout.as_ref() {
        let resolved = resolve_bundle_loadout(state, loadout);
        outcome.loadout_applied = true;
        outcome.missing_iwad = resolved.iwad_missing;
        outcome.missing_mods = resolved.missing_mods;
        let profile = state
            .profile_mut(profile_id)
            .with_context(|| "The selected profile no longer exists.")?;
        if let Some(iwad_id) = resolved.iwad_id {
            profile.iwad_id = Some(iwad_id);
        }
        profile.mods = resolved.mods;
        profile.map_files.clear();
    }
    let profile = state
        .profile_mut(profile_id)
        .with_context(|| "The selected profile no longer exists.")?;
    profile.launch = bundle.launch;
    if !playlist_known {
        profile.launch.map_playlist_id = None;
        profile.clear_playlist_map_files();
    }
    profile.tags = bundle.tags;
    profile.desktop.enabled = bundle.desktop_enabled;
    profile.desktop.desktop_folder = bundle.desktop_folder;
    profile.touch();
    outcome.title = profile.title.clone();
    if outcome.loadout_applied {
        library::populate_mod_library(state);
    }
    Ok(outcome)
}

/// Apply a validated profile bundle to an existing profile. Settings, launch
/// options, tags and shortcut preference are replaced; if the bundle carries a
/// loadout list, the game IWAD and ordered mods are replaced too (unmatched
/// mods stay as Missing entries). Title, artwork and saves are kept.
pub fn apply_profile_bundle(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    bundle: &ProfileBundle,
) -> Result<ProfileBundleApplyOutcome> {
    apply_profile_bundle_inner(state, paths, profile_id, bundle, true)
}

/// Apply a profile bundle's configuration without touching the target's
/// loadout. Used when creating a new profile whose IWAD/mods were already
/// chosen or prefilled in the New profile form.
pub fn apply_profile_bundle_without_loadout(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    bundle: &ProfileBundle,
) -> Result<String> {
    apply_profile_bundle_inner(state, paths, profile_id, bundle, false).map(|outcome| outcome.title)
}

fn profile_prefix(state: &AppState, profile: &Profile) -> String {
    profile
        .iwad_id
        .as_deref()
        .and_then(|id| state.iwad(id))
        .map(|iwad| catalog::config_section_prefix(iwad.game).to_string())
        .unwrap_or_else(|| "doom".to_string())
}

fn explicit_set(settings: &GameSettings) -> BTreeSet<String> {
    sync::explicit_cvars(settings).into_iter().collect()
}

/// Replace Global defaults with the backup's settings. Older profile-sourced
/// backups are accepted and applied to Global defaults too. Runtime configs of
/// affected profiles have stale custom cvars removed so restored settings can
/// fall back to the new Global/vanilla baseline. Returns the target label.
pub fn restore_backup(
    state: &mut AppState,
    paths: &AppPaths,
    backup: &SettingsBackup,
) -> Result<String> {
    let new_settings = normalize_settings(backup.settings.clone());
    let normalized = SettingsBackup {
        settings: new_settings.clone(),
        ..backup.clone()
    };
    validate_backup(&normalized)?;

    let old_cvars = explicit_set(&state.global_settings);
    let new_cvars = explicit_set(&new_settings);
    let removed: Vec<String> = old_cvars.difference(&new_cvars).cloned().collect();
    if !removed.is_empty() {
        let mut clears = Vec::new();
        for profile in &state.profiles {
            if !profile.inherit_global_settings {
                continue;
            }
            let profile_cvars = explicit_set(&profile.settings);
            let prefix = profile_prefix(state, profile);
            for cvar in &removed {
                if !profile_cvars.contains(cvar) {
                    clears.push((profile.id.clone(), prefix.clone(), cvar.clone()));
                }
            }
        }
        for (id, prefix, cvar) in clears {
            sync::clear_runtime_cvar(
                &paths.profile_runtime_config(&id),
                &paths.profile_snapshot(&id),
                &prefix,
                &cvar,
            );
        }
    }
    state.global_settings = new_settings;
    Ok("Global defaults".to_string())
}

#[cfg(test)]
#[path = "backup/tests.rs"]
mod tests;
