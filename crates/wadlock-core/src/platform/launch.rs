//! Platform-specific launch helpers: single-display detection for the Wayland
//! window fix and the AppImage extraction fallback.

use std::path::Path;

/// Physical size of the only display on this machine, if it can be determined
/// unambiguously. Linux queries Hyprland (`hyprctl`) then X11 (`xrandr`).
/// Other platforms currently return `None` so no display-derived overrides are
/// forced there.
#[cfg(target_os = "linux")]
pub(crate) fn detect_single_display_size() -> Option<(u32, u32)> {
    use std::process::{Command, Stdio};

    let looks_valid = |w: u32, h: u32| (320..=32_768).contains(&w) && (240..=32_768).contains(&h);

    // Hyprland: JSON monitor list; only trust it when exactly one is present.
    if let Ok(output) = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
        && let Ok(serde_json::Value::Array(monitors)) =
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && monitors.len() == 1
    {
        let w = monitors[0]
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        let h = monitors[0]
            .get("height")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        if let (Some(w), Some(h)) = (w, h)
            && looks_valid(w, h)
        {
            return Some((w, h));
        }
    }

    // X11 and XWayland: xrandr lists each output; only trust a single connected one.
    if let Ok(output) = Command::new("xrandr")
        .args(["--current"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let mut connected: Vec<(u32, u32)> = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            let Some(_name) = words.next() else {
                continue;
            };
            if words.next() != Some("connected") {
                continue;
            }
            for word in words {
                if let Some(size) = parse_xrandr_geometry(word) {
                    connected.push(size);
                    break;
                }
            }
        }
        if connected.len() == 1 && looks_valid(connected[0].0, connected[0].1) {
            return Some(connected[0]);
        }
    }

    None
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn detect_single_display_size() -> Option<(u32, u32)> {
    None
}

/// Parse an xrandr geometry token like `3840x2160+0+0` (or `1920x1080`).
#[cfg(target_os = "linux")]
fn parse_xrandr_geometry(token: &str) -> Option<(u32, u32)> {
    let (w, rest) = token.split_once('x')?;
    let h = rest.split(['+', '-']).next()?;
    let w: u32 = w.parse().ok()?;
    let h: u32 = h.parse().ok()?;
    Some((w, h))
}

/// The Wayland fractional-scaling workaround only applies to Linux displays.
pub(crate) fn window_fix_supported() -> bool {
    cfg!(target_os = "linux")
}

/// AppImages without FUSE must extract-and-run instead of self-mounting.
/// AppImage is a Linux format, so other platforms never need this.
pub(crate) fn appimage_extract_and_run_needed(program: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let is_appimage = program
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().ends_with(".appimage"))
            .unwrap_or(false);
        is_appimage && !Path::new("/dev/fuse").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = program;
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn xrandr_geometry_tokens() {
        assert_eq!(parse_xrandr_geometry("3840x2160+0+0"), Some((3840, 2160)));
        assert_eq!(
            parse_xrandr_geometry("2560x1440+1920-1080"),
            Some((2560, 1440))
        );
        assert_eq!(parse_xrandr_geometry("primary"), None);
    }
}
