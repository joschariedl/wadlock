//! Last-writer-wins synchronisation between WADlock profile settings and
//! UZDoom's saved game-section cvars.
//!
//! UZDoom only writes its ini on exit, and a single shared ini contains the
//! game sections for every profile using it. To decide whether a profile's
//! explicit WADlock override or a saved in-game value is newer, WADlock keeps
//! per-cvar metadata on each profile:
//!
//! * `setting_written_at[cvar]` – Unix nanoseconds when WADlock last set that
//!   profile cvar.
//! * `game_values_at_setting[cvar]` – the game-section value observed at that
//!   moment (or `None` when no entry existed).
//!
//! A saved value wins over the explicit profile override when the config file
//! changed after the setting write AND either its value differs from the
//! remembered base or a launch happened after the setting edit and the config
//! was saved after that launch (which also catches changing back to the old
//! value). For shared configs only the most recently launched profile owns the
//! game sections, preventing another profile's session from overwriting this
//! profile's explicit settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::catalog::{self, IniValues, ManagedField};
use crate::model::{AppState, ConfigMode, GameSettings, Profile};
use crate::paths::AppPaths;
use crate::util;

/// Parsed WADlock-side sync metadata for one profile at the current point in
/// time. Stored in the options scope and rebuilt for launch plans.
#[derive(Debug, Clone, Default)]
pub struct ProfileSync {
    /// Whether this profile is the latest launched owner of its game config.
    pub owner: bool,
    /// Current modification time of the active config file, if it exists.
    pub config_mtime: Option<u64>,
    /// Unix nanoseconds of the latest WADlock launch of this profile.
    pub last_launch_at: u64,
    /// Unix nanoseconds falling back to legacy `Profile::updated_at` when no
    /// per-cvar tracking exists yet (profiles saved by older WADlock builds).
    pub legacy_updated_at: u64,
    pub setting_written_at: BTreeMap<String, u64>,
    pub game_values_at_setting: BTreeMap<String, Option<String>>,
}

/// Current config file used by a profile (without creating isolated copies).
pub fn active_config_path(profile: &Profile, paths: &AppPaths) -> PathBuf {
    match profile.config_mode {
        ConfigMode::Global => paths.global_config.clone(),
        ConfigMode::Isolated => paths.profile_config(&profile.id),
    }
}

/// WADlock launch timestamp in Unix nanoseconds, including legacy second-only
/// profiles that only have `last_played`.
pub fn profile_launch_nanos(profile: &Profile) -> u64 {
    profile.last_played_at.max(
        profile
            .last_played
            .unwrap_or(0)
            .saturating_mul(1_000_000_000),
    )
}

fn is_config_owner(state: &AppState, profile: &Profile) -> bool {
    match profile.config_mode {
        ConfigMode::Isolated => true,
        ConfigMode::Global => {
            let mine = profile_launch_nanos(profile);
            if mine == 0 {
                return false;
            }
            state
                .profiles
                .iter()
                .filter(|p| {
                    p.config_mode == ConfigMode::Global
                        && (p.id != profile.id || p.created_at != profile.created_at)
                })
                .all(|p| profile_launch_nanos(p) <= mine)
        }
    }
}

impl ProfileSync {
    pub fn for_profile(state: &AppState, profile: &Profile, paths: &AppPaths) -> Self {
        let path = active_config_path(profile, paths);
        let config_mtime = if profile.config_mode == ConfigMode::Isolated && !path.exists() {
            None
        } else {
            util::file_mtime_nanos(&path)
        };
        Self {
            owner: is_config_owner(state, profile),
            config_mtime,
            last_launch_at: profile_launch_nanos(profile),
            legacy_updated_at: profile.updated_at.saturating_mul(1_000_000_000),
            setting_written_at: profile.setting_written_at.clone(),
            game_values_at_setting: profile.game_values_at_setting.clone(),
        }
    }

    /// Record that WADlock just set `cvar` explicitly, remembering the game's
    /// current saved value as the base for later in-game change detection.
    pub fn mark_written(
        &mut self,
        cvar: &str,
        base_game_value: Option<String>,
        config_mtime: Option<u64>,
    ) {
        let key = cvar.to_ascii_lowercase();
        let stamp = util::now_unix_nanos().max(config_mtime.unwrap_or(0).saturating_add(1));
        self.setting_written_at.insert(key.clone(), stamp);
        self.game_values_at_setting
            .insert(key, base_game_value.map(|value| value.trim().to_string()));
    }

    pub fn clear_written(&mut self, cvar: &str) {
        let key = cvar.to_ascii_lowercase();
        self.setting_written_at.remove(&key);
        self.game_values_at_setting.remove(&key);
    }

    /// True when the saved game-section value was written later than the
    /// explicit WADlock profile value, so the in-game value should win.
    pub fn game_wins_over_explicit(
        &self,
        cvar: &str,
        explicit_value: &str,
        current_game_value: Option<&str>,
    ) -> bool {
        if !self.owner {
            return false;
        }
        let Some(current) = current_game_value.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        // Same effective value: keep showing the explicit profile setting.
        if catalog::values_equivalent(explicit_value, current) {
            return false;
        }
        let Some(mtime) = self.config_mtime else {
            return false;
        };
        let key = cvar.to_ascii_lowercase();
        let (Some(&written), Some(base)) = (
            self.setting_written_at.get(&key),
            self.game_values_at_setting.get(&key),
        ) else {
            // Legacy profile saved before per-cvar tracking: only let a later
            // WADlock launch + config save win over the explicit value.
            return self.legacy_updated_at > 0
                && self.last_launch_at > self.legacy_updated_at
                && mtime > self.last_launch_at;
        };
        if mtime <= written {
            return false;
        }
        match base {
            None => true,
            Some(base) => {
                if !catalog::values_equivalent(base, current) {
                    true
                } else {
                    // Same text as when WADlock set the option: this is a real
                    // in-game rewrite only if a launch happened after the edit
                    // and the config was saved after that launch.
                    self.last_launch_at > written && mtime > self.last_launch_at
                }
            }
        }
    }
}

/// Cvars currently explicitly set in `settings` (managed quick fields, axis
/// aliases and generic overrides).
pub fn explicit_cvars(settings: &GameSettings) -> Vec<String> {
    let mut out = BTreeSet::new();
    for key in settings.overrides.keys() {
        out.insert(key.to_ascii_lowercase());
    }
    if settings.mouse_sensitivity.is_some() {
        out.insert("m_sensitivity_x".to_string());
        out.insert("m_sensitivity_y".to_string());
    }
    for field in [
        ManagedField::Fullscreen,
        ManagedField::ResolutionWidth,
        ManagedField::ResolutionHeight,
        ManagedField::Vsync,
        ManagedField::MaxFps,
        ManagedField::TextureFilter,
        ManagedField::MusicVolume,
        ManagedField::SfxVolume,
        ManagedField::AlwaysRun,
        ManagedField::DynamicLights,
        ManagedField::Crosshair,
    ] {
        if managed_is_set(settings, field) {
            for cvar in catalog::managed_cvars(field) {
                out.insert((*cvar).to_string());
            }
        }
    }
    out.into_iter().collect()
}

fn managed_is_set(settings: &GameSettings, field: ManagedField) -> bool {
    match field {
        ManagedField::Fullscreen => settings.fullscreen.is_some(),
        ManagedField::ResolutionWidth => settings.width.is_some(),
        ManagedField::ResolutionHeight => settings.height.is_some(),
        ManagedField::Vsync => settings.vsync.is_some(),
        ManagedField::MaxFps => settings.max_fps.is_some(),
        ManagedField::TextureFilter => settings.texture_filter.is_some(),
        ManagedField::MusicVolume => settings.music_volume.is_some(),
        ManagedField::SfxVolume => settings.sfx_volume.is_some(),
        ManagedField::AlwaysRun => settings.always_run.is_some(),
        ManagedField::DynamicLights => settings.dynamic_lights.is_some(),
        ManagedField::Crosshair => settings.crosshair.is_some(),
    }
}

fn float_text(value: f32) -> String {
    let s = format!("{value:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Explicit value of `cvar` in `settings`, falling back to the mouse axis
/// alias for `m_sensitivity_x`/`m_sensitivity_y`.
pub fn explicit_cvar_value(settings: &GameSettings, cvar: &str) -> Option<String> {
    let key = cvar.to_ascii_lowercase();
    if let Some(value) = settings.overrides.get(&key) {
        return Some(value.clone());
    }
    if matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y") {
        return settings.mouse_sensitivity.map(float_text);
    }
    let field = catalog::managed_field(&key)?;
    match field {
        ManagedField::Fullscreen => settings.fullscreen.map(|v| v.to_string()),
        ManagedField::ResolutionWidth => settings.width.map(|v| v.to_string()),
        ManagedField::ResolutionHeight => settings.height.map(|v| v.to_string()),
        ManagedField::Vsync => settings.vsync.map(|v| v.to_string()),
        ManagedField::MaxFps => settings.max_fps.map(|v| v.to_string()),
        ManagedField::TextureFilter => settings.texture_filter.map(|v| v.to_string()),
        ManagedField::MusicVolume => settings.music_volume.map(float_text),
        ManagedField::SfxVolume => settings.sfx_volume.map(float_text),
        ManagedField::AlwaysRun => settings.always_run.map(|v| v.to_string()),
        ManagedField::DynamicLights => settings.dynamic_lights.map(|v| v.to_string()),
        ManagedField::Crosshair => settings
            .crosshair
            .map(|v| if v { "1".to_string() } else { "0".to_string() }),
    }
}

/// Update per-cvar tracking after quick-settings controls changed fields.
/// Reads the current game config so each newly changed cvar starts from a
/// fresh base snapshot.
pub fn record_setting_changes(
    profile: &mut Profile,
    old: &GameSettings,
    new: &GameSettings,
    config_path: &Path,
    prefix: &str,
) {
    let old_vars: BTreeSet<String> = explicit_cvars(old).into_iter().collect();
    let new_vars: BTreeSet<String> = explicit_cvars(new).into_iter().collect();
    let ini = fs::read_to_string(config_path)
        .map(|text| IniValues::parse(&text))
        .unwrap_or_default();
    let mtime = util::file_mtime_nanos(config_path);
    let stamp = util::now_unix_nanos().max(mtime.unwrap_or(0).saturating_add(1));
    for key in old_vars.union(&new_vars) {
        let old_value = old_vars
            .contains(key)
            .then(|| explicit_cvar_value(old, key))
            .flatten();
        let new_value = new_vars
            .contains(key)
            .then(|| explicit_cvar_value(new, key))
            .flatten();
        let changed = match (&old_value, &new_value) {
            (Some(a), Some(b)) => !catalog::values_equivalent(a, b),
            (None, None) => false,
            _ => true,
        };
        if !changed {
            continue;
        }
        if new_value.is_some() {
            profile.setting_written_at.insert(key.clone(), stamp);
            let base = catalog::ini_game_value(&ini, Some(prefix), key)
                .map(|value| value.trim().to_string());
            profile.game_values_at_setting.insert(key.clone(), base);
        } else {
            profile.setting_written_at.remove(key);
            profile.game_values_at_setting.remove(key);
        }
    }
    profile
        .setting_written_at
        .retain(|key, _| new_vars.contains(key));
    profile
        .game_values_at_setting
        .retain(|key, _| new_vars.contains(key));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            id: "p1".into(),
            title: "Test".into(),
            description: String::new(),
            iwad_id: None,
            mods: Vec::new(),
            banner: None,
            icon: None,
            artwork_auto: true,
            config_mode: ConfigMode::Global,
            inherit_global_settings: true,
            settings: GameSettings::default(),
            launch: Default::default(),
            desktop: Default::default(),
            favorite: false,
            tags: Vec::new(),
            source: Default::default(),
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            last_played_at: 0,
            setting_written_at: BTreeMap::new(),
            game_values_at_setting: BTreeMap::new(),
        }
    }

    #[test]
    fn game_value_wins_when_config_changed_after_wadlock_setting() {
        let mut sync = ProfileSync {
            owner: true,
            config_mtime: Some(800),
            last_launch_at: 700,
            ..Default::default()
        };
        sync.mark_written("fov", Some("105".into()), Some(500));
        // Force the precise timestamps the scenario needs.
        sync.setting_written_at.insert("fov".into(), 1_000);
        sync.game_values_at_setting
            .insert("fov".into(), Some("105".into()));
        // Explicit WADlock setting is newer than the config.
        assert!(!sync.game_wins_over_explicit("fov", "110", Some("105")));
        // In-game change to 120 saved after the WADlock edit wins.
        sync.config_mtime = Some(2_000);
        assert!(sync.game_wins_over_explicit("fov", "110", Some("120")));
        // Same effective value keeps the explicit profile source.
        assert!(!sync.game_wins_over_explicit("fov", "110", Some("110")));
        // Another profile owning the shared config cannot overwrite it.
        sync.owner = false;
        assert!(!sync.game_wins_over_explicit("fov", "110", Some("120")));
    }

    #[test]
    fn in_game_revert_to_remembered_value_wins_only_after_a_launch() {
        let mut sync = ProfileSync {
            owner: true,
            config_mtime: Some(3_000),
            last_launch_at: 2_000,
            ..Default::default()
        };
        sync.setting_written_at.insert("fov".into(), 1_000);
        sync.game_values_at_setting
            .insert("fov".into(), Some("105".into()));
        // Saved value equals the remembered base, but a launch happened after
        // the WADlock edit and UZDoom saved the config after that launch.
        assert!(sync.game_wins_over_explicit("fov", "110", Some("105")));
        // Without a later launch it is just the stale config entry.
        sync.last_launch_at = 500;
        assert!(!sync.game_wins_over_explicit("fov", "110", Some("105")));
    }

    #[test]
    fn setting_changes_record_and_clear_tracking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.ini");
        fs::write(&path, "[Doom.Player]\nfov=105\n").unwrap();
        let mut p = profile();
        let mut old = GameSettings::default();
        let mut new = GameSettings::default();
        new.overrides.insert("fov".into(), "110".into());
        record_setting_changes(&mut p, &old, &new, &path, "doom");
        assert_eq!(
            p.game_values_at_setting.get("fov"),
            Some(&Some("105".into()))
        );
        assert!(p.setting_written_at.contains_key("fov"));
        // Clearing the override removes its tracking entries.
        old = new.clone();
        new.overrides.clear();
        record_setting_changes(&mut p, &old, &new, &path, "doom");
        assert!(p.setting_written_at.is_empty());
        assert!(p.game_values_at_setting.is_empty());
    }

    #[test]
    fn explicit_cvars_include_quick_fields_and_mouse_axes() {
        let mut settings = GameSettings {
            vsync: Some(true),
            width: Some(1920),
            height: Some(1080),
            mouse_sensitivity: Some(1.25),
            ..Default::default()
        };
        settings.overrides.insert("fov".into(), "105".into());
        let vars = explicit_cvars(&settings);
        assert!(vars.contains(&"fov".to_string()));
        assert!(vars.contains(&"vid_vsync".to_string()));
        assert!(vars.contains(&"vid_defwidth".to_string()));
        assert!(vars.contains(&"vid_defheight".to_string()));
        assert!(vars.contains(&"m_sensitivity_x".to_string()));
        assert!(vars.contains(&"m_sensitivity_y".to_string()));
        assert_eq!(
            explicit_cvar_value(&settings, "fov").as_deref(),
            Some("105")
        );
    }
}
