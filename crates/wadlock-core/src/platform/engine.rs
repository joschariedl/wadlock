//! Engine platform integration.
//!
//! Flatpak is Linux-only; on other platforms these entry points report that
//! they are unsupported. The official Windows engine downloader will be added
//! here alongside the Flatpak integration.

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::engine::valid_flatpak_id;

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;

#[cfg(target_os = "linux")]
use anyhow::Context;

#[cfg(target_os = "linux")]
use crate::engine::{FLATHUB_REMOTE, FLATHUB_REPO, find_in_path};

#[cfg(target_os = "linux")]
pub fn flatpak_binary_available() -> bool {
    find_in_path("flatpak").is_some()
}

#[cfg(not(target_os = "linux"))]
pub fn flatpak_binary_available() -> bool {
    false
}

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn flatpak_version(_id: &str) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn flatpak_is_user_installed(_id: &str) -> bool {
    false
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn install_flatpak(id: &str) -> Result<String> {
    reject_flatpak_id(id)
}

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn update_flatpak(id: &str) -> Result<String> {
    reject_flatpak_id(id)
}

/// Uninstall the per-user UZDoom Flatpak installed through WADlock. Refuses
/// to touch system-wide installations (WADlock never elevates privileges) and
/// keeps user data: only the app itself is removed.
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn uninstall_flatpak(id: &str) -> Result<String> {
    reject_flatpak_id(id)
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
pub fn flatpak_reset_overrides(id: &str) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    if !flatpak_binary_available() {
        bail!("Flatpak is not installed on this system.");
    }
    run_flatpak(&["override", "--user", "--reset", id])
}

#[cfg(not(target_os = "linux"))]
pub fn flatpak_reset_overrides(id: &str) -> Result<String> {
    reject_flatpak_id(id)
}

/// Grant the Flatpak app access to the exact files it needs for this launch:
/// read-only to the WAD/mod folders, read-write to just the config/saves
/// folders. Existing overrides are kept by `flatpak override` (it adds to the
/// user's override list; it does not replace unrelated entries).
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn flatpak_apply_overrides(
    id: &str,
    _read_only: &[PathBuf],
    _read_write: &[PathBuf],
) -> Result<()> {
    reject_flatpak_id::<()>(id)
}

#[cfg(not(target_os = "linux"))]
fn reject_flatpak_id<T>(id: &str) -> Result<T> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    bail!("Flatpak is only available on Linux.")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn flatpak_override_paths_are_checked() {
        assert!(validate_override_path(Path::new("/home/user/My WADs")).is_ok());
        assert!(validate_override_path(Path::new("/home/user/a:b")).is_err());
        assert!(validate_override_path(Path::new("relative/path")).is_err());
    }
}
