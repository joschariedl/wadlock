//! Default per-user folder layout for the current platform.

#[cfg(target_os = "windows")]
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::BaseDirs;

use crate::paths::AppPaths;

#[cfg(not(target_os = "windows"))]
pub(crate) fn discover() -> Result<AppPaths> {
    let base = BaseDirs::new().context("Couldn't determine the user's home directory")?;
    let desktop_folder_dir = base.home_dir().join("Desktop");
    Ok(AppPaths::assemble(
        base.config_dir().join("wadlock"),
        base.data_local_dir().join("wadlock"),
        base.cache_dir().join("wadlock"),
        base.data_dir().join("applications"),
        desktop_folder_dir,
    ))
}

/// Windows keeps roaming config in `%APPDATA%\wadlock`, the library in
/// `%LOCALAPPDATA%\wadlock`, caches next to it and shortcuts in a
/// WADlock-owned Start Menu folder, with an optional copy on the user's
/// Desktop (known-folder, so OneDrive-redirected Desktops work).
#[cfg(target_os = "windows")]
pub(crate) fn discover() -> Result<AppPaths> {
    let base = BaseDirs::new().context("Couldn't determine the user's home directory")?;
    let config_dir = base.config_dir().join("wadlock");
    let data_dir = base.data_local_dir().join("wadlock");
    let cache_dir = data_dir.join("cache");
    let desktop_dir = base
        .config_dir()
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("WADlock");
    let desktop_folder_dir = directories::UserDirs::new()
        .and_then(|dirs| dirs.desktop_dir().map(PathBuf::from))
        .unwrap_or_else(|| base.home_dir().join("Desktop"));
    Ok(AppPaths::assemble(
        config_dir,
        data_dir,
        cache_dir,
        desktop_dir,
        desktop_folder_dir,
    ))
}
