//! Default per-user folder layout for the current platform.

use anyhow::{Context, Result};
use directories::BaseDirs;

use crate::paths::AppPaths;

#[cfg(not(target_os = "windows"))]
pub(crate) fn discover() -> Result<AppPaths> {
    let base = BaseDirs::new().context("Cannot determine the user's home directory")?;
    Ok(AppPaths::assemble(
        base.config_dir().join("wadlock"),
        base.data_local_dir().join("wadlock"),
        base.cache_dir().join("wadlock"),
        base.data_dir().join("applications"),
    ))
}

/// Windows keeps roaming config in `%APPDATA%\wadlock`, the library in
/// `%LOCALAPPDATA%\wadlock`, caches next to it and shortcuts in a
/// WADlock-owned Start Menu folder (`.lnk` creation is still to come).
#[cfg(target_os = "windows")]
pub(crate) fn discover() -> Result<AppPaths> {
    let base = BaseDirs::new().context("Cannot determine the user's home directory")?;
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
    Ok(AppPaths::assemble(
        config_dir,
        data_dir,
        cache_dir,
        desktop_dir,
    ))
}
