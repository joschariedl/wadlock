//! Portable backup and restore of WADlock settings.
//!
//! A backup is a small JSON file containing the selected scope's
//! [`GameSettings`]: curated fields, generic option overrides and layered key
//! bindings. `Global defaults` and individual profiles are addressed by
//! [`SettingsScope`]. Restoring replaces only that scope's settings; WADs, mods,
//! artwork, launch options and desktop shortcuts are never touched.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::catalog;
use crate::launch;
use crate::model::{AppState, GameSettings, LaunchOptions, Profile};
use crate::paths::AppPaths;
use crate::settings;
use crate::sync;
use crate::util::{atomic_write_json, now_unix, slugify, valid_map_name};

pub const BACKUP_FORMAT: &str = "wadlock-settings-backup";
pub const BACKUP_VERSION: u32 = 1;
const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
pub const PROFILE_BUNDLE_FORMAT: &str = "wadlock-profile-bundle";
pub const PROFILE_BUNDLE_VERSION: u32 = 1;
const MAX_PROFILE_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BUNDLE_TAGS: usize = 16;
const MAX_BUNDLE_TAG_CHARS: usize = 32;

/// Which settings scope is currently selected in WADlock settings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SettingsScope {
    #[default]
    Global,
    Profile(String),
}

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

/// Portable profile configuration bundle: settings, launch options, tags and
/// desktop-shortcut preference. Deliberately excludes WAD/mod paths, profile
/// ids, artwork and save files so it can be imported into any profile.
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
}

/// Display label for a target or selected scope. Falls back gracefully if a
/// previously selected profile has been removed.
pub fn scope_label(state: &AppState, scope: &SettingsScope) -> String {
    match scope {
        SettingsScope::Global => "Global defaults".to_string(),
        SettingsScope::Profile(id) => state
            .profile(id)
            .map(|profile| profile.title.clone())
            .unwrap_or_else(|| "Missing profile".to_string()),
    }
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

/// Default filename offered in the save dialog for a scope.
pub fn suggested_file_name(state: &AppState, scope: &SettingsScope) -> String {
    let slug = match scope {
        SettingsScope::Global => "global-defaults".to_string(),
        SettingsScope::Profile(id) => state
            .profile(id)
            .map(|profile| slugify(&profile.title))
            .unwrap_or_else(|| "profile".to_string()),
    };
    format!("wadlock-{slug}-settings-backup.json")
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

/// Build a validated backup of the selected scope.
pub fn create_backup(state: &AppState, scope: &SettingsScope) -> Result<SettingsBackup> {
    let (settings, source) = match scope {
        SettingsScope::Global => (
            normalize_settings(state.global_settings.clone()),
            BackupSource::Global,
        ),
        SettingsScope::Profile(id) => {
            let profile = state
                .profile(id)
                .with_context(|| "The selected profile no longer exists.")?;
            (
                normalize_settings(profile.settings.clone()),
                BackupSource::Profile {
                    id: profile.id.clone(),
                    title: profile.title.clone(),
                },
            )
        }
    };
    let errors = settings::validate_settings(&settings);
    if let Some(first) = errors.first() {
        bail!("Cannot back up these settings: {first}");
    }
    Ok(SettingsBackup {
        format: BACKUP_FORMAT.to_string(),
        format_version: BACKUP_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: now_unix(),
        source: Some(source),
        settings,
    })
}

/// Validate format metadata and settings before applying a backup.
pub fn validate_backup(backup: &SettingsBackup) -> Result<()> {
    if backup.format != BACKUP_FORMAT {
        bail!("This file is not a WADlock settings backup.");
    }
    if backup.format_version != BACKUP_VERSION {
        bail!(
            "Unsupported backup format version {} (this WADlock supports version {}).",
            backup.format_version,
            BACKUP_VERSION
        );
    }
    if backup.app_version.len() > 64 || backup.app_version.chars().any(char::is_control) {
        bail!("The backup contains invalid version metadata.");
    }
    if let Some(BackupSource::Profile { id, title }) = &backup.source
        && (id.is_empty()
            || id.len() > 128
            || title.trim().is_empty()
            || title.len() > 512
            || id.chars().chain(title.chars()).any(char::is_control))
    {
        bail!("The backup contains invalid source metadata.");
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
        .with_context(|| format!("Cannot read backup file {}", path.display()))?;
    if !meta.is_file() {
        bail!("The selected backup path is not a file.");
    }
    if meta.len() > MAX_BACKUP_BYTES {
        bail!("The backup file is larger than 16 MB and was not opened.");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .with_context(|| format!("Cannot read backup file {}", path.display()))?
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read backup file {}", path.display()))?;
    if bytes.len() as u64 > MAX_BACKUP_BYTES {
        bail!("The backup file is larger than 16 MB and was not opened.");
    }
    let mut backup: SettingsBackup = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a valid WADlock settings backup", path.display()))?;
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
    bundle
}

/// Validate format, lengths, settings and launch options of a profile bundle.
pub fn validate_profile_bundle(bundle: &ProfileBundle) -> Result<()> {
    if bundle.format != PROFILE_BUNDLE_FORMAT {
        bail!("This file is not a WADlock profile bundle.");
    }
    if bundle.format_version != PROFILE_BUNDLE_VERSION {
        bail!(
            "Unsupported profile bundle version {} (this WADlock supports version {}).",
            bundle.format_version,
            PROFILE_BUNDLE_VERSION
        );
    }
    if bundle.app_version.len() > 64 || bundle.app_version.chars().any(char::is_control) {
        bail!("The profile bundle contains invalid version metadata.");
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
        bail!("The profile bundle contains invalid title, description or tag metadata.");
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
    Ok(())
}

/// Build a validated profile configuration bundle.
pub fn create_profile_bundle(profile: &Profile) -> Result<ProfileBundle> {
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
        launch_parts.push("mute SFX".to_string());
    }
    if !launch.extra_args.trim().is_empty() {
        launch_parts.push("extra args".to_string());
    }
    let launch_label = if launch_parts.is_empty() {
        "defaults".to_string()
    } else {
        launch_parts.join(", ")
    };
    format!(
        "{}  ·  launch: {}  ·  {} tag{}  ·  desktop shortcut {}",
        settings_summary(&bundle.settings),
        launch_label,
        bundle.tags.len(),
        if bundle.tags.len() == 1 { "" } else { "s" },
        if bundle.desktop_enabled { "on" } else { "off" }
    )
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
        .with_context(|| format!("Cannot read profile bundle {}", path.display()))?;
    if !meta.is_file() {
        bail!("The selected profile bundle path is not a file.");
    }
    if meta.len() > MAX_PROFILE_BUNDLE_BYTES {
        bail!("The profile bundle is larger than 4 MB and was not opened.");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .with_context(|| format!("Cannot read profile bundle {}", path.display()))?
        .take(MAX_PROFILE_BUNDLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read profile bundle {}", path.display()))?;
    if bytes.len() as u64 > MAX_PROFILE_BUNDLE_BYTES {
        bail!("The profile bundle is larger than 4 MB and was not opened.");
    }
    let bundle: ProfileBundle = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a valid WADlock profile bundle", path.display()))?;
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
        bail!("Cannot apply these settings: {}", errors.join(" "));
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

/// Apply a validated profile bundle to an existing profile. The profile keeps
/// its title, IWAD, mods, artwork and saves; settings, launch options, tags and
/// the desktop shortcut preference are replaced.
pub fn apply_profile_bundle(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    bundle: &ProfileBundle,
) -> Result<String> {
    let bundle = normalize_bundle(bundle.clone());
    validate_profile_bundle(&bundle)?;
    apply_profile_settings(state, paths, profile_id, bundle.settings.clone())?;
    let profile = state
        .profile_mut(profile_id)
        .with_context(|| "The selected profile no longer exists.")?;
    profile.launch = bundle.launch;
    profile.tags = bundle.tags;
    profile.desktop.enabled = bundle.desktop_enabled;
    profile.touch();
    Ok(profile.title.clone())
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

/// Replace the selected scope with the backup's settings. Returns the target's
/// display label. Runtime configs of affected profiles have stale custom cvars
/// removed so a restored setting can fall back to the Global/vanilla baseline.
pub fn restore_backup(
    state: &mut AppState,
    paths: &AppPaths,
    scope: &SettingsScope,
    backup: &SettingsBackup,
) -> Result<String> {
    let new_settings = normalize_settings(backup.settings.clone());
    let normalized = SettingsBackup {
        settings: new_settings.clone(),
        ..backup.clone()
    };
    validate_backup(&normalized)?;

    match scope {
        SettingsScope::Global => {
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
        SettingsScope::Profile(profile_id) => {
            apply_profile_settings(state, paths, profile_id, new_settings)?;
            Ok(state
                .profile(profile_id)
                .map(|profile| profile.title.clone())
                .unwrap_or_else(|| "Profile".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{BindingKind, Keymap};
    use crate::model::{DesktopIntegration, LaunchOptions, ProfileSource};
    use std::collections::BTreeMap;

    fn test_profile(id: &str, title: &str) -> Profile {
        Profile {
            id: id.to_string(),
            title: title.to_string(),
            description: String::new(),
            iwad_id: None,
            mods: Vec::new(),
            banner: None,
            icon: None,
            artwork_auto: true,
            banner_choices: Vec::new(),
            selected_banner: None,
            banner_choices_scanned: false,
            artwork_version: 0,
            inherit_global_settings: true,
            settings: GameSettings::default(),
            launch: LaunchOptions::default(),
            desktop: DesktopIntegration::default(),
            favorite: false,
            tags: Vec::new(),
            source: ProfileSource::Custom,
            created_at: 1,
            updated_at: 1,
            last_played: None,
            playtime_secs: 0,
            ingame_cvars: BTreeSet::new(),
            ingame_bindings: BTreeSet::new(),
        }
    }

    fn sample_settings() -> GameSettings {
        let mut overrides = BTreeMap::new();
        overrides.insert("gl_tonemap".to_string(), "2".to_string());
        let mut keymap = Keymap::default();
        keymap.set(BindingKind::Game, "f", "+use");
        GameSettings {
            fullscreen: Some(false),
            max_fps: Some(120),
            overrides,
            keymap,
            ..Default::default()
        }
    }

    #[test]
    fn global_backup_roundtrips_through_json() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState {
            global_settings: sample_settings(),
            ..Default::default()
        };
        let backup = create_backup(&state, &SettingsScope::Global).unwrap();
        let path = dir.path().join("global.json");
        write_backup(&path, &backup).unwrap();
        let read = read_backup(&path).unwrap();
        assert_eq!(read.format, BACKUP_FORMAT);
        assert_eq!(read.source, Some(BackupSource::Global));
        assert_eq!(read.settings, backup.settings);
        state.global_settings = backup.settings.clone();
        state
            .global_settings
            .overrides
            .insert("my_global_old".to_string(), "7".to_string());
        let mut overridden = test_profile("o", "Own Override");
        overridden
            .settings
            .overrides
            .insert("my_global_old".to_string(), "9".to_string());
        state.profiles = vec![test_profile("p", "Inheriting Profile"), overridden];
        let runtime = paths.profile_runtime_config("p");
        std::fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        std::fs::write(&runtime, "[Doom.Player]\nmy_global_old=7\n").unwrap();
        let overridden_runtime = paths.profile_runtime_config("o");
        std::fs::create_dir_all(overridden_runtime.parent().unwrap()).unwrap();
        std::fs::write(&overridden_runtime, "[Doom.Player]\nmy_global_old=9\n").unwrap();
        let label = restore_backup(&mut state, &paths, &SettingsScope::Global, &read).unwrap();
        assert_eq!(label, "Global defaults");
        assert_eq!(state.global_settings, backup.settings);
        assert!(
            !std::fs::read_to_string(&runtime)
                .unwrap()
                .contains("my_global_old")
        );
        // A profile's own explicit override stays authoritative and in place.
        assert!(
            std::fs::read_to_string(&overridden_runtime)
                .unwrap()
                .contains("my_global_old=9")
        );
        assert_eq!(
            settings_summary(&read.settings),
            "3 option overrides · 1 key binding"
        );
    }

    #[test]
    fn profile_restore_is_isolated_and_clears_markers_and_stale_runtime_cvar() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState {
            global_settings: GameSettings {
                fullscreen: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut source = test_profile("src", "Source Profile");
        source.settings = sample_settings();
        let mut target = test_profile("dst", "Target Profile");
        target
            .settings
            .overrides
            .insert("my_custom".to_string(), "1".to_string());
        target.ingame_cvars.insert("my_custom".to_string());
        target.ingame_bindings.insert("bindings:f".to_string());
        state.profiles = vec![source, target];

        let backup = create_backup(&state, &SettingsScope::Profile("src".into())).unwrap();
        assert_eq!(
            backup.source,
            Some(BackupSource::Profile {
                id: "src".into(),
                title: "Source Profile".into()
            })
        );

        // Simulate a stale runtime config holding the removed custom cvar.
        let runtime = paths.profile_runtime_config("dst");
        std::fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        std::fs::write(&runtime, "[Doom.Player]\nmy_custom=1\n").unwrap();

        let label = restore_backup(
            &mut state,
            &paths,
            &SettingsScope::Profile("dst".into()),
            &backup,
        )
        .unwrap();
        assert_eq!(label, "Target Profile");
        let dst = state.profile("dst").unwrap();
        assert_eq!(dst.settings, backup.settings);
        assert!(dst.ingame_cvars.is_empty());
        assert!(dst.ingame_bindings.is_empty());
        assert_eq!(state.profiles[0].settings, sample_settings());
        assert_eq!(state.global_settings.fullscreen, Some(true));
        let runtime_text = std::fs::read_to_string(&runtime).unwrap();
        assert!(!runtime_text.contains("my_custom"));
        assert!(
            restore_backup(
                &mut state,
                &paths,
                &SettingsScope::Profile("missing".into()),
                &backup
            )
            .is_err()
        );
    }

    #[test]
    fn read_rejects_bad_files_and_normalizes_legacy_extra_cvars() {
        let dir = tempfile::tempdir().unwrap();
        let invalid = dir.path().join("not-a-backup.json");
        std::fs::write(&invalid, "{not json").unwrap();
        assert!(read_backup(&invalid).is_err());

        let huge = dir.path().join("huge.json");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_BACKUP_BYTES + 1).unwrap();
        assert!(read_backup(&huge).is_err());

        let legacy = dir.path().join("legacy.json");
        let mut settings = GameSettings::default();
        settings.extra_cvars.push(crate::model::CvarSetting {
            name: " GL_Tonemap ".to_string(),
            value: " 2 ".to_string(),
        });
        let backup = create_backup(
            &AppState {
                global_settings: settings,
                ..Default::default()
            },
            &SettingsScope::Global,
        )
        .unwrap();
        let mut value = serde_json::to_value(&backup).unwrap();
        value["settings"]["extra_cvars"] = serde_json::json!([
            { "name": "legacy_only", "value": "yes" }
        ]);
        std::fs::write(&legacy, serde_json::to_vec(&value).unwrap()).unwrap();
        let read = read_backup(&legacy).unwrap();
        assert_eq!(
            read.settings
                .overrides
                .get("gl_tonemap")
                .map(String::as_str),
            Some("2")
        );
        assert_eq!(
            read.settings
                .overrides
                .get("legacy_only")
                .map(String::as_str),
            Some("yes")
        );
        assert!(read.settings.extra_cvars.is_empty());
    }

    #[test]
    fn rejects_wrong_format_version_and_invalid_values() {
        let backup = SettingsBackup {
            format: "something-else".into(),
            format_version: 1,
            app_version: String::new(),
            created_at: 0,
            source: None,
            settings: GameSettings::default(),
        };
        assert!(validate_backup(&backup).is_err());
        let mut wrong_version = backup.clone();
        wrong_version.format = BACKUP_FORMAT.into();
        wrong_version.format_version = 99;
        assert!(validate_backup(&wrong_version).is_err());
        let mut bad = backup.clone();
        bad.format = BACKUP_FORMAT.into();
        bad.settings
            .overrides
            .insert("bad".into(), "+inject".into());
        assert!(validate_backup(&bad).is_err());
        let mut bad_meta = backup;
        bad_meta.format = BACKUP_FORMAT.into();
        bad_meta.source = Some(BackupSource::Profile {
            id: "x".into(),
            title: "x".repeat(600),
        });
        assert!(validate_backup(&bad_meta).is_err());
        assert!(with_json_extension(Path::new("/tmp/a")).ends_with("a.json"));
        assert!(with_json_extension(Path::new("/tmp/a.json")).ends_with("a.json"));
    }

    #[test]
    fn profile_bundle_roundtrips_and_applies_configuration_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut source = test_profile("src", "Bundle Source");
        source.description = "A focused source profile".into();
        source.settings = sample_settings();
        source.launch = LaunchOptions {
            skill: Some(3),
            map: "map01".into(),
            extra_args: "-fast".into(),
            no_music: true,
            no_sfx: false,
        };
        source.tags = vec!["Doom 2".into(), "Custom".into()];
        source.desktop.enabled = true;
        let target = test_profile("dst", "Bundle Target");
        let mut state = AppState {
            profiles: vec![source.clone(), target],
            ..Default::default()
        };
        let bundle = create_profile_bundle(&source).unwrap();
        assert_eq!(bundle.format, PROFILE_BUNDLE_FORMAT);
        assert!(!profile_bundle_summary(&bundle).is_empty());
        let path = dir.path().join("strength.json");
        write_profile_bundle(&path, &bundle).unwrap();
        let read = read_profile_bundle(&path).unwrap();
        assert_eq!(read.settings, bundle.settings);
        assert_eq!(read.launch, bundle.launch);
        assert_eq!(read.tags, bundle.tags);
        assert!(read.desktop_enabled);
        // The bundle JSON never contains profile/mods/IWAD paths.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("mods"));
        assert!(!raw.contains("iwad_id"));

        let title = apply_profile_bundle(&mut state, &paths, "dst", &read).unwrap();
        assert_eq!(title, "Bundle Target");
        let target = state.profile("dst").unwrap();
        assert_eq!(target.id, "dst");
        assert_eq!(target.title, "Bundle Target");
        assert!(target.mods.is_empty());
        assert_eq!(target.settings, source.settings);
        assert_eq!(target.launch, source.launch);
        assert_eq!(target.tags, source.tags);
        assert!(target.desktop.enabled);
        assert!(target.ingame_cvars.is_empty());

        let mut bad = bundle.clone();
        bad.format = "something-else".into();
        assert!(validate_profile_bundle(&bad).is_err());
        let mut bad = bundle.clone();
        bad.format_version = 99;
        assert!(validate_profile_bundle(&bad).is_err());
        let mut bad = bundle;
        bad.launch.map = "../bad map".into();
        assert!(validate_profile_bundle(&bad).is_err());
    }
}
