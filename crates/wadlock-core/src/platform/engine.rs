//! Engine platform integration.
//!
//! Flatpak is Linux-only; on other platforms these entry points report that
//! they are unsupported. The official Windows engine downloader will be added
//! here alongside the Flatpak integration.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
#[cfg(target_os = "linux")]
use serde::{Deserialize, Serialize};

use crate::engine::valid_flatpak_id;

#[cfg(target_os = "linux")]
use std::collections::{BTreeMap, BTreeSet};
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
        .context("Couldn't run flatpak. Is Flatpak installed?")?;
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
    // listed by plain `flatpak remotes`, but isn't usable for a per-user
    // install: flatpak then fails with an error like "No remote named
    // 'flathub'" or a not-found error for the app. Check the user installation
    // specifically and add its own Flathub remote when it is missing.
    let output = Command::new("flatpak")
        .args(["remotes", "--user", "--columns=name"])
        .output()
        .context("Couldn't run flatpak")?;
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
        bail!("Flatpak isn't installed on this system.");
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
        bail!("Flatpak isn't installed on this system.");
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
        bail!("UZDoom isn't installed as a per-user Flatpak.")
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
        .ok_or_else(|| anyhow::anyhow!("Path isn't valid UTF-8: {}", path.display()))?;
    if text.contains(':') || text.contains(';') || text.contains('\n') || text.contains('\r') {
        bail!(
            "Flatpak can't express a path containing ':', ';' or newlines: {}",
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

/// Managed Flatpak filesystem override paths recorded per app id. The record
/// lets WADlock replace only the entries it added on the next launch without
/// touching unrelated user overrides.
#[cfg(target_os = "linux")]
#[derive(Debug, Default, Serialize, Deserialize)]
struct FlatpakManagedState {
    #[serde(default)]
    apps: BTreeMap<String, Vec<String>>,
}

#[cfg(target_os = "linux")]
fn load_flatpak_managed_state(path: &Path) -> FlatpakManagedState {
    let Ok(bytes) = std::fs::read(path) else {
        return FlatpakManagedState::default();
    };
    if bytes.len() > 1024 * 1024 {
        return FlatpakManagedState::default();
    }
    serde_json::from_slice(&bytes).unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn save_flatpak_managed_state(path: &Path, state: &FlatpakManagedState) -> Result<()> {
    if state.apps.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("Couldn't remove {}", path.display()));
            }
        }
        return Ok(());
    }
    crate::util::atomic_write_json(path, state)
}

#[cfg(target_os = "linux")]
fn flatpak_user_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir).join("flatpak"));
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("flatpak")
        })
}

#[cfg(target_os = "linux")]
fn flatpak_override_file(user_dir: &Path, id: &str) -> PathBuf {
    user_dir.join("overrides").join(id)
}

#[cfg(target_os = "linux")]
fn normalize_override_path(entry: &str) -> &str {
    let entry = entry.trim();
    let entry = entry.strip_prefix('!').unwrap_or(entry);
    entry
        .strip_suffix(":ro")
        .or_else(|| entry.strip_suffix(":rw"))
        .unwrap_or(entry)
}

/// Rewrite only the `[Context] filesystems=` list of a Flatpak override file,
/// preserving every other key/group and any unrelated user filesystem entries.
/// Previous WADlock-managed entries are removed, desired entries are appended,
/// and entries with the same root path as a desired entry are replaced.
#[cfg(target_os = "linux")]
fn rewrite_flatpak_filesystems(
    existing: Option<&str>,
    previously_managed: &[String],
    desired: &[String],
) -> String {
    let existing = existing.unwrap_or("");
    let old_managed: BTreeSet<&str> = previously_managed.iter().map(String::as_str).collect();
    let desired_paths: BTreeSet<&str> = desired
        .iter()
        .map(|entry| normalize_override_path(entry))
        .collect();
    let lines: Vec<String> = existing
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect();

    let mut in_context = false;
    let mut filesystems_line: Option<usize> = None;
    let mut existing_entries: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_context = trimmed == "[Context]";
            continue;
        }
        if in_context
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == "filesystems"
        {
            filesystems_line = Some(index);
            existing_entries = value
                .split(';')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect();
            break;
        }
    }

    let mut final_entries: Vec<String> = existing_entries
        .into_iter()
        .filter(|entry| {
            if old_managed.contains(entry.as_str()) {
                return false;
            }
            !desired_paths.contains(normalize_override_path(entry))
        })
        .collect();
    for entry in desired {
        if !final_entries.iter().any(|kept| kept == entry) {
            final_entries.push(entry.clone());
        }
    }
    let new_filesystems = if final_entries.is_empty() {
        None
    } else {
        Some(format!("filesystems={};", final_entries.join(";")))
    };

    let mut out_lines = lines;
    match filesystems_line {
        Some(index) => match new_filesystems {
            Some(value) => out_lines[index] = value,
            None => {
                out_lines.remove(index);
            }
        },
        None => {
            if let Some(value) = new_filesystems {
                if let Some(header) = out_lines.iter().position(|line| line.trim() == "[Context]") {
                    out_lines.insert(header + 1, value);
                } else {
                    if out_lines.last().is_some_and(|line| !line.trim().is_empty()) {
                        out_lines.push(String::new());
                    }
                    out_lines.push("[Context]".to_string());
                    out_lines.push(value);
                }
            }
        }
    }
    if out_lines.iter().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed == "[Context]"
    }) {
        return String::new();
    }
    let had_trailing_newline = existing.ends_with('\n');
    let mut out = out_lines.join("\n");
    if had_trailing_newline || !out.is_empty() {
        out.push('\n');
    }
    out
}

#[cfg(target_os = "linux")]
fn refresh_flatpak_overrides_in(
    id: &str,
    read_only: &[PathBuf],
    read_write: &[PathBuf],
    managed_file: &Path,
    user_dir: &Path,
) -> Result<()> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    // Collect desired entries: read-write wins if the same path appears in
    // both lists; entries are sorted by path for stable override files.
    let mut desired: BTreeMap<String, bool> = BTreeMap::new();
    for path in read_only {
        if !path.exists() {
            continue;
        }
        let text = validate_override_path(path)?;
        desired.entry(text).or_insert(true);
    }
    for path in read_write {
        if !path.exists() {
            std::fs::create_dir_all(path).with_context(|| {
                format!(
                    "Couldn't create folder for Flatpak access: {}",
                    path.display()
                )
            })?;
        }
        let text = validate_override_path(path)?;
        desired.insert(text, false);
    }
    let desired_entries: Vec<String> = desired
        .into_iter()
        .map(|(path, read_only)| {
            if read_only {
                format!("{path}:ro")
            } else {
                path
            }
        })
        .collect();

    let mut state = load_flatpak_managed_state(managed_file);
    let previously_managed = state.apps.remove(id).unwrap_or_default();
    let override_file = flatpak_override_file(user_dir, id);
    let existing = match std::fs::read_to_string(&override_file) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "Couldn't read Flatpak overrides {}",
                    override_file.display()
                )
            });
        }
    };
    if existing
        .as_ref()
        .is_some_and(|text| text.len() > 1024 * 1024)
    {
        bail!(
            "Flatpak override file is unexpectedly large: {}",
            override_file.display()
        );
    }
    let updated =
        rewrite_flatpak_filesystems(existing.as_deref(), &previously_managed, &desired_entries);
    if updated.is_empty() {
        match std::fs::remove_file(&override_file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "Couldn't update Flatpak overrides {}",
                        override_file.display()
                    )
                });
            }
        }
    } else if existing.as_deref() != Some(updated.as_str()) {
        crate::util::atomic_write(&override_file, updated.as_bytes())?;
    }
    if !desired_entries.is_empty() {
        state.apps.insert(id.to_string(), desired_entries);
    }
    save_flatpak_managed_state(managed_file, &state)
}

/// Remove every user-level filesystem override for this Flatpak app and forget
/// the paths WADlock had managed. The next launch grants only the paths needed
/// for the selected profile again.
#[cfg(target_os = "linux")]
pub fn flatpak_reset_overrides(id: &str, managed_file: &Path) -> Result<String> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    if !flatpak_binary_available() {
        bail!("Flatpak isn't installed on this system.");
    }
    let text = run_flatpak(&["override", "--user", "--reset", id])?;
    let mut state = load_flatpak_managed_state(managed_file);
    if state.apps.remove(id).is_some() {
        save_flatpak_managed_state(managed_file, &state)?;
    }
    Ok(text)
}

#[cfg(not(target_os = "linux"))]
pub fn flatpak_reset_overrides(id: &str, _managed_file: &Path) -> Result<String> {
    reject_flatpak_id(id)
}

/// Drop WADlock-managed Flatpak filesystem entries that are no longer
/// referenced by any current profile, loadout or registered IWAD, while
/// leaving unrelated user overrides untouched. Returns the number of stale
/// entries removed.
#[cfg(target_os = "linux")]
fn reconcile_flatpak_overrides_in(
    id: &str,
    read_only: &[PathBuf],
    read_write: &[PathBuf],
    managed_file: &Path,
    user_dir: &Path,
) -> Result<usize> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    let mut state = load_flatpak_managed_state(managed_file);
    let Some(previously_managed) = state.apps.remove(id) else {
        return Ok(0);
    };
    let mut keep = BTreeSet::new();
    for path in read_only {
        if let Ok(text) = validate_override_path(path) {
            keep.insert(format!("{text}:ro"));
        }
    }
    for path in read_write {
        if let Ok(text) = validate_override_path(path) {
            keep.insert(text);
        }
    }
    let kept: Vec<String> = previously_managed
        .iter()
        .filter(|entry| keep.contains(entry.as_str()))
        .cloned()
        .collect();
    let removed = previously_managed.len().saturating_sub(kept.len());
    if removed == 0 {
        state.apps.insert(id.to_string(), previously_managed);
        return Ok(0);
    }
    let override_file = flatpak_override_file(user_dir, id);
    let existing = match std::fs::read_to_string(&override_file) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "Couldn't read Flatpak overrides {}",
                    override_file.display()
                )
            });
        }
    };
    if existing
        .as_ref()
        .is_some_and(|text| text.len() > 1024 * 1024)
    {
        bail!(
            "Flatpak override file is unexpectedly large: {}",
            override_file.display()
        );
    }
    let updated = rewrite_flatpak_filesystems(existing.as_deref(), &previously_managed, &kept);
    if updated.is_empty() {
        match std::fs::remove_file(&override_file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "Couldn't update Flatpak overrides {}",
                        override_file.display()
                    )
                });
            }
        }
    } else if existing.as_deref() != Some(updated.as_str()) {
        crate::util::atomic_write(&override_file, updated.as_bytes())?;
    }
    if !kept.is_empty() {
        state.apps.insert(id.to_string(), kept);
    }
    save_flatpak_managed_state(managed_file, &state)?;
    Ok(removed)
}

#[cfg(target_os = "linux")]
pub fn flatpak_reconcile_managed_overrides(
    id: &str,
    read_only: &[PathBuf],
    read_write: &[PathBuf],
    managed_file: &Path,
) -> Result<usize> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    let Some(user_dir) = flatpak_user_dir() else {
        return Ok(0);
    };
    reconcile_flatpak_overrides_in(id, read_only, read_write, managed_file, &user_dir)
}

#[cfg(not(target_os = "linux"))]
pub fn flatpak_reconcile_managed_overrides(
    id: &str,
    _read_only: &[PathBuf],
    _read_write: &[PathBuf],
    _managed_file: &Path,
) -> Result<usize> {
    reject_flatpak_id::<()>(id)?;
    Ok(0)
}

/// Refresh the Flatpak app's WADlock-managed filesystem access for this
/// launch: read-only to the WAD/mod files and read-write to the profile's
/// config/saves folders. The previous WADlock-managed entries are replaced on
/// every launch (tracked in `managed_file`) while unrelated user overrides in
/// the Flatpak override file are preserved. Creates `managed_file`'s parent
/// as needed.
#[cfg(target_os = "linux")]
pub fn flatpak_apply_overrides(
    id: &str,
    read_only: &[PathBuf],
    read_write: &[PathBuf],
    managed_file: &Path,
) -> Result<()> {
    if !valid_flatpak_id(id) {
        bail!("Invalid Flatpak application id");
    }
    let user_dir = flatpak_user_dir().context(
        "Couldn't determine the Flatpak user data directory (FLATPAK_USER_DIR / XDG_DATA_HOME / HOME)",
    )?;
    refresh_flatpak_overrides_in(id, read_only, read_write, managed_file, &user_dir)
}

#[cfg(not(target_os = "linux"))]
pub fn flatpak_apply_overrides(
    id: &str,
    _read_only: &[PathBuf],
    _read_write: &[PathBuf],
    _managed_file: &Path,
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
        assert!(validate_override_path(Path::new("/home/user/a;b")).is_err());
        assert!(validate_override_path(Path::new("relative/path")).is_err());
    }

    #[test]
    fn flatpak_override_refresh_replaces_only_managed_entries() {
        let dir = tempfile::tempdir().unwrap();
        let user_dir = dir.path().join("flatpak-user");
        let managed = dir.path().join("config/flatpak-overrides.json");
        let wad_a = dir.path().join("mods/a.pk3");
        let wad_b = dir.path().join("mods/b.pk3");
        std::fs::create_dir_all(wad_a.parent().unwrap()).unwrap();
        std::fs::write(&wad_a, b"a").unwrap();
        std::fs::write(&wad_b, b"b").unwrap();
        let profile = dir.path().join("profiles/p1");
        let saves = profile.join("saves");

        // Existing override file: one manual entry, one old WADlock entry, and
        // unrelated keys/groups that must survive untouched.
        std::fs::create_dir_all(user_dir.join("overrides")).unwrap();
        let override_file = flatpak_override_file(&user_dir, "org.zdoom.UZDoom");
        std::fs::write(
            &override_file,
            "[Context]\nfilesystems=/home/user/Manual:ro;/old/profile:ro;\nshared=network;\n\n[Environment]\nFOO=BAR\n",
        )
        .unwrap();
        save_flatpak_managed_state(
            &managed,
            &FlatpakManagedState {
                apps: BTreeMap::from([(
                    "org.zdoom.UZDoom".to_string(),
                    vec!["/old/profile:ro".to_string()],
                )]),
            },
        )
        .unwrap();

        refresh_flatpak_overrides_in(
            "org.zdoom.UZDoom",
            std::slice::from_ref(&wad_a),
            std::slice::from_ref(&saves),
            &managed,
            &user_dir,
        )
        .unwrap();
        let first = std::fs::read_to_string(&override_file).unwrap();
        assert!(first.contains("filesystems=/home/user/Manual:ro;"));
        assert!(!first.contains("/old/profile:ro"));
        let a_text = wad_a.to_string_lossy();
        let saves_text = saves.to_string_lossy();
        assert!(first.contains(&format!("{a_text}:ro;")));
        assert!(first.contains(&format!("{saves_text};")));
        assert!(first.contains("shared=network;"));
        assert!(first.contains("[Environment]\nFOO=BAR\n"));
        let state = load_flatpak_managed_state(&managed);
        let recorded = state.apps.get("org.zdoom.UZDoom").unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(
            recorded
                .iter()
                .any(|entry| entry == &format!("{a_text}:ro"))
        );
        assert!(
            recorded
                .iter()
                .any(|entry| entry == &saves_text.to_string())
        );

        // Next launch with a different mod: the previous mod entry is removed,
        // the manual entry stays, and no duplicates accumulate.
        refresh_flatpak_overrides_in(
            "org.zdoom.UZDoom",
            std::slice::from_ref(&wad_b),
            std::slice::from_ref(&saves),
            &managed,
            &user_dir,
        )
        .unwrap();
        let second = std::fs::read_to_string(&override_file).unwrap();
        assert!(!second.contains(&format!("{a_text}:ro")));
        assert!(second.contains(&format!("{}:ro;", wad_b.to_string_lossy())));
        assert!(second.contains("/home/user/Manual:ro;"));
        assert!(second.contains("shared=network;"));
        assert_eq!(second.matches(&format!("{saves_text};")).count(), 1);

        // Clearing the launch paths drops all managed entries and removes the
        // empty filesystems key, leaving only the manual entry and other keys.
        refresh_flatpak_overrides_in("org.zdoom.UZDoom", &[], &[], &managed, &user_dir).unwrap();
        let third = std::fs::read_to_string(&override_file).unwrap();
        assert!(third.contains("filesystems=/home/user/Manual:ro;\n"));
        assert!(!third.contains(&format!("{}:ro", wad_b.to_string_lossy())));
        assert!(
            !load_flatpak_managed_state(&managed)
                .apps
                .contains_key("org.zdoom.UZDoom")
        );

        // With only managed entries, removing everything deletes the file.
        save_flatpak_managed_state(
            &managed,
            &FlatpakManagedState {
                apps: BTreeMap::from([(
                    "org.zdoom.UZDoom".to_string(),
                    vec!["/home/user/Manual:ro".to_string()],
                )]),
            },
        )
        .unwrap();
        std::fs::write(
            &override_file,
            "[Context]\nfilesystems=/home/user/Manual:ro;\n",
        )
        .unwrap();
        refresh_flatpak_overrides_in("org.zdoom.UZDoom", &[], &[], &managed, &user_dir).unwrap();
        assert!(!override_file.exists());
        assert!(!managed.exists());
    }

    #[test]
    fn flatpak_override_refresh_creates_file_and_preserves_user_entries() {
        let dir = tempfile::tempdir().unwrap();
        let user_dir = dir.path().join("flatpak-user");
        let managed = dir.path().join("config/flatpak-overrides.json");
        let mod_file = dir.path().join("mods/My Mod.pk3");
        std::fs::create_dir_all(mod_file.parent().unwrap()).unwrap();
        std::fs::write(&mod_file, b"m").unwrap();
        let existing = "[Context]\nshared=network;\n\n[Environment]\nFOO=BAR\n";
        std::fs::create_dir_all(user_dir.join("overrides")).unwrap();
        let override_file = flatpak_override_file(&user_dir, "org.zdoom.UZDoom");
        std::fs::write(&override_file, existing).unwrap();
        refresh_flatpak_overrides_in(
            "org.zdoom.UZDoom",
            std::slice::from_ref(&mod_file),
            &[],
            &managed,
            &user_dir,
        )
        .unwrap();
        let text = std::fs::read_to_string(&override_file).unwrap();
        assert!(text.contains("[Context]\nfilesystems="));
        assert!(text.contains(&format!("{}:ro;", mod_file.to_string_lossy())));
        assert!(text.contains("shared=network;"));
        assert!(text.contains("[Environment]\nFOO=BAR\n"));
        // A read-write path that also appears read-only collapses to rw.
        let rw = dir.path().join("profiles/p1");
        std::fs::create_dir_all(&rw).unwrap();
        refresh_flatpak_overrides_in(
            "org.zdoom.UZDoom",
            std::slice::from_ref(&rw),
            std::slice::from_ref(&rw),
            &managed,
            &user_dir,
        )
        .unwrap();
        let text = std::fs::read_to_string(&override_file).unwrap();
        assert!(
            text.contains(&format!(";{};", rw.to_string_lossy()))
                || text.contains(&format!("filesystems={};", rw.to_string_lossy()))
        );
        assert!(!text.contains(&format!("{}:ro", rw.to_string_lossy())));
    }
    #[test]
    fn flatpak_reconcile_removes_stale_managed_entries_only() {
        let dir = tempfile::tempdir().unwrap();
        let user_dir = dir.path().join("flatpak-user");
        let managed = dir.path().join("config/flatpak-overrides.json");
        let keep_mod = dir.path().join("mods/keep.pk3");
        let stale_mod = dir.path().join("mods/stale.pk3");
        let keep_profile = dir.path().join("profiles/p1");
        let stale_profile = dir.path().join("profiles/deleted");
        for path in [&keep_mod, &stale_mod] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        for path in [&keep_profile, &stale_profile] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(user_dir.join("overrides")).unwrap();
        let override_file = flatpak_override_file(&user_dir, "org.zdoom.UZDoom");
        let keep_mod_entry = format!("{}:ro", keep_mod.to_string_lossy());
        let stale_mod_entry = format!("{}:ro", stale_mod.to_string_lossy());
        let keep_profile_entry = keep_profile.to_string_lossy().to_string();
        let stale_profile_entry = stale_profile.to_string_lossy().to_string();
        std::fs::write(
            &override_file,
            format!(
                "[Context]\nfilesystems=/home/user/Manual:ro;{stale_mod_entry};{keep_mod_entry};{stale_profile_entry};{keep_profile_entry};\nshared=network;\n"
            ),
        )
        .unwrap();
        save_flatpak_managed_state(
            &managed,
            &FlatpakManagedState {
                apps: BTreeMap::from([(
                    "org.zdoom.UZDoom".to_string(),
                    vec![
                        stale_mod_entry.clone(),
                        keep_mod_entry.clone(),
                        stale_profile_entry.clone(),
                        keep_profile_entry.clone(),
                    ],
                )]),
            },
        )
        .unwrap();
        let removed = reconcile_flatpak_overrides_in(
            "org.zdoom.UZDoom",
            std::slice::from_ref(&keep_mod),
            std::slice::from_ref(&keep_profile),
            &managed,
            &user_dir,
        )
        .unwrap();
        assert_eq!(removed, 2);
        let text = std::fs::read_to_string(&override_file).unwrap();
        assert!(text.contains("/home/user/Manual:ro;"));
        assert!(text.contains(&keep_mod_entry));
        assert!(text.contains(&keep_profile_entry));
        assert!(
            !text.contains(&stale_mod_entry),
            "text={text:?} stale={stale_mod_entry:?}"
        );
        assert!(!text.contains(&stale_profile_entry));
        assert!(text.contains("shared=network;"));
        let state = load_flatpak_managed_state(&managed);
        let kept = state.apps.get("org.zdoom.UZDoom").unwrap();
        assert_eq!(kept.len(), 2);
        assert!(kept.contains(&keep_mod_entry));
        assert!(kept.contains(&keep_profile_entry));

        // Removing the last managed entries drops the managed state entry.
        let removed =
            reconcile_flatpak_overrides_in("org.zdoom.UZDoom", &[], &[], &managed, &user_dir)
                .unwrap();
        assert_eq!(removed, 2);
        assert!(
            !load_flatpak_managed_state(&managed)
                .apps
                .contains_key("org.zdoom.UZDoom")
        );
        let text = std::fs::read_to_string(&override_file).unwrap();
        assert!(text.contains("/home/user/Manual:ro;"));
        assert!(!text.contains(&keep_mod_entry));
        assert!(!text.contains(&keep_profile_entry));
    }
}
