//! Validation and UZDoom command-line translation for global/per-profile
//! launch settings. These are passed as `+cvar value` pairs, so they apply for
//! the session and never require editing UZDoom's large generated ini.
//!
//! Curated quick-setting fields are emitted first, followed by the generic
//! options-browser overrides (`GameSettings::overrides`) and any legacy extra
//! cvars, so later values win if the same cvar is present twice.

use anyhow::{Result, bail};

use crate::model::GameSettings;

/// `gl_texture_filter` values from UZDoom's `FilterModes` option list.
/// Labels mirror UZDoom's own `FilterModes` option list and menu order.
pub const TEXTURE_FILTER_OPTIONS: &[(u8, &str)] = &[
    (0, "None"),
    (1, "None (nearest mipmap)"),
    (5, "None (linear mipmap)"),
    (6, "None (trilinear)"),
    (2, "Linear"),
    (3, "Bilinear"),
    (4, "Trilinear"),
];

pub fn validate_cvar_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && name.len() <= 64
}

pub fn validate_cvar_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.chars().any(|c| c.is_control())
        && !value.contains('\0')
        && !value.starts_with('+')
}

/// Returns friendly validation errors. Empty means valid.
pub fn validate_settings(settings: &GameSettings) -> Vec<String> {
    let mut errors = Vec::new();

    match (settings.width, settings.height) {
        (Some(w), Some(h)) => {
            if !(320..=16_384).contains(&w) || !(320..=16_384).contains(&h) {
                errors.push("Resolution must be between 320 and 16384 pixels.".to_string());
            }
        }
        (None, None) => {}
        _ => errors.push("Set both width and height, or neither.".to_string()),
    }

    if let Some(adapter) = settings.video_adapter
        && adapter > 64
    {
        errors.push("Monitor selection must be between 0 and 64.".to_string());
    }
    if let Some(fps) = settings.max_fps
        && fps > 1000
    {
        errors.push("FPS cap must be between 0 and 1000 (0 = uncapped).".to_string());
    }
    for (label, value) in [
        ("Music volume", settings.music_volume),
        ("SFX volume", settings.sfx_volume),
    ] {
        if let Some(v) = value
            && !(0.0..=1.0).contains(&v)
        {
            errors.push(format!("{label} must be between 0 and 1."));
        }
    }
    if let Some(v) = settings.mouse_sensitivity
        && !(0.1..=20.0).contains(&v)
    {
        errors.push("Mouse sensitivity must be between 0.1 and 20.".to_string());
    }
    if let Some(filter) = settings.texture_filter
        && !TEXTURE_FILTER_OPTIONS.iter().any(|(v, _)| *v == filter)
    {
        errors.push("Unknown texture filter value.".to_string());
    }
    errors.extend(crate::keymap::validate_keymap(&settings.keymap));
    // Generic options-browser overrides.
    for (name, value) in &settings.overrides {
        if !validate_cvar_name(name) {
            errors.push(format!(
                "Invalid option name '{name}' (letters, digits, '_' and '.' only)."
            ));
        }
        if !validate_cvar_value(value.trim()) {
            errors.push(format!(
                "Invalid value for option '{name}' (single line, non-empty, must not start with '+')."
            ));
        }
    }
    // Legacy entries (normally migrated to `overrides` when state loads).
    for cvar in &settings.extra_cvars {
        if !validate_cvar_name(&cvar.name) {
            errors.push(format!(
                "Invalid cvar name '{}' (letters, digits, '_' and '.' only).",
                cvar.name
            ));
        }
        if !validate_cvar_value(&cvar.value) {
            errors.push(format!(
                "Invalid value for cvar '{}' (single line, non-empty).",
                cvar.name
            ));
        }
    }
    errors
}

/// Translate settings to ordered `+cvar value` argument pairs.
pub fn to_cvar_args(settings: &GameSettings) -> Result<Vec<String>> {
    let errors = validate_settings(settings);
    if let Some(first) = errors.first() {
        bail!("{first}");
    }

    let mut args = Vec::new();
    let mut push = |name: &str, value: String| {
        args.push(format!("+{name}"));
        args.push(value);
    };

    if let Some(v) = settings.fullscreen {
        push("vid_fullscreen", bool_arg(v));
    }
    if let Some(v) = settings.video_adapter {
        push("vid_adapter", v.to_string());
    }
    if let (Some(w), Some(h)) = (settings.width, settings.height) {
        push("vid_defwidth", w.to_string());
        push("vid_defheight", h.to_string());
        // Window size cvars (win_w/win_h/win_x/win_y) for the Wayland
        // fractional-scaling fix are added by `launch::window_fix_args`, which
        // can be turned off globally in Global settings.
    }
    if let Some(v) = settings.vsync {
        push("vid_vsync", bool_arg(v));
    }
    if let Some(v) = settings.max_fps {
        push("vid_maxfps", v.to_string());
    }
    if let Some(v) = settings.music_volume {
        push("snd_musicvolume", format_float(v));
    }
    if let Some(v) = settings.sfx_volume {
        push("snd_sfxvolume", format_float(v));
    }
    if let Some(v) = settings.mouse_sensitivity {
        // UZDoom 5 split mouse sensitivity into per-axis cvars; the quick
        // setting drives both axes equally (the full options browser can set
        // m_sensitivity_x and m_sensitivity_y independently).
        push("m_sensitivity_x", format_float(v));
        push("m_sensitivity_y", format_float(v));
    }
    if let Some(v) = settings.always_run {
        push("cl_run", bool_arg(v));
    }
    if let Some(v) = settings.crosshair {
        push("crosshair", bool_arg(v));
    }
    if let Some(v) = settings.dynamic_lights {
        push("r_dynlights", bool_arg(v));
    }
    if let Some(v) = settings.texture_filter {
        push("gl_texture_filter", v.to_string());
    }
    // Full options-browser overrides. BTreeMap iteration gives deterministic
    // argument order; profile overrides have already replaced global keys with
    // the same name during `GameSettings::overlay`.
    for (name, value) in &settings.overrides {
        push(name, value.trim().to_string());
    }
    // Legacy entries kept for callers that did not go through state loading.
    for cvar in &settings.extra_cvars {
        push(
            &cvar.name.to_ascii_lowercase(),
            cvar.value.trim().to_string(),
        );
    }

    Ok(args)
}

fn bool_arg(v: bool) -> String {
    if v { "1".to_string() } else { "0".to_string() }
}

fn format_float(v: f32) -> String {
    let s = format!("{v:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CvarSetting;

    #[test]
    fn cvars_are_ordered_and_typed() {
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("gl_tonemap".to_string(), "2".to_string());
        overrides.insert("cl_customizeinvulmap".to_string(), "true".to_string());
        let settings = GameSettings {
            fullscreen: Some(true),
            width: Some(1920),
            height: Some(1080),
            vsync: Some(false),
            max_fps: Some(144),
            music_volume: Some(0.5),
            sfx_volume: Some(0.7),
            mouse_sensitivity: Some(1.25),
            always_run: Some(true),
            crosshair: Some(true),
            dynamic_lights: Some(true),
            texture_filter: Some(6),
            overrides,
            ..Default::default()
        };
        let args = to_cvar_args(&settings).unwrap();
        assert_eq!(
            args,
            vec![
                "+vid_fullscreen",
                "1",
                "+vid_defwidth",
                "1920",
                "+vid_defheight",
                "1080",
                "+vid_vsync",
                "0",
                "+vid_maxfps",
                "144",
                "+snd_musicvolume",
                "0.5",
                "+snd_sfxvolume",
                "0.7",
                "+m_sensitivity_x",
                "1.25",
                "+m_sensitivity_y",
                "1.25",
                "+cl_run",
                "1",
                "+crosshair",
                "1",
                "+r_dynlights",
                "1",
                "+gl_texture_filter",
                "6",
                "+cl_customizeinvulmap",
                "true",
                "+gl_tonemap",
                "2",
            ]
        );
    }

    #[test]
    fn bad_extra_cvars_are_rejected() {
        let settings = GameSettings {
            extra_cvars: vec![CvarSetting {
                name: "bad name".into(),
                value: "1".into(),
            }],
            ..Default::default()
        };
        assert!(to_cvar_args(&settings).is_err());

        let settings = GameSettings {
            extra_cvars: vec![CvarSetting {
                name: "snd_musicvolume".into(),
                value: "+quit".into(),
            }],
            ..Default::default()
        };
        assert!(to_cvar_args(&settings).is_err());
    }

    #[test]
    fn invalid_overrides_are_rejected() {
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("bad name".to_string(), "1".to_string());
        let settings = GameSettings {
            overrides,
            ..Default::default()
        };
        assert!(to_cvar_args(&settings).is_err());

        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("cl_run".to_string(), "+quit".to_string());
        let settings = GameSettings {
            overrides,
            ..Default::default()
        };
        assert!(to_cvar_args(&settings).is_err());

        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("cl_run".to_string(), "   ".to_string());
        let settings = GameSettings {
            overrides,
            ..Default::default()
        };
        assert!(to_cvar_args(&settings).is_err());
    }

    #[test]
    fn texture_filter_accepts_all_uzdoom_modes() {
        for value in 0u8..=6 {
            let settings = GameSettings {
                texture_filter: Some(value),
                ..Default::default()
            };
            assert!(validate_settings(&settings).is_empty(), "mode {value}");
        }
        let settings = GameSettings {
            texture_filter: Some(7),
            ..Default::default()
        };
        assert!(!validate_settings(&settings).is_empty());
    }

    #[test]
    fn video_adapter_is_validated_and_emitted() {
        let settings = GameSettings {
            video_adapter: Some(2),
            ..Default::default()
        };
        let args = to_cvar_args(&settings).unwrap();
        assert!(
            args.windows(2).any(|pair| pair == ["+vid_adapter", "2"]),
            "missing vid_adapter pair in {args:?}"
        );
        let invalid = GameSettings {
            video_adapter: Some(65),
            ..Default::default()
        };
        assert!(!validate_settings(&invalid).is_empty());
        for adapter in 0..=64 {
            assert!(
                validate_settings(&GameSettings {
                    video_adapter: Some(adapter),
                    ..Default::default()
                })
                .is_empty()
            );
        }
    }

    #[test]
    fn overlay_replaces_fields_and_merges_overrides() {
        let global = GameSettings {
            fullscreen: Some(true),
            video_adapter: Some(2),
            max_fps: Some(120),
            width: Some(3840),
            height: Some(2160),
            ..Default::default()
        };
        let mut global = global;
        global.overrides.insert("gl_tonemap".into(), "1".into());
        global.overrides.insert("r_dynlights".into(), "true".into());
        let mut local = GameSettings {
            fullscreen: Some(false),
            video_adapter: Some(0),
            ..Default::default()
        };
        local.overrides.insert("gl_tonemap".into(), "3".into());
        local.overrides.insert("snd_hrtf".into(), "1".into());
        let merged = global.overlay(&local);
        assert_eq!(merged.fullscreen, Some(false));
        assert_eq!(merged.video_adapter, Some(0));
        let inherited = global.overlay(&GameSettings::default());
        assert_eq!(inherited.video_adapter, Some(2));
        assert_eq!(merged.max_fps, Some(120));
        assert_eq!(merged.width, Some(3840));
        assert_eq!(
            merged.overrides.get("gl_tonemap").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            merged.overrides.get("r_dynlights").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            merged.overrides.get("snd_hrtf").map(String::as_str),
            Some("1")
        );
    }
}
