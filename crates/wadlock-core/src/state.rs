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
        .with_context(|| format!("Cannot read {}", paths.state_file.display()))?;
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
            "This library was created by a newer Wadlock version (state version {}). Refusing to overwrite it.",
            state.version
        );
    }
    if state.version < STATE_VERSION {
        warnings.push(format!(
            "Migrated library state from version {} to {}.",
            state.version, STATE_VERSION
        ));
        state.version = STATE_VERSION;
    }

    if state.engine.flatpak_id.trim().is_empty() {
        state.engine.flatpak_id = crate::model::FLATPAK_APP_ID.to_string();
    }

    normalize(&mut state, &mut warnings);
    state.updated_at = now_unix();

    Ok(LoadedState {
        state,
        warnings,
        created: false,
    })
}

pub fn save_state(paths: &AppPaths, state: &mut AppState) -> Result<()> {
    paths.ensure()?;
    state.updated_at = now_unix();
    atomic_write_json(&paths.state_file, state)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&paths.state_file, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Cannot protect {}", paths.state_file.display()))?;
    }

    Ok(())
}

fn normalize(state: &mut AppState, warnings: &mut Vec<String>) {
    use std::collections::HashSet;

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
    for profile in &mut state.profiles {
        if profile.created_at == 0 {
            profile.created_at = now_unix();
        }
        if profile.updated_at == 0 {
            profile.updated_at = profile.created_at;
        }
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
            banner: None,
            icon: None,
            artwork_auto: true,
            config_mode: Default::default(),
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
        });
        save_state(&paths, &mut state).unwrap();
        let loaded = load_state(&paths).unwrap();
        assert_eq!(loaded.state.profiles.len(), 1);
        assert_eq!(loaded.state.profiles[0].title, "Test");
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
}
