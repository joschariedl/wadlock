//! Platform-specific launch helpers: monitor detection for WADlock's
//! display picker / Wayland window fix and the AppImage extraction fallback.

use std::path::Path;

use crate::launch::DisplayInfo;

#[cfg(all(test, target_os = "linux"))]
use crate::launch::DetectedDisplay;
#[cfg(all(test, target_os = "linux"))]
use crate::launch::DisplaySelection;

#[cfg(any(target_os = "linux", windows))]
fn valid_size(width: u32, height: u32) -> bool {
    (320..=32_768).contains(&width) && (240..=32_768).contains(&height)
}

/// Enumerate the active displays in the order UZDoom's `vid_adapter` expects
/// for this platform. Linux queries Hyprland (`hyprctl`), sway
/// (`swaymsg`), other wlroots compositors (`wlr-randr`) and then
/// X11/XWayland (`xrandr`). Windows mirrors `EnumDisplayMonitors`, numbering
/// non-primary monitors from 1 while the primary monitor is adapter 0.
#[cfg(target_os = "linux")]
pub(crate) fn detect_displays() -> Vec<DisplayInfo> {
    raw_to_displays(raw_displays())
}

#[cfg(target_os = "linux")]
fn raw_to_displays(displays: &[RawDisplay]) -> Vec<DisplayInfo> {
    displays
        .iter()
        .enumerate()
        .filter(|(_, display)| valid_size(display.width, display.height))
        .map(|(index, display)| DisplayInfo {
            adapter: index as u32,
            name: display.name.clone(),
            x: display.x,
            y: display.y,
            width: display.width,
            height: display.height,
            primary: display.primary,
            focused: display.focused,
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn raw_displays() -> &'static [RawDisplay] {
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    static CACHE: OnceLock<Vec<RawDisplay>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let run = |program: &str, args: &[&str]| -> Option<String> {
            let output = Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        };
        let usable = |displays: &[RawDisplay]| {
            displays
                .iter()
                .any(|display| valid_size(display.width, display.height))
        };

        // Hyprland: JSON monitor list (with focused flag).
        if let Some(stdout) = run("hyprctl", &["monitors", "-j"]) {
            let parsed = parse_hyprctl_monitors(&stdout);
            if usable(&parsed) {
                return parsed;
            }
        }

        // sway / wlroots: JSON output list with rects and current modes.
        if let Some(stdout) = run("swaymsg", &["-t", "get_outputs", "--raw"]) {
            let parsed = parse_sway_outputs(&stdout);
            if usable(&parsed) {
                return parsed;
            }
        }

        // Other wlroots compositors: wlr-randr JSON output list.
        if let Some(stdout) = run("wlr-randr", &["--json"]) {
            let parsed = parse_wlr_randr(&stdout);
            if usable(&parsed) {
                return parsed;
            }
        }

        // X11 and XWayland: xrandr lists each output with its current geometry.
        if let Some(stdout) = run("xrandr", &["--current"]) {
            let parsed = parse_xrandr(&stdout);
            if usable(&parsed) {
                return parsed;
            }
        }

        Vec::new()
    })
}

#[cfg(target_os = "windows")]
pub(crate) fn detect_displays() -> Vec<DisplayInfo> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT, TRUE};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    struct State {
        displays: Vec<RawWindowsDisplay>,
    }

    unsafe extern "system" fn enum_monitor(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> i32 {
        let state = unsafe { &mut *(lparam as *mut State) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0 {
            let len = info
                .szDevice
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..len]);
            let width =
                (info.monitorInfo.rcMonitor.right - info.monitorInfo.rcMonitor.left).max(0) as u32;
            let height =
                (info.monitorInfo.rcMonitor.bottom - info.monitorInfo.rcMonitor.top).max(0) as u32;
            state.displays.push(RawWindowsDisplay {
                name,
                x: info.monitorInfo.rcMonitor.left,
                y: info.monitorInfo.rcMonitor.top,
                width,
                height,
                primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        TRUE
    }

    let mut state = State {
        displays: Vec::new(),
    };
    // SAFETY: `state` outlives the synchronous EnumDisplayMonitors call and
    // the callback only appends owned data to it.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_monitor),
            &mut state as *mut State as LPARAM,
        );
    }
    windows_display_infos(&state.displays)
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct RawWindowsDisplay {
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
}

#[cfg(target_os = "windows")]
fn windows_display_infos(displays: &[RawWindowsDisplay]) -> Vec<DisplayInfo> {
    displays
        .iter()
        .enumerate()
        .filter(|(_, display)| valid_size(display.width, display.height))
        .map(|(index, display)| DisplayInfo {
            // UZDoom on Windows uses 0 for the primary monitor and 1-based
            // EnumDisplayMonitors positions for the others.
            adapter: if display.primary {
                0
            } else {
                (index + 1) as u32
            },
            name: windows_display_name(&display.name),
            x: display.x,
            y: display.y,
            width: display.width,
            height: display.height,
            primary: display.primary,
            focused: false,
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn windows_display_name(device: &str) -> String {
    let trimmed = device.trim();
    if let Some((_, number)) = trimmed.rsplit_once("DISPLAY")
        && !number.is_empty()
    {
        return format!("Display {number}");
    }
    if trimmed.is_empty() {
        "Display".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn detect_displays() -> Vec<DisplayInfo> {
    Vec::new()
}

#[cfg(all(test, target_os = "linux"))]
fn choose_display(displays: &[RawDisplay]) -> Option<DetectedDisplay> {
    let usable: Vec<&RawDisplay> = displays
        .iter()
        .filter(|display| valid_size(display.width, display.height))
        .collect();
    let count = usable.len();
    if count == 0 {
        return None;
    }
    let (chosen, selection) = if count == 1 {
        (usable[0], DisplaySelection::Single)
    } else if let Some(display) = usable.iter().find(|display| display.focused) {
        (*display, DisplaySelection::Focused)
    } else if let Some(display) = usable.iter().find(|display| display.primary) {
        (*display, DisplaySelection::Primary)
    } else if let Some(display) = usable
        .iter()
        .find(|display| display.x == 0 && display.y == 0)
    {
        (*display, DisplaySelection::Origin)
    } else {
        (usable[0], DisplaySelection::First)
    };
    Some(DetectedDisplay {
        x: chosen.x,
        y: chosen.y,
        width: chosen.width,
        height: chosen.height,
        count,
        selection,
    })
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawDisplay {
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    focused: bool,
    primary: bool,
}

#[cfg(target_os = "linux")]
fn json_i64(value: &serde_json::Value, key: &str) -> Option<i64> {
    value.get(key).and_then(serde_json::Value::as_i64)
}

#[cfg(target_os = "linux")]
fn json_u32(value: &serde_json::Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
}

#[cfg(target_os = "linux")]
fn json_flag(value: &serde_json::Value, key: &str) -> bool {
    match value.get(key) {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::String(text)) => {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "true" | "yes" | "1"
            )
        }
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn json_name(value: &serde_json::Value) -> String {
    value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

#[cfg(target_os = "linux")]
fn json_disabled(value: &serde_json::Value) -> bool {
    match value.get("active") {
        Some(serde_json::Value::Bool(false)) => return true,
        Some(serde_json::Value::String(text))
            if matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "false" | "no" | "0"
            ) =>
        {
            return true;
        }
        _ => {}
    }
    matches!(value.get("enabled"), Some(serde_json::Value::Bool(false)))
        || json_flag(value, "disabled")
}

#[cfg(target_os = "linux")]
fn parse_hyprctl_monitors(stdout: &str) -> Vec<RawDisplay> {
    let Ok(serde_json::Value::Array(monitors)) = serde_json::from_str::<serde_json::Value>(stdout)
    else {
        return Vec::new();
    };
    monitors
        .iter()
        .filter(|monitor| !json_disabled(monitor))
        .filter_map(|monitor| {
            let width = json_u32(monitor, "width")?;
            let height = json_u32(monitor, "height")?;
            Some(RawDisplay {
                name: json_name(monitor),
                x: json_i64(monitor, "x").unwrap_or(0) as i32,
                y: json_i64(monitor, "y").unwrap_or(0) as i32,
                width,
                height,
                focused: json_flag(monitor, "focused"),
                primary: false,
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_sway_outputs(stdout: &str) -> Vec<RawDisplay> {
    let Ok(serde_json::Value::Array(outputs)) = serde_json::from_str::<serde_json::Value>(stdout)
    else {
        return Vec::new();
    };
    outputs
        .iter()
        .filter(|output| !json_disabled(output))
        .filter_map(|output| {
            let rect = output.get("rect");
            let rect_w = rect.and_then(|rect| json_u32(rect, "width"));
            let rect_h = rect.and_then(|rect| json_u32(rect, "height"));
            let mode_w = output
                .get("current_mode")
                .and_then(|mode| json_u32(mode, "width"));
            let mode_h = output
                .get("current_mode")
                .and_then(|mode| json_u32(mode, "height"));
            let width = mode_w.or(rect_w)?;
            let height = mode_h.or(rect_h)?;
            let x = rect.and_then(|rect| json_i64(rect, "x")).unwrap_or(0) as i32;
            let y = rect.and_then(|rect| json_i64(rect, "y")).unwrap_or(0) as i32;
            Some(RawDisplay {
                name: json_name(output),
                x,
                y,
                width,
                height,
                focused: json_flag(output, "focused"),
                primary: json_flag(output, "primary"),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_wlr_randr(stdout: &str) -> Vec<RawDisplay> {
    let Ok(serde_json::Value::Array(outputs)) = serde_json::from_str::<serde_json::Value>(stdout)
    else {
        return Vec::new();
    };
    outputs
        .iter()
        .filter(|output| !json_disabled(output))
        .filter_map(|output| {
            let current = output.get("current_mode");
            let mut width = current.and_then(|mode| json_u32(mode, "width"));
            let mut height = current.and_then(|mode| json_u32(mode, "height"));
            if (width.is_none() || height.is_none())
                && let Some(serde_json::Value::Array(modes)) = output.get("modes")
            {
                let picked = modes
                    .iter()
                    .find(|mode| json_flag(mode, "current"))
                    .or_else(|| modes.iter().find(|mode| json_flag(mode, "preferred")))
                    .or_else(|| modes.first());
                if let Some(mode) = picked {
                    width = width.or_else(|| json_u32(mode, "width"));
                    height = height.or_else(|| json_u32(mode, "height"));
                }
            }
            let width = width?;
            let height = height?;
            let position = output.get("position");
            Some(RawDisplay {
                name: json_name(output),
                x: position
                    .and_then(|position| json_i64(position, "x"))
                    .unwrap_or(0) as i32,
                y: position
                    .and_then(|position| json_i64(position, "y"))
                    .unwrap_or(0) as i32,
                width,
                height,
                focused: json_flag(output, "focused"),
                primary: json_flag(output, "primary"),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_xrandr(stdout: &str) -> Vec<RawDisplay> {
    let mut displays = Vec::new();
    for line in stdout.lines() {
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        if words.next() != Some("connected") {
            continue;
        }
        let rest: Vec<&str> = words.collect();
        let primary = rest.contains(&"primary");
        let Some((width, height, x, y)) = rest.iter().find_map(|word| parse_xrandr_geometry(word))
        else {
            continue;
        };
        displays.push(RawDisplay {
            name: name.to_string(),
            x,
            y,
            width,
            height,
            focused: false,
            primary,
        });
    }
    displays
}

/// Parse an xrandr geometry token like `3840x2160+0+0`,
/// `1920x1080+1920-1080`, or `1920x1080`.
#[cfg(target_os = "linux")]
fn parse_xrandr_geometry(token: &str) -> Option<(u32, u32, i32, i32)> {
    let (w, rest) = token.split_once('x')?;
    let w: u32 = w.parse().ok()?;
    let split = rest.find(['+', '-']);
    let Some(split) = split else {
        let h: u32 = rest.parse().ok()?;
        return Some((w, h, 0, 0));
    };
    let h: u32 = rest[..split].parse().ok()?;
    let (x, rest) = parse_xrandr_offset(&rest[split..])?;
    let (y, tail) = parse_xrandr_offset(rest)?;
    if !tail.is_empty() {
        return None;
    }
    Some((w, h, x, y))
}

#[cfg(target_os = "linux")]
fn parse_xrandr_offset(text: &str) -> Option<(i32, &str)> {
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = text[1..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let value: i32 = text[1..1 + digits].parse().ok()?;
    Some((sign * value, &text[1 + digits..]))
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

    fn display(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        focused: bool,
        primary: bool,
    ) -> RawDisplay {
        RawDisplay {
            name: String::new(),
            x,
            y,
            width,
            height,
            focused,
            primary,
        }
    }

    #[test]
    fn raw_displays_keep_adapter_order_and_names() {
        let displays = raw_to_displays(&[
            RawDisplay {
                name: "DP-1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                focused: false,
                primary: true,
            },
            RawDisplay {
                name: "HDMI-A-1".into(),
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                focused: true,
                primary: false,
            },
        ]);
        assert_eq!(displays.len(), 2);
        assert_eq!(displays[0].adapter, 0);
        assert_eq!(displays[0].name, "DP-1");
        assert_eq!(displays[1].adapter, 1);
        assert_eq!(displays[1].name, "HDMI-A-1");
    }

    #[test]
    fn xrandr_geometry_tokens() {
        assert_eq!(
            parse_xrandr_geometry("3840x2160+0+0"),
            Some((3840, 2160, 0, 0))
        );
        assert_eq!(
            parse_xrandr_geometry("2560x1440+1920-1080"),
            Some((2560, 1440, 1920, -1080))
        );
        assert_eq!(parse_xrandr_geometry("1920x1080"), Some((1920, 1080, 0, 0)));
        assert_eq!(parse_xrandr_geometry("primary"), None);
    }

    #[test]
    fn hyprctl_prefers_focused_monitor_on_multi_monitor() {
        let json = r#"[
            {"name":"DP-1","x":0,"y":0,"width":2560,"height":1440,"focused":false},
            {"name":"DP-2","x":2560,"y":0,"width":3840,"height":2160,"focused":true},
            {"name":"DP-3","x":6400,"y":0,"width":1920,"height":1080,"focused":false}
        ]"#;
        let parsed = parse_hyprctl_monitors(json);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].name, "DP-2");
        let display = choose_display(&parsed).unwrap();
        assert_eq!((display.x, display.y), (2560, 0));
        assert_eq!((display.width, display.height), (3840, 2160));
        assert_eq!(display.count, 3);
        assert_eq!(display.selection, DisplaySelection::Focused);

        let single = parse_hyprctl_monitors(
            r#"[{"name":"DP-1","x":0,"y":0,"width":2560,"height":1440,"focused":true}]"#,
        );
        let display = choose_display(&single).unwrap();
        assert_eq!(display.count, 1);
        assert_eq!(display.selection, DisplaySelection::Single);
    }

    #[test]
    fn sway_parses_active_outputs_modes_and_focus() {
        let json = r#"[
            {"name":"eDP-1","active":true,"focused":false,"primary":false,
             "rect":{"x":0,"y":0,"width":1280,"height":800},
             "current_mode":{"width":2560,"height":1600,"refresh":60000}},
            {"name":"HDMI-A-1","active":true,"focused":true,"primary":false,
             "rect":{"x":2560,"y":0,"width":1920,"height":1080},
             "current_mode":{"width":3840,"height":2160,"refresh":60000}},
            {"name":"DP-3","active":false,"focused":false,"primary":false,
             "rect":{"x":0,"y":0,"width":0,"height":0}}
        ]"#;
        let parsed = parse_sway_outputs(json);
        assert_eq!(parsed.len(), 2);
        let display = choose_display(&parsed).unwrap();
        // current_mode wins over the scaled rect size; focused wins over order.
        assert_eq!((display.width, display.height), (3840, 2160));
        assert_eq!((display.x, display.y), (2560, 0));
        assert_eq!(display.count, 2);
        assert_eq!(display.selection, DisplaySelection::Focused);
    }

    #[test]
    fn sway_primary_and_origin_fallbacks() {
        let json = r#"[
            {"name":"A","active":true,"primary":false,"rect":{"x":1920,"y":0,"width":1920,"height":1080},"current_mode":{"width":1920,"height":1080}},
            {"name":"B","active":true,"primary":true,"rect":{"x":0,"y":0,"width":2560,"height":1440},"current_mode":{"width":2560,"height":1440}}
        ]"#;
        let display = choose_display(&parse_sway_outputs(json)).unwrap();
        assert_eq!((display.x, display.y), (0, 0));
        assert_eq!((display.width, display.height), (2560, 1440));
        assert_eq!(display.selection, DisplaySelection::Primary);
    }

    #[test]
    fn wlr_randr_uses_position_and_falls_back_to_origin() {
        let json = r#"[
            {"name":"HDMI-A-1","enabled":true,"position":{"x":2560,"y":0},
             "modes":[{"width":1920,"height":1080,"preferred":true}],
             "current_mode":{"width":1920,"height":1080}},
            {"name":"DP-1","enabled":true,"position":{"x":0,"y":0},
             "current_mode":{"width":2560,"height":1440}},
            {"name":"DP-2","enabled":false,"position":{"x":0,"y":0},
             "current_mode":{"width":3840,"height":2160}}
        ]"#;
        let parsed = parse_wlr_randr(json);
        assert_eq!(parsed.len(), 2);
        let display = choose_display(&parsed).unwrap();
        assert_eq!((display.width, display.height), (2560, 1440));
        assert_eq!(display.count, 2);
        assert_eq!(display.selection, DisplaySelection::Origin);

        let single = r#"[{"name":"HDMI-A-1","enabled":true,"position":{"x":0,"y":0},
            "current_mode":{"width":1920,"height":1080}}]"#;
        let display = choose_display(&parse_wlr_randr(single)).unwrap();
        assert_eq!(display.count, 1);
        assert_eq!(display.selection, DisplaySelection::Single);
    }

    #[test]
    fn xrandr_parses_primary_and_multi_monitor_geometry() {
        let text = r#"
Screen 0: minimum 8 x 8, current 4480 x 1440, maximum 32767 x 32767
eDP-1 connected 2560x1440+0+0 (normal left inverted right x axis y axis) 344mm x 194mm
   2560x1440     60.00*+
HDMI-A-1 connected primary 1920x1080+2560+0 (normal left inverted right x axis y axis) 527mm x 296mm
   1920x1080     60.00*+
DP-1 disconnected (normal left inverted right x axis y axis)
"#;
        let parsed = parse_xrandr(text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "eDP-1");
        assert_eq!(parsed[1].name, "HDMI-A-1");
        let display = choose_display(&parsed).unwrap();
        assert_eq!((display.x, display.y), (2560, 0));
        assert_eq!((display.width, display.height), (1920, 1080));
        assert_eq!(display.count, 2);
        assert_eq!(display.selection, DisplaySelection::Primary);

        let negative = "Screen 0\nDP-1 connected 1920x1080+0+0\nDP-2 connected 2560x1440-2560+0\n";
        let display = choose_display(&parse_xrandr(negative)).unwrap();
        assert_eq!((display.x, display.y), (0, 0));
        assert_eq!(display.selection, DisplaySelection::Origin);
    }

    #[test]
    fn invalid_or_empty_outputs_return_none() {
        assert!(choose_display(&[]).is_none());
        assert!(choose_display(&[display(0, 0, 0, 0, false, false)]).is_none());
        assert!(parse_hyprctl_monitors("not json").is_empty());
        assert!(parse_sway_outputs("{}").is_empty());
        assert!(parse_xrandr("no outputs here").is_empty());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn windows_monitor_mapping_matches_uzdoom_adapter_numbers() {
        let raw = [
            RawWindowsDisplay {
                name: r"\\.\DISPLAY1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                primary: true,
            },
            RawWindowsDisplay {
                name: r"\\.\DISPLAY2".into(),
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                primary: false,
            },
            RawWindowsDisplay {
                name: r"\\.\DISPLAY3".into(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                primary: false,
            },
        ];
        let displays = windows_display_infos(&raw);
        assert_eq!(displays.len(), 3);
        // Primary uses UZDoom's special adapter 0; the others keep their
        // 1-based EnumDisplayMonitors positions.
        assert_eq!(displays[0].adapter, 0);
        assert_eq!(displays[0].name, "Display 1");
        assert_eq!(displays[1].adapter, 2);
        assert_eq!(displays[1].name, "Display 2");
        assert_eq!(displays[2].adapter, 3);
        assert_eq!(displays[2].name, "Display 3");
        assert_eq!(windows_display_name(""), "Display");
    }
}
