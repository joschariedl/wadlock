//! Human-readable diagnostics text for bug reports and beta testing.
//!
//! Includes app/platform info, library counts, engine configuration, path
//! existence checks and the recent WADlock log tail. The user's home directory
//! prefix is replaced with `~`; profile titles/paths are still present, so the
//! UI reminds users to review the text before sharing it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::backup;
use crate::model::AppState;
use crate::paths::AppPaths;
use crate::saves;
use crate::util::{now_unix, relative_time};

const MAX_LOG_TAIL_BYTES: u64 = 128 * 1024;

fn home_dir_string() -> Option<String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
}

fn sanitize_with_home(text: &str, home: Option<&str>) -> String {
    let Some(home) = home else {
        return text.to_string();
    };
    let trimmed = home.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return text.to_string();
    }
    text.replace(trimmed, "~")
}

fn sanitize(text: &str) -> String {
    let home = home_dir_string();
    sanitize_with_home(text, home.as_deref())
}

fn display_path(path: &Path) -> String {
    sanitize(&path.display().to_string())
}

fn log_tail(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "(no WADlock log yet)".to_string();
    };
    if !meta.is_file() {
        return "(log path isn't a file)".to_string();
    }
    let Ok(mut file) = File::open(path) else {
        return "(could not open WADlock log)".to_string();
    };
    let mut truncated = false;
    if meta.len() > MAX_LOG_TAIL_BYTES {
        let start = meta.len() - MAX_LOG_TAIL_BYTES;
        if file.seek(SeekFrom::Start(start)).is_err() {
            return "(could not seek WADlock log)".to_string();
        }
        truncated = true;
    }
    let mut bytes = Vec::new();
    let _ = file.take(MAX_LOG_TAIL_BYTES + 1).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let text = if truncated {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or(&text)
    } else {
        &text
    };
    if text.trim().is_empty() {
        "(WADlock log is empty)".to_string()
    } else {
        sanitize(text.trim_end())
    }
}

/// Build the diagnostics report for the given paths and state.
pub fn build(paths: &AppPaths, state: &AppState) -> String {
    let mut out = String::new();
    out.push_str("WADlock diagnostics\n");
    out.push_str("===================\n");
    out.push_str(&format!(
        "Generated: {} ({})\n",
        now_unix(),
        relative_time(Some(now_unix()))
    ));
    out.push_str(&format!("Version: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!(
        "Platform: {} / {} ({})\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::consts::FAMILY
    ));
    out.push_str(&format!(
        "State version: {} (supported {})\n",
        state.version,
        crate::model::STATE_VERSION
    ));
    out.push_str(
        "Home directory prefix is shown as `~`. Review profile titles and paths before sharing.\n",
    );

    out.push_str("\n[Paths]\n");
    out.push_str(&format!("config: {}\n", display_path(&paths.config_dir)));
    out.push_str(&format!("data: {}\n", display_path(&paths.data_dir)));
    out.push_str(&format!("cache: {}\n", display_path(&paths.cache_dir)));
    out.push_str(&format!(
        "profiles: {}\n",
        display_path(&paths.profiles_dir)
    ));
    out.push_str(&format!("artwork: {}\n", display_path(&paths.artwork_dir)));
    out.push_str(&format!("wads: {}\n", display_path(&paths.wads_dir)));
    out.push_str(&format!("engines: {}\n", display_path(&paths.engines_dir)));
    out.push_str(&format!("logs: {}\n", display_path(&paths.logs_dir)));

    out.push_str("\n[Engine config]\n");
    let engine = &state.engine;
    out.push_str(&format!("kind: {}\n", engine.kind.label()));
    out.push_str(&format!("flatpak_id: {}\n", engine.flatpak_id));
    out.push_str(&format!(
        "appimage: {} (exists: {})\n",
        engine
            .appimage_path
            .as_deref()
            .map(display_path)
            .unwrap_or_else(|| "(not configured)".to_string()),
        engine.appimage_path.as_ref().is_some_and(|p| p.is_file())
    ));
    out.push_str(&format!(
        "windows_build: {} (exists: {})\n",
        engine
            .windows_path
            .as_deref()
            .map(display_path)
            .unwrap_or_else(|| "(not configured)".to_string()),
        engine.windows_path.as_ref().is_some_and(|p| p.is_file())
    ));
    out.push_str(&format!(
        "system_engine: {} (exists: {})\n",
        engine
            .system_path
            .as_deref()
            .map(display_path)
            .unwrap_or_else(|| "(auto-detected)".to_string()),
        engine.system_path.as_ref().is_some_and(|p| p.is_file())
    ));
    out.push_str(&format!(
        "auto_update_check: {} · latest_known: {} · last_checked: {}\n",
        engine.auto_update_check,
        engine.latest_uzdoom_version.as_deref().unwrap_or("none"),
        engine
            .last_update_check
            .map(|t| relative_time(Some(t)))
            .unwrap_or_else(|| "never".to_string())
    ));

    out.push_str("\n[Library]\n");
    out.push_str(&format!(
        "profiles: {} · iwads: {} · mod_library: {} · map_playlists: {} · first_run_complete: {}\n",
        state.profiles.len(),
        state.iwads.len(),
        state.mod_library.len(),
        state.map_playlists.len(),
        state.first_run_complete
    ));
    out.push_str(&format!(
        "global_settings: {} · fullscreen={:?} · resolution={:?}x{:?} · video_adapter={:?}\n",
        backup::settings_summary(&state.global_settings),
        state.global_settings.fullscreen,
        state.global_settings.width,
        state.global_settings.height,
        state.global_settings.video_adapter
    ));
    out.push_str(&format!(
        "sdl_video_driver: {:?} · wayland_window_fix: {} · auto_save_snapshots: {} · auto_refresh_library: {}\n",
        state.sdl_video_driver,
        state.wayland_window_fix,
        state.auto_save_snapshots,
        state.auto_refresh_library
    ));

    out.push_str("\n[Profiles]\n");
    if state.profiles.is_empty() {
        out.push_str("(none)\n");
    }
    for profile in &state.profiles {
        let iwad_missing = profile
            .iwad_id
            .as_deref()
            .is_none_or(|id| state.iwad(id).is_none_or(|iwad| !iwad.path.is_file()));
        let enabled = profile.mods.iter().filter(|m| m.enabled).count();
        let missing = profile.all_mods().filter(|m| !m.path.is_file()).count();
        let save_summary = saves::saves_summary(paths, &profile.id);
        out.push_str(&format!(
            "- {} ({}) · iwad: {} · mods: {}/{} enabled, {} missing · map files: {} · saves: {} files ({}) · last_played: {} · playtime: {} · active_play: {}\n",
            profile.title,
            profile.id,
            if iwad_missing { "missing" } else { "present" },
            enabled,
            profile.mods.len(),
            missing,
            profile.map_files.len(),
            save_summary.file_count,
            crate::util::human_size(save_summary.total_bytes),
            profile
                .last_played
                .map(|t| relative_time(Some(t)))
                .unwrap_or_else(|| "never".to_string()),
            crate::util::format_playtime(profile.playtime_secs),
            profile.active_play.is_some()
        ));
    }

    out.push_str("\n[IWADs]\n");
    if state.iwads.is_empty() {
        out.push_str("(none)\n");
    }
    for iwad in &state.iwads {
        out.push_str(&format!(
            "- {} ({}) · {} · {}\n",
            iwad.name,
            iwad.id,
            iwad.game.label(),
            if iwad.path.is_file() {
                "present"
            } else {
                "missing"
            }
        ));
    }

    out.push_str("\n[Recent WADlock log]\n");
    out.push_str(&log_tail(&paths.log_file));
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use crate::model::ProfileSource;

    #[test]
    fn sanitizes_home_prefix() {
        assert_eq!(
            sanitize_with_home("/home/alice/wadlock/file", Some("/home/alice")),
            "~/wadlock/file"
        );
        assert_eq!(
            sanitize_with_home(r"C:\Users\alice\wadlock", Some(r"C:\Users\alice")),
            r"~\wadlock"
        );
        assert_eq!(sanitize_with_home("plain", None), "plain");
    }

    #[test]
    fn diagnostics_contains_version_state_and_profile() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = AppState::default();
        state.profiles.push(Profile {
            id: "abc".into(),
            title: "Diagnostic Profile".into(),
            description: String::new(),
            iwad_id: None,
            mods: Vec::new(),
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
            tags: Vec::new(),
            source: ProfileSource::Custom,
            created_at: 1,
            updated_at: 1,
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        });
        let report = build(&paths, &state);
        assert!(report.contains(env!("CARGO_PKG_VERSION")));
        assert!(report.contains("Diagnostic Profile"));
        assert!(report.contains("[Paths]"));
        assert!(report.contains("[Recent WADlock log]"));
    }
}
