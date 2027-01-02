#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

//! WADlock — a native game library and launcher for UZDoom.
//!
//! `wadlock` opens the library GUI. `.desktop` shortcuts created by WADlock
//! call `wadlock --launch <profile-id>`, which builds the launch plan headlessly
//! and starts UZDoom without opening a window. `--profile <id>` opens the GUI
//! focused on a profile (used by the shortcut's "Configure" action).

mod app;
mod dialogs;
mod discord;
mod gamepad;
mod images;
mod jobs;
mod keylayout;
mod options;
mod screenshots;
mod theme;
mod views;
mod watcher;
mod widgets;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use eframe::egui;
use wadlock_core::launch;
use wadlock_core::library;
use wadlock_core::paths::AppPaths;
use wadlock_core::state;
use wadlock_core::updater;
use wadlock_core::util;

use crate::app::WadlockApp;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let startup_started = std::time::Instant::now();
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(code) = try_run_update_helper(&raw_args) {
        return code;
    }
    let args: Vec<String> = raw_args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    let mut launch_id: Option<String> = None;
    let mut profile_id: Option<String> = None;
    let mut screenshot_scene: Option<&'static screenshots::ScreenshotScene> = None;
    let mut show_version = false;
    let mut show_help = false;
    let mut delete_all_data = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--screenshot" {
            let Some(value) = args.get(i + 1) else {
                eprintln!(
                    "WADlock: --screenshot needs a scene name ({}).",
                    screenshots::scene_names()
                );
                return ExitCode::from(2);
            };
            let Some(scene) = screenshots::find(value) else {
                eprintln!(
                    "WADlock: unknown screenshot scene '{value}'. Available: {}",
                    screenshots::scene_names()
                );
                return ExitCode::from(2);
            };
            screenshot_scene = Some(scene);
            i += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--screenshot=") {
            let Some(scene) = screenshots::find(value) else {
                eprintln!(
                    "WADlock: unknown screenshot scene '{value}'. Available: {}",
                    screenshots::scene_names()
                );
                return ExitCode::from(2);
            };
            screenshot_scene = Some(scene);
            i += 1;
            continue;
        }
        if arg == "--launch" || arg == "--profile" {
            let Some(value) = args.get(i + 1) else {
                eprintln!("WADlock: {arg} needs a profile id.");
                return ExitCode::from(2);
            };
            if arg == "--launch" {
                launch_id = Some(value.clone());
            } else {
                profile_id = Some(value.clone());
            }
            i += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--launch=") {
            launch_id = Some(value.to_string());
            i += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--profile=") {
            profile_id = Some(value.to_string());
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--version" | "-V" => show_version = true,
            "--help" | "-h" => show_help = true,
            "--delete-all-data" => delete_all_data = true,
            other => {
                eprintln!("WADlock: unknown argument '{other}'. Try `wadlock --help`.");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    if show_version {
        println!("wadlock {VERSION}");
        return ExitCode::SUCCESS;
    }
    if show_help {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }

    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .try_init();

    let paths = match AppPaths::discover() {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("WADlock: {err:#}");
            return ExitCode::FAILURE;
        }
    };

    if delete_all_data {
        return delete_all_wadlock_data_cli(&paths);
    }

    if let Some(id) = launch_id {
        return ExitCode::from(headless_launch(&paths, &id));
    }

    let _gui_lock = match GuiLock::acquire(&paths) {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!("WADlock: {err}");
            let _ = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("WADlock is already open")
                .set_description(err)
                .show();
            return ExitCode::SUCCESS;
        }
    };

    let load_started = std::time::Instant::now();
    let mut loaded = match state::load_state(&paths) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("WADlock: {err:#}");
            let _ = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("WADlock couldn't open the library")
                .set_description(format!("{err:#}"))
                .show();
            return ExitCode::FAILURE;
        }
    };
    util::log_timing("startup load state", load_started);
    if library::reconcile_unfinished_play_sessions(
        &mut loaded.state,
        util::now_unix(),
        util::process_is_alive,
    ) && let Err(err) = state::save_state(&paths, &mut loaded.state)
    {
        eprintln!("WADlock: could not save recovered playtime: {err:#}");
    }
    util::log_timing("startup before window", startup_started);

    match run_gui(paths, loaded, profile_id, screenshot_scene) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("WADlock: {err:#}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateHelperCommand {
    Zip {
        staging: PathBuf,
        target_dir: PathBuf,
        version: String,
        parent_pid: u32,
    },
    Msi {
        msi: PathBuf,
        target_dir: PathBuf,
        parent_pid: u32,
    },
    WaitAndRelaunch {
        parent_pid: u32,
    },
}

fn parse_update_helper_args(args: &[OsString]) -> Result<Option<UpdateHelperCommand>, String> {
    let Some(mode) = args.first().and_then(|arg| arg.to_str()) else {
        return Ok(None);
    };
    let parse_pid = |value: &OsString| {
        value
            .to_string_lossy()
            .parse::<u32>()
            .map_err(|_| "The update helper process id isn't valid.".to_string())
    };
    match mode {
        "--apply-update-zip" => {
            if args.len() != 5 {
                return Err(
                    "The zip update helper needs staging, target, version and pid arguments."
                        .into(),
                );
            }
            Ok(Some(UpdateHelperCommand::Zip {
                staging: PathBuf::from(&args[1]),
                target_dir: PathBuf::from(&args[2]),
                version: args[3].to_string_lossy().into_owned(),
                parent_pid: parse_pid(&args[4])?,
            }))
        }
        "--apply-update-msi" => {
            if args.len() != 4 {
                return Err("The MSI update helper needs msi, target and pid arguments.".into());
            }
            Ok(Some(UpdateHelperCommand::Msi {
                msi: PathBuf::from(&args[1]),
                target_dir: PathBuf::from(&args[2]),
                parent_pid: parse_pid(&args[3])?,
            }))
        }
        "--wait-and-relaunch" => {
            if args.len() != 2 {
                return Err("The restart helper needs one parent pid argument.".into());
            }
            Ok(Some(UpdateHelperCommand::WaitAndRelaunch {
                parent_pid: parse_pid(&args[1])?,
            }))
        }
        _ => Ok(None),
    }
}

/// Hidden headless entry point used by uninstallers after the user opts in to
/// deleting all WADlock data. Never acquires the GUI lock or opens a window.
fn delete_all_wadlock_data_cli(paths: &AppPaths) -> ExitCode {
    let profiles = state::load_state(paths)
        .map(|loaded| loaded.state.profiles)
        .unwrap_or_default();
    match wadlock_core::cleanup::delete_all_data(paths, &profiles) {
        Ok(summary) => {
            println!(
                "Deleted all WADlock data ({} data folder{}, {} profile shortcut{}).",
                summary.removed_roots.len(),
                if summary.removed_roots.len() == 1 {
                    ""
                } else {
                    "s"
                },
                summary.removed_shortcuts,
                if summary.removed_shortcuts == 1 {
                    ""
                } else {
                    "s"
                },
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("WADlock couldn't delete all data: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Hidden helper entry point used after WADlock closes for Windows zip/MSI
/// updates. It never acquires the GUI lock or touches library state.
fn try_run_update_helper(args: &[OsString]) -> Option<ExitCode> {
    match parse_update_helper_args(args) {
        Ok(None) => None,
        Ok(Some(command)) => {
            let result = match command {
                UpdateHelperCommand::Zip {
                    staging,
                    target_dir,
                    version,
                    parent_pid,
                } => updater::run_zip_update_helper(&staging, &target_dir, &version, parent_pid),
                UpdateHelperCommand::Msi {
                    msi,
                    target_dir,
                    parent_pid,
                } => updater::run_msi_update_helper(&msi, &target_dir, parent_pid),
                UpdateHelperCommand::WaitAndRelaunch { parent_pid } => {
                    updater::restart_after_update_helper(parent_pid)
                }
            };
            Some(match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    let body = format!(
                        "WADlock couldn't finish installing or restarting after the update:\n\n{err:#}\n\nStart WADlock again from your app launcher, or download the latest release from https://github.com/joschariedl/wadlock/releases and install it manually. Your library, profiles, saves and settings were not touched."
                    );
                    util::notify_failure("WADlock update failed", &body);
                    eprintln!("WADlock update failed: {err:#}");
                    ExitCode::FAILURE
                }
            })
        }
        Err(err) => {
            eprintln!("WADlock: {err}");
            Some(ExitCode::from(2))
        }
    }
}

/// Single-instance guard for the GUI (headless `--launch` is never blocked).
/// The lock holds the GUI process id; a stale lock from a crashed process is
/// detected via `/proc/<pid>` on Linux or `OpenProcess` on Windows and replaced.
struct GuiLock {
    path: PathBuf,
}

impl GuiLock {
    fn acquire(paths: &AppPaths) -> Result<Self, String> {
        let path = paths.config_dir.join("gui.lock");
        if let Err(err) = std::fs::create_dir_all(&paths.config_dir) {
            return Err(format!(
                "Couldn't create the config folder {}: {err}",
                paths.config_dir.display()
            ));
        }
        for attempt in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    return Ok(Self { path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let pid = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok());
                    if let Some(pid) = pid
                        && util::process_is_alive(pid)
                    {
                        return Err(format!(
                            "WADlock is already running (process {pid}). Switch to that window or close it first."
                        ));
                    }
                    let _ = std::fs::remove_file(&path);
                    if attempt == 1 {
                        return Err("Couldn't lock the WADlock config folder.".to_string());
                    }
                }
                Err(err) => {
                    return Err(format!(
                        "Couldn't create the lock file {}: {err}",
                        path.display()
                    ));
                }
            }
        }
        Err("Couldn't lock the WADlock config folder.".to_string())
    }
}

impl Drop for GuiLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Eframe stores native window settings under the `"window"` key in its RON
/// key-value file. Only treat the file as restoreable when a normal geometry
/// was actually written; otherwise center the window like a fresh run.
fn has_saved_window_geometry(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|contents| {
        contents.contains("\"window\"") && contents.contains("normal_geometry")
    })
}

fn run_gui(
    paths: AppPaths,
    loaded: state::LoadedState,
    initial_profile: Option<String>,
    screenshot_scene: Option<&'static screenshots::ScreenshotScene>,
) -> eframe::Result<()> {
    // Window icon: the same pixel-W mark that install.sh puts in the
    // application menu and icon theme.
    let icon_image = image::load_from_memory(include_bytes!("../../../assets/wadlock.png"))
        .expect("bundled wadlock.png is a valid PNG")
        .to_rgba8();
    let (icon_w, icon_h) = icon_image.dimensions();
    let icon = egui::IconData {
        rgba: icon_image.into_raw(),
        width: icon_w,
        height: icon_h,
    };

    let renderer = {
        #[cfg(windows)]
        {
            eframe::Renderer::Wgpu
        }
        #[cfg(not(windows))]
        {
            eframe::Renderer::Glow
        }
    };
    // Persist the native window geometry (including its monitor, physical
    // position and maximized state) through eframe's storage so Windows and
    // mixed-DPI multi-monitor setups reopen exactly where they last were.
    // Centering is only for the very first run or documentation captures;
    // eframe re-centres unconditionally when `centered` is true, which would
    // override a restored position.
    let persistence_path = paths.config_dir.join("window.ron");
    let has_saved_window = has_saved_window_geometry(&persistence_path);
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WADlock")
            .with_app_id("wadlock")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1060.0, 680.0])
            .with_icon(Arc::new(icon)),
        renderer,
        centered: screenshot_scene.is_some() || !has_saved_window,
        persist_window: true,
        persistence_path: Some(persistence_path),
        ..Default::default()
    };
    #[cfg(windows)]
    let native_options = configure_windows_wgpu(native_options);

    eframe::run_native(
        "WADlock",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(WadlockApp::new(
                cc,
                paths,
                loaded,
                initial_profile,
                screenshot_scene,
            )) as Box<dyn eframe::App>)
        }),
    )
}

/// Winit registers all mice and keyboards for Raw Input on Windows with its
/// default `DeviceEvents::WhenFocused`. While WADlock has keyboard focus that
/// delivers every 1-2 kHz gaming-mouse report as a separate `WM_INPUT`
/// message — even when the pointer is over another app or a Windows UI
/// element — starving the UI thread and making the cursor stutter. Egui gets
/// pointer movement from normal window messages, so take the raw registration
/// back once the event loop has been created (the same thing winit's
/// `listen_device_events(DeviceEvents::Never)` does).
#[cfg(target_os = "windows")]
fn disable_windows_raw_input() {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HID_USAGE_GENERIC_KEYBOARD, HID_USAGE_GENERIC_MOUSE, HID_USAGE_PAGE_GENERIC,
    };
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};

    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        },
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        },
    ];
    // SAFETY: the pointer and count describe the stack array above, and
    // `RIDEV_REMOVE` requires a null target window handle.
    let removed = unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
        )
    };
    if removed == 0 {
        eprintln!("WADlock: couldn't disable Windows raw input registration.");
    }
}

/// Force the Windows wgpu backend to Direct3D 12 and use the low-latency
/// swapchain preset for this mostly-2D egui UI.
#[cfg(windows)]
fn configure_windows_wgpu(mut options: eframe::NativeOptions) -> eframe::NativeOptions {
    options.wgpu_options.surface = eframe::SurfaceConfig::LOW_LATENCY;
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }
    options
}

/// Headless mode used by desktop shortcuts: load state, build the plan and
/// spawn UZDoom. Errors are printed and also surfaced as a desktop
/// notification, because a shortcut launch has no terminal attached.
fn headless_launch(paths: &AppPaths, id: &str) -> u8 {
    let fail = |summary: &str, body: String| -> u8 {
        eprintln!("WADlock: {body}");
        util::notify_failure(summary, &body);
        1
    };

    let mut loaded = match state::load_state(paths) {
        Ok(loaded) => loaded,
        Err(err) => return fail("WADlock couldn't launch the game", format!("{err:#}")),
    };
    if library::reconcile_unfinished_play_sessions(
        &mut loaded.state,
        util::now_unix(),
        util::process_is_alive,
    ) && let Err(err) = state::save_state(paths, &mut loaded.state)
    {
        eprintln!("WADlock: could not save recovered playtime: {err:#}");
    }
    if loaded.state.profile(id).is_none() {
        return fail(
            "WADlock couldn't launch the game",
            "This shortcut points to a profile that is no longer in your library. Open WADlock and recreate the shortcut from the profile's Launch & desktop tab.".to_string(),
        );
    }
    // Same in-game sync the GUI performs before opening/launching a profile.
    let mut synced = false;
    for profile in &mut loaded.state.profiles {
        match wadlock_core::sync::extract_profile_changes(profile, paths) {
            Ok(true) => {
                profile.touch();
                synced = true;
            }
            Ok(false) => {}
            Err(err) => eprintln!(
                "WADlock: could not sync runtime config for {}: {err:#}",
                profile.title
            ),
        }
    }
    if synced && let Err(err) = state::save_state(paths, &mut loaded.state) {
        eprintln!("WADlock: could not save synced in-game changes: {err:#}");
    }
    let Some(profile) = loaded.state.profile(id).cloned() else {
        return fail(
            "WADlock couldn't launch the game",
            "The selected profile disappeared while preparing the launch.".to_string(),
        );
    };
    let discord_game = profile
        .iwad_id
        .as_deref()
        .and_then(|iwad_id| loaded.state.iwad(iwad_id))
        .map(|iwad| iwad.name.clone());
    let plan = match launch::build_plan(&loaded.state, &profile, paths) {
        Ok(plan) => plan,
        Err(err) => {
            return fail(
                &format!("Couldn't launch {}", profile.title),
                format!("{err:#}"),
            );
        }
    };
    match launch::spawn_plan(&plan) {
        Ok(mut child) => {
            let mut discord = loaded
                .state
                .ui
                .discord_presence
                .then(discord::DiscordPresence::start);
            if let Some(presence) = &discord {
                presence.set(discord::DiscordActivity::playing(
                    &profile.title,
                    discord_game.as_deref(),
                ));
            }
            let started = std::time::Instant::now();
            if let Some(profile) = loaded.state.profile_mut(id) {
                library::record_play_start(profile, util::now_unix());
            }
            if let Err(err) = state::save_state(paths, &mut loaded.state) {
                eprintln!("WADlock: could not save launch state: {err:#}");
            }
            let wait_result = child.wait();
            if let Some(mut presence) = discord.take() {
                presence.shutdown();
            }
            let secs = started.elapsed().as_secs();
            match state::load_state(paths) {
                Ok(mut latest) => {
                    let changed = latest
                        .state
                        .profile_mut(id)
                        .is_some_and(|profile| library::record_playtime(profile, secs));
                    if changed && let Err(err) = state::save_state(paths, &mut latest.state) {
                        eprintln!("WADlock: could not save playtime: {err:#}");
                    }
                }
                Err(err) => eprintln!("WADlock: could not record playtime: {err:#}"),
            }
            match wait_result {
                Ok(_) => 0,
                Err(err) => fail(
                    &format!("{} ended unexpectedly", profile.title),
                    format!("Couldn't wait for the game process: {err:#}"),
                ),
            }
        }
        Err(err) => fail(
            &format!("Couldn't launch {}", profile.title),
            format!("{err:#}"),
        ),
    }
}

const HELP: &str = "\
WADlock — a native game library and launcher for UZDoom

Usage:
  wadlock                    Open the library
  wadlock --profile <ID>     Open the library focused on one profile
  wadlock --launch <ID>      Launch a profile without opening a window
  wadlock --screenshot <S>   Open a documentation screenshot scene (for automation)
  wadlock --delete-all-data  Permanently delete all WADlock data on this PC
  wadlock --version          Print the version
  wadlock --help             Show this help

Shortcuts created by WADlock run it with `--launch <profile-id>`.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_lock_blocks_second_instance_and_recovers_stale_lock() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        let lock = GuiLock::acquire(&paths).unwrap();
        assert!(GuiLock::acquire(&paths).is_err());
        drop(lock);
        let lock = GuiLock::acquire(&paths).unwrap();
        drop(lock);
        std::fs::write(paths.config_dir.join("gui.lock"), "4294967295").unwrap();
        let recovered = GuiLock::acquire(&paths).unwrap();
        drop(recovered);
    }
    #[test]
    fn saved_window_geometry_detection_requires_normal_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.ron");
        assert!(!has_saved_window_geometry(&path));
        std::fs::write(&path, "{\n    \"other\": \"x\",\n}").unwrap();
        assert!(!has_saved_window_geometry(&path));
        std::fs::write(
            &path,
            "{\n    \"window\": \"(normal_geometry:(outer_position_pixels:Some((x:240.0,y:160.0)),scale_factor:1.0,inner_size_points:(x:1280.0,y:760.0)),fullscreen:false,maximized:false)\",\n}",
        )
        .unwrap();
        assert!(has_saved_window_geometry(&path));
    }

    #[test]
    fn update_helper_arguments_are_parsed_strictly() {
        let zip: Vec<OsString> = [
            "--apply-update-zip",
            "/tmp/staging",
            "/tmp/target",
            "0.2.0",
            "123",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parse_update_helper_args(&zip).unwrap(),
            Some(UpdateHelperCommand::Zip {
                staging: PathBuf::from("/tmp/staging"),
                target_dir: PathBuf::from("/tmp/target"),
                version: "0.2.0".into(),
                parent_pid: 123,
            })
        );
        let msi: Vec<OsString> = [
            "--apply-update-msi",
            "/tmp/WADlock.msi",
            "/tmp/target",
            "77",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parse_update_helper_args(&msi).unwrap(),
            Some(UpdateHelperCommand::Msi {
                msi: PathBuf::from("/tmp/WADlock.msi"),
                target_dir: PathBuf::from("/tmp/target"),
                parent_pid: 77,
            })
        );
        let relaunch: Vec<OsString> = ["--wait-and-relaunch", "99"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            parse_update_helper_args(&relaunch).unwrap(),
            Some(UpdateHelperCommand::WaitAndRelaunch { parent_pid: 99 })
        );
        assert!(parse_update_helper_args(&[OsString::from("--wait-and-relaunch")]).is_err());
        assert!(parse_update_helper_args(&[OsString::from("--apply-update-zip")]).is_err());
        let bad_pid: Vec<OsString> = [
            "--apply-update-msi",
            "/tmp/WADlock.msi",
            "/tmp/target",
            "not-a-pid",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert!(parse_update_helper_args(&bad_pid).is_err());
        assert_eq!(
            parse_update_helper_args(&[OsString::from("--version")]).unwrap(),
            None
        );
    }
}
