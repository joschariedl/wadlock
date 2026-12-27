//! All filesystem locations used by WADlock live here.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::util::ensure_dir;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub profiles_dir: PathBuf,
    pub engines_dir: PathBuf,
    pub wads_dir: PathBuf,
    pub artwork_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub state_file: PathBuf,
    pub global_config: PathBuf,
    pub log_file: PathBuf,
    /// Where profile shortcuts are installed: `$XDG_DATA_HOME/applications`
    /// on Linux, a WADlock-owned Start Menu folder on Windows.
    pub desktop_dir: PathBuf,
    /// Optional second shortcut location on the user's Windows Desktop (an
    /// isolated folder under `with_root` for tests/portable runs).
    pub desktop_folder_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        // Portable/test override: keep configuration, library and cache
        // together under one folder instead of the OS default locations.
        if let Some(root) = std::env::var_os("WADLOCK_HOME").filter(|value| !value.is_empty()) {
            return Ok(Self::with_root(Path::new(&root)));
        }
        crate::platform::paths::discover()
    }

    /// Deterministic, isolated paths for tests and portable experiments.
    pub fn with_root(root: &Path) -> Self {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
        let desktop_dir = data_dir.join("desktop").join("applications");
        let desktop_folder_dir = data_dir.join("desktop-folder");
        Self::assemble(
            config_dir,
            data_dir,
            cache_dir,
            desktop_dir,
            desktop_folder_dir,
        )
    }

    /// Build the full derived layout from the four top-level folders chosen by
    /// the platform (or by `with_root`).
    pub(crate) fn assemble(
        config_dir: PathBuf,
        data_dir: PathBuf,
        cache_dir: PathBuf,
        desktop_dir: PathBuf,
        desktop_folder_dir: PathBuf,
    ) -> Self {
        Self {
            profiles_dir: data_dir.join("profiles"),
            engines_dir: data_dir.join("engines"),
            wads_dir: data_dir.join("wads"),
            artwork_dir: data_dir.join("artwork"),
            downloads_dir: cache_dir.join("downloads"),
            logs_dir: data_dir.join("logs"),
            state_file: config_dir.join("state.json"),
            // Keep engine configs in their own subfolder so a Flatpak override
            // never exposes state.json to the sandboxed game.
            global_config: config_dir.join("uzdoom").join("global.ini"),
            log_file: data_dir.join("logs").join("wadlock.log"),
            desktop_dir,
            desktop_folder_dir,
            config_dir,
            data_dir,
            cache_dir,
        }
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.profiles_dir,
            &self.engines_dir,
            &self.wads_dir,
            &self.artwork_dir,
            &self.downloads_dir,
            &self.logs_dir,
        ] {
            ensure_dir(dir)?;
        }
        Ok(())
    }

    pub fn profile_dir(&self, id: &str) -> PathBuf {
        self.profiles_dir.join(id)
    }

    pub fn profile_config(&self, id: &str) -> PathBuf {
        self.profile_dir(id).join("uzdoom.ini")
    }

    /// Per-profile layered UZDoom config materialized from vanilla + Global
    /// defaults + profile settings before each launch.
    pub fn profile_runtime_config(&self, id: &str) -> PathBuf {
        self.profile_dir(id).join("uzdoom.runtime.ini")
    }

    /// Expected-value snapshot used to extract in-game changes after UZDoom
    /// saves its runtime config.
    pub fn profile_snapshot(&self, id: &str) -> PathBuf {
        self.profile_dir(id).join("uzdoom.runtime.snapshot.json")
    }

    pub fn profile_saves(&self, id: &str) -> PathBuf {
        self.profile_dir(id).join("saves")
    }

    /// Small JSON record of the Flatpak filesystem entries WADlock manages,
    /// so each launch can replace them instead of accumulating overrides.
    pub fn flatpak_overrides_file(&self) -> PathBuf {
        self.config_dir.join("flatpak-overrides.json")
    }
}
