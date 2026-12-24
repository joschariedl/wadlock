//! All filesystem locations used by WADlock live here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::BaseDirs;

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
    /// `$XDG_DATA_HOME/applications` on Linux.
    pub desktop_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        let base = BaseDirs::new().context("Cannot determine the user's home directory")?;
        let config_dir = base.config_dir().join("wadlock");
        let data_dir = base.data_local_dir().join("wadlock");
        let cache_dir = base.cache_dir().join("wadlock");
        let xdg_data = base.data_dir();

        Ok(Self {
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
            desktop_dir: xdg_data.join("applications"),
            config_dir,
            data_dir,
            cache_dir,
        })
    }

    /// Deterministic, isolated paths for tests and portable experiments.
    pub fn with_root(root: &Path) -> Self {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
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
            desktop_dir: data_dir.join("desktop/applications"),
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
}
