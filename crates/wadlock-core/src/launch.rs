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

use crate::engine::{ResolvedEngine, flatpak_apply_overrides, resolve_engine};
use crate::model::{AppImageSandbox, AppState, EngineKind, GameSettings, ModKind, Profile};
use crate::paths::AppPaths;
use crate::settings::to_cvar_args;
use crate::sync;
use crate::util::{ensure_dir, now_unix, valid_id, valid_map_name};
use crate::wad::{WadKind, read_wad_info, validate_iwad};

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
    /// Generated playlist campaign wrapper loaded for this launch, if any.
    pub playlist_campaign: Option<PathBuf>,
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
    build_plan_with_campaign(state, profile, paths, true)
}

/// Build the same launch plan for the UI's command preview without
/// materializing (or rewriting) a generated playlist campaign wrapper. The
/// wrapper path and virtual start map are predicted from current state; only
/// an actual launch builds the cache on its own lane.
pub fn preview_plan(state: &AppState, profile: &Profile, paths: &AppPaths) -> Result<LaunchPlan> {
    build_plan_with_campaign(state, profile, paths, false)
}

fn build_plan_with_campaign(
    state: &AppState,
    profile: &Profile,
    paths: &AppPaths,
    materialize_campaign: bool,
) -> Result<LaunchPlan> {
    paths.ensure()?;

    if !valid_id(&profile.id) {
        bail!("Profile has an unsafe id; refusing to build paths from it.");
    }

    let iwad_id = profile
        .iwad_id
        .as_deref()
        .context("This profile has no game IWAD selected.")?;
    let iwad = state.iwad(iwad_id).with_context(|| {
        format!("The game IWAD for this profile is no longer registered ({iwad_id}).")
    })?;
    if !iwad.path.is_file() {
        bail!("The game IWAD is missing: {}", iwad.path.display());
    }
    validate_iwad(&iwad.path)
        .with_context(|| format!("The game IWAD isn't usable: {}", iwad.path.display()))?;

    let mut files: Vec<PathBuf> = Vec::new();
    let mut dehacked: Vec<PathBuf> = Vec::new();
    let mut all_mods: Vec<PathBuf> = Vec::new();

    for entry in profile.all_mods() {
        if !entry.enabled {
            continue;
        }
        if !entry.path.is_file() {
            bail!(
                "An enabled mod file is missing: {} (disable or remove it first).",
                entry.path.display()
            );
        }
        match ModKind::from_path(&entry.path) {
            ModKind::Wad => {
                let info = read_wad_info(&entry.path)
                    .with_context(|| format!("Mod WAD is unreadable: {}", entry.path.display()))?;
                if info.header == WadKind::Iwad {
                    bail!(
                        "A game IWAD can't be loaded as a mod: {}. Move it to the game IWAD slot.",
                        entry.path.display()
                    );
                }
                files.push(entry.path.clone());
            }
            ModKind::Archive | ModKind::Pk7 => {
                if matches!(
                    crate::wad::path_extension_value(&entry.path).as_str(),
                    "ipk3" | "iwad"
                ) && crate::wad::archive_iwad_info(&entry.path)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    bail!(
                        "{} is a standalone game IWAD, not a mod. Move it to the game IWAD slot.",
                        entry.path.display()
                    );
                }
                files.push(entry.path.clone());
            }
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

    let playlist_campaign = if materialize_campaign {
        crate::playlist::prepare_playlist_campaign(state, profile, paths, iwad)?
    } else {
        crate::playlist::planned_playlist_campaign(state, profile, paths, iwad)?
    };
    let campaign_start_map = playlist_campaign
        .as_ref()
        .map(|campaign| campaign.start_map.clone());
    let campaign_archive = playlist_campaign
        .as_ref()
        .map(|campaign| campaign.archive_path.clone());
    if let Some(archive) = &campaign_archive {
        // Loaded last so its virtual map definitions and cloned map WADs win
        // over the original files while keeping their resources available.
        files.push(archive.clone());
        all_mods.push(archive.clone());
    }

    let profile_dir = paths.profile_dir(&profile.id);
    let saves_dir = paths.profile_saves(&profile.id);
    ensure_dir(&profile_dir)?;
    ensure_dir(&saves_dir)?;

    // Materialize a per-profile layered config: immutable vanilla baseline +
    // Global defaults + profile settings. UZDoom reads/writes only this file.
    let prepared = sync::prepare_runtime_config(state, profile, paths)?;
    let config_path = prepared.config_path;
    if config_path.is_dir() {
        bail!("Config path is a directory: {}", config_path.display());
    }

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
    let window_fix = crate::platform::launch::window_fix_supported() && state.wayland_window_fix;
    let display = if window_fix && effective_fullscreen {
        Some(merged_settings.video_adapter.unwrap_or(0))
            .and_then(detect_display_for_adapter)
            .or_else(detect_display)
    } else {
        None
    };
    let window_args = window_fix_args(
        &merged_settings,
        window_fix,
        effective_fullscreen,
        ini_has_resolution,
        display,
    );
    for arg in &window_args {
        args.push(arg.clone().into());
    }

    // Explicit mute flags win over the volume cvars above.
    let mut dynamic_cvars = sync::extra_arg_cvars(&window_args);
    if profile.launch.no_music {
        args.push("+snd_musicvolume".into());
        args.push("0".into());
        dynamic_cvars.insert("snd_musicvolume".into(), "0".into());
    }
    if profile.launch.no_sfx {
        args.push("+snd_sfxvolume".into());
        args.push("0".into());
        dynamic_cvars.insert("snd_sfxvolume".into(), "0".into());
    }

    let map = campaign_start_map
        .as_deref()
        .unwrap_or_else(|| profile.launch.map.trim());
    if !map.is_empty() {
        if !valid_map_name(map) {
            bail!("Map name '{map}' isn't valid. Use a name such as MAP01 or E1M1.");
        }
        args.push("+map".into());
        args.push(map.to_ascii_uppercase().into());
    }

    let extra_args = parse_extra_args(&profile.launch.extra_args)?;
    dynamic_cvars.extend(sync::extra_arg_cvars_os(&extra_args));
    for arg in extra_args {
        args.push(arg);
    }
    sync::add_snapshot_overrides(paths, profile, &dynamic_cvars)?;

    let mut env: Vec<(OsString, OsString)> = Vec::new();
    // Also covers AppImages selected through "Locate executable" (System kind):
    // without FUSE they need to extract-and-run instead of self-mounting.
    if crate::platform::launch::appimage_extract_and_run_needed(&resolved.program) {
        env.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
    }
    #[cfg(target_os = "linux")]
    if let Some(driver) = state.sdl_video_driver.env_value() {
        env.push(("SDL_VIDEODRIVER".into(), driver.into()));
    }

    // Flatpak's sandbox only sees its own data folder by default. Expose the
    // exact files for this launch (read-only), plus the profile's config and
    // saves folders (read-write). WADlock rewrites only its own managed entries
    // in the user's Flatpak override file, dropping previous launch entries
    // while keeping unrelated user overrides.
    if let Some(flatpak_id) = resolved.flatpak_id.as_deref() {
        let mut read_only: Vec<PathBuf> = Vec::new();
        read_only.push(iwad.path.clone());
        read_only.extend(all_mods.iter().cloned());

        let mut read_write: Vec<PathBuf> = Vec::new();
        if let Some(parent) = config_path.parent() {
            read_write.push(parent.to_path_buf());
        }
        read_write.push(saves_dir.clone());

        flatpak_apply_overrides(
            flatpak_id,
            &read_only,
            &read_write,
            &paths.flatpak_overrides_file(),
        )
        .context("Couldn't prepare Flatpak sandbox access for this launch")?;
    }

    let mut program = resolved.program.clone();
    let mut full_args: Vec<OsString> = resolved.prefix_args.clone();
    full_args.extend(args);

    if state.appimage_sandbox == AppImageSandbox::Bubblewrap
        && is_appimage_program(&resolved.program)
    {
        let bwrap = crate::engine::find_in_path("bwrap").context(
            "Bubblewrap AppImage sandboxing is enabled, but `bwrap` wasn't found in PATH. Install bubblewrap or turn off AppImage sandboxing in WADlock Settings.",
        )?;
        if !env.iter().any(|(key, _)| key == "APPIMAGE_EXTRACT_AND_RUN") {
            env.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
        }
        let sandbox_home = profile_dir.join("sandbox-home");
        ensure_dir(&sandbox_home)?;
        ensure_dir(&sandbox_home.join(".config"))?;
        ensure_dir(&sandbox_home.join(".cache"))?;
        ensure_dir(&sandbox_home.join(".local").join("share"))?;
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let x11_dir = Path::new("/tmp/.X11-unix")
            .is_dir()
            .then(|| PathBuf::from("/tmp/.X11-unix"));
        let xauthority = std::env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".Xauthority"))
                    .filter(|path| path.is_file())
            });
        let bwrap_args = bubblewrap_args(BubblewrapLaunch {
            program: &resolved.program,
            inner_args: &full_args,
            profile_dir: &profile_dir,
            sandbox_home: &sandbox_home,
            iwad_path: &iwad.path,
            mod_paths: &all_mods,
            runtime_dir: runtime_dir.as_deref(),
            x11_dir: x11_dir.as_deref(),
            xauthority: xauthority.as_deref(),
        });
        program = bwrap;
        full_args = bwrap_args;
    }

    Ok(LaunchPlan {
        profile_id: profile.id.clone(),
        engine_kind: resolved.kind,
        program,
        args: full_args,
        env,
        cwd: profile_dir,
        config_path,
        saves_dir,
        log_path: paths.log_file.clone(),
        playlist_campaign: campaign_archive,
    })
}

/// Reconcile WADlock's managed Flatpak filesystem entries with the current
/// library after profiles, loadouts or IWADs change, so removed profiles and
/// disabled mods do not leave stale sandbox grants behind. Only entries
/// WADlock previously wrote are touched; unrelated user overrides stay as-is.
pub fn reconcile_flatpak_overrides(state: &AppState, paths: &AppPaths) -> Result<usize> {
    #[cfg(target_os = "linux")]
    {
        let mut read_only: Vec<PathBuf> = Vec::new();
        for iwad in &state.iwads {
            read_only.push(iwad.path.clone());
        }
        for profile in &state.profiles {
            for entry in profile.all_mods() {
                if entry.enabled {
                    read_only.push(entry.path.clone());
                }
            }
        }
        let mut read_write: Vec<PathBuf> = Vec::new();
        for profile in &state.profiles {
            read_write.push(paths.profile_dir(&profile.id));
            read_write.push(paths.profile_saves(&profile.id));
        }
        let id = if state.engine.flatpak_id.trim().is_empty() {
            crate::model::FLATPAK_APP_ID
        } else {
            state.engine.flatpak_id.as_str()
        };
        crate::engine::flatpak_reconcile_managed_overrides(
            id,
            &read_only,
            &read_write,
            &paths.flatpak_overrides_file(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state, paths);
        Ok(0)
    }
}

fn is_appimage_program(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".appimage"))
}

fn bubblewrap_push_bind(args: &mut Vec<OsString>, option: &str, source: &Path, dest: &Path) {
    args.push(OsString::from(option));
    args.push(source.as_os_str().to_owned());
    args.push(dest.as_os_str().to_owned());
}

/// Build the Bubblewrap argument vector for a filesystem-sandboxed AppImage
/// launch. System libraries/configuration are mounted read-only; only the
/// profile folder (including saves/runtime config and a sandbox HOME) is
/// writable, while the AppImage, IWAD and enabled mod files are exposed
/// read-only. The host network and display/audio runtime sockets stay usable.
struct BubblewrapLaunch<'a> {
    program: &'a Path,
    inner_args: &'a [OsString],
    profile_dir: &'a Path,
    sandbox_home: &'a Path,
    iwad_path: &'a Path,
    mod_paths: &'a [PathBuf],
    runtime_dir: Option<&'a Path>,
    x11_dir: Option<&'a Path>,
    xauthority: Option<&'a Path>,
}

fn bubblewrap_args(launch: BubblewrapLaunch<'_>) -> Vec<OsString> {
    let BubblewrapLaunch {
        program,
        inner_args,
        profile_dir,
        sandbox_home,
        iwad_path,
        mod_paths,
        runtime_dir,
        x11_dir,
        xauthority,
    } = launch;
    let mut args: Vec<OsString> = Vec::new();
    for option in ["--die-with-parent", "--unshare-all", "--share-net"] {
        args.push(OsString::from(option));
    }
    for dir in [
        "/usr", "/etc", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/libx32",
    ] {
        let source = Path::new(dir);
        if source.exists() {
            bubblewrap_push_bind(&mut args, "--ro-bind", source, source);
        }
    }
    if Path::new("/sys").exists() {
        bubblewrap_push_bind(&mut args, "--ro-bind", Path::new("/sys"), Path::new("/sys"));
    }
    args.push(OsString::from("--proc"));
    args.push(OsString::from("/proc"));
    bubblewrap_push_bind(
        &mut args,
        "--dev-bind",
        Path::new("/dev"),
        Path::new("/dev"),
    );
    args.push(OsString::from("--tmpfs"));
    args.push(OsString::from("/tmp"));
    if let Some(dir) = x11_dir {
        bubblewrap_push_bind(&mut args, "--bind", dir, dir);
    }
    if let Some(dir) = runtime_dir {
        bubblewrap_push_bind(&mut args, "--bind", dir, dir);
    }
    if let Some(file) = xauthority {
        bubblewrap_push_bind(&mut args, "--ro-bind", file, file);
    }
    for path in std::iter::once(program)
        .chain(std::iter::once(iwad_path))
        .chain(mod_paths.iter().map(PathBuf::as_path))
    {
        bubblewrap_push_bind(&mut args, "--ro-bind", path, path);
    }
    bubblewrap_push_bind(&mut args, "--bind", profile_dir, profile_dir);
    args.push(OsString::from("--chdir"));
    args.push(profile_dir.as_os_str().to_owned());
    for (key, value) in [
        ("HOME", sandbox_home.to_path_buf()),
        ("XDG_CONFIG_HOME", sandbox_home.join(".config")),
        ("XDG_CACHE_HOME", sandbox_home.join(".cache")),
        ("XDG_DATA_HOME", sandbox_home.join(".local").join("share")),
    ] {
        args.push(OsString::from("--setenv"));
        args.push(OsString::from(key));
        args.push(value.into_os_string());
    }
    args.push(OsString::from("--"));
    args.push(program.as_os_str().to_owned());
    args.extend(inner_args.iter().cloned());
    args
}

/// Extra `+cvar value` launch arguments that keep UZDoom's SDL window aligned
/// with the display (the Wayland fractional-scaling cut-off fix).
///
/// Disabled entirely when the global compatibility toggle is off.
///
/// * An explicit Resolution always produces `win_w`/`win_h` (windowed size and
///   fullscreen initial window size) so the SDL window matches the chosen size.
/// * With fullscreen on and a detected display (single monitor, or the
///   focused/primary monitor on a multi-monitor setup), the window position is
///   pinned to that display's top-left origin (`x`/`y`).
/// * With fullscreen on, no explicit resolution, and a detected display, the
///   window is sized to that display. A fresh config (no resolution keys yet)
///   also gets the native display resolution instead of UZDoom's 640x480
///   fallback.
/// * When no display can be detected, there are no automatic size/position
///   overrides; an explicit resolution still sets the window size.
fn window_fix_args(
    merged: &GameSettings,
    fix_enabled: bool,
    fullscreen: bool,
    ini_has_resolution: bool,
    display: Option<DetectedDisplay>,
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
            && let Some(display) = display
        {
            if !ini_has_resolution {
                push("vid_defwidth", display.width.to_string());
                push("vid_defheight", display.height.to_string());
            }
            push("win_w", display.width.to_string());
            push("win_h", display.height.to_string());
        }
        if let Some(display) = display {
            // Pin the window to the chosen display's origin (0,0 for a single
            // display; the focused/primary monitor's offset on multi-monitor
            // setups); this also overrides stale coordinates saved by older
            // windowed sessions.
            push("win_x", display.x.to_string());
            push("win_y", display.y.to_string());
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

/// How a display was picked when more than one active display exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplaySelection {
    /// Only one active display was found.
    Single,
    /// The compositor reported a focused output (Hyprland / sway).
    Focused,
    /// The output marked primary (sway / XRandR).
    Primary,
    /// The first active output positioned at (0, 0).
    Origin,
    /// No focus/primary/origin hint was available; the first active output.
    First,
    /// The user selected this display through the monitor setting.
    Selected,
}

impl DisplaySelection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "single display",
            Self::Focused => "focused display",
            Self::Primary => "primary display",
            Self::Origin => "display at (0, 0)",
            Self::First => "first display",
            Self::Selected => "selected display",
        }
    }
}

/// One monitor discovered by WADlock. `adapter` is the value UZDoom expects
/// for `vid_adapter` on this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    pub adapter: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub focused: bool,
}

/// A display targeted by the Wayland fractional-scaling window fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectedDisplay {
    /// Top-left position in the compositor layout; (0, 0) for a single display.
    pub x: i32,
    pub y: i32,
    /// Display resolution in pixels (the mode size where available).
    pub width: u32,
    pub height: u32,
    /// Number of active/connected displays found.
    pub count: usize,
    /// Why this display was selected.
    pub selection: DisplaySelection,
}

struct DisplayCache {
    inner: std::sync::RwLock<Option<Vec<DisplayInfo>>>,
}

impl DisplayCache {
    const fn new() -> Self {
        Self {
            inner: std::sync::RwLock::new(None),
        }
    }

    fn get_or_detect(&self, detect: impl FnOnce() -> Vec<DisplayInfo>) -> Vec<DisplayInfo> {
        if let Ok(cache) = self.inner.read()
            && let Some(displays) = cache.as_ref()
        {
            return displays.clone();
        }
        let displays = detect();
        if let Ok(mut cache) = self.inner.write() {
            *cache = Some(displays.clone());
        }
        displays
    }

    fn refresh(&self, detect: impl FnOnce() -> Vec<DisplayInfo>) -> Vec<DisplayInfo> {
        let displays = detect();
        if let Ok(mut cache) = self.inner.write() {
            *cache = Some(displays.clone());
        }
        displays
    }
}

static DISPLAY_CACHE: DisplayCache = DisplayCache::new();

/// Enumerate all active monitors for WADlock's monitor picker and for
/// `vid_adapter` selection. Linux queries local compositor tools; Windows
/// uses `EnumDisplayMonitors`. Cached until [`refresh_displays`] is called.
pub fn detect_displays() -> Vec<DisplayInfo> {
    DISPLAY_CACHE.get_or_detect(crate::platform::launch::detect_displays)
}

/// Re-run display detection immediately (for hot-plugging monitors or
/// docking/undocking) and replace the cached monitor list.
pub fn refresh_displays() -> Vec<DisplayInfo> {
    DISPLAY_CACHE.refresh(crate::platform::launch::detect_displays)
}

fn choose_detected_display(displays: &[DisplayInfo]) -> Option<DetectedDisplay> {
    let count = displays.len();
    if count == 0 {
        return None;
    }
    let (chosen, selection) = if count == 1 {
        (&displays[0], DisplaySelection::Single)
    } else if let Some(display) = displays.iter().find(|display| display.focused) {
        (display, DisplaySelection::Focused)
    } else if let Some(display) = displays.iter().find(|display| display.primary) {
        (display, DisplaySelection::Primary)
    } else if let Some(display) = displays
        .iter()
        .find(|display| display.x == 0 && display.y == 0)
    {
        (display, DisplaySelection::Origin)
    } else {
        (&displays[0], DisplaySelection::First)
    };
    Some(DetectedDisplay {
        x: chosen.x,
        y: chosen.y,
        width: chosen.width,
        height: chosen.height,
        count,
        selection,
    })
}

/// Detect the display used for the fullscreen window-size fix and shown in
/// Global settings. On multi-monitor setups it picks the focused/primary
/// display, falling back to the display at (0, 0) or the first active one.
pub fn detect_display() -> Option<DetectedDisplay> {
    choose_detected_display(&detect_displays())
}

/// Resolve a chosen UZDoom adapter number to its detected display geometry.
pub fn detect_display_for_adapter(adapter: u32) -> Option<DetectedDisplay> {
    let displays = detect_displays();
    let chosen = displays.iter().find(|display| display.adapter == adapter)?;
    Some(DetectedDisplay {
        x: chosen.x,
        y: chosen.y,
        width: chosen.width,
        height: chosen.height,
        count: displays.len(),
        selection: if displays.len() == 1 {
            DisplaySelection::Single
        } else {
            DisplaySelection::Selected
        },
    })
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
            bail!("Extra arguments can't contain NUL bytes.");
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
        .with_context(|| format!("Couldn't open the log file {}", plan.log_path.display()))?;
    writeln!(
        log,
        "\n[{}] launch profile={} engine={:?}",
        now_unix(),
        plan.profile_id,
        plan.engine_kind
    )?;
    writeln!(log, "$ {}", plan.display_command())?;
    log.flush().ok();

    let stdout = log.try_clone().context("Couldn't duplicate log handle")?;
    let stderr = log.try_clone().context("Couldn't duplicate log handle")?;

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
            "Couldn't start {} ({})",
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

    fn write_minimal_wad(path: &Path, header: &[u8; 4]) {
        let mut data = Vec::new();
        data.extend_from_slice(header);
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&12i32.to_le_bytes());
        fs::write(path, data).unwrap();
    }

    fn fake_engine(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
        // On Windows any existing file counts as executable; build_plan only
        // checks the path and the tests never spawn this placeholder engine.
        #[cfg(not(unix))]
        fs::write(path, b"").unwrap();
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
            standalone: false,
            source: IwadSource::Imported,
            version: None,
            size: 12,
            sha256: None,
            banner: None,
            icon: None,
            artwork_version: 0,
            added_at: 0,
        });
        let profile = Profile {
            id: "profile1".into(),
            title: "Test".into(),
            description: String::new(),
            iwad_id: Some("iwad1".into()),
            map_files: Vec::new(),
            mods: vec![
                ModEntry {
                    path: mod_path,
                    enabled: true,
                    kind: ModKind::Wad,
                    title: None,
                    sha256: None,
                    size: 12,
                    file_mtime: None,
                    file_ctime: None,
                    note: String::new(),

                    maps: Vec::new(),

                    map_family: Default::default(),

                    map_only: false,
                    map_scan_version: 1,
                    playlist_managed: false,
                },
                ModEntry {
                    path: deh_path,
                    enabled: true,
                    kind: ModKind::Dehacked,
                    title: None,
                    sha256: None,
                    size: 1,
                    file_mtime: None,
                    file_ctime: None,
                    note: String::new(),

                    maps: Vec::new(),

                    map_family: Default::default(),

                    map_only: false,
                    map_scan_version: 1,
                    playlist_managed: false,
                },
            ],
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
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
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
        let single = |width: u32, height: u32| DetectedDisplay {
            x: 0,
            y: 0,
            width,
            height,
            count: 1,
            selection: DisplaySelection::Single,
        };
        let explicit = GameSettings {
            width: Some(3840),
            height: Some(2160),
            ..Default::default()
        };
        assert_eq!(
            window_fix_args(&explicit, true, true, false, Some(single(3840, 2160))),
            vec![
                "+win_w", "3840", "+win_h", "2160", "+win_x", "0", "+win_y", "0"
            ]
        );
        // Windowed mode with an explicit resolution still sizes the window but
        // keeps its own position.
        assert_eq!(
            window_fix_args(&explicit, true, false, false, Some(single(3840, 2160))),
            vec!["+win_w", "3840", "+win_h", "2160"]
        );
        // Disabled globally: no window cvars at all.
        assert!(
            window_fix_args(&explicit, false, true, false, Some(single(3840, 2160))).is_empty()
        );
        // Undetectable display: size only, no position pinning.
        assert_eq!(
            window_fix_args(&explicit, true, true, false, None),
            vec!["+win_w", "3840", "+win_h", "2160"]
        );

        // Fullscreen without an explicit resolution on a single detected display:
        // a fresh config also gets the native internal resolution.
        let default = GameSettings::default();
        assert_eq!(
            window_fix_args(&default, true, true, false, Some(single(2560, 1440))),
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
            window_fix_args(&default, true, true, true, Some(single(2560, 1440))),
            vec![
                "+win_w", "2560", "+win_h", "1440", "+win_x", "0", "+win_y", "0"
            ]
        );
        // Multi-monitor setup: the focused/primary display's origin is used
        // for position and its mode size sizes a fullscreen window without an
        // explicit resolution.
        let second_monitor = DetectedDisplay {
            x: 2560,
            y: 0,
            width: 3840,
            height: 2160,
            count: 2,
            selection: DisplaySelection::Focused,
        };
        assert_eq!(
            window_fix_args(&default, true, true, false, Some(second_monitor)),
            vec![
                "+vid_defwidth",
                "3840",
                "+vid_defheight",
                "2160",
                "+win_w",
                "3840",
                "+win_h",
                "2160",
                "+win_x",
                "2560",
                "+win_y",
                "0",
            ]
        );
        assert_eq!(
            window_fix_args(&explicit, true, true, false, Some(second_monitor)),
            vec![
                "+win_w", "3840", "+win_h", "2160", "+win_x", "2560", "+win_y", "0"
            ]
        );
        let left_monitor = DetectedDisplay {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
            count: 2,
            selection: DisplaySelection::Focused,
        };
        // Windowed explicit resolution still does not pin position.
        assert_eq!(
            window_fix_args(&explicit, true, false, false, Some(left_monitor)),
            vec!["+win_w", "3840", "+win_h", "2160"]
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
        assert_eq!(plan.config_path, paths.profile_runtime_config(&profile.id));
        assert!(plan.config_path.exists());
        assert!(paths.profile_snapshot(&profile.id).exists());
        assert!(plan.saves_dir.is_dir());

        // SDL video driver override: Auto adds no env; Linux passes the chosen
        // driver through SDL_VIDEODRIVER and shows it in the launch preview.
        let mut state = state;
        state.sdl_video_driver = crate::model::SdlVideoDriver::Auto;
        let auto_plan = build_plan(&state, &profile, &paths).unwrap();
        assert!(!auto_plan.env.iter().any(|(k, _)| k == "SDL_VIDEODRIVER"));
        state.sdl_video_driver = crate::model::SdlVideoDriver::Wayland;
        let wayland_plan = build_plan(&state, &profile, &paths).unwrap();
        let wayland_env = wayland_plan
            .env
            .iter()
            .find(|(k, _)| k == "SDL_VIDEODRIVER")
            .map(|(_, v)| v.to_string_lossy().into_owned());
        #[cfg(target_os = "linux")]
        {
            assert_eq!(wayland_env.as_deref(), Some("wayland"));
            assert!(
                wayland_plan
                    .display_command()
                    .contains("SDL_VIDEODRIVER=wayland")
            );
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!(wayland_env, None);
        state.sdl_video_driver = crate::model::SdlVideoDriver::X11;
        let x11_plan = build_plan(&state, &profile, &paths).unwrap();
        let x11_env = x11_plan
            .env
            .iter()
            .find(|(k, _)| k == "SDL_VIDEODRIVER")
            .map(|(_, v)| v.to_string_lossy().into_owned());
        #[cfg(target_os = "linux")]
        assert_eq!(x11_env.as_deref(), Some("x11"));
        #[cfg(not(target_os = "linux"))]
        assert_eq!(x11_env, None);
    }

    fn write_test_map_wad(path: &Path, map: &str) {
        let mut data = Vec::new();
        data.extend_from_slice(b"PWAD");
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(&12i32.to_le_bytes());
        data.extend_from_slice(b"THINGS");
        let dir_offset = data.len() as i32;
        data[8..12].copy_from_slice(&dir_offset.to_le_bytes());
        for (name, offset, size) in [(map, 12i32, 0i32), ("THINGS", 12, 4)] {
            data.extend_from_slice(&offset.to_le_bytes());
            data.extend_from_slice(&size.to_le_bytes());
            let mut padded = [0u8; 8];
            padded[..name.len()].copy_from_slice(name.as_bytes());
            data.extend_from_slice(&padded);
        }
        fs::write(path, data).unwrap();
    }

    #[test]
    fn plan_uses_generated_playlist_campaign_wrapper_last() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        let map_path = dir.path().join("playlist_map.wad");
        write_test_map_wad(&map_path, "MAP01");
        state.map_playlists.push(crate::model::MapPlaylist {
            id: "pl1".into(),
            name: "Campaign".into(),
            description: String::new(),
            entries: vec![crate::model::MapPlaylistEntry {
                path: map_path.clone(),
                map: "MAP01".into(),
            }],
        });
        profile.launch.map = "MAP01".into();
        profile.launch.map_playlist_id = Some("pl1".into());
        profile.map_files.push(ModEntry {
            path: map_path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            maps: vec!["MAP01".into()],
            map_only: true,
            ..Default::default()
        });
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let campaign = plan.playlist_campaign.clone().unwrap();
        assert!(campaign.is_file());
        let args = args_strings(&plan);
        let mod_pos = args.iter().position(|a| a.ends_with("mod.wad")).unwrap();
        let map_pos = args
            .iter()
            .position(|a| a.ends_with("playlist_map.wad"))
            .unwrap();
        let wrapper_pos = args
            .iter()
            .position(|a| a == &campaign.to_string_lossy())
            .unwrap();
        assert!(mod_pos < map_pos && map_pos < wrapper_pos);
        let map_arg = args.iter().position(|a| a == "+map").unwrap();
        assert_eq!(args[map_arg + 1], "WLP00001");
        assert_eq!(plan.playlist_campaign, Some(campaign));
    }

    #[test]
    fn preview_plan_predicts_campaign_wrapper_without_building_it() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        let map_path = dir.path().join("playlist_map.wad");
        write_test_map_wad(&map_path, "MAP01");
        state.map_playlists.push(crate::model::MapPlaylist {
            id: "pl1".into(),
            name: "Campaign".into(),
            description: String::new(),
            entries: vec![crate::model::MapPlaylistEntry {
                path: map_path,
                map: "MAP01".into(),
            }],
        });
        profile.launch.map_playlist_id = Some("pl1".into());

        let preview = preview_plan(&state, &profile, &paths).unwrap();
        let campaign = preview.playlist_campaign.clone().unwrap();
        assert!(
            !campaign.exists(),
            "preview must not materialize the campaign wrapper"
        );
        let args = args_strings(&preview);
        assert!(args.iter().any(|a| a == &campaign.to_string_lossy()));
        let map_arg = args.iter().position(|a| a == "+map").unwrap();
        assert_eq!(args[map_arg + 1], "WLP00001");

        let plan = build_plan(&state, &profile, &paths).unwrap();
        assert!(campaign.is_file());
        assert_eq!(preview.display_command(), plan.display_command());
    }

    #[test]
    fn plan_loads_profile_map_files_after_visible_mods() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        let map_a = dir.path().join("map_a.wad");
        let map_b = dir.path().join("map_b.wad");
        write_minimal_wad(&map_a, b"PWAD");
        write_minimal_wad(&map_b, b"PWAD");
        profile.map_files.push(ModEntry {
            path: map_a.clone(),
            enabled: true,
            kind: ModKind::Wad,
            ..Default::default()
        });
        profile.map_files.push(ModEntry {
            path: map_b.clone(),
            enabled: false,
            kind: ModKind::Wad,
            ..Default::default()
        });
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let args = args_strings(&plan);
        let mod_pos = args.iter().position(|a| a.ends_with("mod.wad")).unwrap();
        let map_a_pos = args.iter().position(|a| a.ends_with("map_a.wad")).unwrap();
        let map_b_pos = args.iter().position(|a| a.ends_with("map_b.wad"));
        assert!(mod_pos < map_a_pos);
        assert!(map_b_pos.is_none(), "disabled map files are not loaded");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_window_fix_toggle_controls_window_cvars() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        profile.settings.width = Some(3840);
        profile.settings.height = Some(2160);
        state.wayland_window_fix = true;
        // Display detection varies by host (headless CI has no display), so
        // only assert position pinning when a display is detected.
        // `window_fix_args_covers_wayland_scaling_cases` covers both cases.
        let display_detected = detect_display().is_some();
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        assert!(args.contains(&"+vid_defwidth".to_string()));
        assert!(args.contains(&"+win_w".to_string()));
        assert!(args.contains(&"+win_h".to_string()));
        assert_eq!(args.contains(&"+win_x".to_string()), display_detected);
        assert_eq!(args.contains(&"+win_y".to_string()), display_detected);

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

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn wayland_window_fix_is_ignored_outside_linux() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        profile.settings.width = Some(3840);
        profile.settings.height = Some(2160);
        state.wayland_window_fix = true;
        let args = args_strings(&build_plan(&state, &profile, &paths).unwrap());
        // The explicit internal resolution is still sent, but the Linux-only
        // Wayland window geometry overrides are not.
        assert!(args.contains(&"+vid_defwidth".to_string()));
        assert!(args.contains(&"+vid_defheight".to_string()));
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
    fn layered_runtime_config_uses_vanilla_global_profile_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        state
            .global_settings
            .overrides
            .insert("fov".into(), "100".into());
        profile
            .settings
            .overrides
            .insert("fov".into(), "110".into());
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let runtime = fs::read_to_string(&plan.config_path).unwrap();
        let values = sync::effective_values(&runtime, "doom");
        // Profile override beats Global default.
        assert_eq!(values.get("fov").map(String::as_str), Some("110"));
        // Other Global values are present in the materialized config too.
        assert_eq!(
            values.get("snd_musicvolume").map(String::as_str),
            Some("0.4")
        );
        // The runtime file is per-profile, not the shared legacy global.ini.
        assert_ne!(plan.config_path, paths.global_config);
        assert_eq!(plan.config_path, paths.profile_runtime_config(&profile.id));
        let args = args_strings(&plan);
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "110");

        // Without a profile override the Global default applies over vanilla.
        profile.settings.overrides.remove("fov");
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let runtime = fs::read_to_string(&plan.config_path).unwrap();
        let values = sync::effective_values(&runtime, "doom");
        assert_eq!(values.get("fov").map(String::as_str), Some("100"));
    }

    #[test]
    fn in_game_changes_are_extracted_into_profile_settings_after_save() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, mut state, mut profile) = state_with_profile(dir.path());
        state
            .global_settings
            .overrides
            .insert("fov".into(), "100".into());
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let runtime_path = plan.config_path.clone();
        let original = fs::read_to_string(&runtime_path).unwrap();
        let edited = original.replace("fov=100", "fov=120");
        assert_ne!(original, edited, "global fov must be materialized");
        fs::write(&runtime_path, edited).unwrap();

        assert!(sync::extract_profile_changes(&mut profile, &paths).unwrap());
        assert_eq!(
            profile.settings.overrides.get("fov").map(String::as_str),
            Some("120")
        );
        assert!(profile.ingame_cvars.contains("fov"));

        // Next launch uses the extracted profile value over Global.
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let bytes = fs::read_to_string(&plan.config_path).unwrap();
        let values = sync::effective_values(&bytes, "doom");
        assert_eq!(values.get("fov").map(String::as_str), Some("120"));
        let args = args_strings(&plan);
        let fov = args.iter().position(|a| a == "+fov").unwrap();
        assert_eq!(args[fov + 1], "120");

        // Changing the game value back to the Global baseline removes the
        // profile override instead of freezing the old value.
        let after = bytes.replace("fov=120", "fov=100");
        assert_ne!(bytes, after);
        fs::write(&plan.config_path, after).unwrap();
        assert!(sync::extract_profile_changes(&mut profile, &paths).unwrap());
        assert!(!profile.settings.overrides.contains_key("fov"));
        assert!(!profile.ingame_cvars.contains("fov"));
    }

    #[test]
    fn profiles_use_layered_runtime_config_without_global_inheritance() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, state, mut profile) = state_with_profile(dir.path());
        profile.inherit_global_settings = false;

        let plan = build_plan(&state, &profile, &paths).unwrap();
        assert_eq!(plan.config_path, paths.profile_runtime_config(&profile.id));
        assert!(plan.config_path.exists());
        let bytes = fs::read_to_string(&plan.config_path).unwrap();
        // Vanilla baseline is present (for example default FOV 90) and the
        // profile's own vsync override is materialized.
        let values = sync::effective_values(&bytes, "doom");
        assert_eq!(values.get("fov").map(String::as_str), Some("90"));
        assert_eq!(values.get("vid_vsync").map(String::as_str), Some("true"));
        let args = args_strings(&plan);
        // Global fullscreen/maxfps/volume overrides are ignored when this
        // profile does not inherit Global defaults.
        assert!(!args.contains(&"+vid_fullscreen".to_string()));
        assert!(!args.contains(&"+vid_maxfps".to_string()));
        assert!(!args.contains(&"+snd_musicvolume".to_string()));
        assert!(args.contains(&"+vid_vsync".to_string()));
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
    #[test]
    fn display_cache_can_be_refreshed_without_restart() {
        let display = |name: &str| DisplayInfo {
            adapter: 0,
            name: name.to_string(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            primary: true,
            focused: true,
        };
        let cache = DisplayCache::new();
        let mut calls = 0;
        let first = cache.get_or_detect(|| {
            calls += 1;
            vec![display("First")]
        });
        assert_eq!(calls, 1);
        assert_eq!(first[0].name, "First");
        let cached = cache.get_or_detect(|| {
            calls += 1;
            vec![display("Second")]
        });
        assert_eq!(calls, 1);
        assert_eq!(cached[0].name, "First");
        let refreshed = cache.refresh(|| {
            calls += 1;
            vec![display("Second")]
        });
        assert_eq!(calls, 2);
        assert_eq!(refreshed[0].name, "Second");
        let after = cache.get_or_detect(|| {
            calls += 1;
            vec![display("Third")]
        });
        assert_eq!(calls, 2);
        assert_eq!(after[0].name, "Second");
    }
    #[test]
    fn bubblewrap_args_bind_only_needed_paths_and_profile_writable() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profiles/p1");
        let sandbox_home = profile.join("sandbox-home");
        let appimage = dir.path().join("UZDoom.AppImage");
        let iwad = dir.path().join("doom2.wad");
        let mod_file = dir.path().join("mod.pk3");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(&appimage, b"appimage").unwrap();
        std::fs::write(&iwad, b"iwad").unwrap();
        std::fs::write(&mod_file, b"mod").unwrap();
        let runtime = dir.path().join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let inner = vec![OsString::from("-iwad"), OsString::from("x.wad")];
        let args = bubblewrap_args(BubblewrapLaunch {
            program: &appimage,
            inner_args: &inner,
            profile_dir: &profile,
            sandbox_home: &sandbox_home,
            iwad_path: &iwad,
            mod_paths: std::slice::from_ref(&mod_file),
            runtime_dir: Some(&runtime),
            x11_dir: None,
            xauthority: None,
        });
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(text.contains(&"--unshare-all".to_string()));
        assert!(text.contains(&"--share-net".to_string()));
        assert!(text.contains(&"--ro-bind".to_string()));
        assert!(text.contains(&appimage.to_string_lossy().into_owned()));
        assert!(text.contains(&iwad.to_string_lossy().into_owned()));
        assert!(text.contains(&mod_file.to_string_lossy().into_owned()));
        assert!(text.contains(&"--bind".to_string()));
        assert!(text.contains(&profile.to_string_lossy().into_owned()));
        assert!(text.contains(&runtime.to_string_lossy().into_owned()));
        assert!(
            text.windows(2)
                .any(|pair| pair == ["--chdir", &profile.to_string_lossy()])
        );
        assert!(text.windows(3).any(|triple| {
            triple[0] == "--setenv"
                && triple[1] == "HOME"
                && triple[2] == sandbox_home.to_string_lossy()
        }));
        let separator = text.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(text[separator + 1], appimage.to_string_lossy());
        assert_eq!(
            &text[separator + 2..],
            &["-iwad".to_string(), "x.wad".to_string()]
        );
        assert_eq!(text.last().map(String::as_str), Some("x.wad"));
    }

    #[test]
    fn build_plan_launches_standalone_ipk3_as_iwad_and_rejects_it_as_mod() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (paths, mut state, mut profile) = state_with_profile(root);
        let ipk3_path = root.join("standalone.ipk3");
        let file = fs::File::create(&ipk3_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("iwadinfo.txt", options).unwrap();
        writer
            .write_all(b"IWad { Name = \"Standalone\" AutoName = \"Standalone\" Game = \"Doom\" }")
            .unwrap();
        writer.finish().unwrap();
        let iwad_path = root.join("standalone-iwad.ipk3");
        fs::copy(&ipk3_path, &iwad_path).unwrap();
        state.iwads.push(Iwad {
            id: "standalone1".into(),
            name: "Standalone".into(),
            path: iwad_path,
            game: crate::model::GameFamily::Doom2,
            standalone: true,
            source: IwadSource::Imported,
            version: None,
            size: fs::metadata(&ipk3_path).unwrap().len(),
            sha256: None,
            banner: None,
            icon: None,
            artwork_version: 0,
            added_at: 0,
        });
        profile.iwad_id = Some("standalone1".into());
        profile.mods.clear();
        let plan = build_plan(&state, &profile, &paths).unwrap();
        let args: Vec<String> = plan
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let iwad_pos = args.iter().position(|arg| arg == "-iwad").unwrap();
        assert_eq!(
            fs::canonicalize(&args[iwad_pos + 1]).unwrap(),
            fs::canonicalize(root.join("standalone-iwad.ipk3")).unwrap()
        );
        assert!(!args.iter().any(|arg| arg == "-file"));

        profile.mods.push(ModEntry {
            path: ipk3_path,
            enabled: true,
            kind: ModKind::Archive,
            ..Default::default()
        });
        let err = build_plan(&state, &profile, &paths)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("standalone game IWAD"),
            "unexpected error: {err}"
        );
    }
}
