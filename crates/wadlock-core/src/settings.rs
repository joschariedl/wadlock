//! Validation and UZDoom command-line translation for global/per-profile
//! launch settings. These are passed as `+cvar value` pairs, so they apply for
//! the session and never require editing UZDoom's large generated ini.

use anyhow::{Result, bail};

use crate::model::GameSettings;

pub const TEXTURE_FILTER_OPTIONS: &[(u8, &str)] = &[
    (0, "None (nearest)"),
    (2, "Linear"),
    (3, "Bilinear"),
    (4, "Trilinear (engine default)"),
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
    if let (Some(w), Some(h)) = (settings.width, settings.height) {
        push("vid_defwidth", w.to_string());
        push("vid_defheight", h.to_string());
        // Keep the SDL window the same size as the chosen resolution. UZDoom
        // defaults win_w/win_h to 80% of the detected display when they are
        // unset (-1); under Wayland fractional scaling (XWayland) that smaller
        // window can be clipped, showing black areas at the bottom and right.
        // Passing the window size also makes windowed play use the resolution
        // chosen here instead of the ini's last window size.
        push("win_w", w.to_string());
        push("win_h", h.to_string());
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
        push("mouse_sensitivity", format_float(v));
    }
    if let Some(v) = settings.always_run {
        push("cl_run", bool_arg(v));
    }
    if let Some(v) = settings.crosshair {
        push("crosshair", bool_arg(v));
    }
    if let Some(v) = settings.dynamic_lights {
        push("gl_lights", bool_arg(v));
    }
    if let Some(v) = settings.texture_filter {
        push("gl_texture_filter", v.to_string());
    }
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
        let settings = GameSettings {
            fullscreen: Some(true),
            width: Some(1920),
            height: Some(1080),
            vsync: Some(false),
            max_fps: Some(144),
            music_volume: Some(0.5),
            always_run: Some(true),
            texture_filter: Some(4),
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
                "+win_w",
                "1920",
                "+win_h",
                "1080",
                "+vid_vsync",
                "0",
                "+vid_maxfps",
                "144",
                "+snd_musicvolume",
                "0.5",
                "+cl_run",
                "1",
                "+gl_texture_filter",
                "4",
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
    fn overlay_replaces_fields() {
        let global = GameSettings {
            fullscreen: Some(true),
            max_fps: Some(120),
            ..Default::default()
        };
        let local = GameSettings {
            fullscreen: Some(false),
            ..Default::default()
        };
        let merged = global.overlay(&local);
        assert_eq!(merged.fullscreen, Some(false));
        assert_eq!(merged.max_fps, Some(120));
    }
}
