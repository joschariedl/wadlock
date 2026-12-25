//! UZDoom engine discovery and policy resolution.
//!
//! Platform integrations (Flatpak on Linux) live under `platform::engine`.
//! Every external command is invoked directly with an argument vector. There
//! is no shell and no user-supplied path is ever interpreted as an option.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::model::{EngineConfig, EngineKind, FLATPAK_APP_ID};
use crate::util::is_executable;

pub use crate::platform::engine::{
    flatpak_apply_overrides, flatpak_binary_available, flatpak_is_user_installed,
    flatpak_reset_overrides, flatpak_version, install_flatpak, uninstall_flatpak, update_flatpak,
};

pub const FLATHUB_REPO: &str = "https://flathub.org/repo/flathub.flatpakrepo";
pub const FLATHUB_REMOTE: &str = "flathub";

#[derive(Debug, Clone)]
pub struct ResolvedEngine {
    /// If this is a Flatpak engine, the application id.
    pub flatpak_id: Option<String>,
    pub kind: EngineKind,
    pub program: PathBuf,
    /// Arguments placed before game arguments (Flatpak needs `run <app-id>`).
    pub prefix_args: Vec<OsString>,
    pub description: String,
}

impl ResolvedEngine {
    pub fn is_flatpak(&self) -> bool {
        self.kind == EngineKind::Flatpak
    }
}

pub fn valid_flatpak_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() && is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn find_system_engine(hint: Option<&Path>) -> Option<PathBuf> {
    if let Some(hint) = hint
        && hint.is_file()
        && is_executable(hint)
    {
        return Some(hint.to_path_buf());
    }
    #[cfg(windows)]
    let names = ["uzdoom.exe", "uzdoom"];
    #[cfg(not(windows))]
    let names = ["uzdoom", "UZDoom", "uzdoom.AppImage"];

    for name in names {
        if let Some(found) = find_in_path(name) {
            return Some(found);
        }
    }
    None
}

fn resolved_system(path: PathBuf) -> ResolvedEngine {
    ResolvedEngine {
        kind: EngineKind::System,
        flatpak_id: None,
        description: format!("System UZDoom {}", path.display()),
        program: path,
        prefix_args: Vec::new(),
    }
}

/// Resolve the engine using already-probed Flatpak/system candidates. Keeps
/// startup/UI probes from spawning duplicate subprocesses.
#[cfg(target_os = "linux")]
pub fn resolve_engine_with(
    cfg: &EngineConfig,
    flatpak: Option<String>,
    system: Option<PathBuf>,
) -> Result<ResolvedEngine> {
    let id = if valid_flatpak_id(&cfg.flatpak_id) {
        cfg.flatpak_id.clone()
    } else if cfg.flatpak_id.trim().is_empty() {
        FLATPAK_APP_ID.to_string()
    } else {
        bail!("Invalid Flatpak application id in settings");
    };

    let appimage = cfg.appimage_path.as_ref().filter(|p| p.is_file());

    let chosen = match cfg.kind {
        EngineKind::Flatpak => {
            if flatpak.is_none() {
                bail!("UZDoom is not installed as the {id} Flatpak yet. Install it from Settings.");
            }
            EngineKind::Flatpak
        }
        EngineKind::AppImage => {
            if appimage.is_none() {
                bail!(
                    "The UZDoom AppImage is not configured or is missing. Reinstall it from Settings."
                );
            }
            EngineKind::AppImage
        }
        EngineKind::System => {
            if system.is_none() {
                bail!(
                    "No system uzdoom executable was found in PATH. Locate it in Settings or use Flatpak/AppImage."
                );
            }
            EngineKind::System
        }
        EngineKind::Auto => {
            if system.is_some() {
                EngineKind::System
            } else if appimage.is_some() {
                EngineKind::AppImage
            } else if flatpak.is_some() {
                EngineKind::Flatpak
            } else {
                bail!(
                    "No UZDoom engine found. Install the Flatpak or the official AppImage from Settings."
                );
            }
        }
    };

    match chosen {
        EngineKind::Flatpak => {
            let version = flatpak.unwrap_or_else(|| id.clone());
            Ok(ResolvedEngine {
                kind: EngineKind::Flatpak,
                flatpak_id: Some(id.clone()),
                program: PathBuf::from("flatpak"),
                prefix_args: vec![OsString::from("run"), OsString::from(id.clone())],
                description: format!("Flatpak {id} {version}"),
            })
        }
        EngineKind::AppImage => {
            let path = appimage.expect("checked above").to_path_buf();
            if !is_executable(&path) {
                bail!(
                    "The UZDoom engine at {} is not executable. Reinstall or fix permissions.",
                    path.display()
                );
            }
            Ok(ResolvedEngine {
                kind: EngineKind::AppImage,
                flatpak_id: None,
                description: format!("UZDoom AppImage {}", path.display()),
                program: path,
                prefix_args: Vec::new(),
            })
        }
        EngineKind::System => Ok(resolved_system(system.expect("checked above"))),
        EngineKind::Auto => unreachable!("auto is resolved above"),
    }
}

/// Non-Linux platforms have no Flatpak or AppImage integration yet: `Auto`
/// and `System` resolve a local UZDoom executable, while Linux-only strategies
/// explain why they cannot run instead of probing tools that do not exist.
#[cfg(not(target_os = "linux"))]
pub fn resolve_engine_with(
    cfg: &EngineConfig,
    _flatpak: Option<String>,
    system: Option<PathBuf>,
) -> Result<ResolvedEngine> {
    let _id = if valid_flatpak_id(&cfg.flatpak_id) {
        cfg.flatpak_id.clone()
    } else if cfg.flatpak_id.trim().is_empty() {
        FLATPAK_APP_ID.to_string()
    } else {
        bail!("Invalid Flatpak application id in settings");
    };

    match cfg.kind {
        EngineKind::Flatpak => {
            bail!(
                "Flatpak engines are only available on Linux. Locate a system UZDoom executable instead."
            );
        }
        EngineKind::AppImage => {
            bail!(
                "AppImage engines are only available on Linux. Locate a system UZDoom executable instead."
            );
        }
        EngineKind::System | EngineKind::Auto => {
            let Some(path) = system else {
                bail!("No UZDoom engine found. Locate your UZDoom executable in Settings.");
            };
            Ok(resolved_system(path))
        }
    }
}

pub fn resolve_engine(cfg: &EngineConfig) -> Result<ResolvedEngine> {
    let system = find_system_engine(cfg.system_path.as_deref());
    let appimage_ready =
        cfg!(target_os = "linux") && cfg.appimage_path.as_ref().is_some_and(|p| p.is_file());
    let needs_flatpak = match cfg.kind {
        EngineKind::Flatpak => true,
        EngineKind::System => system.is_none(),
        EngineKind::AppImage => false,
        EngineKind::Auto => system.is_none() && !appimage_ready,
    };
    let flatpak = if needs_flatpak && flatpak_binary_available() {
        flatpak_version(&cfg.flatpak_id)
    } else {
        None
    };
    resolve_engine_with(cfg, flatpak, system)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_option_like_flatpak_ids() {
        assert!(valid_flatpak_id("org.zdoom.UZDoom"));
        assert!(!valid_flatpak_id("--help"));
        assert!(!valid_flatpak_id("org.zdoom.UZDoom --filesystem=host"));
        assert!(!valid_flatpak_id(""));
    }

    #[test]
    fn flatpak_reset_and_uninstall_reject_option_like_ids() {
        assert!(flatpak_reset_overrides("--reset").is_err());
        assert!(flatpak_reset_overrides("org.zdoom.UZDoom --filesystem=host").is_err());
        assert!(uninstall_flatpak("--uninstall").is_err());
        assert!(uninstall_flatpak("org.zdoom.UZDoom --system").is_err());
        assert!(uninstall_flatpak("").is_err());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn flatpak_and_appimage_engines_are_rejected_outside_linux() {
        assert!(!flatpak_binary_available());
        let mut cfg = EngineConfig {
            kind: EngineKind::Flatpak,
            ..Default::default()
        };
        assert!(
            resolve_engine(&cfg)
                .unwrap_err()
                .to_string()
                .contains("Linux")
        );
        cfg.kind = EngineKind::AppImage;
        assert!(
            resolve_engine(&cfg)
                .unwrap_err()
                .to_string()
                .contains("Linux")
        );
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(if cfg!(windows) {
            "uzdoom.exe"
        } else {
            "uzdoom"
        });
        std::fs::write(&exe, b"").unwrap();
        cfg.kind = EngineKind::Auto;
        cfg.system_path = Some(exe.clone());
        let resolved = resolve_engine(&cfg).unwrap();
        assert_eq!(resolved.kind, EngineKind::System);
        assert_eq!(resolved.program, exe);
    }
}
