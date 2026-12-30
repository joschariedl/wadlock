//! UZDoom engine discovery and policy resolution.
//!
//! Platform integrations (Flatpak on Linux) live under `platform::engine`.
//! Every external command is invoked directly with an argument vector. There
//! is no shell and no user-supplied path is ever interpreted as an option.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

#[cfg(target_os = "linux")]
use crate::model::FLATPAK_APP_ID;
use crate::model::{EngineConfig, EngineKind};
use crate::util::is_executable;

pub use crate::platform::engine::{
    flatpak_apply_overrides, flatpak_binary_available, flatpak_is_user_installed,
    flatpak_reconcile_managed_overrides, flatpak_reset_overrides, flatpak_version, install_flatpak,
    uninstall_flatpak, update_flatpak,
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

fn validate_flatpak_id_setting(cfg: &EngineConfig) -> Result<()> {
    if valid_flatpak_id(&cfg.flatpak_id) || cfg.flatpak_id.trim().is_empty() {
        Ok(())
    } else {
        bail!("Invalid Flatpak application id in settings")
    }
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
    validate_flatpak_id_setting(cfg)?;
    let id = if cfg.flatpak_id.trim().is_empty() {
        FLATPAK_APP_ID.to_string()
    } else {
        cfg.flatpak_id.clone()
    };

    let appimage = cfg.appimage_path.as_ref().filter(|p| p.is_file());

    let chosen = match cfg.kind {
        EngineKind::Flatpak => {
            if flatpak.is_none() {
                bail!(
                    "UZDoom isn't installed as the {id} Flatpak yet. Install it from Engine & IWADs."
                );
            }
            EngineKind::Flatpak
        }
        EngineKind::AppImage => {
            if appimage.is_none() {
                bail!(
                    "The UZDoom AppImage isn't configured or is missing. Reinstall it from Engine & IWADs."
                );
            }
            EngineKind::AppImage
        }
        EngineKind::WindowsZip => {
            bail!(
                "The official UZDoom build for Windows is only available on Windows. Locate a system UZDoom executable or use Flatpak or the official AppImage."
            );
        }
        EngineKind::System => {
            if system.is_none() {
                bail!(
                    "No system UZDoom executable was found in PATH. Locate it in Engine & IWADs or use Flatpak or the official AppImage."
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
                    "No UZDoom engine found. Install the Flatpak or the official AppImage from Engine & IWADs."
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
                    "The UZDoom engine at {} isn't executable. Reinstall it or fix its permissions.",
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
        EngineKind::WindowsZip | EngineKind::Auto => unreachable!("resolved above"),
    }
}

/// Windows resolves a local UZDoom executable or WADlock's extracted official
/// Windows build. Flatpak and AppImage are Linux-only strategies.
#[cfg(windows)]
pub fn resolve_engine_with(
    cfg: &EngineConfig,
    _flatpak: Option<String>,
    system: Option<PathBuf>,
) -> Result<ResolvedEngine> {
    validate_flatpak_id_setting(cfg)?;
    let managed = cfg.windows_path.as_ref().filter(|p| p.is_file());

    let chosen = match cfg.kind {
        EngineKind::Flatpak | EngineKind::AppImage => {
            bail!(
                "Flatpak and AppImage engines are only available on Linux. Use the official Windows build or locate a system UZDoom executable instead."
            );
        }
        EngineKind::WindowsZip => {
            if managed.is_none() {
                bail!(
                    "The official Windows UZDoom build isn't downloaded yet. Download it from Engine & IWADs."
                );
            }
            EngineKind::WindowsZip
        }
        EngineKind::System => {
            if system.is_none() {
                bail!(
                    "No uzdoom.exe was found in PATH. Locate it in Engine & IWADs or download the official Windows build."
                );
            }
            EngineKind::System
        }
        EngineKind::Auto => {
            if system.is_some() {
                EngineKind::System
            } else if managed.is_some() {
                EngineKind::WindowsZip
            } else {
                bail!(
                    "No UZDoom engine found. Download the official Windows build or locate your UZDoom executable in Engine & IWADs."
                );
            }
        }
    };

    match chosen {
        EngineKind::WindowsZip => {
            let path = managed.expect("checked above").to_path_buf();
            Ok(ResolvedEngine {
                kind: EngineKind::WindowsZip,
                flatpak_id: None,
                description: format!(
                    "UZDoom {} · Windows x86_64",
                    cfg.windows_version.as_deref().unwrap_or("official build")
                ),
                program: path,
                prefix_args: Vec::new(),
            })
        }
        EngineKind::System => Ok(resolved_system(system.expect("checked above"))),
        EngineKind::Flatpak | EngineKind::AppImage | EngineKind::Auto => {
            unreachable!("resolved above")
        }
    }
}

/// Other non-Linux platforms have no managed engine download yet: `Auto` and
/// `System` resolve a local UZDoom executable, while the platform-specific
/// strategies explain why they cannot run.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn resolve_engine_with(
    cfg: &EngineConfig,
    _flatpak: Option<String>,
    system: Option<PathBuf>,
) -> Result<ResolvedEngine> {
    validate_flatpak_id_setting(cfg)?;

    match cfg.kind {
        EngineKind::Flatpak | EngineKind::AppImage => {
            bail!(
                "Flatpak and AppImage engines are only available on Linux. Locate a system UZDoom executable instead."
            );
        }
        EngineKind::WindowsZip => {
            bail!("The official Windows UZDoom build is only available on Windows.");
        }
        EngineKind::System | EngineKind::Auto => {
            let Some(path) = system else {
                bail!("No UZDoom engine found. Locate your UZDoom executable in Engine & IWADs.");
            };
            Ok(resolved_system(path))
        }
    }
}

pub fn resolve_engine(cfg: &EngineConfig) -> Result<ResolvedEngine> {
    let system = find_system_engine(cfg.system_path.as_deref());
    let appimage_ready =
        cfg!(target_os = "linux") && cfg.appimage_path.as_ref().is_some_and(|p| p.is_file());
    let windows_ready = cfg!(windows) && cfg.windows_path.as_ref().is_some_and(|p| p.is_file());
    let needs_flatpak = match cfg.kind {
        EngineKind::Flatpak => true,
        EngineKind::System => system.is_none(),
        EngineKind::AppImage | EngineKind::WindowsZip => false,
        EngineKind::Auto => system.is_none() && !appimage_ready && !windows_ready,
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
        let managed = std::path::Path::new("/tmp/wadlock-flatpak-overrides-test.json");
        assert!(flatpak_reset_overrides("--reset", managed).is_err());
        assert!(flatpak_reset_overrides("org.zdoom.UZDoom --filesystem=host", managed).is_err());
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

    #[cfg(target_os = "linux")]
    #[test]
    fn windows_build_engine_is_rejected_on_linux() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("uzdoom.exe");
        std::fs::write(&exe, b"").unwrap();
        let cfg = EngineConfig {
            kind: EngineKind::WindowsZip,
            windows_path: Some(exe),
            windows_version: Some("5.0.4".into()),
            ..Default::default()
        };
        let err = resolve_engine(&cfg).unwrap_err().to_string();
        assert!(err.contains("only available on Windows"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_build_resolves_and_auto_prefers_system() {
        let dir = tempfile::tempdir().unwrap();
        let managed = dir.path().join("uzdoom.exe");
        std::fs::write(&managed, b"").unwrap();
        let mut cfg = EngineConfig {
            kind: EngineKind::WindowsZip,
            windows_path: Some(managed.clone()),
            windows_version: Some("5.0.4".into()),
            ..Default::default()
        };
        let resolved = resolve_engine(&cfg).unwrap();
        assert_eq!(resolved.kind, EngineKind::WindowsZip);
        assert_eq!(resolved.program, managed);
        assert!(resolved.description.contains("5.0.4"));

        cfg.kind = EngineKind::Auto;
        let resolved = resolve_engine(&cfg).unwrap();
        assert_eq!(resolved.kind, EngineKind::WindowsZip);

        // A located system executable wins Auto over the managed build.
        let system = dir.path().join("uzdoom-system.exe");
        std::fs::write(&system, b"").unwrap();
        cfg.system_path = Some(system.clone());
        let resolved = resolve_engine(&cfg).unwrap();
        assert_eq!(resolved.kind, EngineKind::System);
        assert_eq!(resolved.program, system);

        cfg.system_path = None;
        cfg.kind = EngineKind::WindowsZip;
        cfg.windows_path = Some(dir.path().join("missing.exe"));
        let err = resolve_engine(&cfg).unwrap_err().to_string();
        assert!(err.contains("isn't downloaded"), "{err}");
    }
}
