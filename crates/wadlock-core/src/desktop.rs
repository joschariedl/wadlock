//! Desktop entry (.desktop) generation for profiles.
//!
//! The entry invokes WADlock itself with `--launch <profile-id>`, so no shell
//! command line is stored in the desktop file and profile IDs are validated.
//! Platform-specific installation lives under `platform::desktop` (Linux
//! writes freedesktop entries; Windows `.lnk` shortcuts are still to come).

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::model::{APP_NAME, Profile};
#[cfg(not(target_os = "windows"))]
use crate::util::slugify;
use crate::util::valid_id;
#[cfg(target_os = "windows")]
use crate::util::windows_file_stem;

pub use crate::platform::desktop::{
    InstalledDesktopShortcuts, install_desktop, install_desktop_shortcuts, remove_desktop,
    remove_desktop_folder_shortcut,
};

pub fn desktop_file_name(profile: &Profile) -> String {
    // Windows shows the .lnk file name directly in the Start Menu/Desktop, so
    // use the profile title 1:1 (e.g. "Project Brutality.lnk"), preserving its
    // capitalization and spaces. Linux .desktop names stay lowercase per XDG
    // convention; the entry's Name= carries the exact title.
    #[cfg(target_os = "windows")]
    {
        format!("{}.lnk", windows_file_stem(&profile.title))
    }
    #[cfg(not(target_os = "windows"))]
    {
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
        .context("WADlock executable path isn't valid UTF-8")?;
    let icon_str = icon.to_str().context("Icon path isn't valid UTF-8")?;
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
            map_files: Vec::new(),
            banner: None,
            icon: None,
            background: None,
            artwork_auto: true,
            icon_auto: true,
            icon_bg_shortcut: true,
            icon_bg_header: false,
            icon_bg_quick_launch: true,
            icon_bg_profile_card: true,
            background_auto: true,
            banner_choices: Vec::new(),
            selected_banner: None,
            background_choices: Vec::new(),
            selected_background: None,
            banner_choices_scanned: false,
            artwork_version: 0,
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
            active_play: None,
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

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn renders_valid_entry() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("bin with space").join("wadlock");
        let icon = dir.path().join("icon.png");

        let profile = test_profile();
        let text = render_desktop_entry(&profile, &exe, &icon).unwrap();
        assert!(text.contains("Name=Freedoom: Phase 1 & \"Friends\" 100%"));
        assert!(text.contains("--launch \"12345678-aaaa-bbbb-cccc-1234567890ab\""));
        assert!(!text.contains("Second line"));
        assert!(text.contains("[Desktop Action Configure]"));
        assert!(text.contains("Name=Configure in WADlock"));
        assert!(text.contains(&format!("Icon={}", icon.display())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn renders_valid_entry_and_installs() {
        use crate::paths::AppPaths;
        use crate::util::ensure_dir;
        use std::fs;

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
        assert!(remove_desktop(&paths, &profile.id, &installed).unwrap());
        assert!(!installed.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_to_delete_foreign_files() {
        use crate::paths::AppPaths;
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let foreign = dir.path().join("something.desktop");
        fs::write(&foreign, b"x").unwrap();
        assert!(remove_desktop(&paths, "12345678-aaaa-bbbb-cccc-1234567890ab", &foreign).is_err());
        let outside = dir.path().join("wadlock-evil.desktop");
        fs::write(&outside, b"x").unwrap();
        assert!(remove_desktop(&paths, "12345678-aaaa-bbbb-cccc-1234567890ab", &outside).is_err());
    }
}
