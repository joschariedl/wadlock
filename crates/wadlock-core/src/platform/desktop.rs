//! Desktop shortcut installation for the current platform.
//!
//! Linux writes and validates freedesktop `.desktop` entries. Windows `.lnk`
//! shortcuts are not implemented yet; those actions return a clear error so
//! the rest of the app can keep one portable API.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::model::Profile;
use crate::paths::AppPaths;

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

#[cfg(target_os = "windows")]
pub fn install_desktop(
    _profile: &Profile,
    _exe: &Path,
    _icon: &Path,
    _paths: &AppPaths,
) -> Result<PathBuf> {
    anyhow::bail!("Windows shortcuts (.lnk) are not implemented yet.")
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn install_desktop(
    _profile: &Profile,
    _exe: &Path,
    _icon: &Path,
    _paths: &AppPaths,
) -> Result<PathBuf> {
    anyhow::bail!("Desktop shortcuts are only available on Linux.")
}

#[cfg(target_os = "linux")]
fn validate_desktop_file(path: &Path) -> Result<()> {
    if find_tool("desktop-file-validate").is_none() {
        return Ok(());
    }
    let output = Command::new("desktop-file-validate")
        .arg(path)
        .output()
        .context("Could not run desktop-file-validate")?;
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
pub fn remove_desktop(paths: &AppPaths, desktop_file: &Path) -> Result<bool> {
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
            .with_context(|| format!("Cannot remove {}", desktop_file.display()))?;
        refresh_desktop_database(&paths.desktop_dir);
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(target_os = "windows")]
pub fn remove_desktop(_paths: &AppPaths, _desktop_file: &Path) -> Result<bool> {
    anyhow::bail!("Windows shortcuts (.lnk) are not implemented yet.")
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn remove_desktop(_paths: &AppPaths, _desktop_file: &Path) -> Result<bool> {
    anyhow::bail!("Desktop shortcuts are only available on Linux.")
}
