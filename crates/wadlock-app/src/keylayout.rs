//! System keyboard-layout labels for key-binding chips.
//!
//! UZDoom's config file stores keyboard bindings using its own (largely
//! US-QWERTY) key names, but on layouts such as German the physical key at the
//! `\` position is labelled `#`, the `[` position is `ü`, and so on. WADlock
//! reads the current XKB layout (Hyprland/Sway/X11/system locale, whichever is
//! available) and translates those config key ids to the labels printed on the
//! user's keyboard. The stored/bound UZDoom key id never changes, so game
//! bindings keep working; only the displayed keycap follows the system layout.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use xkbcommon_dl::{xkb_context_flags, xkb_keymap_compile_flags, xkb_rule_names, xkbcommon_option};

use wadlock_core::keymap;

/// (WADlock/UZDoom key id, Linux evdev scancode of its US-QWERTY position).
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

/// Does the XKB keysym correspond to a UZDoom key that keysym-first matching
/// in UZDoom's SDL input backend would select? `Some(true)` means it maps to
/// `target_id`, `Some(false)` means it maps to some other UZDoom key, and
/// `None` means it is not in UZDoom's keysym table (so UZDoom falls back to
/// the physical scancode, which is exactly this key's position).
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

fn is_dead_keysym(sym: u32) -> bool {
    (0xfe50..=0xfeff).contains(&sym)
}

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
    let text = text?.trim_matches('\0');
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
            let len =
                (lib.xkb_state_key_get_utf8)(state, keycode, buf.as_mut_ptr().cast(), buf.len());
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

fn layout_labels() -> Option<&'static BTreeMap<String, String>> {
    static LABELS: OnceLock<Option<BTreeMap<String, String>>> = OnceLock::new();
    LABELS.get_or_init(compute_layout_labels).as_ref()
}

/// Friendly keycap label using the current system keyboard layout where one
/// is available; falls back to the canonical UZDoom label.
pub fn display_key_label(key_id: &str) -> String {
    if let Some(labels) = layout_labels()
        && let Some(label) = labels.get(key_id)
    {
        return label.clone();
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
}
