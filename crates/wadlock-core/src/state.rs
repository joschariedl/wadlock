//! Loading and saving the single local state file.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::model::{AppState, STATE_VERSION};
use crate::paths::AppPaths;
use crate::util::{atomic_write_json, backup_path, now_unix};

#[derive(Debug)]
pub struct LoadedState {
    pub state: AppState,
    pub warnings: Vec<String>,
    pub created: bool,
}

pub fn load_state(paths: &AppPaths) -> Result<LoadedState> {
    paths.ensure()?;
    let mut warnings = Vec::new();

    if !paths.state_file.exists() {
        return Ok(LoadedState {
            state: AppState::default(),
            warnings,
            created: true,
        });
    }

    let bytes = fs::read(&paths.state_file)
        .with_context(|| format!("Couldn't read {}", paths.state_file.display()))?;
    let mut state: AppState = match serde_json::from_slice(&bytes) {
        Ok(state) => state,
        Err(err) => {
            let backup = backup_path(&paths.state_file);
            let _ = fs::rename(&paths.state_file, &backup);
            warnings.push(format!(
                "The state file was unreadable ({err}). It was moved to {} and a fresh library was started.",
                backup.display()
            ));
            return Ok(LoadedState {
                state: AppState::default(),
                warnings,
                created: true,
            });
        }
    };

    if state.version > STATE_VERSION {
        bail!(
            "This library was created by a newer WADlock version (state version {}). Refusing to overwrite it.",
            state.version
        );
    }
    let mut version_migrated = false;
    if state.version < STATE_VERSION {
        warnings.push(format!(
            "Migrated library state from version {} to {}.",
            state.version, STATE_VERSION
        ));
        state.version = STATE_VERSION;
        version_migrated = true;
    }

    if state.engine.flatpak_id.trim().is_empty() {
        state.engine.flatpak_id = crate::model::FLATPAK_APP_ID.to_string();
    }

    normalize(&mut state, &mut warnings);
    let mut migrated = version_migrated;
    migrated |= crate::sync::migrate_legacy_layered(&mut state, paths);
    migrated |= crate::sync::migrate_runtime_keybinds(&mut state, paths);
    if migrated {
        // Persist the migration marker and migrated layers immediately.
        save_state(paths, &mut state)?;
    }
    state.updated_at = now_unix();

    Ok(LoadedState {
        state,
        warnings,
        created: false,
    })
}

/// Normalize an imported library state (legacy fields, duplicate warnings,
/// playlist link validation). The caller has already checked the state
/// version, so this only applies the current data model normalisation.
pub fn normalize_imported_state(state: &mut AppState) -> Vec<String> {
    let mut warnings = Vec::new();
    if state.version < STATE_VERSION {
        state.version = STATE_VERSION;
    }
    normalize(state, &mut warnings);
    warnings
}

pub fn save_state(paths: &AppPaths, state: &mut AppState) -> Result<()> {
    state.updated_at = now_unix();
    save_state_snapshot(paths, state)
}

/// Write an immutable state snapshot without touching its timestamp. Used by
/// the background state writer so it can serialize a shared Arc snapshot
/// without cloning the whole library on the UI thread.
pub fn save_state_snapshot(paths: &AppPaths, state: &AppState) -> Result<()> {
    paths.ensure()?;
    atomic_write_json(&paths.state_file, state)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&paths.state_file, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Couldn't protect {}", paths.state_file.display()))?;
    }

    Ok(())
}

fn normalize(state: &mut AppState, warnings: &mut Vec<String>) {
    use std::collections::{HashMap, HashSet};

    let mut profile_ids = HashSet::new();
    for profile in &state.profiles {
        if profile.id.trim().is_empty() {
            warnings.push(format!("Profile '{}' has an empty id.", profile.title));
        } else if !profile_ids.insert(profile.id.clone()) {
            warnings.push(format!("Duplicate profile id '{}'.", profile.id));
        }
    }

    let mut iwad_paths = HashSet::new();
    for iwad in &state.iwads {
        if !iwad_paths.insert(iwad.path.clone()) {
            warnings.push(format!(
                "IWAD '{}' is registered more than once.",
                iwad.path.display()
            ));
        }
    }

    if !state.profiles.is_empty() && !state.first_run_complete {
        state.first_run_complete = true;
    }

    if state.created_at == 0 {
        state.created_at = now_unix();
    }
    migrate_legacy_cvars(&mut state.global_settings);
    let playlist_ids: HashSet<String> = state
        .map_playlists
        .iter()
        .map(|playlist| playlist.id.clone())
        .collect();
    let playlist_map_paths: HashMap<String, HashSet<std::path::PathBuf>> = state
        .map_playlists
        .iter()
        .map(|playlist| {
            (
                playlist.id.clone(),
                playlist
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect(),
            )
        })
        .collect();
    if !state.map_files_migrated {
        // Older builds inserted playlist and profile-map files directly into
        // the visible loadout. Move those implicit map files into
        // `Profile::map_files` once so they stay out of Loadout while still
        // loading with the profile.
        for profile in &mut state.profiles {
            let active_paths = profile
                .launch
                .map_playlist_id
                .as_deref()
                .and_then(|id| playlist_map_paths.get(id))
                .cloned()
                .unwrap_or_default();
            let mut kept = Vec::with_capacity(profile.mods.len());
            for mut entry in profile.mods.drain(..) {
                let playlist_file = active_paths.contains(&entry.path);
                if playlist_file || entry.map_only {
                    entry.playlist_managed = playlist_file;
                    if let Some(existing) = profile
                        .map_files
                        .iter_mut()
                        .find(|existing| existing.path == entry.path)
                    {
                        existing.enabled |= entry.enabled;
                        existing.playlist_managed |= entry.playlist_managed;
                    } else {
                        profile.map_files.push(entry);
                    }
                } else {
                    kept.push(entry);
                }
            }
            profile.mods = kept;
        }
        state.map_files_migrated = true;
    }
    crate::library::populate_mod_library(state);
    let mut pack_paths = HashSet::new();
    state.map_pack_names.retain_mut(|pack| {
        pack.name = crate::util::single_line(&pack.name, 80);
        !pack.name.is_empty() && pack_paths.insert(pack.path.clone())
    });
    let mut mod_pack_paths = HashSet::new();
    state.mod_pack_names.retain_mut(|pack| {
        pack.name = crate::util::single_line(&pack.name, 80);
        !pack.name.is_empty() && mod_pack_paths.insert(pack.path.clone())
    });
    for profile in &mut state.profiles {
        migrate_legacy_cvars(&mut profile.settings);
        // Profiles written before `icon_auto` existed defaulted the new field
        // to true; recover custom icons from their deterministic filename.
        if profile.icon_auto
            && profile
                .icon
                .as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("-icon-custom.png"))
        {
            profile.icon_auto = false;
        }
        if profile.created_at == 0 {
            profile.created_at = now_unix();
        }
        if profile.updated_at == 0 {
            profile.updated_at = profile.created_at;
        }
        if profile
            .launch
            .map_playlist_id
            .as_ref()
            .is_some_and(|id| !playlist_ids.contains(id))
        {
            profile.launch.map_playlist_id = None;
            profile.clear_playlist_map_files();
        }
    }
}

/// Move pre-options-browser `extra_cvars` entries into the generic overrides
/// map so they keep working and show up in the full UZDoom options editor.
fn migrate_legacy_cvars(settings: &mut crate::model::GameSettings) {
    if settings.extra_cvars.is_empty() {
        return;
    }
    let legacy = std::mem::take(&mut settings.extra_cvars);
    for cvar in legacy {
        let name = cvar.name.trim().to_ascii_lowercase();
        let value = cvar.value.trim().to_string();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        settings.overrides.entry(name).or_insert(value);
    }
}

/// Make a canonical path for comparisons, falling back to the original path
/// if the file does not exist (missing mods should remain visible in the UI).
pub fn comparable_path(path: &Path) -> std::path::PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;

    #[test]
    fn state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState::default();
        state.profiles.push(Profile {
            id: "abc".into(),
            title: "Test".into(),
            description: String::new(),
            iwad_id: None,
            mods: vec![],
            map_files: Vec::new(),
            banner: None,
            icon: None,
            background: None,
            artwork_auto: true,
            icon_auto: true,
            icon_bg_shortcut: true,
            icon_bg_header: false,
            icon_bg_quick_launch: true,
            icon_bg_profile_card: true,
            background_auto: true,
            banner_choices: Vec::new(),
            selected_banner: None,
            background_choices: Vec::new(),
            selected_background: None,
            banner_choices_scanned: false,
            artwork_version: 0,
            inherit_global_settings: true,
            settings: Default::default(),
            launch: Default::default(),
            desktop: Default::default(),
            favorite: false,
            tags: vec![],
            source: Default::default(),
            created_at: now_unix(),
            updated_at: now_unix(),
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        });
        state.map_pack_names.push(crate::model::MapPackName {
            path: std::path::PathBuf::from("/maps/favourites"),
            name: "Favourites".into(),
        });
        state.mod_pack_names.push(crate::model::ModPackName {
            path: std::path::PathBuf::from("/mods/collection"),
            name: "Collection".into(),
        });
        save_state(&paths, &mut state).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert_eq!(loaded.state.profiles.len(), 1);
        assert_eq!(loaded.state.profiles[0].title, "Test");
        assert_eq!(loaded.state.map_pack_names.len(), 1);
        assert_eq!(loaded.state.map_pack_names[0].name, "Favourites");
        assert_eq!(loaded.state.mod_pack_names.len(), 1);
        assert_eq!(loaded.state.mod_pack_names[0].name, "Collection");
    }

    #[test]
    fn legacy_loadout_map_files_move_to_profile_map_files_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let legacy = serde_json::json!({
            "version": 2,
            "map_playlists": [{
                "id": "pl1",
                "name": "Run",
                "entries": [{"path": "/maps/playlist.wad", "map": "MAP01"}]
            }],
            "profiles": [{
                "id": "p1",
                "title": "Legacy maps",
                "icon": "/artwork/profile-p1-icon-custom.png",
                "launch": {"map": "MAP01", "map_playlist_id": "pl1"},
                "mods": [
                    {"path": "/mods/normal.pk3"},
                    {"path": "/maps/pure.wad", "map_only": true, "maps": ["MAP02"], "map_scan_version": 2},
                    {"path": "/maps/playlist.wad", "map_only": false, "maps": ["MAP01"], "map_scan_version": 2}
                ],
                "created_at": 1,
                "updated_at": 1
            }],
            "created_at": 1,
            "updated_at": 1
        });
        fs::write(&paths.state_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert!(loaded.state.map_files_migrated);
        let profile = loaded.state.profile("p1").unwrap();
        assert!(!profile.icon_auto);
        assert_eq!(profile.mods.len(), 1);
        assert_eq!(
            profile.mods[0].path,
            std::path::PathBuf::from("/mods/normal.pk3")
        );
        let map_files: Vec<(&std::path::Path, bool)> = profile
            .map_files
            .iter()
            .map(|entry| (entry.path.as_path(), entry.playlist_managed))
            .collect();
        assert_eq!(
            map_files,
            vec![
                (std::path::Path::new("/maps/pure.wad"), false),
                (std::path::Path::new("/maps/playlist.wad"), true)
            ]
        );

        // After the one-time migration, map-only files manually placed in the
        // visible loadout stay there for the user to manage.
        let mut state = loaded.state;
        state.profile_mut("p1").unwrap().mods.push(
            serde_json::from_value(serde_json::json!({
                "path": "/maps/manual.wad", "map_only": true
            }))
            .unwrap(),
        );
        save_state(&paths, &mut state).unwrap();
        let reloaded = load_state(&paths).unwrap();
        let profile = reloaded.state.profile("p1").unwrap();
        assert_eq!(profile.mods.len(), 2);
        assert_eq!(
            profile.mods[1].path,
            std::path::PathBuf::from("/maps/manual.wad")
        );
    }

    #[test]
    fn legacy_extra_cvars_migrate_and_wayland_fix_defaults_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "global_settings": {
                "extra_cvars": [{"name": "My_Cvar", "value": " 7 "}, {"name": "", "value": "x"}]
            },
            "profiles": [{
                "id": "p1",
                "title": "Legacy",
                "settings": {
                    "extra_cvars": [{"name": "snd_musicvolume", "value": "0.5"}]
                },
                "created_at": 1,
                "updated_at": 1
            }],
            "created_at": 1,
            "updated_at": 1
        });
        fs::write(&paths.state_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert!(loaded.state.wayland_window_fix);
        assert_eq!(
            loaded.state.sdl_video_driver,
            crate::model::SdlVideoDriver::Auto
        );
        assert!(loaded.state.global_settings.extra_cvars.is_empty());
        assert_eq!(
            loaded
                .state
                .global_settings
                .overrides
                .get("my_cvar")
                .map(String::as_str),
            Some("7")
        );
        let profile = &loaded.state.profiles[0];
        assert!(profile.settings.extra_cvars.is_empty());
        assert_eq!(
            profile
                .settings
                .overrides
                .get("snd_musicvolume")
                .map(String::as_str),
            Some("0.5")
        );

        let mut state = loaded.state;
        state.wayland_window_fix = false;
        state.sdl_video_driver = crate::model::SdlVideoDriver::Wayland;
        save_state(&paths, &mut state).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&paths.state_file).unwrap()).unwrap();
        assert_eq!(saved["wayland_window_fix"], serde_json::json!(false));
        assert_eq!(saved["sdl_video_driver"], serde_json::json!("wayland"));
        assert!(saved.get("extra_cvars").is_none());
        assert!(saved["global_settings"].get("extra_cvars").is_none());
        let reloaded = load_state(&paths).unwrap();
        assert!(!reloaded.state.wayland_window_fix);
        assert_eq!(
            reloaded.state.sdl_video_driver,
            crate::model::SdlVideoDriver::Wayland
        );
        assert_eq!(
            reloaded
                .state
                .global_settings
                .overrides
                .get("my_cvar")
                .map(String::as_str),
            Some("7")
        );
    }

    #[test]
    fn legacy_ui_prefs_default_to_standard_card_width() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "ui": {"sort": "title"},
            "created_at": 1,
            "updated_at": 1
        });
        fs::write(&paths.state_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert_eq!(loaded.state.ui.card_width, 272.0);
        assert_eq!(loaded.state.ui.sort, crate::model::LibrarySort::Title);
        assert!(loaded.state.ui.sidebar_expanded);
        assert!(!loaded.state.ui.discord_presence);
        assert!(loaded.state.ui.wadlock_update_check);
        assert_eq!(
            loaded.state.ui.wadlock_update_channel,
            crate::model::default_update_channel()
        );
        assert_eq!(loaded.state.wadlock_update_cache.last_checked, None);
        assert!(loaded.state.wadlock_update_cache.latest.is_none());
    }

    #[test]
    fn wadlock_update_prefs_default_and_persist() {
        use crate::model::{UpdateChannel, WadlockUpdateInfo, default_update_channel};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState::default();
        assert!(state.ui.wadlock_update_check);
        assert_eq!(state.ui.wadlock_update_channel, default_update_channel());
        if env!("CARGO_PKG_VERSION").contains('-') {
            assert_eq!(state.ui.wadlock_update_channel, UpdateChannel::Beta);
        }
        save_state(&paths, &mut state).unwrap();
        let mut loaded = load_state(&paths).unwrap().state;
        assert!(loaded.ui.wadlock_update_check);
        loaded.ui.wadlock_update_check = false;
        loaded.ui.wadlock_update_channel = UpdateChannel::Stable;
        loaded.wadlock_update_cache.last_checked = Some(123);
        loaded.wadlock_update_cache.latest = Some(WadlockUpdateInfo {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            html_url: "https://github.com/joschariedl/wadlock/releases/tag/v0.2.0".into(),
            notes: "• note".into(),
            published_at: None,
            prerelease: false,
            assets: Vec::new(),
        });
        save_state(&paths, &mut loaded).unwrap();
        let reloaded = load_state(&paths).unwrap().state;
        assert!(!reloaded.ui.wadlock_update_check);
        assert_eq!(reloaded.ui.wadlock_update_channel, UpdateChannel::Stable);
        assert_eq!(reloaded.wadlock_update_cache.last_checked, Some(123));
        assert_eq!(
            reloaded
                .wadlock_update_cache
                .latest
                .as_ref()
                .map(|u| u.version.as_str()),
            Some("0.2.0")
        );
    }

    #[test]
    fn discord_presence_defaults_off_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState::default();
        assert!(!state.ui.discord_presence);
        save_state(&paths, &mut state).unwrap();
        let mut loaded = load_state(&paths).unwrap().state;
        assert!(!loaded.ui.discord_presence);

        loaded.ui.discord_presence = true;
        save_state(&paths, &mut loaded).unwrap();
        let reloaded = load_state(&paths).unwrap().state;
        assert!(reloaded.ui.discord_presence);
    }

    #[test]
    fn sidebar_expanded_preference_persists() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState::default();
        assert!(state.ui.sidebar_expanded);
        save_state(&paths, &mut state).unwrap();
        let mut loaded = load_state(&paths).unwrap().state;
        assert!(loaded.ui.sidebar_expanded);

        loaded.ui.sidebar_expanded = false;
        save_state(&paths, &mut loaded).unwrap();
        let reloaded = load_state(&paths).unwrap().state;
        assert!(!reloaded.ui.sidebar_expanded);
    }

    #[test]
    fn corrupt_state_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        fs::write(&paths.state_file, b"{not json").unwrap();
        let loaded = load_state(&paths).unwrap();
        assert!(loaded.created);
        assert!(!loaded.warnings.is_empty());
        assert!(!paths.state_file.exists());
    }

    #[test]
    fn version_1_state_migrates_to_version_2_and_ignores_legacy_config_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "profiles": [{
                "id": "p1",
                "title": "Legacy",
                "config_mode": "isolated",
                "created_at": 1,
                "updated_at": 1
            }],
            "created_at": 1,
            "updated_at": 1
        });
        fs::write(&paths.state_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert_eq!(loaded.state.version, 2);
        assert!(loaded.state.auto_save_snapshots);
        assert!(!loaded.state.auto_refresh_library);
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&paths.state_file).unwrap()).unwrap();
        assert_eq!(saved["version"], serde_json::json!(2));
        assert!(saved["profiles"][0].get("config_mode").is_none());
    }

    #[test]
    fn legacy_state_without_map_metadata_loads_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let legacy = serde_json::json!({
            "version": 2,
            "profiles": [{
                "id": "p1",
                "title": "Old library",
                "mods": [{"path": "/tmp/old_maps.wad", "enabled": true, "kind": "wad"}],
                "launch": {"map": "MAP01", "map_playlist_id": "unchanged-missing-playlist"},
                "created_at": 1,
                "updated_at": 1
            }],
            "mod_library": [{"path": "/tmp/old_maps.wad", "enabled": true, "kind": "wad"}],
            "created_at": 1,
            "updated_at": 1
        });
        fs::write(&paths.state_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert!(loaded.state.map_playlists.is_empty());
        let profile = &loaded.state.profiles[0];
        assert!(profile.launch.map_playlist_id.is_none());
        assert!(profile.mods[0].maps.is_empty());
        assert_eq!(
            profile.mods[0].map_family,
            crate::model::GameFamily::Unknown
        );
        assert_eq!(profile.mods[0].map_scan_version, 0);
        assert!(crate::library::map_entry_needs_scan(&profile.mods[0]));
        assert_eq!(loaded.state.mod_library[0].map_scan_version, 0);
    }
}
