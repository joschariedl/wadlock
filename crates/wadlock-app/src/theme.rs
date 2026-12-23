//! Wadlock's visual language: a dark "ember + obsidian" palette, Barlow
//! typography, and compact, rounded surfaces.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
    vec2,
};

// ── Palette ────────────────────────────────────────────────────────────────

pub const BG: Color32 = Color32::from_rgb(10, 12, 17);
pub const SIDEBAR: Color32 = Color32::from_rgb(13, 16, 23);
pub const CARD: Color32 = Color32::from_rgb(20, 24, 35);
pub const CARD_HOVER: Color32 = Color32::from_rgb(26, 31, 46);
pub const ELEVATED: Color32 = Color32::from_rgb(29, 34, 50);
pub const INPUT: Color32 = Color32::from_rgb(14, 17, 26);
pub const BORDER: Color32 = Color32::from_rgb(37, 43, 60);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(54, 62, 86);

pub const ACCENT: Color32 = Color32::from_rgb(232, 93, 61);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(247, 118, 84);
pub const ACCENT_DARK: Color32 = Color32::from_rgb(160, 56, 36);
pub const GOLD: Color32 = Color32::from_rgb(242, 184, 75);
pub const SUCCESS: Color32 = Color32::from_rgb(87, 192, 138);
pub const WARNING: Color32 = Color32::from_rgb(229, 180, 84);
pub const DANGER: Color32 = Color32::from_rgb(239, 93, 93);
pub const INFO: Color32 = Color32::from_rgb(109, 167, 245);

// Official UZDoom brand colours (from UZDoom's branding/source/Color Guide).
pub const UZDOOM_CYAN: Color32 = Color32::from_rgb(46, 237, 252);
pub const UZDOOM_TEAL: Color32 = Color32::from_rgb(3, 63, 83);

pub const TEXT: Color32 = Color32::from_rgb(242, 239, 233);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(164, 168, 182);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(108, 114, 134);
pub const ON_ACCENT: Color32 = Color32::from_rgb(255, 250, 244);

// ── Fonts ──────────────────────────────────────────────────────────────────

const F_REGULAR: &str = "barlow-regular";
const F_MEDIUM: &str = "barlow-medium";
const F_SEMIBOLD: &str = "barlow-semibold";
const F_DISPLAY: &str = "barlow-condensed-semibold";
const F_DISPLAY_BOLD: &str = "barlow-condensed-bold";

fn named(name: &str) -> FontFamily {
    FontFamily::Name(Arc::from(name))
}

pub fn body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, named("wadlock-medium"))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, named("wadlock-semibold"))
}

/// Condensed semibold — section headings and titles.
pub fn display(size: f32) -> FontId {
    FontId::new(size, named("wadlock-display"))
}

/// Condensed bold — hero titles and the wordmark.
pub fn display_bold(size: f32) -> FontId {
    FontId::new(size, named("wadlock-display-bold"))
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    for (name, bytes) in [
        (
            F_REGULAR,
            &include_bytes!("../assets/fonts/Barlow-Regular.ttf")[..],
        ),
        (
            F_MEDIUM,
            &include_bytes!("../assets/fonts/Barlow-Medium.ttf")[..],
        ),
        (
            F_SEMIBOLD,
            &include_bytes!("../assets/fonts/Barlow-SemiBold.ttf")[..],
        ),
        (
            F_DISPLAY,
            &include_bytes!("../assets/fonts/BarlowCondensed-SemiBold.ttf")[..],
        ),
        (
            F_DISPLAY_BOLD,
            &include_bytes!("../assets/fonts/BarlowCondensed-Bold.ttf")[..],
        ),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }

    // Keep the built-in symbol/emoji fallbacks at the end of every family.
    let fallbacks: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let mut family = |name: &str, primary: &[&str]| {
        let mut list: Vec<String> = primary.iter().map(|s| (*s).to_owned()).collect();
        for fallback in &fallbacks {
            if !list.contains(fallback) {
                list.push(fallback.clone());
            }
        }
        fonts.families.insert(named(name), list);
    };

    family("wadlock-medium", &[F_MEDIUM, F_REGULAR]);
    family("wadlock-semibold", &[F_SEMIBOLD, F_MEDIUM, F_REGULAR]);
    family("wadlock-display", &[F_DISPLAY, F_SEMIBOLD, F_REGULAR]);
    family(
        "wadlock-display-bold",
        &[F_DISPLAY_BOLD, F_DISPLAY, F_SEMIBOLD, F_REGULAR],
    );

    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.clear();
    proportional.extend([F_REGULAR, F_MEDIUM, F_SEMIBOLD].map(str::to_owned));
    for fallback in &fallbacks {
        if !proportional.contains(fallback) {
            proportional.push(fallback.clone());
        }
    }

    ctx.set_fonts(fonts);
}

// ── Style ──────────────────────────────────────────────────────────────────

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();

    style.text_styles.insert(TextStyle::Small, body(12.0));
    style.text_styles.insert(TextStyle::Body, body(14.5));
    style.text_styles.insert(TextStyle::Button, medium(14.5));
    style.text_styles.insert(TextStyle::Heading, display(24.0));
    style.text_styles.insert(TextStyle::Monospace, mono(13.0));

    style.spacing.item_spacing = vec2(8.0, 8.0);
    style.spacing.button_padding = vec2(14.0, 7.0);
    style.spacing.interact_size = vec2(36.0, 34.0);
    style.spacing.combo_width = 170.0;
    style.spacing.indent = 18.0;
    style.spacing.window_margin = egui::Margin::same(14);
    style.spacing.menu_margin = egui::Margin::same(8);
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_width = 9.0;
    style.spacing.scroll.floating_width = 7.0;
    style.spacing.scroll.handle_min_length = 36.0;

    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = None;
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = INPUT;
    visuals.faint_bg_color = CARD;
    visuals.window_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.hyperlink_color = GOLD;
    visuals.warn_fg_color = WARNING;
    visuals.error_fg_color = DANGER;
    visuals.selection.bg_fill =
        Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 110);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_HOVER);

    let w = &mut visuals.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.weak_bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = CornerRadius::same(10);

    w.inactive.bg_fill = ELEVATED;
    w.inactive.weak_bg_fill = ELEVATED;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = CornerRadius::same(8);

    w.hovered.bg_fill = CARD_HOVER;
    w.hovered.weak_bg_fill = CARD_HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.corner_radius = CornerRadius::same(8);
    w.hovered.expansion = 0.0;

    w.active.bg_fill = ELEVATED;
    w.active.weak_bg_fill = ELEVATED;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.0, TEXT);
    w.active.corner_radius = CornerRadius::same(8);
    w.active.expansion = 0.0;

    w.open.bg_fill = ELEVATED;
    w.open.weak_bg_fill = ELEVATED;
    w.open.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = CornerRadius::same(8);

    style.visuals = visuals;

    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

// ── Small color helpers ────────────────────────────────────────────────────

/// Same hue with a custom alpha (0..=255).
pub fn alpha(color: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// A very dark translucent wash used behind floating cards.
pub fn scrim(a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(5, 6, 10, a)
}
