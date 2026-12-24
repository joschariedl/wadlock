//! Launch plan construction and spawning.
//!
//! A plan is built from saved state, validated, and executed directly without
//! a shell. Per-profile configuration and saves live in the WADlock profile
//! folder, so profiles never stomp on each other's bindings or save games.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::catalog;
use crate::engine::{ResolvedEngine, flatpak_apply_overrides, resolve_engine};
use crate::model::{AppState, ConfigMode, EngineKind, GameFamily, GameSettings, ModKind, Profile};
use crate::paths::AppPaths;
use crate::settings::to_cvar_args;
use crate::sync::{self, ProfileSync};
use crate::util::{atomic_write, ensure_dir, now_unix, valid_id, valid_map_name};
use crate::wad::{WadKind, inspect_iwad, read_wad_info};

#[derive(Debug, Clone)]
pub struct LaunchPlan {
    pub profile_id: String,
    pub engine_kind: EngineKind,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
    pub config_path: PathBuf,
    pub saves_dir: PathBuf,
    pub log_path: PathBuf,
}

impl LaunchPlan {
    /// Human-readable command for logs and the UI. Never executed via a shell.
    pub fn display_command(&self) -> String {
        let mut parts = vec![shell_words::quote(&self.program.to_string_lossy()).into_owned()];
        for (key, value) in &self.env {
            parts.push(format!(
                "{}={}",
                key.to_string_lossy(),
                shell_words::quote(&value.to_string_lossy())
            ));
        }
        for arg in &self.args {
            parts.push(shell_words::quote(&arg.to_string_lossy()).into_owned());
        }
        parts.join(" ")
    }
}

pub fn build_plan(state: &AppState, profile: &Profile, paths: &AppPaths) -> Result<LaunchPlan> {
    paths.ensure()?;

    if !valid_id(&profile.id) {
        bail!("Profile has an unsafe id; refusing to build paths from it.");
    }

    let iwad_id = profile
        .iwad_id
        .as_deref()
        .context("This profile has no IWAD selected.")?;
    let iwad = state.iwad(iwad_id).with_context(|| {
        format!("The IWAD for this profile is no longer registered ({iwad_id}).")
    })?;
    if !iwad.path.is_file() {
        bail!("The IWAD is missing: {}", iwad.path.display());
    }
    inspect_iwad(&iwad.path)
        .with_context(|| format!("The IWAD is not usable: {}", iwad.path.display()))?;

    let mut files: Vec<PathBuf> = Vec::new();
    let mut dehacked: Vec<PathBuf> = Vec::new();
    let mut all_mods: Vec<PathBuf> = Vec::new();

    for entry in &profile.mods {
        if !entry.enabled {
            continue;
        }
        if !entry.path.is_file() {
            bail!(
                "Enabled mod file is missing: {} (disable or remove it first).",
                entry.path.display()
            );
        }
        match ModKind::from_path(&entry.path) {
            ModKind::Wad => {
                let info = read_wad_info(&entry.path)
                    .with_context(|| format!("Mod WAD is unreadable: {}", entry.path.display()))?;
                if info.header == WadKind::Iwad {
                    bail!(
                        "An IWAD cannot be loaded as a mod: {}. Move it to the IWAD slot.",
                        entry.path.display()
                    );
                }
                files.push(entry.path.clone());
            }
            ModKind::Archive | ModKind::Pk7 => files.push(entry.path.clone()),
            ModKind::Dehacked => dehacked.push(entry.path.clone()),
            ModKind::Other => {
                bail!(
                    "Unsupported mod file type: {}. Use WAD, PK3/IPK3/PKE/ZIP, PK7, DEH or BEX.",
                    entry.path.display()
                )
            }
        }
        all_mods.push(entry.path.clone());
    }

    // Ensure the shared global ini exists. Isolated profiles get a copy.
    ensure_config_file(&paths.global_config)?;
    let config_path = match profile.config_mode {
        ConfigMode::Global => paths.global_config.clone(),
        ConfigMode::Isolated => {
            let isolated = paths.profile_config(&profile.id);
            if !isolated.exists() {
                ensure_dir(&paths.profile_dir(&profile.id))?;
                fs::copy(&paths.global_config, &isolated).with_context(|| {
                    format!(
                        "Cannot create isolated config from {}",
                        paths.global_config.display()
                    )
                })?;
                // Keep the source mtime so a fresh copy is not mistaken for
                // a newer in-game save over explicit profile settings.
                if let Ok(meta) = fs::metadata(&paths.global_config)
                    && let Ok(modified) = meta.modified()
                    && let Ok(file) = OpenOptions::new().write(true).open(&isolated)
                {
                    let _ = file.set_modified(modified);
                }
            }
            isolated
        }
    };
    if config_path.is_dir() {
        bail!("Config path is a directory: {}", config_path.display());
    }

    let profile_dir = paths.profile_dir(&profile.id);
    let saves_dir = paths.profile_saves(&profile.id);
    ensure_dir(&profile_dir)?;
    ensure_dir(&saves_dir)?;

    let resolved = resolve_engine(&state.engine)?;

    let mut args: Vec<OsString> = Vec::new();

    args.push("-iwad".into());
    args.push(iwad.path.clone().into_os_string());

    if !files.is_empty() {
        args.push("-file".into());
        for file in &files {
            args.push(file.clone().into_os_string());
        }
    }
    if !dehacked.is_empty() {
        args.push("-deh".into());
        for file in &dehacked {
            args.push(file.clone().into_os_string());
        }
    }

    args.push("-config".into());
    args.push(config_path.clone().into_os_string());
    args.push("-savedir".into());
    args.push(saves_dir.clone().into_os_string());

    if let Some(skill) = profile.launch.skill {
        if !(1..=5).contains(&skill) {
            bail!("Skill must be between 1 and 5.");
        }
        args.push("-skill".into());
        args.push(skill.to_string().into());
    }

    let mut merged_settings = if profile.inherit_global_settings {
        state.global_settings.overlay(&profile.settings)
    } else {
        profile.settings.clone()
    };
    // Last-writer-wins between explicit WADlock profile settings and values
    // UZDoom saved in this game family's sections. When no explicit profile
    // value exists, a non-default in-game value beats inherited Global
    // defaults; engine-default archive entries are ignored so untouched ini
    // values never mask a global default. When an explicit profile value
    // exists, the newer side (tracked via ProfileSync) wins.
    let profile_sync = ProfileSync::for_profile(state, profile, paths);
    apply_in_game_profile_overrides(
        &mut merged_settings,
        &profile.settings,
        &config_path,
        iwad.game,
        &profile_sync,
    );
    for arg in to_cvar_args(&merged_settings)? {
        args.push(arg.into());
    }

    // Wayland fractional-scaling window fix: UZDoom's SDL backend normally
    // creates its window at 80% of the display (win_w/win_h default to -1 and
    // get computed as bounds * 8 / 10). Under Wayland with fractional scaling
    // (XWayland) that leaves the game clipped with black areas on the bottom
    // and right. When the global compatibility toggle is enabled, this adds
    // win_w/win_h from the pinned resolution (or from the single detected
    // display in fullscreen) and pins fullscreen windows to the display origin.
    let ini_has_resolution = ini_value(&config_path, "vid_defwidth").is_some()
        && ini_value(&config_path, "vid_defheight").is_some();
    let effective_fullscreen = merged_settings
        .fullscreen
        .or_else(|| {
            ini_value(&config_path, "vid_fullscreen").and_then(|value| parse_ini_bool(&value))
        })
        .unwrap_or(true);
    let display = if state.wayland_window_fix && effective_fullscreen {
        detect_single_display_size()
    } else {
        None
    };
    for arg in window_fix_args(
        &merged_settings,
        state.wayland_window_fix,
        effective_fullscreen,
        ini_has_resolution,
        display,
    ) {
        args.push(arg.into());
    }

    // Explicit mute flags win over the volume cvars above.
    if profile.launch.no_music {
        args.push("+snd_musicvolume".into());
        args.push("0".into());
    }
    if profile.launch.no_sfx {
        args.push("+snd_sfxvolume".into());
        args.push("0".into());
    }

    let map = profile.launch.map.trim();
    if !map.is_empty() {
        if !valid_map_name(map) {
            bail!("Map name '{map}' is not valid. Use a lump name such as MAP01 or E1M1.");
        }
        args.push("+map".into());
        args.push(map.to_ascii_uppercase().into());
    }

    for arg in parse_extra_args(&profile.launch.extra_args)? {
        args.push(arg);
    }

    let mut env: Vec<(OsString, OsString)> = Vec::new();
    // Also covers AppImages selected through "Locate executable" (System kind):
    // without FUSE they need to extract-and-run instead of self-mounting.
    let is_appimage = resolved
        .program
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().ends_with(".appimage"))
        .unwrap_or(false);
    if is_appimage && !Path::new("/dev/fuse").exists() {
        env.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
    }

    // Flatpak's sandbox only sees its own data folder by default. Expose the
    // exact files for this launch (read-only), plus the profile's config and
    // saves folders (read-write). This is one `flatpak override --user` call.
    if let Some(flatpak_id) = resolved.flatpak_id.as_deref() {
        let mut read_only: Vec<PathBuf> = Vec::new();
        read_only.push(iwad.path.clone());
        read_only.extend(all_mods.iter().cloned());

        let mut read_write: Vec<PathBuf> = Vec::new();
        if let Some(parent) = config_path.parent() {
            read_write.push(parent.to_path_buf());
        }
        read_write.push(saves_dir.clone());

        flatpak_apply_overrides(flatpak_id, &read_only, &read_write)
            .context("Could not prepare Flatpak sandbox access for this launch")?;
    }

    let mut full_args: Vec<OsString> = resolved.prefix_args;
    full_args.extend(args);

    Ok(LaunchPlan {
        profile_id: profile.id.clone(),
        engine_kind: resolved.kind,
        program: resolved.program,
        args: full_args,
        env,
        cwd: profile_dir,
        config_path,
        saves_dir,
        log_path: paths.log_file.clone(),
    })
}

fn apply_in_game_profile_overrides(
    merged: &mut GameSettings,
    profile: &GameSettings,
    config_path: &Path,
    family: GameFamily,
    profile_sync: &ProfileSync,
) {
    let Ok(text) = fs::read_to_string(config_path) else {
        return;
    };
    if text.is_empty() {
        return;
    }
    let ini = catalog::IniValues::parse(&text);
    let prefix = catalog::config_section_prefix(family);
    let cat = catalog::catalog();
    for def in &cat.options {
        let key = def.cvar.to_ascii_lowercase();
        let saved = catalog::ini_game_value(&ini, Some(prefix), &key);
        if let Some(explicit) = sync::explicit_cvar_value(profile, &key) {
            // Explicit WADlock profile setting: normally wins, unless the
            // game saved a newer value for this cvar (last writer wins).
            if profile_sync.game_wins_over_explicit(&key, &explicit, saved.as_deref())
                && let Some(saved) = saved
                && !saved.trim().is_empty()
            {
                merged.overrides.insert(key, saved.trim().to_string());
            }
            continue;
        }
        // No explicit profile value: only synthesize an override when the
        // merged WADlock settings already supply a value (normally an
        // inherited global default) that would mask the saved in-game value.
        if sync::explicit_cvar_value(merged, &key).is_none() {
            continue;
        }
        let Some(saved) = saved else {
            continue;
        };
        let saved = saved.trim();
        if saved.is_empty() {
            continue;
        }
        if !def.default.trim().is_empty() && catalog::values_equivalent(saved, &def.default) {
            continue;
        }
        merged.overrides.insert(key, saved.to_string());
    }
    // Explicit profile overrides for mod/custom cvars not in the catalog also
    // participate in last-writer-wins against saved game-section values.
    for key in sync::explicit_cvars(profile) {
        if cat.has_cvar(&key) {
            continue;
        }
        let Some(explicit) = sync::explicit_cvar_value(profile, &key) else {
            continue;
        };
        let saved = catalog::ini_game_value(&ini, Some(prefix), &key);
        if profile_sync.game_wins_over_explicit(&key, &explicit, saved.as_deref())
            && let Some(saved) = saved
            && !saved.trim().is_empty()
        {
            merged.overrides.insert(key, saved.trim().to_string());
        }
    }
}

/// Extra `+cvar value` launch arguments that keep UZDoom's SDL window aligned
/// with the display (the Wayland fractional-scaling cut-off fix).
///
/// Disabled entirely when the global compatibility toggle is off.
///
/// * An explicit Resolution always produces `win_w`/`win_h` (windowed size and
///   fullscreen initial window size) so the SDL window matches the chosen size.
/// * With fullscreen on and exactly one detected display, the window position
///   is pinned to that display's top-left (0, 0).
/// * With fullscreen on, no explicit resolution, and a single detected display,
///   the window is sized to that display. A fresh config (no resolution keys
///   yet) also gets the native display resolution instead of UZDoom's 640x480
///   fallback.
/// * Multi-monitor setups (no unambiguous single display) never get position
///   or automatic size overrides; there an explicit resolution only sets the
///   window size and lets UZDoom centre it on its adapter.
fn window_fix_args(
    merged: &GameSettings,
    fix_enabled: bool,
    fullscreen: bool,
    ini_has_resolution: bool,
    display: Option<(u32, u32)>,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if !fix_enabled {
        return args;
    }
    let explicit = merged.width.zip(merged.height);
    let mut push = |name: &str, value: String| {
        args.push(format!("+{name}"));
        args.push(value);
    };

    if let Some((w, h)) = explicit {
        push("win_w", w.to_string());
        push("win_h", h.to_string());
    }
    if fullscreen {
        if explicit.is_none()
            && let Some((w, h)) = display
        {
            if !ini_has_resolution {
                push("vid_defwidth", w.to_string());
                push("vid_defheight", h.to_string());
            }
            push("win_w", w.to_string());
            push("win_h", h.to_string());
        }
        if display.is_some() {
            // A single display starts at (0, 0); pinning the position also
            // overrides stale coordinates saved by older windowed sessions.
            push("win_x", "0".to_string());
            push("win_y", "0".to_string());
        }
    }
    args
}

/// Last value of `key` in a UZDoom ini-style file (sections/comment lines are
/// skipped). Returns `None` for missing or unreadable files.
fn ini_value(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut value: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with(';')
            || line.starts_with('#')
            || line.starts_with('[')
        {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            value = Some(v.trim().to_string());
        }
    }
    value
}

fn parse_ini_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Physical size of the only display on this machine, if it can be determined
/// unambiguously. Used for the fullscreen window-size fix and shown in Global
/// settings; multi-monitor setups return `None` so the user's explicit
/// resolution setting (or the game's own handling) is left in charge.
///
/// The result is cached for the lifetime of the process because detection
/// spawns local helper commands (`hyprctl` / `xrandr`).
pub fn detect_single_display_size() -> Option<(u32, u32)> {
    static CACHE: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *CACHE.get_or_init(detect_single_display_size_uncached)
}

#[cfg(target_os = "linux")]
fn detect_single_display_size_uncached() -> Option<(u32, u32)> {
    use std::process::{Command, Stdio};

    let looks_valid = |w: u32, h: u32| (320..=32_768).contains(&w) && (240..=32_768).contains(&h);

    // Hyprland: JSON monitor list; only trust it when exactly one is present.
    if let Ok(output) = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
        && let Ok(serde_json::Value::Array(monitors)) =
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && monitors.len() == 1
    {
        let w = monitors[0]
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        let h = monitors[0]
            .get("height")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        if let (Some(w), Some(h)) = (w, h)
            && looks_valid(w, h)
        {
            return Some((w, h));
        }
    }

    // X11 and XWayland: xrandr lists each output; only trust a single connected one.
    if let Ok(output) = Command::new("xrandr")
        .args(["--current"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let mut connected: Vec<(u32, u32)> = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            let Some(_name) = words.next() else {
                continue;
            };
            if words.next() != Some("connected") {
                continue;
            }
            for word in words {
                if let Some(size) = parse_xrandr_geometry(word) {
                    connected.push(size);
                    break;
                }
            }
        }
        if connected.len() == 1 && looks_valid(connected[0].0, connected[0].1) {
            return Some(connected[0]);
        }
    }

    None
}

#[cfg(not(target_os = "linux"))]
fn detect_single_display_size_uncached() -> Option<(u32, u32)> {
    None
}

/// Parse an xrandr geometry token like `3840x2160+0+0` (or `1920x1080`).
#[cfg(target_os = "linux")]
fn parse_xrandr_geometry(token: &str) -> Option<(u32, u32)> {
    let (w, rest) = token.split_once('x')?;
    let h = rest.split(['+', '-']).next()?;
    let w: u32 = w.parse().ok()?;
    let h: u32 = h.parse().ok()?;
    Some((w, h))
}

fn ensure_config_file(path: &Path) -> Result<()> {
    if path.exists() {
        if path.is_dir() {
            bail!("Config file path is a directory: {}", path.display());
        }
        return Ok(());
    }
    ensure_dir(path.parent().context("Config path has no parent")?)?;
    atomic_write(path, b"").with_context(|| format!("Cannot create {}", path.display()))
}

/// Validate the free-form extra arguments field without building a plan.
pub fn validate_extra_args(input: &str) -> Result<()> {
    parse_extra_args(input).map(|_| ())
}

fn parse_extra_args(input: &str) -> Result<Vec<OsString>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let parts = shell_words::split(trimmed).context("Extra arguments have unbalanced quotes")?;
    if parts.len() > 64 {
        bail!("Too many extra arguments (limit 64).");
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        if part.len() > 4096 {
            bail!("An extra argument is longer than 4096 bytes.");
        }
        if part.contains('\0') {
            bail!("Extra arguments cannot contain NUL bytes.");
        }
        out.push(part.into());
    }
    Ok(out)
}

/// Spawn the prepared plan. stdout/stderr go to WADlock's log file (opened in
/// append mode) so the game never blocks on a full pipe and failures leave a
/// trail for diagnosing desktop-entry launches.
pub fn spawn_plan(plan: &LaunchPlan) -> Result<Child> {
    ensure_dir(plan.cwd.parent().unwrap_or(Path::new(".")))?;
    ensure_dir(&plan.cwd)?;
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&plan.log_path)
        .with_context(|| format!("Cannot open log file {}", plan.log_path.display()))?;
    writeln!(
        log,
        "\n[{}] launch profile={} engine={:?}",
        now_unix(),
        plan.profile_id,
        plan.engine_kind
    )?;
    writeln!(log, "$ {}", plan.display_command())?;
    log.flush().ok();

    let stdout = log.try_clone().context("Cannot duplicate log handle")?;
    let stderr = log.try_clone().context("Cannot duplicate log handle")?;

    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&plan.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));

    command.spawn().with_context(|| {
        format!(
            "Cannot start {} ({})",
            plan.program.display(),
            plan.display_command()
        )
    })
}

/// Parse a UZDoom `-version`/`--version` output for a friendly engine label.
pub fn probe_engine_version(resolved: &ResolvedEngine) -> Option<String> {
    let mut command = Command::new(&resolved.program);
    command.args(&resolved.prefix_args).arg("--version");
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        None
    } else {
        Some(line.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GameSettings, Iwad, IwadSource, LaunchOptions, ModEntry};
    use crate::util;
    use std::os::unix::fs::PermissionsExt;

    fn write_minimal_wad(path: &Path, header: &[u8; 4]) {
        let mut data = Vec::new();
        data.extend_from_slice(header);
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&12i32.to_le_bytes());
        fs::write(path, data).unwrap();
    }

    fn fake_engine(path: &Path) {
        fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    fn state_with_profile(root: &Path) -> (AppPaths, AppState, Profile) {
        let paths = AppPaths::with_root(root);
        paths.ensure().unwrap();
        let iwad_path = root.join("iwad.wad");
        let mod_path = root.join("mod.wad");
        let deh_path = root.join("patch.deh");
        let engine_path = root.join("uzdoom");
        write_minimal_wad(&iwad_path, b"IWAD");
        write_minimal_wad(&mod_path, b"PWAD");
        fs::write(&deh_path, b"Patch File for DeHackEd v3.0\n").unwrap();
        fake_engine(&engine_path);

        let mut state = AppState::default();
        state.engine.kind = EngineKind::System;
        state.engine.system_path = Some(engine_path);
        state.engine.flatpak_id = "org.zdoom.UZDoom".into();
        state.iwads.push(Iwad {
            id: "iwad1".into(),
            name: "Test IWAD".into(),
            path: iwad_path,
            game: crate::model::GameFamily::Doom2,
            source: IwadSource::Imported,
            version: None,
            size: 12,
            sha256: None,
            banner: None,
            icon: None,
            added_at: 0,
        });
        let profile = Profile {
            id: "profile1".into(),
            title: "Test".into(),
            description: String::new(),
            iwad_id: Some("iwad1".into()),
            mods: vec![
                ModEntry {
                    path: mod_path,
                    enabled: true,
                    kind: ModKind::Wad,
                    title: None,
                    sha256: None,
                    size: 12,
                    note: String::new(),
                },
                ModEntry {
                    path: deh_path,
                    enabled: true,
                    kind: ModKind::Dehacked,
                    title: None,
                    sha256: None,
                    size: 1,
                    note: String::new(),
                },
            ],
            banner: None,
            icon: None,
            artwork_auto: true,
            config_mode: ConfigMode::Global,
            inherit_global_settings: true,
            settings: GameSettings {
                vsync: Some(true),
                ..Default::default()
            },
            launch: LaunchOptions {
                skill: Some(3),
                map: "map01".into(),
                extra_args: "-fast +set test \"hello world\"".into(),
                ..Default::default()
            },
            desktop: Default::default(),
            favorite: false,
            tags: vec![],
            source: Default::default(),
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            last_played_at: 0,
            setting_written_at: Default::default(),
            game_values_at_setting: Default::default(),
        };
        state.global_settings = GameSettings {
            fullscreen: Some(true),
            max_fps: Some(120),
            ..Default::default()
        };
        state
            .global_settings
            .overrides
            .insert("snd_musicvolume".into(), "0.4".into());
        (paths, state, profile)
    }

    fn args_strings(plan: &LaunchPlan) -> Vec<String> {
        plan.args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn window_fix_args_covers_wayland_scaling_cases() {
        // Explicit resolution: win_w/win_h are added, plus position pinning
        // when fullscreen and a single display is detected.
        let explicit = GameSettings {
            width: Some(3840),
            height: Some(2160),
            ..Default::default()
        };
        assert_eq!(
            window_fix_args(&explicit, true, true, false, Some((3840, 2160))),
            vec![
                "+win_w", "3840", "+win_h", "2160", "+win_x", "0", "+win_y", "0"
            ]
        );
        // Windowed mode with an explicit resolution still sizes the window but
        // keeps its own position.
        assert_eq!(
            window_fix_args(&explicit, true, false, false, Some((3840, 2160))),
            vec!["+win_w", "3840", "+win_h", "2160"]
        );
        // Disabled globally: no window cvars at all.
        assert!(window_fix_args(&explicit, false, true, false, Some((3840, 2160))).is_empty());
        // Multi-monitor / undetectable display: size only, no position pinning.
        assert_eq!(
            window_fix_args(&explicit, true, true, false, None),
            vec!["+win_w", "3840", "+win_h", "2160"]
        );

        // Fullscreen without an explicit resolution on a single detected display:
        // a fresh config also gets the native internal resolution.
        let default = GameSettings::default();
        assert_eq!(
            window_fix_args(&default, true, true, false, Some((2560, 1440))),
            vec![
                "+vid_defwidth",
                "2560",
                "+vid_defheight",
                "1440",
                "+win_w",
                "2560",
                "+win_h",
                "1440",
                "+win_x",
                "0",
                "+win_y",
                "0",
            ]
        );
        // An existing config keeps its resolution; only the window is fitted.
        assert_eq!(
            window_fix_args(&default, true, true, true, Some((2560, 1440))),
            vec![
                "+win_w", "2560", "+win_h", "1440", "+win_x", "0", "+win_y", "0"
            ]
        );
        // Nothing detectable and no explicit resolution -> no overrides.
        assert!(window_fix_args(&default, true, true, false, None).is_empty());
    }

    #[test]
    fn ini_value_reads_last_assignment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.ini");
        fs::write(
            &path,
            "; comment\n[GlobalSettings]\nvid_fullscreen=false\nwin_w=3072\nvid_fullscreen=true\n",
        )
        .unwrap();
        assert_eq!(ini_value(&path, "vid_fullscreen").as_deref(), Some("true"));
        assert_eq!(ini_value(&path, "WIN_W").as_deref(), Some("3072"));
        assert_eq!(ini_value(&path, "missing"), None);
        assert_eq!(ini_value(&dir.path().join("absent.ini"), "win_w"), None);
        assert_eq!(parse_ini_bool("false"), Some(false));
        assert_eq!(parse_ini_bool("1"), Some(true));
        assert_eq!(parse_ini_bool("maybe"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn xrandr_geometry_tokens() {
        assert_eq!(parse_xrandr_geometry("3840x2160+0+0"), Some((3840, 2160)));
        assert_eq!(
            parse_xrandr_geometry("2560x1440+1920-1080"),
            Some((2560, 1440))
        );
        assert_eq!(parse_xrandr_geometry("primary"), None);
    }

    #[test]
    fn plan_orders_files_config_cvars_and_map() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, profile) = state_with_profile(dir.path());
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let args = args_strings(&plan);

        assert_eq!(args[0], "-iwad");
        let file_pos = args.iter().position(|a| a == "-file").unwrap();
        let mod_pos = args.iter().position(|a| a.ends_with("mod.wad")).unwrap();
        let deh_pos = args.iter().position(|a| a == "-deh").unwrap();
        let config_pos = args.iter().position(|a| a == "-config").unwrap();
        assert!(file_pos < mod_pos && mod_pos < deh_pos && deh_pos < config_pos);

        assert!(args.contains(&"+vid_fullscreen".to_string()));
        assert!(args.contains(&"120".to_string()));
        assert!(args.contains(&"+vid_vsync".to_string()));
        assert!(args.contains(&"+snd_musicvolume".to_string()));
        assert!(args.contains(&"-skill".to_string()));
        assert!(args.contains(&"3".to_string()));
        let map_pos = args.iter().position(|a| a == "+map").unwrap();
        assert_eq!(args[map_pos + 1], "MAP01");
        assert_eq!(&args[args.len() - 3..], &["+set", "test", "hello world"]);
        assert_eq!(plan.config_path, paths.global_config);
        assert!(paths.global_config.exists());
        assert!(plan.saves_dir.is_dir());
    }

    #[test]
    fn wayland_window_fix_toggle_controls_window_cvars() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        profile.settings.width = Some(3840);
        profile.settings.height = Some(2160);
        state.wayland_window_fix = true;
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        assert!(args.contains(&"+vid_defwidth".to_string()));
        assert!(args.contains(&"+win_w".to_string()));
        assert!(args.contains(&"+win_h".to_string()));
        assert!(args.contains(&"+win_x".to_string()));
        assert!(args.contains(&"+win_y".to_string()));

        state.wayland_window_fix = false;
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        // The chosen internal resolution is still sent, but no window-size or
        // position cvars from the compatibility workaround.
        assert!(args.contains(&"+vid_defwidth".to_string()));
        assert!(!args.contains(&"+win_w".to_string()));
        assert!(!args.contains(&"+win_h".to_string()));
        assert!(!args.contains(&"+win_x".to_string()));
        assert!(!args.contains(&"+win_y".to_string()));
    }

    #[test]
    fn overrides_are_emitted_after_curated_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        state
            .global_settings
            .overrides
            .insert("gl_tonemap".into(), "2".into());
        profile
            .settings
            .overrides
            .insert("gl_tonemap".into(), "3".into());
        profile
            .settings
            .overrides
            .insert("pb_setting".into(), "5".into());
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        // The profile override replaces the global value for the same cvar.
        assert_eq!(
            args.iter().filter(|a| a.as_str() == "+gl_tonemap").count(),
            1
        );
        let tonemap = args.iter().position(|a| a == "+gl_tonemap").unwrap();
        assert_eq!(args[tonemap + 1], "3");
        assert!(args.contains(&"+pb_setting".to_string()));
        let vsync = args.iter().position(|a| a == "+vid_vsync").unwrap();
        assert!(tonemap > vsync);
    }

    #[test]
    fn in_game_saved_values_override_global_defaults_until_profile_override() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        state
            .global_settings
            .overrides
            .insert("fov".into(), "100".into());
        state
            .global_settings
            .overrides
            .insert("hud_scalefactor".into(), "1.5".into());
        fs::create_dir_all(paths.global_config.parent().unwrap()).unwrap();
        // Archive default value (fov 90) must not mask the global default 100.
        fs::write(&paths.global_config, "[Doom.Player]\nfov=90\n").unwrap();
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "100");
        assert_eq!(args.iter().filter(|a| *a == "+fov").count(), 1);

        // A in-game change saved by UZDoom becomes the profile value and wins
        // over the inherited global default.
        fs::write(
            &paths.global_config,
            "[Doom.Player]\nfov=105\n[Doom.ConsoleVariables]\nhud_scalefactor=0.6\n",
        )
        .unwrap();
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "105");
        let hud = args.iter().position(|a| a == "+hud_scalefactor").unwrap();
        assert_eq!(args[hud + 1], "0.6");

        // Explicit WADlock profile override still beats the saved config.
        profile
            .settings
            .overrides
            .insert("fov".into(), "110".into());
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "110");
        assert_eq!(args.iter().filter(|a| *a == "+fov").count(), 1);
    }

    #[test]
    fn last_writer_wins_between_profile_override_and_in_game_value() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        fs::create_dir_all(paths.global_config.parent().unwrap()).unwrap();
        fs::write(&paths.global_config, "[Doom.Player]\nfov=105\n").unwrap();
        profile
            .settings
            .overrides
            .insert("fov".into(), "110".into());
        profile.last_played_at = 1;
        // WADlock explicit setting newer than the saved config -> 110 wins.
        let mtime = util::file_mtime_nanos(&paths.global_config).unwrap();
        profile
            .setting_written_at
            .insert("fov".into(), mtime + 10_000);
        profile
            .game_values_at_setting
            .insert("fov".into(), Some("105".into()));
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "110");
        assert_eq!(args.iter().filter(|a| *a == "+fov").count(), 1);

        // In-game saved value newer than the WADlock setting -> 120 wins.
        profile.setting_written_at.insert("fov".into(), 1);
        profile
            .game_values_at_setting
            .insert("fov".into(), Some("105".into()));
        fs::write(&paths.global_config, "[Doom.Player]\nfov=120\n").unwrap();
        profile.last_played_at = util::now_unix_nanos();
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "120");
        assert_eq!(args.iter().filter(|a| *a == "+fov").count(), 1);

        // Changing back in-game to the remembered old value also wins after a
        // launch + config save cycle (file mtime > launch > setting write).
        fs::write(&paths.global_config, "[Doom.Player]\nfov=105\n").unwrap();
        profile.setting_written_at.insert("fov".into(), 1);
        profile.last_played_at = 2;
        profile
            .game_values_at_setting
            .insert("fov".into(), Some("105".into()));
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "105");
    }

    #[test]
    fn isolated_config_is_copied_once() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        ensure_dir(paths.global_config.parent().unwrap()).unwrap();
        fs::write(&paths.global_config, b"[GlobalSettings]\nfoo=bar\n").unwrap();
        profile.config_mode = ConfigMode::Isolated;
        profile.inherit_global_settings = false;

        let plan = build_plan(&state, &profile, &paths).unwrap();
        assert_eq!(plan.config_path, paths.profile_config(&profile.id));
        assert_eq!(
            fs::read_to_string(&plan.config_path).unwrap(),
            "[GlobalSettings]\nfoo=bar\n"
        );
        assert!(!args_strings(&plan).contains(&"+vid_fullscreen".to_string()));
    }

    #[test]
    fn missing_mod_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        profile.mods[0].path = dir.path().join("gone.wad");
        let err = build_plan(&state, &profile, &paths)
            .unwrap_err()
            .to_string();
        assert!(err.contains("missing"), "{err}");
    }

    #[test]
    fn bad_extra_args_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        profile.launch.extra_args = "\"unclosed".into();
        assert!(build_plan(&state, &profile, &paths).is_err());
        profile.launch.extra_args = String::new();
        profile.launch.map = "MAP01 +quit".into();
        assert!(build_plan(&state, &profile, &paths).is_err());
    }

    #[test]
    fn unsafe_profile_ids_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        profile.id = "../../escape".into();
        assert!(build_plan(&state, &profile, &paths).is_err());
    }
}
