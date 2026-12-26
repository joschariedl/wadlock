//! System keyboard-layout labels for key-binding chips.
//!
//! UZDoom's config file stores keyboard bindings using its own (largely
//! US-QWERTY) key names, but on layouts such as German the physical key at the
//! `\` position is labelled `#`, the `[` position is `ü`, and so on. WADlock
//! reads the current keyboard layout — XKB on Linux, the active Win32 keyboard
//! layout (HKL) on Windows — and translates those config key ids to the labels
//! printed on the user's keyboard. The stored/bound UZDoom key id never
//! changes, so game bindings keep working; only the displayed keycap follows
//! the system layout.

use wadlock_core::keymap;

/// (WADlock/UZDoom key id, physical US-QWERTY position scancode).
/// The numbers are Linux evdev codes (which equal the PC set-1 make codes
/// Windows uses for `MapVirtualKeyExW`/`ToUnicodeEx`).
const SYMBOL_KEYS: &[(&str, u32)] = &[
    ("-", 12),
    ("equals", 13),
    ("leftbracket", 26),
    ("rightbracket", 27),
    (";", 39),
    ("'", 40),
    ("`", 41),
    ("\\", 43),
    (",", 51),
    (".", 52),
    ("/", 53),
];

/// Does the XKB keysym correspond to a UZDoom key that keysym-first matching
/// in UZDoom's SDL input backend would select? `Some(true)` means it maps to
/// `target_id`, `Some(false)` means it maps to some other UZDoom key, and
/// `None` means it is not in UZDoom's keysym table (so UZDoom falls back to
/// the physical scancode, which is exactly this key's position).
#[cfg(any(target_os = "linux", test))]
fn keysym_maps_to_uzdoom_key(sym: u32, target_id: &str) -> Option<bool> {
    let matches = match sym {
        0x2d => target_id == "-",
        0x3d => target_id == "equals",
        0x5b => target_id == "leftbracket",
        0x5d => target_id == "rightbracket",
        0x3b => target_id == ";",
        0x27 => target_id == "'",
        0x60 => target_id == "`",
        0x5c => target_id == "\\",
        0x2c => target_id == ",",
        0x2e => target_id == ".",
        0x2f => target_id == "/",
        0x20 => target_id == "space",
        0x61..=0x7a | 0x41..=0x5a => {
            let lower = (sym as u8).to_ascii_lowercase() as char;
            target_id.len() == 1 && target_id.eq_ignore_ascii_case(&lower.to_string())
        }
        0x30..=0x39 => (sym as u8 as char).to_string() == target_id,
        _ => return None,
    };
    Some(matches)
}

#[cfg(any(target_os = "linux", test))]
fn is_dead_keysym(sym: u32) -> bool {
    (0xfe50..=0xfeff).contains(&sym)
}

/// Format a single printed character as a keycap label. Rejects multi-char
/// strings, spaces, control codes and combining marks (dead-key output).
#[cfg(any(target_os = "linux", windows, test))]
fn label_from_printed_text(text: &str) -> Option<String> {
    let text = text.trim_matches('\0');
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() || ch == ' ' {
        return None;
    }
    // Combining marks (dead-key output) are not useful keycap labels.
    if ('\u{0300}'..='\u{036f}').contains(&ch) {
        return None;
    }
    if ch.is_ascii_alphabetic() {
        Some(ch.to_ascii_uppercase().to_string())
    } else {
        Some(ch.to_string())
    }
}

#[cfg(any(target_os = "linux", test))]
fn label_from_level0_key(sym: u32, target_id: &str, text: Option<&str>) -> Option<String> {
    if is_dead_keysym(sym) {
        return None;
    }
    // If this physical key would be handled by UZDoom through a different
    // keysym mapping, it cannot trigger `target_id`; keep the target's own
    // logical symbol label instead (e.g. German Shift+7 "/" on the key whose
    // unshifted legend is "-").
    if keysym_maps_to_uzdoom_key(sym, target_id) == Some(false) {
        return None;
    }
    text.and_then(label_from_printed_text)
}

/// Does the single character produced by a Windows keyboard layout map to the
/// same UZDoom key id as `target_id` through UZDoom's keysym table?
/// `Some(false)` means it maps to another UZDoom key; `None` means the symbol
/// is not in the table and UZDoom falls back to the physical scancode.
#[cfg(any(target_os = "windows", test))]
fn printed_text_maps_to_key(text: &str, target_id: &str) -> Option<bool> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let mapped = match ch {
        '-' => "-",
        '=' => "equals",
        '[' => "leftbracket",
        ']' => "rightbracket",
        ';' => ";",
        '\'' => "'",
        '`' => "`",
        '\\' => "\\",
        ',' => ",",
        '.' => ".",
        '/' => "/",
        ' ' => "space",
        c if c.is_ascii_alphanumeric() => return Some(false),
        _ => return None,
    };
    Some(mapped == target_id)
}

#[cfg(target_os = "linux")]
mod xkb_layout {
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    use xkbcommon_dl::{
        xkb_context_flags, xkb_keymap_compile_flags, xkb_rule_names, xkbcommon_option,
    };

    use wadlock_core::keymap;

    use super::{SYMBOL_KEYS, label_from_level0_key};

    #[derive(Debug, Clone, Default)]
    struct Rmlvo {
        rules: String,
        model: String,
        layout: String,
        variant: String,
        options: String,
    }

    impl Rmlvo {
        fn usable(&self) -> bool {
            !self.layout.trim().is_empty()
        }
    }

    fn command_output(program: &str, args: &[&str]) -> Option<String> {
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn env_or_empty(name: &str) -> String {
        std::env::var(name).unwrap_or_default().trim().to_string()
    }

    fn rmlvo_from_env() -> Rmlvo {
        Rmlvo {
            rules: env_or_empty("XKB_DEFAULT_RULES"),
            model: env_or_empty("XKB_DEFAULT_MODEL"),
            layout: env_or_empty("XKB_DEFAULT_LAYOUT"),
            variant: env_or_empty("XKB_DEFAULT_VARIANT"),
            options: env_or_empty("XKB_DEFAULT_OPTIONS"),
        }
    }

    fn hyprctl_string_option(name: &str) -> Option<String> {
        let output = command_output("hyprctl", &["getoption", name])?;
        let first = output.lines().next()?.trim();
        let value = first.strip_prefix("str:")?.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("(null)") {
            None
        } else {
            Some(value.to_string())
        }
    }

    fn rmlvo_from_hyprland() -> Option<Rmlvo> {
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
        let layout = hyprctl_string_option("input:kb_layout")?;
        Some(Rmlvo {
            rules: hyprctl_string_option("input:kb_rules").unwrap_or_else(|| "evdev".into()),
            model: hyprctl_string_option("input:kb_model").unwrap_or_else(|| "pc105".into()),
            layout,
            variant: hyprctl_string_option("input:kb_variant").unwrap_or_default(),
            options: hyprctl_string_option("input:kb_options").unwrap_or_default(),
        })
    }

    fn rmlvo_from_setxkbmap() -> Option<Rmlvo> {
        std::env::var_os("DISPLAY")?;
        let output = command_output("setxkbmap", &["-query"])?;
        let mut out = Rmlvo {
            rules: "evdev".into(),
            model: "pc105".into(),
            ..Default::default()
        };
        for line in output.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim().to_string();
            match key.trim() {
                "rules" if !value.is_empty() => out.rules = value,
                "model" if !value.is_empty() => out.model = value,
                "layout" => out.layout = value,
                "variant" => out.variant = value,
                "options" => out.options = value,
                _ => {}
            }
        }
        out.usable().then_some(out)
    }

    fn rmlvo_from_localectl() -> Option<Rmlvo> {
        let output = command_output("localectl", &["--no-pager", "status"])?;
        let mut out = Rmlvo {
            rules: "evdev".into(),
            model: "pc105".into(),
            ..Default::default()
        };
        for line in output.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("X11 Layout:") {
                out.layout = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("X11 Variant:") {
                out.variant = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("X11 Model:") {
                if !value.trim().is_empty() {
                    out.model = value.trim().to_string();
                }
            } else if let Some(value) = line.strip_prefix("X11 Options:") {
                out.options = value.trim().to_string();
            }
        }
        out.usable().then_some(out)
    }

    fn rmlvo_from_etc_keyboard() -> Option<Rmlvo> {
        let text = std::fs::read_to_string("/etc/default/keyboard").ok()?;
        let mut out = Rmlvo {
            rules: "evdev".into(),
            model: "pc105".into(),
            ..Default::default()
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            match key.trim() {
                "XKBRULES" if !value.is_empty() => out.rules = value,
                "XKBMODEL" if !value.is_empty() => out.model = value,
                "XKBLAYOUT" => out.layout = value,
                "XKBVARIANT" => out.variant = value,
                "XKBOPTIONS" => out.options = value,
                _ => {}
            }
        }
        out.usable().then_some(out)
    }

    fn system_rmlvo() -> Rmlvo {
        let env = rmlvo_from_env();
        if env.usable() {
            return normalize_rmlvo(env);
        }
        rmlvo_from_hyprland()
            .or_else(rmlvo_from_setxkbmap)
            .or_else(rmlvo_from_localectl)
            .or_else(rmlvo_from_etc_keyboard)
            .map(normalize_rmlvo)
            .unwrap_or_else(|| Rmlvo {
                rules: "evdev".into(),
                model: "pc105".into(),
                layout: "us".into(),
                ..Default::default()
            })
    }

    fn normalize_rmlvo(mut rmlvo: Rmlvo) -> Rmlvo {
        if rmlvo.rules.trim().is_empty() {
            rmlvo.rules = "evdev".into();
        }
        if rmlvo.model.trim().is_empty() {
            rmlvo.model = "pc105".into();
        }
        // If several layouts are configured, show the first (the usual primary
        // group); xkbcommon accepts comma-separated lists too, but taking one keeps
        // labels deterministic on dual-layout setups.
        if let Some(first) = rmlvo.layout.split(',').next() {
            rmlvo.layout = first.trim().to_string();
        }
        if let Some(first) = rmlvo.variant.split(',').next() {
            rmlvo.variant = first.trim().to_string();
        }
        rmlvo
    }

    fn compute_layout_labels() -> Option<BTreeMap<String, String>> {
        let lib = xkbcommon_option()?;
        let rmlvo = system_rmlvo();
        let rules = CString::new(rmlvo.rules).ok()?;
        let model = CString::new(rmlvo.model).ok()?;
        let layout = CString::new(rmlvo.layout).ok()?;
        let variant = CString::new(rmlvo.variant).ok()?;
        let options = CString::new(rmlvo.options).ok()?;
        let names = xkb_rule_names {
            rules: rules.as_ptr(),
            model: model.as_ptr(),
            layout: layout.as_ptr(),
            variant: variant.as_ptr(),
            options: options.as_ptr(),
        };
        unsafe {
            let ctx = (lib.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() {
                return None;
            }
            let keymap = (lib.xkb_keymap_new_from_names)(
                ctx,
                &names,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (lib.xkb_context_unref)(ctx);
                return None;
            }
            let state = (lib.xkb_state_new)(keymap);
            if state.is_null() {
                (lib.xkb_keymap_unref)(keymap);
                (lib.xkb_context_unref)(ctx);
                return None;
            }
            let mut labels = BTreeMap::new();
            for (id, scancode) in SYMBOL_KEYS {
                let keycode = *scancode + 8;
                let sym = (lib.xkb_state_key_get_one_sym)(state, keycode);
                let mut buf = [0u8; 32];
                let len = (lib.xkb_state_key_get_utf8)(
                    state,
                    keycode,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                );
                let text = if len > 0 {
                    std::str::from_utf8(&buf[..(len as usize).min(buf.len() - 1)]).ok()
                } else {
                    None
                };
                if let Some(label) = label_from_level0_key(sym, id, text)
                    && label != keymap::display_key_label(id)
                {
                    labels.insert((*id).to_string(), label);
                }
            }
            (lib.xkb_state_unref)(state);
            (lib.xkb_keymap_unref)(keymap);
            (lib.xkb_context_unref)(ctx);
            Some(labels)
        }
    }

    pub(crate) fn layout_labels() -> Option<&'static BTreeMap<String, String>> {
        static LABELS: OnceLock<Option<BTreeMap<String, String>>> = OnceLock::new();
        LABELS.get_or_init(compute_layout_labels).as_ref()
    }
}

#[cfg(windows)]
mod win32_layout {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, HKL, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, ToUnicodeEx,
    };

    use wadlock_core::keymap;

    use super::{SYMBOL_KEYS, label_from_printed_text, printed_text_maps_to_key};

    fn compute_layout_labels(hkl: HKL) -> BTreeMap<String, String> {
        let mut labels = BTreeMap::new();
        let key_state = [0u8; 256];
        for (id, scancode) in SYMBOL_KEYS {
            let scan = *scancode;
            // SAFETY: `hkl` is a keyboard layout handle from GetKeyboardLayout
            // and the key-state buffer is a valid 256-byte array.
            let vk = unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, hkl) };
            if vk == 0 {
                continue;
            }
            let mut buffer = [0u16; 16];
            // SAFETY: the output buffer is valid for `buffer.len()` UTF-16 units.
            let len = unsafe {
                ToUnicodeEx(
                    vk,
                    scan,
                    key_state.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len() as i32,
                    0,
                    hkl,
                )
            };
            if len <= 0 {
                // No mapping or a dead key; let UZDoom's default label stand.
                continue;
            }
            let text = String::from_utf16_lossy(&buffer[..len as usize]);
            if printed_text_maps_to_key(&text, id) == Some(false) {
                continue;
            }
            if let Some(label) = label_from_printed_text(&text)
                && label != keymap::display_key_label(id)
            {
                labels.insert((*id).to_string(), label);
            }
        }
        labels
    }

    fn compute_off_thread(hkl: HKL) -> BTreeMap<String, String> {
        // ToUnicodeEx keeps dead-key state per thread. Running the probe on a
        // short-lived worker guarantees querying keycap labels never changes
        // the UI thread's keyboard input state.
        let address = hkl as usize;
        std::thread::spawn(move || compute_layout_labels(address as HKL))
            .join()
            .unwrap_or_default()
    }

    pub(crate) fn layout_label(key_id: &str) -> Option<String> {
        static CACHE: Mutex<Option<(usize, BTreeMap<String, String>)>> = Mutex::new(None);
        // SAFETY: GetKeyboardLayout(0) queries the calling thread's active HKL.
        let hkl = unsafe { GetKeyboardLayout(0) };
        let raw = hkl as usize;
        let mut cached = CACHE.lock().ok()?;
        if cached.as_ref().is_none_or(|(handle, _)| *handle != raw) {
            let labels = compute_off_thread(hkl);
            *cached = Some((raw, labels));
        }
        cached.as_ref()?.1.get(key_id).cloned()
    }
}

/// Friendly keycap label using the current system keyboard layout where one
/// is available; falls back to the canonical UZDoom label.
pub fn display_key_label(key_id: &str) -> String {
    #[cfg(target_os = "linux")]
    if let Some(labels) = xkb_layout::layout_labels()
        && let Some(label) = labels.get(key_id)
    {
        return label.clone();
    }
    #[cfg(target_os = "windows")]
    if let Some(label) = win32_layout::layout_label(key_id) {
        return label;
    }
    keymap::display_key_label(key_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysym_mapping_distinguishes_layout_symbols() {
        // '#' is not in UZDoom's keysym table, so the physical scancode wins.
        assert_eq!(keysym_maps_to_uzdoom_key(0x23, "\\"), None);
        // German '-' sits on the physical US slash key; UZDoom maps its
        // keysym to '-' not '/', so that physical key cannot trigger '/'.
        assert_eq!(keysym_maps_to_uzdoom_key(0x2d, "/"), Some(false));
        assert_eq!(keysym_maps_to_uzdoom_key(0x2d, "-"), Some(true));
        assert_eq!(keysym_maps_to_uzdoom_key(0xfc, "leftbracket"), None);
        assert_eq!(
            label_from_level0_key(0x23, "\\", Some("#")).as_deref(),
            Some("#")
        );
        assert_eq!(label_from_level0_key(0x2d, "/", Some("-")), None);
        assert_eq!(
            label_from_level0_key(0xdf, "-", Some("ß")).as_deref(),
            Some("ß")
        );
        // Dead keys do not produce a printable keycap label.
        assert_eq!(label_from_level0_key(0xfe51, "equals", Some("´")), None);
    }

    #[test]
    fn printed_text_mapping_matches_uzdoom_rules() {
        assert_eq!(printed_text_maps_to_key("#", "\\"), None);
        assert_eq!(printed_text_maps_to_key("-", "/"), Some(false));
        assert_eq!(printed_text_maps_to_key("-", "-"), Some(true));
        assert_eq!(printed_text_maps_to_key("ü", "leftbracket"), None);
        assert_eq!(printed_text_maps_to_key("a", "leftbracket"), Some(false));
        assert_eq!(label_from_printed_text("ü").as_deref(), Some("ü"));
        assert_eq!(label_from_printed_text("abc"), None);
        assert_eq!(label_from_printed_text(" "), None);
    }
}
