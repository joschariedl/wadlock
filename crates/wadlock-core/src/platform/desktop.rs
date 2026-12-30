//! Desktop shortcut installation for the current platform.
//!
//! Linux writes and validates freedesktop `.desktop` entries. Windows writes
//! Start Menu `.lnk` shortcuts through the Shell COM API with a generated
//! multi-size `.ico` icon.

use std::path::{Path, PathBuf};

use anyhow::Result;

#[cfg(target_os = "windows")]
use std::fs;

#[cfg(target_os = "windows")]
use anyhow::{Context, bail};

use crate::model::Profile;
use crate::paths::AppPaths;

#[cfg(target_os = "windows")]
use crate::desktop::desktop_file_name;
#[cfg(target_os = "windows")]
use crate::ico::write_shortcut_icon;
#[cfg(target_os = "windows")]
use crate::util::{ensure_dir, now_unix_nanos, truncate_chars, valid_id};

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use anyhow::{Context, bail};

#[cfg(target_os = "linux")]
use crate::desktop::{desktop_file_name, render_desktop_entry};
#[cfg(target_os = "linux")]
use crate::util::{atomic_write, ensure_dir};

/// Paths created by [`install_desktop_shortcuts`]. `desktop_folder` is only
/// populated on Windows when the profile opts into an additional Desktop
/// shortcut.
#[derive(Debug, Clone)]
pub struct InstalledDesktopShortcuts {
    pub primary: PathBuf,
    pub desktop_folder: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
pub fn install_desktop(
    profile: &Profile,
    exe: &Path,
    icon: &Path,
    paths: &AppPaths,
) -> Result<PathBuf> {
    if !exe.is_file() {
        bail!("WADlock executable not found at {}", exe.display());
    }
    if !icon.is_file() {
        bail!("Profile icon not found at {}", icon.display());
    }
    let exe = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let icon = fs::canonicalize(icon).unwrap_or_else(|_| icon.to_path_buf());

    ensure_dir(&paths.desktop_dir)?;
    let content = render_desktop_entry(profile, &exe, &icon)?;
    let target = paths.desktop_dir.join(desktop_file_name(profile));
    atomic_write(&target, content.as_bytes())?;

    if let Err(err) = validate_desktop_file(&target) {
        let _ = fs::remove_file(&target);
        return Err(err);
    }

    refresh_desktop_database(&paths.desktop_dir);
    Ok(target)
}

#[cfg(target_os = "linux")]
pub fn install_desktop_shortcuts(
    profile: &Profile,
    exe: &Path,
    icon: &Path,
    paths: &AppPaths,
) -> Result<InstalledDesktopShortcuts> {
    let primary = install_desktop(profile, exe, icon, paths)?;
    Ok(InstalledDesktopShortcuts {
        primary,
        desktop_folder: None,
    })
}

#[cfg(target_os = "linux")]
pub fn remove_desktop_folder_shortcut(
    _paths: &AppPaths,
    _profile_id: &str,
    _desktop_file: &Path,
) -> Result<bool> {
    Ok(false)
}

#[cfg(target_os = "windows")]
pub fn install_desktop(
    profile: &Profile,
    exe: &Path,
    icon: &Path,
    paths: &AppPaths,
) -> Result<PathBuf> {
    Ok(install_desktop_shortcuts(profile, exe, icon, paths)?.primary)
}

#[cfg(target_os = "windows")]
pub fn install_desktop_shortcuts(
    profile: &Profile,
    exe: &Path,
    icon: &Path,
    paths: &AppPaths,
) -> Result<InstalledDesktopShortcuts> {
    if !valid_id(&profile.id) {
        bail!("Profile id is unsafe for a shortcut.");
    }
    if profile.title.trim().is_empty() {
        bail!("Profile has no title.");
    }
    if !exe.is_file() {
        bail!("WADlock executable not found at {}", exe.display());
    }
    if !icon.is_file() {
        bail!("Profile icon not found at {}", icon.display());
    }
    let exe = shortcut_absolute_path(exe);
    let icon = shortcut_absolute_path(icon);

    ensure_dir(&paths.artwork_dir)?;
    let ico_path = paths
        .artwork_dir
        .join(format!("profile-{}-shortcut.ico", profile.id));
    write_shortcut_icon(&icon, &ico_path)?;
    let ico_path = shortcut_absolute_path(&ico_path);

    let primary = install_windows_shortcut_at(profile, &exe, &ico_path, &paths.desktop_dir)?;
    let mut desktop_folder = None;
    if profile.desktop.desktop_folder {
        match install_windows_shortcut_at(profile, &exe, &ico_path, &paths.desktop_folder_dir) {
            Ok(path) => desktop_folder = Some(path),
            Err(err) => {
                let _ = fs::remove_file(&primary);
                return Err(err);
            }
        }
    }
    Ok(InstalledDesktopShortcuts {
        primary,
        desktop_folder,
    })
}

#[cfg(target_os = "windows")]
fn install_windows_shortcut_at(
    profile: &Profile,
    exe: &Path,
    ico_path: &Path,
    target_dir: &Path,
) -> Result<PathBuf> {
    ensure_dir(target_dir)?;
    let target = target_dir.join(desktop_file_name(profile));
    let temp = target_dir.join(format!(
        "wadlock-{}-tmp-{}.lnk",
        profile.id,
        now_unix_nanos()
    ));
    let arguments = format!("--launch {}", profile.id);
    let description = shortcut_description(profile);
    let working_dir = exe.parent().map(Path::to_path_buf);

    if let Err(err) = write_windows_shortcut(
        &temp,
        exe,
        &arguments,
        working_dir.as_deref(),
        ico_path,
        &description,
    ) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    if target.exists()
        && let Err(err) = fs::remove_file(&target)
    {
        let _ = fs::remove_file(&temp);
        return Err(err)
            .with_context(|| format!("Couldn't replace the old shortcut {}", target.display()));
    }
    if let Err(err) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(err)
            .with_context(|| format!("Couldn't move shortcut into {}", target.display()));
    }
    Ok(target)
}

/// Absolute path without the `\\?\` verbatim prefix, so Explorer and the
/// Shell link object can display/use the target and icon across drive APIs.
#[cfg(target_os = "windows")]
fn shortcut_absolute_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let Some(text) = absolute.to_str() else {
        return absolute;
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        absolute
    }
}

#[cfg(target_os = "windows")]
fn shortcut_description(profile: &Profile) -> String {
    let line = profile
        .description
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().filter(|c| !c.is_control()).collect::<String>())
        .unwrap_or_default();
    if line.is_empty() {
        format!("Launch {} with UZDoom", profile.title.trim())
    } else {
        truncate_chars(&line, 260)
    }
}

#[cfg(target_os = "windows")]
struct ComGuard(bool);

#[cfg(target_os = "windows")]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances a successful CoInitializeEx on this thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(target_os = "windows")]
fn init_com() -> Result<ComGuard> {
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    // SAFETY: CoInitializeEx has no pointer arguments.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_ok() {
        Ok(ComGuard(true))
    } else if hr == RPC_E_CHANGED_MODE {
        // COM is already initialized on this thread with another apartment
        // model; ShellLink can still be created.
        Ok(ComGuard(false))
    } else {
        bail!(
            "Couldn't initialize COM for the shortcut: {}",
            windows::core::Error::from(hr)
        );
    }
}

#[cfg(target_os = "windows")]
fn wide_hstring(value: &std::ffi::OsStr) -> windows::core::HSTRING {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = value.encode_wide().collect();
    windows::core::HSTRING::from_wide(&wide)
}

#[cfg(target_os = "windows")]
fn write_windows_shortcut(
    lnk_path: &Path,
    exe: &Path,
    arguments: &str,
    working_dir: Option<&Path>,
    icon: &Path,
    description: &str,
) -> Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};

    let _guard = init_com()?;
    // SAFETY: COM is initialized above; interfaces are released before
    // returning and HSTRING buffers outlive each call.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(
            &ShellLink,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
        .context("Couldn't create the Windows shortcut object")?;
        link.SetPath(&wide_hstring(exe.as_os_str()))
            .context("Couldn't set the shortcut target")?;
        link.SetArguments(&HSTRING::from(arguments))
            .context("Couldn't set the shortcut arguments")?;
        link.SetDescription(&HSTRING::from(description))
            .context("Couldn't set the shortcut description")?;
        link.SetIconLocation(&wide_hstring(icon.as_os_str()), 0)
            .context("Couldn't set the shortcut icon")?;
        if let Some(dir) = working_dir {
            link.SetWorkingDirectory(&wide_hstring(dir.as_os_str()))
                .context("Couldn't set the shortcut working directory")?;
        }
        let persist: IPersistFile = link
            .cast()
            .context("Couldn't access the shortcut file writer")?;
        persist
            .Save(&wide_hstring(lnk_path.as_os_str()), true)
            .with_context(|| format!("Couldn't write shortcut {}", lnk_path.display()))?;
    }
    if !lnk_path.is_file() {
        bail!(
            "Windows didn't create the shortcut file {}.",
            lnk_path.display()
        );
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn wide_buffer_to_string(buffer: &[u16]) -> String {
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

/// Read a shortcut's target path and arguments through Shell COM so removal
/// can verify a `.lnk` really belongs to this WADlock profile before deleting it.
#[cfg(target_os = "windows")]
fn read_windows_shortcut_target_arguments(lnk_path: &Path) -> Result<(String, String)> {
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;

    // Reject non-shortcut files before handing them to the Shell parser: a
    // foreign file in a Desktop/Start Menu folder must never be treated as ours
    // (and malformed data should not reach the COM loader).
    let mut header = [0u8; 20];
    {
        use std::io::Read;
        let mut file = fs::File::open(lnk_path)
            .with_context(|| format!("Couldn't open shortcut {}", lnk_path.display()))?;
        file.read_exact(&mut header).with_context(|| {
            format!("Refusing to read non-shortcut file {}", lnk_path.display())
        })?;
    }
    const SHELL_LINK_HEADER: [u8; 20] = [
        0x4C, 0x00, 0x00, 0x00, // HeaderSize = 0x4C
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, // CLSID ShellLink
        0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
    ];
    if header != SHELL_LINK_HEADER {
        bail!(
            "Refusing to read a file that isn't a Windows shortcut: {}",
            lnk_path.display()
        );
    }

    let _guard = init_com()?;
    // SAFETY: COM is initialized above; interface buffers are stack arrays and
    // outlive each call.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(
            &ShellLink,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
        .context("Couldn't open the Windows shortcut")?;
        let persist: IPersistFile = link
            .cast()
            .context("Couldn't access the shortcut file reader")?;
        persist
            .Load(&wide_hstring(lnk_path.as_os_str()), STGM_READ)
            .with_context(|| format!("Couldn't read shortcut {}", lnk_path.display()))?;
        let mut target = [0u16; 2048];
        let mut find: WIN32_FIND_DATAW = std::mem::zeroed();
        link.GetPath(&mut target, &mut find, 0)
            .context("Couldn't read the shortcut target")?;
        let mut arguments = [0u16; 2048];
        link.GetArguments(&mut arguments)
            .context("Couldn't read the shortcut arguments")?;
        Ok((
            wide_buffer_to_string(&target),
            wide_buffer_to_string(&arguments),
        ))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn install_desktop(
    _profile: &Profile,
    _exe: &Path,
    _icon: &Path,
    _paths: &AppPaths,
) -> Result<PathBuf> {
    anyhow::bail!("Desktop shortcuts are only available on Linux and Windows.")
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn install_desktop_shortcuts(
    _profile: &Profile,
    _exe: &Path,
    _icon: &Path,
    _paths: &AppPaths,
) -> Result<InstalledDesktopShortcuts> {
    anyhow::bail!("Desktop shortcuts are only available on Linux and Windows.")
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn remove_desktop_folder_shortcut(
    _paths: &AppPaths,
    _profile_id: &str,
    _desktop_file: &Path,
) -> Result<bool> {
    anyhow::bail!("Desktop shortcuts are only available on Linux and Windows.")
}

#[cfg(target_os = "linux")]
fn validate_desktop_file(path: &Path) -> Result<()> {
    if find_tool("desktop-file-validate").is_none() {
        return Ok(());
    }
    let output = Command::new("desktop-file-validate")
        .arg(path)
        .output()
        .context("Couldn't run desktop-file-validate")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    bail!(
        "desktop-file-validate rejected {}: {} {}",
        path.display(),
        stderr.trim(),
        stdout.trim()
    );
}

#[cfg(target_os = "linux")]
fn refresh_desktop_database(desktop_dir: &Path) {
    if find_tool("update-desktop-database").is_some() {
        let _ = Command::new("update-desktop-database")
            .arg(desktop_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(target_os = "linux")]
fn find_tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Remove only files WADlock itself creates, and only inside its desktop dir.
#[cfg(target_os = "linux")]
pub fn remove_desktop(paths: &AppPaths, _profile_id: &str, desktop_file: &Path) -> Result<bool> {
    let Some(name) = desktop_file.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    if !name.starts_with("wadlock-") || !name.ends_with(".desktop") {
        bail!(
            "Refusing to remove a non-WADlock desktop file: {}",
            desktop_file.display()
        );
    }
    let Some(parent) = desktop_file.parent() else {
        return Ok(false);
    };
    let parent_canon = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let expected =
        fs::canonicalize(&paths.desktop_dir).unwrap_or_else(|_| paths.desktop_dir.clone());
    if parent_canon != expected {
        bail!(
            "Refusing to remove a desktop file outside {}: {}",
            paths.desktop_dir.display(),
            desktop_file.display()
        );
    }
    if desktop_file.exists() {
        fs::remove_file(desktop_file)
            .with_context(|| format!("Couldn't remove {}", desktop_file.display()))?;
        refresh_desktop_database(&paths.desktop_dir);
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(target_os = "windows")]
pub fn remove_desktop(paths: &AppPaths, profile_id: &str, desktop_file: &Path) -> Result<bool> {
    remove_windows_shortcut_in(&paths.desktop_dir, profile_id, desktop_file)
}

#[cfg(target_os = "windows")]
pub fn remove_desktop_folder_shortcut(
    paths: &AppPaths,
    profile_id: &str,
    desktop_file: &Path,
) -> Result<bool> {
    remove_windows_shortcut_in(&paths.desktop_folder_dir, profile_id, desktop_file)
}

#[cfg(target_os = "windows")]
fn remove_windows_shortcut_in(
    expected_dir: &Path,
    profile_id: &str,
    desktop_file: &Path,
) -> Result<bool> {
    let Some(name) = desktop_file.file_name().and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    if !name.to_ascii_lowercase().ends_with(".lnk") {
        bail!(
            "Refusing to remove a non-WADlock shortcut: {}",
            desktop_file.display()
        );
    }
    let Some(parent) = desktop_file.parent() else {
        return Ok(false);
    };
    let parent_canon = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let expected = fs::canonicalize(expected_dir).unwrap_or_else(|_| expected_dir.to_path_buf());
    if parent_canon != expected {
        bail!(
            "Refusing to remove a shortcut outside {}: {}",
            expected_dir.display(),
            desktop_file.display()
        );
    }
    if desktop_file.exists() {
        // Shortcut names are the profile title (1:1), so verify the link itself
        // belongs to this profile before deleting anything.
        let expected_arguments = format!("--launch {profile_id}");
        let (_, arguments) =
            read_windows_shortcut_target_arguments(desktop_file).with_context(|| {
                format!(
                    "Refusing to remove shortcut not created by WADlock: {}",
                    desktop_file.display()
                )
            })?;
        if arguments != expected_arguments {
            bail!(
                "Refusing to remove a shortcut that doesn't launch this profile: {}",
                desktop_file.display()
            );
        }
        fs::remove_file(desktop_file)
            .with_context(|| format!("Couldn't remove {}", desktop_file.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn remove_desktop(_paths: &AppPaths, _profile_id: &str, _desktop_file: &Path) -> Result<bool> {
    anyhow::bail!("Desktop shortcuts are only available on Linux and Windows.")
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use super::*;
    use crate::desktop::{
        desktop_file_name, install_desktop, install_desktop_shortcuts, remove_desktop,
        remove_desktop_folder_shortcut,
    };
    use crate::model::Profile;
    use crate::paths::AppPaths;
    use std::path::Path;

    fn test_profile() -> Profile {
        Profile {
            id: "12345678-aaaa-bbbb-cccc-1234567890ab".into(),
            title: "Freedoom: Phase 1 & \"Friends\" 100%".into(),
            description: "A test profile.\nSecond line.".into(),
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
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        }
    }

    fn wide_string(buffer: &[u16]) -> String {
        let len = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    }

    fn read_shortcut(path: &Path) -> (String, String, String, String) {
        use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::{HSTRING, Interface};

        let _guard = init_com().unwrap();
        unsafe {
            let link: IShellLinkW = CoCreateInstance(
                &ShellLink,
                None::<&windows::core::IUnknown>,
                CLSCTX_INPROC_SERVER,
            )
            .unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            persist
                .Load(&HSTRING::from(path.to_str().unwrap()), STGM_READ)
                .unwrap();
            let mut target = [0u16; 2048];
            let mut find: WIN32_FIND_DATAW = std::mem::zeroed();
            link.GetPath(&mut target, &mut find, 0).unwrap();
            let mut arguments = [0u16; 2048];
            link.GetArguments(&mut arguments).unwrap();
            let mut icon = [0u16; 2048];
            let mut icon_index = 0i32;
            link.GetIconLocation(&mut icon, &mut icon_index).unwrap();
            let mut description = [0u16; 2048];
            link.GetDescription(&mut description).unwrap();
            (
                wide_string(&target),
                wide_string(&arguments),
                wide_string(&icon),
                wide_string(&description),
            )
        }
    }

    #[test]
    fn installs_windows_shortcut_with_icon_and_removes_only_managed_lnk() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let exe = dir.path().join("bin").join("wadlock.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fake exe").unwrap();
        let icon = paths.artwork_dir.join("profile-test-icon.png");
        let image = image::RgbaImage::from_fn(64, 64, |x, y| {
            image::Rgba([(x * 4) as u8, (y * 4) as u8, 120, 255])
        });
        image::DynamicImage::ImageRgba8(image).save(&icon).unwrap();

        let profile = test_profile();
        let name = desktop_file_name(&profile);
        assert_eq!(name, "Freedoom- Phase 1 & -Friends- 100%.lnk");

        let installed = install_desktop(&profile, &exe, &icon, &paths).unwrap();
        assert_eq!(installed, paths.desktop_dir.join(&name));
        assert!(installed.is_file());
        assert!(fs::metadata(&installed).unwrap().len() > 0);
        let ico = paths
            .artwork_dir
            .join(format!("profile-{}-shortcut.ico", profile.id));
        assert!(ico.is_file());

        let (target, arguments, icon_location, description) = read_shortcut(&installed);
        // ShellLink expands 8.3 short path components (RUNNER~1 -> runneradmin),
        // so compare canonicalized paths rather than raw spellings.
        assert_eq!(
            fs::canonicalize(&target).unwrap(),
            fs::canonicalize(&exe).unwrap()
        );
        assert_eq!(arguments, format!("--launch {}", profile.id));
        assert_eq!(
            fs::canonicalize(&icon_location).unwrap(),
            fs::canonicalize(&ico).unwrap()
        );
        assert!(description.starts_with("A test profile."), "{description}");

        // Updating overwrites the shortcut cleanly.
        let updated = install_desktop(&profile, &exe, &icon, &paths).unwrap();
        assert_eq!(updated, installed);
        assert!(updated.is_file());

        // Foreign or outside files are never removed.
        let foreign = paths.desktop_dir.join("other.lnk");
        fs::write(&foreign, b"not ours").unwrap();
        assert!(remove_desktop(&paths, &profile.id, &foreign).is_err());
        assert!(foreign.is_file());
        let outside = dir.path().join("wadlock-evil.lnk");
        fs::write(&outside, b"outside").unwrap();
        assert!(remove_desktop(&paths, &profile.id, &outside).is_err());
        assert!(outside.is_file());

        assert!(remove_desktop(&paths, &profile.id, &installed).unwrap());
        assert!(!installed.exists());
        assert!(!remove_desktop(&paths, &profile.id, &installed).unwrap());
        assert!(foreign.is_file());
    }
    #[test]
    fn optional_desktop_folder_shortcut_is_separate_and_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let exe = paths.engines_dir.join("wadlock.exe");
        fs::write(&exe, b"fake exe").unwrap();
        let icon = paths.artwork_dir.join("profile-test-icon.png");
        let image = image::RgbaImage::from_fn(48, 48, |x, y| {
            image::Rgba([(x * 5) as u8, (y * 5) as u8, 90, 255])
        });
        image::DynamicImage::ImageRgba8(image).save(&icon).unwrap();

        let mut profile = test_profile();
        profile.desktop.desktop_folder = true;
        let installed = install_desktop_shortcuts(&profile, &exe, &icon, &paths).unwrap();
        let name = desktop_file_name(&profile);
        assert_eq!(installed.primary, paths.desktop_dir.join(&name));
        let folder_shortcut = installed
            .desktop_folder
            .expect("desktop folder shortcut path");
        assert_eq!(folder_shortcut, paths.desktop_folder_dir.join(&name));
        assert!(installed.primary.is_file());
        assert!(folder_shortcut.is_file());

        let (target, arguments, _, _) = read_shortcut(&folder_shortcut);
        assert_eq!(
            fs::canonicalize(&target).unwrap(),
            fs::canonicalize(&exe).unwrap()
        );
        assert_eq!(arguments, format!("--launch {}", profile.id));

        // Removing the folder shortcut never accepts foreign names or files
        // that are not in the configured Desktop shortcut folder.
        let outside = dir.path().join("wadlock-elsewhere.lnk");
        fs::write(&outside, b"outside").unwrap();
        assert!(remove_desktop_folder_shortcut(&paths, &profile.id, &outside).is_err());
        assert!(outside.is_file());
        let foreign = paths.desktop_folder_dir.join("notes.lnk");
        fs::write(&foreign, b"foreign").unwrap();
        assert!(remove_desktop_folder_shortcut(&paths, &profile.id, &foreign).is_err());
        assert!(foreign.is_file());

        assert!(remove_desktop_folder_shortcut(&paths, &profile.id, &folder_shortcut).unwrap());
        assert!(!folder_shortcut.exists());
        assert!(installed.primary.is_file());
        assert!(remove_desktop(&paths, &profile.id, &installed.primary).unwrap());
        assert!(!installed.primary.exists());
    }
}
