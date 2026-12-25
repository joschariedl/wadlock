//! UZDoom engine discovery, Flatpak management, and Flatpak sandbox overrides.
//!
//! Every external command is invoked directly with an argument vector. There
//! is no shell and no user-supplied path is ever interpreted as an option.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::model::{EngineConfig, EngineKind, FLATPAK_APP_ID};
use crate::util::is_executable;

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

pub fn flatpak_binary_available() -> bool {
    find_in_path("flatpak").is_some()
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

/// Returns the installed Flatpak version, or None when not installed / flatpak
/// itself is unavailable.
pub fn flatpak_version(id: &str) -> Option<String> {
    if !valid_flatpak_id(id) {
        return None;
    }
    let output = Command::new("flatpak")
        .args(["info", "--user", id])
        .output()
        .ok()?;
    if output.status.success() {
        return Some(parse_flatpak_info(
            &String::from_utf8_lossy(&output.stdout),
            id,
        ));
    }
    let output = Command::new("flatpak").args(["info", id]).output().ok()?;
    if output.status.success() {
        return Some(parse_flatpak_info(
            &String::from_utf8_lossy(&output.stdout),
            id,
        ));
    }
    None
}

fn parse_flatpak_info(stdout: &str, default: &str) -> String {
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(version) = line.strip_prefix("Version:") {
            let version = version.trim();
            if !version.is_empty() {
                return version.to_string();
            }
        }
    }
    default.to_string()
}

pub fn flatpak_is_user_installed(id: &str) -> bool {
    valid_flatpak_id(id)
        && Command::new("flatpak")
            .args(["info", "--user", id])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

/// Resolve the engine using already-probed Flatpak/system candidates. Keeps
/// startup/UI probes from spawning duplicate subprocesses.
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
        EngineKind::System => {
            let path = system.expect("checked above");
            Ok(ResolvedEngine {
                kind: EngineKind::System,
                flatpak_id: None,
                description: format!("System UZDoom {}", path.display()),
                program: path,
                prefix_args: Vec::new(),
            })
        }
        EngineKind::Auto => unreachable!("auto is resolved above"),
    }
}

pub fn resolve_engine(cfg: &EngineConfig) -> Result<ResolvedEngine> {
    let system = find_system_engine(cfg.system_path.as_deref());
    let appimage_ready = cfg.appimage_path.as_ref().is_some_and(|p| p.is_file());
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

fn run_flatpak(args: &[&str]) -> Result<String> {
    let output = Command::new("flatpak")
        .args(args)
        .output()
        .context("Could not run flatpak. Is Flatpak installed?")?;
    let mut text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if !output.status.success() {
        bail!(
            "flatpak {} failed ({}): {}",
            args.join(" "),
            output.status,
            tail_lines(&text, 12)
        );
    }
    Ok(text)
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

fn ensure_flathub_user_remote() -> Result<()> {
    // `install --user` only looks at remotes in the *user* installation. A
    // system-wide Flathub remote (common on Fedora/SteamOS/custom setups) is
    // listed by plain `flatpak remotes`, but is not usable for a per-user
    // install: flatpak then fails with an error like "No remote named
    // 'flathub'" or a not-found error for the app. Check the user installation
    // specifically and add its own Flathub remote when it is missing.
    let output = Command::new("flatpak")
        .args(["remotes", "--user", "--columns=name"])
        .output()
        .context("Could not run flatpak")?;
    if output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.trim() == FLATHUB_REMOTE)
    {
        return Ok(());
    }
    run_flatpak(&[
        "remote-add",
        "--user",
        "--if-not-exists",
        FLATHUB_REMOTE,
        FLATHUB_REPO,
    ])?;
    Ok(())
}

/// Install UZDoom per-user from Flathub. Never needs root. Returns combined logs.
pub fn install_flatpak(id: &str) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    if !flatpak_binary_available() {
        bail!("Flatpak is not installed on this system.");
    }
    ensure_flathub_user_remote()?;
    let text = run_flatpak(&[
        "install",
        "--user",
        "--noninteractive",
        "-y",
        FLATHUB_REMOTE,
        id,
    ])?;
    if flatpak_version(id).is_none() {
        bail!("Flatpak finished but {id} is still not visible. Check `flatpak info {id}`.");
    }
    Ok(text)
}

pub fn update_flatpak(id: &str) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    let mut args = vec!["update", "--noninteractive", "-y"];
    if flatpak_is_user_installed(id) {
        args.push("--user");
    }
    args.push(id);
    run_flatpak(&args)
}

/// Uninstall the per-user UZDoom Flatpak installed through WADlock. Refuses
/// to touch system-wide installations (WADlock never elevates privileges) and
/// keeps user data: only the app itself is removed.
pub fn uninstall_flatpak(id: &str) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    if !flatpak_binary_available() {
        bail!("Flatpak is not installed on this system.");
    }
    if flatpak_is_user_installed(id) {
        let text = run_flatpak(&["uninstall", "--user", "--noninteractive", "-y", id])?;
        if flatpak_is_user_installed(id) {
            bail!("Flatpak finished but {id} is still installed for your user.");
        }
        Ok(text)
    } else if flatpak_version(id).is_some() {
        bail!(
            "UZDoom is installed system-wide as {id}. WADlock only uninstalls per-user Flatpaks; remove the system installation with your system package manager."
        )
    } else {
        bail!("UZDoom is not installed as a per-user Flatpak.")
    }
}

fn validate_override_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Path is not valid UTF-8: {}", path.display()))?;
    if text.contains(':') || text.contains('\n') || text.contains('\r') {
        bail!(
            "Flatpak cannot express a path containing ':' or newlines: {}",
            path.display()
        );
    }
    if !path.is_absolute() {
        bail!(
            "Flatpak filesystem overrides need absolute paths: {}",
            path.display()
        );
    }
    Ok(text.to_string())
}

/// Remove every user-level filesystem override for this Flatpak app. The next
/// launch grants the exact paths needed for the selected profile again.
pub fn flatpak_reset_overrides(id: &str) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    if !flatpak_binary_available() {
        bail!("Flatpak is not installed on this system.");
    }
    run_flatpak(&["override", "--user", "--reset", id])
}

/// Grant the Flatpak app access to the exact files it needs for this launch:
/// read-only to the WAD/mod folders, read-write to just the config/saves
/// folders. Existing overrides are kept by `flatpak override` (it adds to the
/// user's override list; it does not replace unrelated entries).
pub fn flatpak_apply_overrides(
    id: &str,
    read_only: &[PathBuf],
    read_write: &[PathBuf],
) -> Result<()> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    let mut args: Vec<OsString> = vec!["override".into(), "--user".into()];
    let mut seen = BTreeSet::new();
    for path in read_only {
        let key = path.clone();
        if !key.exists() {
            continue;
        }
        let text = validate_override_path(&key)?;
        if seen.insert(format!("{text}:ro")) {
            args.push(format!("--filesystem={text}:ro").into());
        }
    }
    for path in read_write {
        let key = path.clone();
        if !key.exists() {
            std::fs::create_dir_all(&key).with_context(|| {
                format!("Cannot create folder for Flatpak access: {}", key.display())
            })?;
        }
        let text = validate_override_path(&key)?;
        if seen.insert(format!("{text}:rw")) {
            args.push(format!("--filesystem={text}:rw").into());
        }
    }
    if args.len() <= 2 {
        return Ok(());
    }
    args.push(id.into());
    let output = Command::new("flatpak")
        .args(&args)
        .output()
        .context("Could not run flatpak override")?;
    if !output.status.success() {
        bail!(
            "Could not grant the Flatpak sandbox access ({}): {}",
            output.status,
            tail_lines(&String::from_utf8_lossy(&output.stderr), 8)
        );
    }
    Ok(())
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
    fn flatpak_override_paths_are_checked() {
        assert!(validate_override_path(Path::new("/home/user/My WADs")).is_ok());
        assert!(validate_override_path(Path::new("/home/user/a:b")).is_err());
        assert!(validate_override_path(Path::new("relative/path")).is_err());
    }

    #[test]
    fn flatpak_reset_and_uninstall_reject_option_like_ids() {
        assert!(flatpak_reset_overrides("--reset").is_err());
        assert!(flatpak_reset_overrides("org.zdoom.UZDoom --filesystem=host").is_err());
        assert!(uninstall_flatpak("--uninstall").is_err());
        assert!(uninstall_flatpak("org.zdoom.UZDoom --system").is_err());
        assert!(uninstall_flatpak("").is_err());
    }
}
