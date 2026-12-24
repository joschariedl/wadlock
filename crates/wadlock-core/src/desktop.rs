//! Desktop entry (.desktop) generation for profiles.
//!
//! The entry invokes WADlock itself with `--launch <profile-id>`, so no shell
//! command line is stored in the desktop file and profile IDs are validated.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::model::APP_NAME;
use crate::model::Profile;
use crate::paths::AppPaths;
use crate::util::{atomic_write, ensure_dir, slugify, valid_id};

pub fn desktop_file_name(profile: &Profile) -> String {
    let slug = slugify(&profile.title);
    let id_bit: String = profile
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let id_bit = if id_bit.is_empty() {
        "profile".to_string()
    } else {
        id_bit
    };
    format!("wadlock-{slug}-{id_bit}.desktop")
}

/// Quote one argument for the Exec key.
/// <https://specifications.freedesktop.org/desktop-entry-spec/latest/exec-variables.html>
pub fn quote_exec_arg(arg: &str) -> String {
    let mut escaped = String::with_capacity(arg.len() + 2);
    for ch in arg.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '%' => escaped.push_str("%%"),
            '\n' | '\r' => escaped.push(' '),
            c if c.is_control() => {}
            c => escaped.push(c),
        }
    }
    format!("\"{escaped}\"")
}

/// Escape a free-text string value for a desktop entry.
fn desktop_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

pub fn render_desktop_entry(profile: &Profile, exe: &Path, icon: &Path) -> Result<String> {
    if !valid_id(&profile.id) {
        bail!("Profile id is unsafe for a desktop entry.");
    }
    if profile.title.trim().is_empty() {
        bail!("Profile has no title.");
    }
    let exe_str = exe
        .to_str()
        .context("WADlock executable path is not valid UTF-8")?;
    let icon_str = icon.to_str().context("Icon path is not valid UTF-8")?;
    if icon_str.contains('\n') || icon_str.contains('\r') {
        bail!("Icon path contains a newline.");
    }

    let name = desktop_string(&profile.title);
    let comment = if profile.description.trim().is_empty() {
        format!("Launch {name} with UZDoom")
    } else {
        desktop_string(profile.description.lines().next().unwrap_or(""))
    };
    let exec_launch = format!(
        "{} --launch {}",
        quote_exec_arg(exe_str),
        quote_exec_arg(&profile.id)
    );
    let exec_configure = format!(
        "{} --profile {}",
        quote_exec_arg(exe_str),
        quote_exec_arg(&profile.id)
    );

    Ok(format!(
        "[Desktop Entry]\n\
Type=Application\n\
Version=1.0\n\
Name={name}\n\
Comment={comment}\n\
Exec={exec_launch}\n\
Icon={icon_str}\n\
Terminal=false\n\
Categories=Game;\n\
Keywords=Doom;UZDoom;WAD;Mod;Freedoom;\n\
StartupNotify=false\n\
StartupWMClass=uzdoom\n\
Actions=Configure;\n\
X-WADlock-Managed=true\n\
X-WADlock-Profile={id}\n\
\n\
[Desktop Action Configure]\n\
Name=Configure in {APP_NAME}\n\
Exec={exec_configure}\n",
        id = profile.id
    ))
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;

    fn test_profile() -> Profile {
        Profile {
            id: "12345678-aaaa-bbbb-cccc-1234567890ab".into(),
            title: "Freedoom: Phase 1 & \"Friends\" 100%".into(),
            description: "A test profile.\nSecond line.\n".into(),
            iwad_id: None,
            mods: vec![],
            banner: None,
            icon: None,
            artwork_auto: true,
            banner_choices: Vec::new(),
            selected_banner: None,
            banner_choices_scanned: false,
            artwork_version: 0,
            config_mode: Default::default(),
            inherit_global_settings: true,
            settings: Default::default(),
            launch: Default::default(),
            desktop: Default::default(),
            favorite: false,
            tags: vec![],
            source: Default::default(),
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        }
    }

    #[test]
    fn exec_quoting_matches_spec() {
        assert_eq!(quote_exec_arg("simple"), "\"simple\"");
        assert_eq!(
            quote_exec_arg("My \"Game\" $HOME `x` \\ 100%"),
            "\"My \\\"Game\\\" \\$HOME \\`x\\` \\\\ 100%%\""
        );
        assert_eq!(quote_exec_arg("a\nb"), "\"a b\"");
    }

    #[test]
    fn renders_valid_entry_and_installs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let exe_dir = dir.path().join("bin with space");
        ensure_dir(&exe_dir).unwrap();
        let exe = exe_dir.join("wadlock");
        fs::write(&exe, b"fake").unwrap();
        let icon = dir.path().join("icon.png");
        fs::write(&icon, b"fake").unwrap();

        let profile = test_profile();
        let text = render_desktop_entry(&profile, &exe, &icon).unwrap();
        assert!(text.contains("Name=Freedoom: Phase 1 & \"Friends\" 100%"));
        assert!(text.contains("--launch \"12345678-aaaa-bbbb-cccc-1234567890ab\""));
        assert!(!text.contains("Second line"));
        assert!(text.contains("[Desktop Action Configure]"));
        assert!(text.contains("Name=Configure in WADlock"));
        assert!(text.contains(&format!("Icon={}", icon.display())));

        let installed = install_desktop(&profile, &exe, &icon, &paths).unwrap();
        assert!(installed.exists());
        assert_eq!(
            installed,
            paths
                .desktop_dir
                .join("wadlock-freedoom-phase-1-friends-100-12345678.desktop")
        );
        assert!(remove_desktop(&paths, &installed).unwrap());
        assert!(!installed.exists());
    }

    #[test]
    fn refuses_to_delete_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let foreign = dir.path().join("something.desktop");
        fs::write(&foreign, b"x").unwrap();
        assert!(remove_desktop(&paths, &foreign).is_err());
        let outside = dir.path().join("wadlock-evil.desktop");
        fs::write(&outside, b"x").unwrap();
        assert!(remove_desktop(&paths, &outside).is_err());
    }
}
