//! Launch plan construction and spawning.
//!
//! A plan is built from saved state, validated, and executed directly without
//! a shell. Per-profile configuration and saves live in the Wadlock profile
//! folder, so profiles never stomp on each other's bindings or save games.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::engine::{ResolvedEngine, flatpak_apply_overrides, resolve_engine};
use crate::model::{AppState, ConfigMode, EngineKind, ModKind, Profile};
use crate::paths::AppPaths;
use crate::settings::to_cvar_args;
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

    let merged_settings = if profile.inherit_global_settings {
        state.global_settings.overlay(&profile.settings)
    } else {
        profile.settings.clone()
    };
    for arg in to_cvar_args(&merged_settings)? {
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
    if resolved.kind == EngineKind::AppImage {
        let is_appimage = resolved
            .program
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().ends_with(".appimage"))
            .unwrap_or(false);
        let has_fuse = Path::new("/dev/fuse").exists();
        if is_appimage && !has_fuse {
            env.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
        }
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

/// Spawn the prepared plan. stdout/stderr go to Wadlock's log file (opened in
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
    use crate::model::{CvarSetting, GameSettings, Iwad, IwadSource, LaunchOptions, ModEntry};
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
        };
        state.global_settings = GameSettings {
            fullscreen: Some(true),
            max_fps: Some(120),
            extra_cvars: vec![CvarSetting {
                name: "snd_musicvolume".into(),
                value: "0.4".into(),
            }],
            ..Default::default()
        };
        (paths, state, profile)
    }

    fn args_strings(plan: &LaunchPlan) -> Vec<String> {
        plan.args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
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
