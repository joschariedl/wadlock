//! Shared settings controls used by Global Settings and the profile Settings
//! tab: tri-state rows (inherit / on / off), optional sliders, the extra-cvar
//! editor, and the complete game-settings form.

use std::ops::RangeInclusive;

use eframe::egui::{self, Align, DragValue, Layout, Margin, RichText, Slider, TextEdit, Ui};
use wadlock_core::model::{CvarSetting, GameSettings};
use wadlock_core::settings::{TEXTURE_FILTER_OPTIONS, validate_cvar_name, validate_cvar_value};

use crate::theme::{self, *};
use crate::widgets::{Btn, BtnKind, Icon, IconBtn, card_frame};

// ── Layout helpers ─────────────────────────────────────────────────────────

/// A card with a display heading, an optional one-line subtitle and contents.
pub fn panel_card(ui: &mut Ui, title: &str, subtitle: &str, add: impl FnOnce(&mut Ui)) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).font(theme::display(21.0)).color(TEXT));
        if !subtitle.is_empty() {
            ui.add_space(1.0);
            ui.label(
                RichText::new(subtitle)
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
            );
        }
        ui.add_space(10.0);
        add(ui);
    });
    ui.add_space(14.0);
}

/// A label + help text on the left, control(s) right-aligned on the right.
/// The `control` closure runs in a right-to-left layout, so add widgets in
/// visual right-to-left order (rightmost first).
pub fn setting_row(ui: &mut Ui, title: &str, help: &str, control: impl FnOnce(&mut Ui)) {
    if ui.available_width() < 520.0 {
        // Narrow layout: stack the control underneath.
        ui.label(RichText::new(title).font(theme::semibold(14.5)).color(TEXT));
        if !help.is_empty() {
            ui.label(
                RichText::new(help)
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
        }
        ui.add_space(2.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(2.0);
            control(ui);
        });
    } else {
        ui.horizontal(|ui| {
            let avail = ui.available_width();
            let left_w = (avail - 310.0).max(170.0);
            ui.vertical(|ui| {
                ui.set_max_width(left_w);
                ui.label(RichText::new(title).font(theme::semibold(14.5)).color(TEXT));
                if !help.is_empty() {
                    ui.add_space(-2.0);
                    ui.label(
                        RichText::new(help)
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    );
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(2.0);
                control(ui);
            });
        });
    }
    ui.add_space(6.0);
}

pub fn row_divider(ui: &mut Ui) {
    ui.add_space(2.0);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0, alpha(BORDER, 170));
    ui.add_space(6.0);
}

pub fn sub_heading(ui: &mut Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(text.to_uppercase())
            .font(theme::semibold(11.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(2.0);
}

// ── Tri-state / optional controls (expected inside an RTL control slot) ────

fn seg_kind(selected: bool) -> BtnKind {
    if selected {
        BtnKind::Primary
    } else {
        BtnKind::Secondary
    }
}

/// Optional boolean as three small segmented buttons: [none] [On] [Off].
pub fn opt_bool(ui: &mut Ui, value: &mut Option<bool>, none_label: &str) -> bool {
    let mut changed = false;
    let current = *value;
    if ui
        .add(
            Btn::new("Off")
                .small()
                .height(29.0)
                .kind(seg_kind(current == Some(false))),
        )
        .clicked()
    {
        *value = Some(false);
        changed = current != Some(false);
    }
    if ui
        .add(
            Btn::new("On")
                .small()
                .height(29.0)
                .kind(seg_kind(current == Some(true))),
        )
        .clicked()
    {
        *value = Some(true);
        changed = current != Some(true);
    }
    if ui
        .add(
            Btn::new(none_label)
                .small()
                .height(29.0)
                .kind(seg_kind(current.is_none())),
        )
        .clicked()
    {
        *value = None;
        changed = current.is_some();
    }
    changed
}

/// Optional 0..=1 slider displayed as a percentage.
pub fn opt_percent(ui: &mut Ui, value: &mut Option<f32>, none_label: &str, initial: f32) -> bool {
    let mut changed = false;
    if let Some(v) = value.as_mut() {
        if ui
            .add(IconBtn::ghost(Icon::Close).size(26.0).icon_scale(0.40))
            .on_hover_text(format!("Reset to {none_label}"))
            .clicked()
        {
            *value = None;
            return true;
        }
        ui.label(
            RichText::new(format!("{:.0}%", *v * 100.0))
                .font(theme::medium(13.0))
                .color(TEXT),
        );
        ui.spacing_mut().slider_width = 128.0;
        let mut val = *v;
        if ui
            .add(
                Slider::new(&mut val, 0.0..=1.0)
                    .show_value(false)
                    .step_by(0.01),
            )
            .changed()
        {
            *v = val.clamp(0.0, 1.0);
            changed = true;
        }
    } else {
        if ui.add(Btn::new("Override").small().height(29.0)).clicked() {
            *value = Some(initial.clamp(0.0, 1.0));
            changed = true;
        }
        ui.label(
            RichText::new(none_label)
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
        );
    }
    changed
}

/// Optional numeric value edited with a drag field.
#[allow(clippy::too_many_arguments)]
pub fn opt_drag(
    ui: &mut Ui,
    value: &mut Option<f32>,
    range: RangeInclusive<f32>,
    speed: f32,
    decimals: usize,
    none_label: &str,
    initial: f32,
    suffix: &str,
) -> bool {
    let mut changed = false;
    if let Some(v) = value.as_mut() {
        if ui
            .add(IconBtn::ghost(Icon::Close).size(26.0).icon_scale(0.40))
            .on_hover_text(format!("Reset to {none_label}"))
            .clicked()
        {
            *value = None;
            return true;
        }
        let mut val = *v;
        let resp = ui.add(
            DragValue::new(&mut val)
                .range(range.clone())
                .speed(speed)
                .fixed_decimals(decimals)
                .suffix(suffix),
        );
        if resp.changed() {
            *v = val;
            changed = true;
        }
    } else {
        if ui.add(Btn::new("Override").small().height(29.0)).clicked() {
            *value = Some(initial.clamp(*range.start(), *range.end()));
            changed = true;
        }
        ui.label(
            RichText::new(none_label)
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
        );
    }
    changed
}

/// Optional integer value edited with a drag field.
#[allow(clippy::too_many_arguments)]
pub fn opt_drag_u32(
    ui: &mut Ui,
    value: &mut Option<u32>,
    range: RangeInclusive<u32>,
    speed: f32,
    none_label: &str,
    initial: u32,
    suffix: &str,
) -> bool {
    let mut changed = false;
    if let Some(v) = value.as_mut() {
        if ui
            .add(IconBtn::ghost(Icon::Close).size(26.0).icon_scale(0.40))
            .on_hover_text(format!("Reset to {none_label}"))
            .clicked()
        {
            *value = None;
            return true;
        }
        let mut val = *v;
        if ui
            .add(
                DragValue::new(&mut val)
                    .range(range.clone())
                    .speed(speed)
                    .suffix(suffix),
            )
            .changed()
        {
            *v = val;
            changed = true;
        }
    } else {
        if ui.add(Btn::new("Override").small().height(29.0)).clicked() {
            *value = Some(initial.clamp(*range.start(), *range.end()));
            changed = true;
        }
        ui.label(
            RichText::new(none_label)
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
        );
    }
    changed
}

/// Optional choice rendered as a combo box.
pub fn opt_choice<T: PartialEq + Copy>(
    ui: &mut Ui,
    salt: &str,
    value: &mut Option<T>,
    none_label: &str,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let current_label = match *value {
        None => none_label.to_owned(),
        Some(v) => options
            .iter()
            .find(|(o, _)| *o == v)
            .map(|(_, label)| (*label).to_owned())
            .unwrap_or_else(|| "Unknown".to_owned()),
    };
    egui::ComboBox::from_id_salt(salt)
        .selected_text(
            RichText::new(current_label)
                .font(theme::medium(13.5))
                .color(if value.is_some() { TEXT } else { TEXT_MUTED }),
        )
        .width(206.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(
                    value.is_none(),
                    RichText::new(none_label).font(theme::body(13.5)),
                )
                .clicked()
                && value.is_some()
            {
                *value = None;
                changed = true;
            }
            for (opt, label) in options {
                let selected = *value == Some(*opt);
                if ui
                    .selectable_label(selected, RichText::new(*label).font(theme::body(13.5)))
                    .clicked()
                    && !selected
                {
                    *value = Some(*opt);
                    changed = true;
                }
            }
        });
    changed
}

// ── Extra cvars editor ─────────────────────────────────────────────────────

pub fn extra_cvars_editor(ui: &mut Ui, cvars: &mut Vec<CvarSetting>) -> bool {
    let mut changed = false;
    if cvars.is_empty() {
        ui.label(
            RichText::new("No custom cvars. Standard settings above cover the common ones.")
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
        );
        ui.add_space(6.0);
    }
    let mut remove: Option<usize> = None;
    for (index, cvar) in cvars.iter_mut().enumerate() {
        ui.push_id(("cvar", index), |ui| {
            ui.horizontal(|ui| {
                let avail = ui.available_width();
                let name_w = ((avail - 26.0 - 140.0 - 24.106) * 0.5).clamp(120.0, 280.0);
                let value_w = (avail - 26.0 - name_w - 8.33).clamp(90.0, 240.0);
                let name_resp = ui.add(
                    TextEdit::singleline(&mut cvar.name)
                        .hint_text("cvar_name")
                        .font(theme::mono(13.0))
                        .desired_width(name_w)
                        .margin(Margin::symmetric(8, 6)),
                );
                let value_resp = ui.add(
                    TextEdit::singleline(&mut cvar.value)
                        .hint_text("value")
                        .font(theme::mono(13.0))
                        .desired_width(value_w)
                        .margin(Margin::symmetric(8, 6)),
                );
                if name_resp.changed() || value_resp.changed() {
                    changed = true;
                }
                if ui
                    .add(IconBtn::ghost(Icon::Trash).size(30.0))
                    .on_hover_text("Remove this cvar")
                    .clicked()
                {
                    remove = Some(index);
                }
            });
            let name_ok = validate_cvar_name(&cvar.name);
            let value_ok = validate_cvar_value(&cvar.value);
            if !name_ok || !value_ok {
                let msg = if cvar.name.trim().is_empty() {
                    "Enter a cvar name (letters, digits, '_' and '.').".to_owned()
                } else if !name_ok {
                    format!("'{}' is not a valid cvar name.", cvar.name)
                } else {
                    format!(
                        "The value for '{}' must be a non-empty single line and not start with '+'.",
                        cvar.name
                    )
                };
                ui.label(RichText::new(msg).font(theme::body(12.0)).color(WARNING));
            }
        });
    }
    if let Some(index) = remove {
        cvars.remove(index);
        changed = true;
    }
    ui.add_space(2.0);
    if ui
        .add(Btn::new("Add cvar").small().icon(Icon::Plus))
        .on_hover_text("Add a custom UZDoom console variable")
        .clicked()
    {
        cvars.push(CvarSetting {
            name: String::new(),
            value: String::new(),
        });
        changed = true;
    }
    changed
}

// ── The complete settings form ─────────────────────────────────────────────

/// Render every game setting. `global` is `Some` when editing profile
/// overrides layered on top of global settings, `None` for global defaults
/// (where "Default" means the engine default). Returns true if anything
/// changed.
pub fn settings_controls(
    ui: &mut Ui,
    settings: &mut GameSettings,
    global: Option<&GameSettings>,
) -> bool {
    let mut changed = false;
    let profile_mode = global.is_some();
    let none_label = if profile_mode { "Inherit" } else { "Default" };

    // Display ───────────────────────────────────────────────────────────
    sub_heading(ui, "Display");
    setting_row(
        ui,
        "Fullscreen",
        if profile_mode {
            "Start on the display. Inherit uses the global choice."
        } else {
            "Start UZDoom fullscreen. Default leaves it to the engine config."
        },
        |ui| {
            changed |= opt_bool(ui, &mut settings.fullscreen, none_label);
        },
    );
    row_divider(ui);

    setting_row(
        ui,
        "Resolution",
        "Window size in pixels (vid_defwidth / vid_defheight and win_w / win_h). On Wayland with fractional scaling, choose your monitor's native resolution (for example 3840×2160) so fullscreen isn't cut off with black edges.",
        |ui| {
            let has_res = settings.width.is_some() || settings.height.is_some();
            if has_res {
                if ui
                    .add(IconBtn::ghost(Icon::Close).size(26.0).icon_scale(0.40))
                    .on_hover_text(format!("Reset to {none_label}"))
                    .clicked()
                {
                    settings.width = None;
                    settings.height = None;
                    changed = true;
                } else {
                    let mut h = settings.height.unwrap_or(1080);
                    let mut w = settings.width.unwrap_or(1920);
                    if ui
                        .add(DragValue::new(&mut h).range(320..=16384).speed(10.0))
                        .changed()
                    {
                        settings.height = Some(h);
                        settings.width = Some(settings.width.unwrap_or(1920));
                        changed = true;
                    }
                    ui.label(RichText::new("x").font(theme::body(13.0)).color(TEXT_FAINT));
                    if ui
                        .add(DragValue::new(&mut w).range(320..=16384).speed(10.0))
                        .changed()
                    {
                        settings.width = Some(w);
                        settings.height = Some(settings.height.unwrap_or(1080));
                        changed = true;
                    }
                }
            } else {
                let init_w = global.and_then(|g| g.width).unwrap_or(1920);
                let init_h = global.and_then(|g| g.height).unwrap_or(1080);
                if ui.add(Btn::new("Override").small().height(29.0)).clicked() {
                    settings.width = Some(init_w);
                    settings.height = Some(init_h);
                    changed = true;
                }
                ui.label(
                    RichText::new(none_label)
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                );
            }
        },
    );
    row_divider(ui);

    setting_row(
        ui,
        "Vertical sync",
        "Synchronise frames with the display to avoid screen tearing.",
        |ui| {
            changed |= opt_bool(ui, &mut settings.vsync, none_label);
        },
    );
    row_divider(ui);

    setting_row(
        ui,
        "FPS cap",
        "Limit the frame rate with vid_maxfps. 0 means uncapped.",
        |ui| {
            changed |= opt_drag_u32(
                ui,
                &mut settings.max_fps,
                0..=1000,
                5.0,
                none_label,
                global.and_then(|g| g.max_fps).unwrap_or(0),
                " fps",
            );
        },
    );
    row_divider(ui);

    setting_row(
        ui,
        "Texture filtering",
        "Filtering mode for world textures (gl_texture_filter).",
        |ui| {
            changed |= opt_choice(
                ui,
                "texture_filter",
                &mut settings.texture_filter,
                none_label,
                TEXTURE_FILTER_OPTIONS,
            );
        },
    );

    ui.add_space(12.0);
    sub_heading(ui, "Audio");
    setting_row(
        ui,
        "Music volume",
        "Music playback level (snd_musicvolume).",
        |ui| {
            changed |= opt_percent(
                ui,
                &mut settings.music_volume,
                none_label,
                global.and_then(|g| g.music_volume).unwrap_or(0.5),
            );
        },
    );
    row_divider(ui);
    setting_row(
        ui,
        "Sound effects volume",
        "Weapons, monsters and ambience (snd_sfxvolume).",
        |ui| {
            changed |= opt_percent(
                ui,
                &mut settings.sfx_volume,
                none_label,
                global.and_then(|g| g.sfx_volume).unwrap_or(0.7),
            );
        },
    );

    ui.add_space(12.0);
    sub_heading(ui, "Controls & gameplay");
    setting_row(
        ui,
        "Mouse sensitivity",
        "Look speed for mouse input (mouse_sensitivity).",
        |ui| {
            changed |= opt_drag(
                ui,
                &mut settings.mouse_sensitivity,
                0.1..=20.0,
                0.05,
                2,
                none_label,
                global.and_then(|g| g.mouse_sensitivity).unwrap_or(1.0),
                "",
            );
        },
    );
    row_divider(ui);
    setting_row(
        ui,
        "Always run",
        "Move forward by default instead of walking (cl_run).",
        |ui| {
            changed |= opt_bool(ui, &mut settings.always_run, none_label);
        },
    );
    row_divider(ui);
    setting_row(
        ui,
        "Crosshair",
        "Draw a crosshair in the centre of the view (crosshair).",
        |ui| {
            changed |= opt_bool(ui, &mut settings.crosshair, none_label);
        },
    );
    row_divider(ui);
    setting_row(
        ui,
        "Dynamic lights",
        "Coloured lights from projectiles and decorations (gl_lights).",
        |ui| {
            changed |= opt_bool(ui, &mut settings.dynamic_lights, none_label);
        },
    );

    ui.add_space(12.0);
    sub_heading(ui, "Extra cvars");
    ui.label(
        RichText::new(
            "Each entry is passed to UZDoom at launch as +name value. Later entries win if two set the same cvar.",
        )
        .font(theme::body(12.5))
        .color(TEXT_FAINT),
    );
    ui.add_space(6.0);
    changed |= extra_cvars_editor(ui, &mut settings.extra_cvars);

    changed
}
