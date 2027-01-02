//! Reusable painted widgets: icons, buttons, pills, cards and gradients.
//!
//! Everything here is drawn with egui's painter so the app keeps one visual
//! language without shipping an icon font. Text glyphs in the UI are limited
//! to what Barlow and the system fallback cover; symbols are painted.

use std::borrow::Cow;

use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, Label, Layout, Margin, Mesh, Painter, Pos2,
    Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextureHandle, Ui, Vec2, pos2,
    vec2,
};
use eframe::egui::{Image, Widget};

use crate::theme::{self, *};

pub const R_LG: u8 = 16;
pub const R_MD: u8 = 12;

// ── Icons ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Library,
    Engine,
    Mods,
    Map,
    Settings,
    Plus,
    Play,
    Search,
    Folder,
    Trash,
    Refresh,
    Desktop,
    Download,
    Backup,
    Restore,
    Star,
    StarFilled,
    Check,
    Warning,
    Info,
    Close,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Lock,
    Picture,
    Options,
    Link,
    Keyboard,
    Grip,
    Edit,
    More,
    ChevronDown,
    ChevronRight,
    GitHub,
    Globe,
}

/// Row bitmasks for the WADlock pixel-W logo: 9 rows of 11 columns, each bit
/// marking a rounded cyan dot (60 dots total).
const PIXEL_W_ROWS: [u16; 9] = [1571, 1651, 1911, 886, 990, 990, 990, 396, 396];

/// Paint the WADlock logo's pixel-W braille dots fitted inside `rect` in a
/// single colour, for use as a UI glyph (the WADlock Settings nav icon). A 7×5
/// dot-matrix reduction of the 11×9 logo W keeps the dots legible at 17 px.
fn paint_pixel_w_dots(painter: &Painter, rect: Rect, color: Color32) {
    const ROWS: [u16; 5] = [
        0b1001001, // top corners + centre peak
        0b1001001, 0b1011101, 0b1101011, 0b0100010, // two feet
    ];
    const COLS: usize = 7;
    let s = rect.width().min(rect.height());
    let extent = s * 0.90;
    let step_x = extent / COLS as f32;
    let step_y = step_x * 1.28;
    let dot = step_x * 0.72;
    let grid_w = step_x * COLS as f32;
    let grid_h = step_y * (ROWS.len() - 1) as f32 + dot;
    let x0 = rect.center().x - grid_w / 2.0 + step_x / 2.0;
    let y0 = rect.center().y - grid_h / 2.0 + dot / 2.0;
    for (row, &mask) in ROWS.iter().enumerate() {
        for col in 0..COLS {
            if mask & (1 << (COLS - 1 - col)) == 0 {
                continue;
            }
            painter.circle_filled(
                pos2(x0 + col as f32 * step_x, y0 + row as f32 * step_y),
                dot / 2.0,
                color,
            );
        }
    }
}

fn arc_points(center: Pos2, radius: f32, start_deg: f32, end_deg: f32, steps: usize) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let angle = (start_deg + (end_deg - start_deg) * t).to_radians();
            center + vec2(angle.cos() * radius, angle.sin() * radius)
        })
        .collect()
}

/// Fill a star-shaped polygon by fanning triangles from its center.
fn fill_fan(painter: &Painter, center: Pos2, points: &[Pos2], color: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for p in points {
        mesh.colored_vertex(*p, color);
    }
    let n = points.len() as u32;
    for i in 0..n {
        let a = 1 + i;
        let b = 1 + (i + 1) % n;
        mesh.add_triangle(0, a, b);
    }
    painter.add(Shape::mesh(mesh));
}

pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height()).max(4.0);
    let rect = Rect::from_center_size(rect.center(), vec2(s, s));
    let sw = (s * 0.095).clamp(1.25, 2.6);
    let stroke = Stroke::new(sw, color);
    let p = |x: f32, y: f32| pos2(rect.min.x + x * s, rect.min.y + y * s);
    let seg = |a: f32, b: f32, c: f32, d: f32| {
        painter.line_segment([p(a, b), p(c, d)], stroke);
    };
    let path = |pts: &[(f32, f32)], closed: bool| {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        if closed {
            painter.add(Shape::closed_line(v, stroke));
        } else {
            painter.add(Shape::line(v, stroke));
        }
    };
    let fill_poly = |pts: &[(f32, f32)]| {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(Shape::convex_polygon(v, color, Stroke::NONE));
    };
    let dot = |x: f32, y: f32, r: f32| {
        painter.circle_filled(p(x, y), r * s, color);
    };

    match icon {
        Icon::Library => {
            let r = CornerRadius::same((s * 0.06) as u8);
            for (x0, y0) in [(0.12, 0.12), (0.56, 0.12), (0.12, 0.56), (0.56, 0.56)] {
                painter.rect_filled(
                    Rect::from_min_max(p(x0, y0), p(x0 + 0.32, y0 + 0.32)),
                    r,
                    color,
                );
            }
        }
        Icon::Engine => {
            // Chip with pins.
            for v in [0.36, 0.64] {
                seg(v, 0.10, v, 0.24);
                seg(v, 0.76, v, 0.90);
                seg(0.10, v, 0.24, v);
                seg(0.76, v, 0.90, v);
            }
            painter.rect_stroke(
                Rect::from_min_max(p(0.24, 0.24), p(0.76, 0.76)),
                CornerRadius::same((s * 0.07) as u8),
                stroke,
                StrokeKind::Middle,
            );
            painter.rect_filled(
                Rect::from_min_max(p(0.40, 0.40), p(0.60, 0.60)),
                CornerRadius::same((s * 0.03) as u8),
                color,
            );
        }
        Icon::Mods => {
            // Reusable mod package: outlined archive case with a lid seam and latch.
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.18), p(0.88, 0.86)),
                CornerRadius::same((s * 0.10) as u8),
                stroke,
                StrokeKind::Middle,
            );
            seg(0.12, 0.40, 0.88, 0.40);
            path(
                &[(0.42, 0.40), (0.42, 0.55), (0.58, 0.55), (0.58, 0.40)],
                false,
            );
            seg(0.5, 0.64, 0.5, 0.74);
        }
        Icon::Map => {
            // Folded map with three panels.
            path(
                &[
                    (0.10, 0.24),
                    (0.36, 0.14),
                    (0.64, 0.24),
                    (0.90, 0.14),
                    (0.90, 0.78),
                    (0.64, 0.88),
                    (0.36, 0.78),
                    (0.10, 0.88),
                ],
                true,
            );
            seg(0.36, 0.14, 0.36, 0.78);
            seg(0.64, 0.24, 0.64, 0.88);
        }
        Icon::Settings => {
            // WADlock Settings uses the WADlock logo's pixel-W braille dots.
            paint_pixel_w_dots(painter, rect, color);
        }
        Icon::Plus => {
            seg(0.5, 0.16, 0.5, 0.84);
            seg(0.16, 0.5, 0.84, 0.5);
        }
        Icon::Play => {
            fill_poly(&[(0.30, 0.16), (0.84, 0.5), (0.30, 0.84)]);
        }
        Icon::Search => {
            painter.circle_stroke(p(0.44, 0.44), 0.26 * s, stroke);
            seg(0.64, 0.64, 0.86, 0.86);
        }
        Icon::Folder => {
            fill_poly(&[
                (0.10, 0.24),
                (0.40, 0.24),
                (0.49, 0.34),
                (0.90, 0.34),
                (0.90, 0.82),
                (0.10, 0.82),
            ]);
        }
        Icon::Trash => {
            seg(0.16, 0.26, 0.84, 0.26);
            path(
                &[(0.38, 0.26), (0.38, 0.16), (0.62, 0.16), (0.62, 0.26)],
                false,
            );
            path(
                &[(0.24, 0.30), (0.28, 0.88), (0.72, 0.88), (0.76, 0.30)],
                false,
            );
            seg(0.42, 0.42, 0.42, 0.74);
            seg(0.58, 0.42, 0.58, 0.74);
        }
        Icon::Refresh => {
            let center = p(0.5, 0.5);
            let radius = 0.30 * s;
            let pts = arc_points(center, radius, -50.0, 230.0, 22);
            painter.add(Shape::line(pts, stroke));
            let end_angle = 230f32.to_radians();
            let end = center + vec2(end_angle.cos() * radius, end_angle.sin() * radius);
            let dir = vec2(-end_angle.sin(), end_angle.cos());
            let perp = vec2(-dir.y, dir.x);
            let head = 0.20 * s;
            painter.line_segment([end, end - dir * head + perp * head], stroke);
            painter.line_segment([end, end - dir * head - perp * head], stroke);
        }
        Icon::Desktop => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.16), p(0.88, 0.68)),
                CornerRadius::same((s * 0.06) as u8),
                stroke,
                StrokeKind::Middle,
            );
            seg(0.5, 0.68, 0.5, 0.84);
            seg(0.30, 0.84, 0.70, 0.84);
        }
        Icon::Download => {
            seg(0.5, 0.12, 0.5, 0.62);
            path(&[(0.28, 0.42), (0.5, 0.64), (0.72, 0.42)], false);
            path(
                &[(0.14, 0.70), (0.14, 0.86), (0.86, 0.86), (0.86, 0.70)],
                false,
            );
        }
        Icon::Backup => {
            // Open tray with an arrow pointing up (save/export).
            path(
                &[(0.18, 0.56), (0.18, 0.84), (0.82, 0.84), (0.82, 0.56)],
                false,
            );
            seg(0.5, 0.64, 0.5, 0.18);
            path(&[(0.30, 0.38), (0.5, 0.18), (0.70, 0.38)], false);
        }
        Icon::Restore => {
            // Open tray with an arrow pointing down (load/import).
            path(
                &[(0.18, 0.56), (0.18, 0.84), (0.82, 0.84), (0.82, 0.56)],
                false,
            );
            seg(0.5, 0.16, 0.5, 0.62);
            path(&[(0.30, 0.42), (0.5, 0.62), (0.70, 0.42)], false);
        }
        Icon::Star | Icon::StarFilled => {
            let center = p(0.5, 0.52);
            let pts: Vec<Pos2> = (0..10)
                .map(|i| {
                    let angle = (-90.0 + i as f32 * 36.0).to_radians();
                    let radius = if i % 2 == 0 { 0.42 } else { 0.18 } * s;
                    center + vec2(angle.cos() * radius, angle.sin() * radius)
                })
                .collect();
            if icon == Icon::StarFilled {
                fill_fan(painter, center, &pts, color);
            } else {
                painter.add(Shape::closed_line(pts, stroke));
            }
        }
        Icon::Check => {
            path(&[(0.16, 0.54), (0.40, 0.78), (0.86, 0.24)], false);
        }
        Icon::Warning => {
            path(&[(0.5, 0.12), (0.92, 0.86), (0.08, 0.86)], true);
            seg(0.5, 0.38, 0.5, 0.60);
            dot(0.5, 0.72, 0.055);
        }
        Icon::Info => {
            painter.circle_stroke(p(0.5, 0.5), 0.38 * s, stroke);
            seg(0.5, 0.45, 0.5, 0.68);
            dot(0.5, 0.32, 0.055);
        }
        Icon::Close => {
            seg(0.20, 0.20, 0.80, 0.80);
            seg(0.80, 0.20, 0.20, 0.80);
        }
        Icon::ArrowUp => {
            seg(0.5, 0.84, 0.5, 0.18);
            path(&[(0.26, 0.42), (0.5, 0.18), (0.74, 0.42)], false);
        }
        Icon::ArrowDown => {
            seg(0.5, 0.16, 0.5, 0.82);
            path(&[(0.26, 0.58), (0.5, 0.82), (0.74, 0.58)], false);
        }
        Icon::ArrowLeft => {
            seg(0.86, 0.5, 0.16, 0.5);
            path(&[(0.40, 0.26), (0.16, 0.5), (0.40, 0.74)], false);
        }
        Icon::ArrowRight => {
            seg(0.14, 0.5, 0.84, 0.5);
            path(&[(0.60, 0.26), (0.84, 0.5), (0.60, 0.74)], false);
        }
        Icon::Options => {
            // Three vertical sliders with knobs at different heights.
            for (x, ky) in [(0.26, 0.36), (0.5, 0.66), (0.74, 0.26)] {
                seg(x, 0.14, x, 0.86);
                dot(x, ky, 0.095);
            }
        }
        Icon::Grip => {
            for y in [0.28, 0.5, 0.72] {
                painter.circle_filled(p(0.37, y), 0.06 * s, color);
                painter.circle_filled(p(0.63, y), 0.06 * s, color);
            }
        }
        Icon::ChevronDown => {
            path(&[(0.25, 0.38), (0.5, 0.65), (0.75, 0.38)], false);
        }
        Icon::ChevronRight => {
            path(&[(0.38, 0.25), (0.65, 0.5), (0.38, 0.75)], false);
        }
        Icon::Edit => {
            // Pencil at 45 degrees.
            path(
                &[
                    (0.18, 0.82),
                    (0.25, 0.61),
                    (0.67, 0.19),
                    (0.81, 0.33),
                    (0.39, 0.75),
                ],
                true,
            );
            seg(0.60, 0.26, 0.74, 0.40);
            seg(0.25, 0.61, 0.39, 0.75);
        }
        Icon::More => {
            for x in [0.26, 0.5, 0.74] {
                dot(x, 0.5, 0.068);
            }
        }
        Icon::Link => {
            // Two interlocking chain links angled diagonally.
            const DIAG: f32 = std::f32::consts::FRAC_1_SQRT_2;
            let dir = vec2(DIAG, -DIAG);
            let perp = vec2(DIAG, DIAG);
            let center = p(0.5, 0.5);
            let half_straight = 0.11 * s;
            let radius = 0.12 * s;
            let offset = 0.13 * s;
            for sign in [-1.0_f32, 1.0] {
                let link_center = center + dir * (sign * offset);
                let mut pts = Vec::with_capacity(24);
                for i in 0..=10 {
                    let angle =
                        -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 10.0;
                    let local_x = half_straight + radius * angle.cos();
                    let local_y = radius * angle.sin();
                    pts.push(link_center + dir * local_x + perp * local_y);
                }
                for i in 0..=10 {
                    let angle =
                        std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 10.0;
                    let local_x = -half_straight + radius * angle.cos();
                    let local_y = radius * angle.sin();
                    pts.push(link_center + dir * local_x + perp * local_y);
                }
                painter.add(Shape::closed_line(pts, stroke));
            }
        }
        Icon::Lock => {
            let center = p(0.5, 0.42);
            let pts = arc_points(center, 0.18 * s, 180.0, 360.0, 14);
            painter.add(Shape::line(pts, stroke));
            painter.rect_stroke(
                Rect::from_min_max(p(0.24, 0.42), p(0.76, 0.86)),
                CornerRadius::same((s * 0.08) as u8),
                stroke,
                StrokeKind::Middle,
            );
            dot(0.5, 0.60, 0.06);
            seg(0.5, 0.62, 0.5, 0.72);
        }
        Icon::Keyboard => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.08, 0.24), p(0.92, 0.76)),
                CornerRadius::same((s * 0.09) as u8),
                stroke,
                StrokeKind::Middle,
            );
            for (row, y) in [(0.0, 0.38), (0.5, 0.56)] {
                for col in 0..4 {
                    let x = 0.21 + col as f32 * 0.155 + row * 0.03;
                    dot(x, y, 0.045);
                }
            }
            seg(0.30, 0.67, 0.70, 0.67);
        }
        Icon::Picture => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.18), p(0.88, 0.82)),
                CornerRadius::same((s * 0.08) as u8),
                stroke,
                StrokeKind::Middle,
            );
            dot(0.34, 0.38, 0.065);
            path(
                &[
                    (0.16, 0.72),
                    (0.40, 0.48),
                    (0.54, 0.62),
                    (0.66, 0.50),
                    (0.84, 0.70),
                ],
                false,
            );
        }
        Icon::GitHub => {
            painter.circle_stroke(rect.center(), 0.36 * s, stroke);
            path(
                &[
                    (0.34, 0.43),
                    (0.32, 0.29),
                    (0.43, 0.35),
                    (0.50, 0.33),
                    (0.57, 0.35),
                    (0.68, 0.29),
                    (0.66, 0.43),
                    (0.64, 0.54),
                    (0.57, 0.60),
                    (0.50, 0.62),
                    (0.43, 0.60),
                    (0.36, 0.54),
                ],
                true,
            );
            path(
                &[(0.56, 0.62), (0.55, 0.69), (0.61, 0.76), (0.68, 0.74)],
                false,
            );
        }
        Icon::Globe => {
            painter.circle_stroke(rect.center(), 0.34 * s, stroke);
            seg(0.16, 0.50, 0.84, 0.50);
            path(
                &[
                    (0.50, 0.16),
                    (0.36, 0.50),
                    (0.50, 0.84),
                    (0.64, 0.50),
                    (0.50, 0.16),
                ],
                false,
            );
        }
    }
}

/// Paint the sidebar collapse/expand chevron: `›` when collapsed and `‹` when
/// expanded. When `glow` is set, draw a small soft accent halo behind it for
/// hover feedback.
pub fn paint_sidebar_chevron(
    painter: &Painter,
    rect: Rect,
    collapsed: bool,
    color: Color32,
    glow: bool,
) {
    let s = rect.width().min(rect.height()).max(4.0);
    let rect = Rect::from_center_size(rect.center(), vec2(s, s));
    let p = |x: f32, y: f32| pos2(rect.min.x + x * s, rect.min.y + y * s);
    let stroke_width = (s * 0.13).clamp(1.7, 2.4);
    let points = if collapsed {
        vec![p(0.38, 0.23), p(0.63, 0.50), p(0.38, 0.77)]
    } else {
        vec![p(0.62, 0.23), p(0.37, 0.50), p(0.62, 0.77)]
    };
    if glow {
        let center = rect.center();
        painter.circle_filled(center, s * 0.66, alpha(color, 10));
        painter.circle_filled(center, s * 0.46, alpha(color, 17));
        for (multiplier, halo_alpha) in [(3.0, 12), (2.0, 20), (1.4, 32)] {
            painter.add(Shape::line(
                points.clone(),
                Stroke::new(stroke_width * multiplier, alpha(color, halo_alpha)),
            ));
        }
    }
    painter.add(Shape::line(points, Stroke::new(stroke_width, color)));
}

// ── Brand mark ─────────────────────────────────────────────────────────────

/// The WADlock mark: a deep-teal rounded tile with a chunky, pixel-built cyan
/// W, matching `assets/wadlock.svg` and `assets/wadlock.png`.
///
/// Original WADlock artwork (MIT-licensed); the palette uses UZDoom cyan
/// (`#2EEDFC`), deep teal (`#033F53`) and pale cyan (`#A8F8FF`). See
/// `assets/BRANDING-NOTICE.md`.
pub fn paint_logo(painter: &Painter, rect: Rect) {
    let s = rect.width().min(rect.height());
    let rect = Rect::from_center_size(rect.center(), vec2(s, s));
    let p = |x: f32, y: f32| pos2(rect.min.x + x * s, rect.min.y + y * s);

    // Deep-teal rounded tile with two soft, unclipped glow discs.
    painter.rect_filled(
        rect,
        CornerRadius::same((s * (128.0 / 512.0)).round() as u8),
        UZDOOM_TEAL,
    );
    painter.circle_filled(p(0.29, 0.27), s * 0.24, alpha(ACCENT, 33));
    painter.circle_filled(p(0.71, 0.73), s * 0.24, alpha(HIGHLIGHT, 13));

    // Cyan rim (rect x/y/w/h = 9/9/494/494, rx 120, stroke 8 in the SVG).
    let inset = 9.0 / 512.0;
    painter.rect_stroke(
        Rect::from_min_max(p(inset, inset), p(1.0 - inset, 1.0 - inset)),
        CornerRadius::same((s * (120.0 / 512.0)).round() as u8),
        Stroke::new(s * (8.0 / 512.0), alpha(ACCENT, 217)),
        StrokeKind::Middle,
    );

    // 9 × 11 grid of rounded cyan pixel blocks forming the W. Each row's set
    // bits are the occupied columns (71 + col*34, 105 + row*34, 30 px cells,
    // 6 px corner radius in the 512 px artwork).
    let cell = s * (30.0 / 512.0);
    let step = s * (34.0 / 512.0);
    let radius = logo_cell_corner_radius(s);
    for (row, &mask) in PIXEL_W_ROWS.iter().enumerate() {
        for col in 0..11 {
            if mask & (1 << col) == 0 {
                continue;
            }
            let x = rect.min.x + s * (71.0 / 512.0) + col as f32 * step;
            let y = rect.min.y + s * (105.0 / 512.0) + row as f32 * step;
            let cell_rect = Rect::from_min_size(pos2(x, y), vec2(cell, cell));
            // egui's CornerRadius is an integer in points, so rounding the
            // SVG's 6/512 corner radius here forced 48 px sidebar cells to a
            // 1 pt radius (nearly a circle) and smeared the pixel-W into dots.
            // A convex polygon with fractional corner points keeps the block
            // geometry proportional to the SVG at every logo/DPI size.
            painter.add(Shape::convex_polygon(
                rounded_rect_outline(cell_rect, radius),
                ACCENT,
                Stroke::NONE,
            ));
        }
    }
}

fn logo_cell_corner_radius(logo_size: f32) -> f32 {
    logo_size * (6.0 / 512.0)
}

/// Clockwise outline of a rounded rectangle with sub-pixel/fractional corner
/// radius, suitable for `Shape::convex_polygon` (anti-aliased by egui).
fn rounded_rect_outline(rect: Rect, radius: f32) -> Vec<Pos2> {
    const CORNER_SEGMENTS: usize = 4;
    let radius = radius
        .max(0.0)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5);
    if radius <= 0.01 {
        return vec![
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
            rect.left_top(),
        ];
    }
    let corners = [
        (
            pos2(rect.max.x - radius, rect.min.y + radius),
            -std::f32::consts::FRAC_PI_2,
        ),
        (pos2(rect.max.x - radius, rect.max.y - radius), 0.0),
        (
            pos2(rect.min.x + radius, rect.max.y - radius),
            std::f32::consts::FRAC_PI_2,
        ),
        (
            pos2(rect.min.x + radius, rect.min.y + radius),
            std::f32::consts::PI,
        ),
    ];
    let mut points = Vec::with_capacity(4 * (CORNER_SEGMENTS + 1));
    for (center, start) in corners {
        for step in 0..=CORNER_SEGMENTS {
            let angle = start + std::f32::consts::FRAC_PI_2 * step as f32 / CORNER_SEGMENTS as f32;
            points.push(center + vec2(angle.cos() * radius, angle.sin() * radius));
        }
    }
    points
}

/// WCAG-friendly 2 px keyboard focus ring drawn just outside a control.
pub fn paint_focus_ring(painter: &Painter, rect: Rect, corner: u8) {
    painter.rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(corner.saturating_add(2)),
        Stroke::new(2.0, HIGHLIGHT),
        StrokeKind::Middle,
    );
}

// ── Buttons ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtnKind {
    Primary,
    Secondary,
    Accent,
    Ghost,
    Danger,
    DangerSolid,
}

struct BtnPalette {
    fill: Color32,
    hover: Color32,
    active: Color32,
    fg: Color32,
    hover_fg: Color32,
    stroke: Color32,
    hover_stroke: Color32,
}

impl BtnKind {
    fn palette(self) -> BtnPalette {
        match self {
            Self::Primary => BtnPalette {
                fill: ACCENT,
                hover: ACCENT_HOVER,
                active: ACCENT_DARK,
                fg: ON_ACCENT,
                hover_fg: ON_ACCENT,
                stroke: Color32::TRANSPARENT,
                hover_stroke: Color32::TRANSPARENT,
            },
            Self::Secondary => BtnPalette {
                fill: ELEVATED,
                hover: CARD_HOVER,
                active: CARD,
                fg: TEXT,
                hover_fg: TEXT,
                stroke: BORDER,
                hover_stroke: BORDER_STRONG,
            },
            Self::Accent => BtnPalette {
                fill: alpha(ACCENT, 22),
                hover: alpha(ACCENT, 48),
                active: alpha(ACCENT, 70),
                fg: ACCENT_HOVER,
                hover_fg: HIGHLIGHT,
                stroke: alpha(ACCENT, 90),
                hover_stroke: alpha(ACCENT, 180),
            },
            Self::Ghost => BtnPalette {
                fill: Color32::TRANSPARENT,
                hover: alpha(TEXT, 18),
                active: alpha(TEXT, 28),
                fg: TEXT_MUTED,
                hover_fg: TEXT,
                stroke: Color32::TRANSPARENT,
                hover_stroke: Color32::TRANSPARENT,
            },
            Self::Danger => BtnPalette {
                fill: alpha(DANGER, 22),
                hover: alpha(DANGER, 52),
                active: alpha(DANGER, 76),
                fg: DANGER,
                hover_fg: Color32::from_rgb(255, 160, 160),
                stroke: alpha(DANGER, 90),
                hover_stroke: alpha(DANGER, 180),
            },
            Self::DangerSolid => BtnPalette {
                fill: Color32::from_rgb(198, 62, 62),
                hover: Color32::from_rgb(222, 78, 78),
                active: Color32::from_rgb(158, 46, 46),
                fg: TEXT,
                hover_fg: TEXT,
                stroke: Color32::TRANSPARENT,
                hover_stroke: Color32::TRANSPARENT,
            },
        }
    }
}

/// A painted button with optional leading icon. Returns a normal `Response`
/// so callers can attach tooltips or use it in `ui.add`.
pub struct Btn<'a> {
    text: Cow<'a, str>,
    icon: Option<Icon>,
    kind: BtnKind,
    min_width: f32,
    height: f32,
    font_size: f32,
    padding_x: f32,
    corner: u8,
    selected: Option<bool>,
}

impl<'a> Btn<'a> {
    pub fn new(text: impl Into<Cow<'a, str>>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            kind: BtnKind::Secondary,
            min_width: 0.0,
            height: 36.0,
            font_size: 14.5,
            padding_x: 14.0,
            corner: 10,
            selected: None,
        }
    }
    pub fn primary(text: impl Into<Cow<'a, str>>) -> Self {
        Self::new(text).kind(BtnKind::Primary)
    }
    pub fn ghost(text: impl Into<Cow<'a, str>>) -> Self {
        Self::new(text).kind(BtnKind::Ghost)
    }
    pub fn danger(text: impl Into<Cow<'a, str>>) -> Self {
        Self::new(text).kind(BtnKind::Danger)
    }
    pub fn danger_solid(text: impl Into<Cow<'a, str>>) -> Self {
        Self::new(text).kind(BtnKind::DangerSolid)
    }
    pub fn kind(mut self, kind: BtnKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    /// Minimum outer width in points.
    pub fn width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }
    pub fn fill_width(mut self) -> Self {
        self.min_width = f32::MAX;
        self
    }
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
    pub fn small(mut self) -> Self {
        self.height = 30.0;
        self.font_size = 13.0;
        self.padding_x = 10.0;
        self.corner = 8;
        self
    }
    pub fn large(mut self) -> Self {
        self.height = 46.0;
        self.font_size = 16.5;
        self.padding_x = 22.0;
        self.corner = 12;
        self
    }
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }
    /// Expose selected/tab state to assistive technology without changing paint.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }
}

impl Widget for Btn<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let enabled = ui.is_enabled();
        let pal = self.kind.palette();
        let font = theme::semibold(self.font_size);
        let text_str: &str = self.text.as_ref();
        let has_text = !text_str.is_empty();
        let icon_size = (self.font_size * 1.05).round();
        let gap = if self.icon.is_some() && has_text {
            8.0
        } else {
            0.0
        };

        // First pass to measure: use a neutral color, layout width is identical.
        let text_w = if has_text {
            ui.painter()
                .layout_no_wrap(text_str.to_owned(), font.clone(), TEXT)
                .size()
                .x
        } else {
            0.0
        };
        let content_w = (if self.icon.is_some() { icon_size } else { 0.0 }) + gap + text_w;
        let pad = if self.icon.is_some() && !has_text {
            (self.height - icon_size).max(0.0) / 2.0
        } else {
            self.padding_x
        };
        let natural = content_w + pad * 2.0;
        let width = if self.min_width == f32::MAX {
            ui.available_width().max(natural)
        } else {
            self.min_width.max(natural)
        };

        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, self.height), sense);
        let selected = self.selected;
        response.widget_info(|| match selected {
            Some(selected) => {
                egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, text_str)
            }
            None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, text_str),
        });
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        // Resolve colors for the current interaction state.
        let pressed = enabled && response.is_pointer_button_down_on();
        let hovering = enabled && (response.hovered() || response.has_focus());
        let mut fill = if pressed {
            pal.active
        } else if hovering {
            pal.hover
        } else {
            pal.fill
        };
        let mut fg = if hovering { pal.hover_fg } else { pal.fg };
        let mut stroke_col = if hovering {
            pal.hover_stroke
        } else {
            pal.stroke
        };
        if !enabled {
            match self.kind {
                BtnKind::Primary => {
                    fill = alpha(ACCENT, 76);
                    fg = alpha(TEXT, 190);
                }
                BtnKind::Danger | BtnKind::DangerSolid => {
                    fill = alpha(pal.fill, (pal.fill.a() as f32 * 0.6) as u8);
                    fg = alpha(TEXT_MUTED, 190);
                }
                BtnKind::Accent => {
                    fill = alpha(pal.fill, (pal.fill.a() as f32 * 0.6) as u8);
                    fg = alpha(TEXT_MUTED, 190);
                }
                _ => {
                    fill = alpha(pal.fill, (pal.fill.a() as f32 * 0.5) as u8);
                    fg = alpha(TEXT_MUTED, 180);
                }
            }
            stroke_col = alpha(pal.stroke, (pal.stroke.a() as f32 * 0.55) as u8);
        }

        let painter = ui.painter_at(rect.expand(6.0));
        let corner = CornerRadius::same(self.corner);
        if fill.a() > 0 {
            painter.rect_filled(rect, corner, fill);
        }
        if stroke_col.a() > 0 {
            painter.rect_stroke(
                rect,
                corner,
                Stroke::new(1.0, stroke_col),
                StrokeKind::Inside,
            );
        }
        if response.has_focus() && enabled {
            paint_focus_ring(&painter, rect, self.corner);
        }

        let center = rect.center();
        let start_x = center.x - content_w / 2.0;
        if let Some(icon) = self.icon {
            let icon_rect = Rect::from_center_size(
                pos2(start_x + icon_size / 2.0, center.y),
                vec2(icon_size, icon_size),
            );
            paint_icon(&painter, icon_rect, icon, fg);
        }
        if has_text {
            let galley = painter.layout_no_wrap(text_str.to_owned(), font, fg);
            let pos = pos2(
                start_x
                    + (if self.icon.is_some() {
                        icon_size + gap
                    } else {
                        0.0
                    }),
                center.y - galley.size().y / 2.0,
            );
            painter.galley(pos, galley, fg);
        }

        response
    }
}

/// A square icon-only button. Chain `.on_hover_text` on the response.
pub struct IconBtn {
    icon: Icon,
    kind: BtnKind,
    size: f32,
    icon_scale: f32,
    label: Option<Cow<'static, str>>,
}

impl IconBtn {
    pub fn new(icon: Icon) -> Self {
        Self {
            icon,
            kind: BtnKind::Secondary,
            size: 34.0,
            icon_scale: 0.5,
            label: None,
        }
    }
    pub fn ghost(icon: Icon) -> Self {
        Self::new(icon).kind(BtnKind::Ghost)
    }
    pub fn kind(mut self, kind: BtnKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
    pub fn icon_scale(mut self, scale: f32) -> Self {
        self.icon_scale = scale;
        self
    }
    /// Accessible name for an icon-only action (also used by screen readers).
    pub fn label(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.label = Some(label.into());
        self
    }
}

impl Widget for IconBtn {
    fn ui(self, ui: &mut Ui) -> Response {
        let enabled = ui.is_enabled();
        let pal = self.kind.palette();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(self.size), sense);
        if let Some(label) = self.label.as_deref() {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let pressed = enabled && response.is_pointer_button_down_on();
        let hovering = enabled && (response.hovered() || response.has_focus());
        let mut fill = if pressed {
            pal.active
        } else if hovering {
            pal.hover
        } else {
            pal.fill
        };
        let mut fg = if hovering { pal.hover_fg } else { pal.fg };
        let mut stroke_col = if hovering {
            pal.hover_stroke
        } else {
            pal.stroke
        };
        if !enabled {
            if self.kind == BtnKind::Primary {
                fill = alpha(ACCENT, 70);
                fg = alpha(TEXT, 180);
            } else {
                fill = alpha(pal.fill, (pal.fill.a() as f32 * 0.5) as u8);
                fg = alpha(pal.fg, 140);
            }
            stroke_col = alpha(pal.stroke, (pal.stroke.a() as f32 * 0.55) as u8);
        }
        let painter = ui.painter_at(rect.expand(6.0));
        let corner = CornerRadius::same(if self.size >= 40.0 { 12 } else { 9 });
        if fill.a() > 0 {
            painter.rect_filled(rect, corner, fill);
        }
        if stroke_col.a() > 0 {
            painter.rect_stroke(
                rect,
                corner,
                Stroke::new(1.0, stroke_col),
                StrokeKind::Inside,
            );
        }
        if response.has_focus() && enabled {
            paint_focus_ring(&painter, rect, if self.size >= 40.0 { 12 } else { 9 });
        }
        let is = self.size * self.icon_scale;
        paint_icon(
            &painter,
            Rect::from_center_size(rect.center(), Vec2::splat(is)),
            self.icon,
            fg,
        );
        response
    }
}

// ── Surfaces & decoration ──────────────────────────────────────────────────

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(R_LG))
        .inner_margin(Margin::same(18))
}

/// Card-styled section introduction with a display heading and wrapped
/// description, matching the Map playlists card header.
pub fn section_intro(ui: &mut Ui, title: &str, description: &str) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).font(theme::display(21.0)).color(TEXT));
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(description)
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            )
            .wrap(),
        );
    });
}

pub fn inset_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(INPUT)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(Margin::same(14))
}

/// Center-cropping UV rectangle so an image covers `target` without distortion.
pub fn cover_uv(image: Vec2, target: Vec2) -> Rect {
    if image.x <= 0.0 || image.y <= 0.0 || target.x <= 0.0 || target.y <= 0.0 {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    }
    let image_ratio = image.x / image.y;
    let target_ratio = target.x / target.y;
    if image_ratio > target_ratio {
        let w = target_ratio / image_ratio;
        Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = image_ratio / target_ratio;
        Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0))
    }
}

/// Paint a texture as a center-cropped, rounded cover inside `rect`.
pub fn paint_cover(ui: &Ui, rect: Rect, texture: &TextureHandle, corner: impl Into<CornerRadius>) {
    paint_cover_tinted(ui, rect, texture, corner, Color32::WHITE);
}

/// Paint a center-cropped cover with a tint/alpha multiplier, used for faint
/// monochrome full-bleed page backgrounds.
pub fn paint_cover_tinted(
    ui: &Ui,
    rect: Rect,
    texture: &TextureHandle,
    corner: impl Into<CornerRadius>,
    tint: Color32,
) {
    let uv = cover_uv(texture.resolution_vec2(), rect.size());
    let image = Image::new((texture.id(), texture.resolution_vec2()))
        .uv(uv)
        .fit_to_exact_size(rect.size())
        .maintain_aspect_ratio(false)
        .corner_radius(corner.into())
        .tint(tint);
    image.paint_at(ui, rect);
}

/// Paint a standard right-pointing play triangle sized for a circular play
/// button of `radius`, optically centred (slightly right of bbox centre).
pub fn paint_play_triangle(painter: &Painter, center: Pos2, radius: f32, color: Color32) {
    let half_h = radius * 0.52;
    let width = radius * 0.84;
    let left = center.x - width * 0.36;
    let right = center.x + width * 0.64;
    painter.add(Shape::convex_polygon(
        vec![
            pos2(left, center.y - half_h),
            pos2(right, center.y),
            pos2(left, center.y + half_h),
        ],
        color,
        Stroke::NONE,
    ));
}

/// Paint a bottom-anchored dark gradient scrim for full-bleed overlay cards.
/// The lower silhouette follows the card's rounded bottom corners so the
/// gradient never leaks outside the artwork edge.
pub fn paint_bottom_scrim(
    painter: &Painter,
    rect: Rect,
    corner: u8,
    start_fraction: f32,
    max_alpha: u8,
) {
    let r = corner as f32;
    let start_y = rect.min.y + rect.height() * start_fraction.clamp(0.0, 1.0);
    let span = (rect.max.y - start_y).max(1.0);
    let steps = 24usize;
    let mut mesh = Mesh::default();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let y = start_y + span * t;
        let alpha = (t.powf(1.55) * max_alpha as f32).round() as u8;
        let color = Color32::from_rgba_unmultiplied(3, 7, 10, alpha);
        let dy = (y - (rect.max.y - r)).clamp(0.0, r);
        let inset = if dy > 0.0 {
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        };
        mesh.colored_vertex(pos2(rect.min.x + inset, y), color);
        mesh.colored_vertex(pos2(rect.max.x - inset, y), color);
        if i > 0 {
            let prev = (i as u32 - 1) * 2;
            mesh.add_triangle(prev, prev + 1, prev + 2);
            mesh.add_triangle(prev + 1, prev + 3, prev + 2);
        }
    }
    painter.add(Shape::mesh(mesh));
}

pub fn status_dot(painter: &Painter, center: Pos2, color: Color32) {
    painter.circle_filled(center, 7.0, alpha(color, 42));
    painter.circle_filled(center, 3.6, color);
}

// ── Small components ───────────────────────────────────────────────────────

/// A rounded uppercase tag.
pub fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    let font = theme::semibold(11.0);
    let label = text.to_uppercase();
    let galley = ui.painter().layout_no_wrap(label, font, fg);
    let size = vec2(galley.size().x + 16.0, 21.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.galley(
        pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0 + 0.5,
        ),
        galley,
        fg,
    );
    response
}

/// A small dot + label used for statuses ("Detected", "Warnings", ...).
pub fn status_badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let font = theme::semibold(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = vec2(galley.size().x + 30.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(7), alpha(color, 30));
    let dot = pos2(rect.min.x + 12.0, rect.center().y);
    painter.circle_filled(dot, 3.2, color);
    painter.galley(
        pos2(rect.min.x + 21.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    response
}

/// A horizontal progress bar. `fraction == None` draws a moving busy segment.
pub fn progress_bar(ui: &mut Ui, fraction: Option<f32>, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter();
    let corner = CornerRadius::same((height / 2.0).round().clamp(2.0, 8.0) as u8);
    painter.rect_filled(rect, corner, alpha(TEXT, 20));
    match fraction {
        Some(f) => {
            let f = f.clamp(0.0, 1.0);
            if f > 0.0 {
                let fill = Rect::from_min_size(
                    rect.min,
                    vec2((rect.width() * f).max(height), rect.height()),
                );
                painter.rect_filled(fill, corner, ACCENT);
            }
        }
        None => {
            let t = (ui.input(|i| i.time) as f32 * 0.9).fract();
            let seg_w = rect.width() * 0.32;
            let x = rect.min.x + (rect.width() + seg_w) * t - seg_w;
            let clip = painter.with_clip_rect(rect.intersect(ui.clip_rect()));
            let fill = Rect::from_min_size(pos2(x, rect.min.y), vec2(seg_w, rect.height()));
            clip.rect_filled(fill, corner, ACCENT);
            ui.ctx().request_repaint();
        }
    }
}

/// Info/warning/error box with an icon, headline and wrapped body text.
pub fn callout(ui: &mut Ui, color: Color32, icon: Icon, title: &str, body: &str) {
    egui::Frame::new()
        .fill(alpha(color, 20))
        .stroke(Stroke::new(1.0, alpha(color, 70)))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                paint_icon(ui.painter(), r, icon, color);
                ui.add_space(2.0);
                ui.label(RichText::new(title).font(theme::semibold(14.5)).color(TEXT));
            });
            if !body.trim().is_empty() {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(body.trim())
                        .font(theme::body(13.5))
                        .color(TEXT_MUTED),
                );
            }
        });
}

/// App-styled checkbox row with a title and optional wrapped description.
/// Returns the new checked state when the box or text is activated.
pub fn check_row(ui: &mut Ui, checked: bool, title: &str, description: &str) -> bool {
    let mut toggled = false;
    ui.horizontal_top(|ui| {
        let (rect, box_resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
        box_resp
            .widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, checked, title));
        if box_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let hovered = box_resp.hovered();
        let fill = if checked {
            ACCENT
        } else if hovered {
            ELEVATED
        } else {
            INPUT
        };
        let stroke_color = if checked {
            ACCENT_HOVER
        } else if hovered {
            BORDER_STRONG
        } else {
            BORDER
        };
        ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(5),
            Stroke::new(1.0, stroke_color),
            StrokeKind::Inside,
        );
        if box_resp.has_focus() {
            paint_focus_ring(ui.painter(), rect, 5);
        }
        if checked {
            paint_icon(
                ui.painter(),
                rect.shrink(3.0),
                Icon::Check,
                Color32::from_rgb(4, 17, 23),
            );
        }
        if box_resp.clicked() {
            toggled = true;
        }
        let width = (ui.available_width() - 2.0).max(120.0);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            let title_resp = ui
                .add(
                    Label::new(RichText::new(title).font(theme::semibold(13.2)).color(TEXT))
                        .wrap()
                        .sense(Sense::click()),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            if title_resp.clicked() {
                toggled = true;
            }
            if !description.is_empty() {
                ui.add_space(2.0);
                let desc_resp = ui
                    .add(
                        Label::new(
                            RichText::new(description)
                                .font(theme::body(12.2))
                                .color(TEXT_MUTED),
                        )
                        .wrap()
                        .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                if desc_resp.clicked() {
                    toggled = true;
                }
            }
        });
    });
    if toggled { !checked } else { checked }
}

/// A painted switch. The caller flips its bool when the response is clicked.
/// `label` provides the accessible name for assistive technology.
pub fn toggle_labeled(ui: &mut Ui, on: bool, label: impl Into<String>) -> Response {
    let label = label.into();
    let (rect, response) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    let enabled = ui.is_enabled();
    response
        .widget_info(move || egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, on, &label));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(12);
    let track = if on {
        if response.hovered() {
            ACCENT_HOVER
        } else {
            ACCENT
        }
    } else if response.hovered() {
        ELEVATED
    } else {
        INPUT
    };
    painter.rect_filled(rect, corner, track);
    if !on {
        painter.rect_stroke(
            rect,
            corner,
            Stroke::new(
                1.0,
                if response.hovered() {
                    BORDER_STRONG
                } else {
                    BORDER
                },
            ),
            StrokeKind::Inside,
        );
    }
    if response.has_focus() {
        paint_focus_ring(&painter, rect, 12);
    }
    let knob_x = if on {
        rect.max.x - 12.0
    } else {
        rect.min.x + 12.0
    };
    painter.circle_filled(
        pos2(knob_x, rect.center().y),
        8.5,
        if on { ON_ACCENT } else { TEXT_MUTED },
    );
    response
}

/// Round star toggle for favourite state; designed to sit over artwork.
pub fn favorite_button(ui: &mut Ui, favorite: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, favorite, "Favourite")
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(10);
    let fill = if favorite {
        alpha(HIGHLIGHT, 44)
    } else if response.hovered() {
        alpha(TEXT, 24)
    } else {
        scrim(140)
    };
    painter.rect_filled(rect, corner, fill);
    painter.rect_stroke(
        rect,
        corner,
        Stroke::new(
            1.0,
            if response.has_focus() {
                alpha(ACCENT_HOVER, 200)
            } else if favorite {
                alpha(HIGHLIGHT, 160)
            } else if response.hovered() {
                alpha(TEXT, 90)
            } else {
                alpha(TEXT, 46)
            },
        ),
        StrokeKind::Inside,
    );
    if response.has_focus() {
        paint_focus_ring(&painter, rect, 10);
    }
    paint_icon(
        &painter,
        Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
        if favorite {
            Icon::StarFilled
        } else {
            Icon::Star
        },
        if favorite { HIGHLIGHT } else { TEXT },
    );
    response
}

/// Painted dropdown trigger matching the hero glass controls. Shows a
/// chevron that flips while the menu is open and full hover/pressed states.
pub fn dropdown_trigger(ui: &mut Ui, label: &str, open: bool, height: f32) -> Response {
    let enabled = ui.is_enabled();
    let font = theme::semibold(13.0);
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
        .size()
        .x;
    let chevron = 12.0;
    let gap = 7.0;
    let pad = 12.0;
    let width = text_w + gap + chevron + pad * 2.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pressed = enabled && response.is_pointer_button_down_on();
    let hovering = enabled && (response.hovered() || response.has_focus());
    let active = open || pressed;
    let (fill, stroke, fg) = if !enabled {
        (alpha(TEXT, 8), alpha(TEXT, 30), alpha(TEXT_MUTED, 180))
    } else if active {
        (alpha(ACCENT, 28), ACCENT, HIGHLIGHT)
    } else if hovering {
        (alpha(TEXT, 26), alpha(TEXT, 105), TEXT)
    } else {
        (scrim(150), alpha(TEXT, 46), TEXT)
    };
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(10);
    painter.rect_filled(rect, corner, fill);
    painter.rect_stroke(rect, corner, Stroke::new(1.0, stroke), StrokeKind::Inside);
    if response.has_focus() && enabled {
        paint_focus_ring(&painter, rect, 10);
    }
    let center = rect.center();
    let galley = painter.layout_no_wrap(label.to_owned(), font, fg);
    painter.galley(
        pos2(rect.min.x + pad, center.y - galley.size().y / 2.0),
        galley,
        fg,
    );
    paint_icon(
        &painter,
        Rect::from_center_size(
            pos2(rect.max.x - pad - chevron / 2.0, center.y),
            Vec2::splat(chevron),
        ),
        if open { Icon::ArrowUp } else { Icon::ArrowDown },
        if active || hovering {
            HIGHLIGHT
        } else {
            TEXT_MUTED
        },
    );
    response
}

fn popup_open_command(ui: &Ui, trigger: &Response, id: egui::Id) -> Option<egui::SetOpenCommand> {
    let press_key = id.with("press-opened");
    let was_open = egui::Popup::is_id_open(ui.ctx(), id);
    if !was_open && trigger.is_pointer_button_down_on() {
        // Open on pointer-down like a native menu so the click reacts
        // immediately instead of waiting for release.
        ui.data_mut(|data| data.insert_temp(press_key, true));
        Some(egui::SetOpenCommand::Bool(true))
    } else if trigger.clicked() {
        let opened_on_press = ui
            .data_mut(|data| data.remove_temp::<bool>(press_key))
            .unwrap_or(false);
        if opened_on_press {
            None
        } else {
            Some(egui::SetOpenCommand::Toggle)
        }
    } else {
        if !ui.input(|input| input.pointer.any_down()) {
            ui.data_mut(|data| data.remove_temp::<bool>(press_key));
        }
        None
    }
}

fn show_dropdown_popup<R>(
    trigger: &Response,
    id: egui::Id,
    open_command: Option<egui::SetOpenCommand>,
    align: egui::RectAlign,
    gap: f32,
    menu_width: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<egui::InnerResponse<R>> {
    egui::Popup::from_response(trigger)
        .id(id)
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down(egui::Align::Min))
        .align(align)
        .gap(gap)
        .open_memory(open_command)
        .frame(menu_frame())
        .show(|ui| {
            ui.set_width(menu_width);
            ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
            ui.add_space(2.0);
            let result = add_contents(ui);
            ui.add_space(2.0);
            result
        })
}

/// Combined dropdown trigger and app-styled popup. Opens immediately on
/// pointer-down (clicking toggles), keeps the trigger highlighted while open
/// and renders `add_contents` inside [`menu_frame`], right-aligned beneath the
/// trigger. `id` identifies the popup in egui memory.
pub fn dropdown_menu<R>(
    ui: &mut Ui,
    id: egui::Id,
    label: &str,
    height: f32,
    menu_width: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<egui::InnerResponse<R>>) {
    let was_open = egui::Popup::is_id_open(ui.ctx(), id);
    let trigger = dropdown_trigger(ui, label, was_open, height);
    let open_command = popup_open_command(ui, &trigger, id);
    let inner = show_dropdown_popup(
        &trigger,
        id,
        open_command,
        egui::RectAlign::BOTTOM_END,
        6.0,
        menu_width,
        add_contents,
    );
    (trigger, inner)
}

/// Shared width for pack/playlist overflow menus so their full descriptions
/// (especially the map pack forget note) fit without ellipsis.
pub const OVERFLOW_MENU_WIDTH: f32 = 380.0;

/// Compact square icon-only overflow menu used by pack headers and cards.
/// Opens on pointer-down like [`dropdown_menu`], paints a three-dot glyph and
/// right-aligns its menu beneath the trigger.
pub fn overflow_menu<R>(
    ui: &mut Ui,
    id: egui::Id,
    label: &str,
    size: f32,
    menu_width: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<egui::InnerResponse<R>>) {
    let was_open = egui::Popup::is_id_open(ui.ctx(), id);
    let enabled = ui.is_enabled();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, trigger) = ui.allocate_exact_size(Vec2::splat(size), sense);
    trigger.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled && trigger.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pressed = enabled && trigger.is_pointer_button_down_on();
    let hovering = enabled && (trigger.hovered() || trigger.has_focus());
    let active = was_open || pressed;
    let fill = if !enabled {
        Color32::TRANSPARENT
    } else if active {
        alpha(ACCENT, 28)
    } else if hovering {
        alpha(TEXT, 18)
    } else {
        Color32::TRANSPARENT
    };
    let stroke_col = if !enabled {
        alpha(BORDER, 90)
    } else if active {
        alpha(ACCENT, 125)
    } else if hovering {
        alpha(TEXT, 70)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if !enabled {
        alpha(TEXT_MUTED, 130)
    } else if active {
        HIGHLIGHT
    } else if hovering {
        TEXT
    } else {
        TEXT_MUTED
    };
    let painter = ui.painter_at(rect.expand(4.0));
    let corner = CornerRadius::same(if size >= 34.0 { 10 } else { 8 });
    if fill.a() > 0 {
        painter.rect_filled(rect, corner, fill);
    }
    if stroke_col.a() > 0 {
        painter.rect_stroke(
            rect,
            corner,
            Stroke::new(1.0, stroke_col),
            StrokeKind::Inside,
        );
    }
    if trigger.has_focus() && enabled {
        paint_focus_ring(&painter, rect, if size >= 34.0 { 10 } else { 8 });
    }
    paint_icon(
        &painter,
        Rect::from_center_size(rect.center(), Vec2::splat(size * 0.5)),
        Icon::More,
        fg,
    );
    let open_command = popup_open_command(ui, &trigger, id);
    let inner = show_dropdown_popup(
        &trigger,
        id,
        open_command,
        egui::RectAlign::BOTTOM_END,
        6.0,
        menu_width,
        add_contents,
    );
    (trigger, inner)
}

fn combo_trigger(
    ui: &mut Ui,
    text: &str,
    font: egui::FontId,
    text_color: Color32,
    width: f32,
    open: bool,
) -> Response {
    let enabled = ui.is_enabled();
    let height = 34.0;
    let pad = 12.0;
    let gap = 8.0;
    let chevron = 12.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), sense);
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::new(egui::Role::ComboBox);
        info.enabled = enabled;
        info.current_text_value = Some(text.to_owned());
        info
    });
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pressed = enabled && response.is_pointer_button_down_on();
    let hovering = enabled && (response.hovered() || response.has_focus());
    let active = open || pressed;
    let (fill, stroke, fg) = if !enabled {
        (
            alpha(INPUT, 150),
            alpha(BORDER, 160),
            alpha(TEXT_MUTED, 170),
        )
    } else if active {
        (alpha(ACCENT, 22), ACCENT, HIGHLIGHT)
    } else if hovering {
        (CARD_HOVER, BORDER_STRONG, TEXT)
    } else {
        (INPUT, BORDER, text_color)
    };
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(10);
    painter.rect_filled(rect, corner, fill);
    painter.rect_stroke(rect, corner, Stroke::new(1.0, stroke), StrokeKind::Inside);
    if response.has_focus() && enabled {
        paint_focus_ring(&painter, rect, 10);
    }
    let center_y = rect.center().y;
    let max_text_w = (rect.width() - pad * 2.0 - chevron - gap).max(24.0);
    let clipped = truncate_to_width(&painter, text, font.clone(), max_text_w);
    let galley = painter.layout_no_wrap(clipped, font, fg);
    painter.galley(
        pos2(rect.min.x + pad, center_y - galley.size().y / 2.0),
        galley,
        fg,
    );
    paint_icon(
        &painter,
        Rect::from_center_size(
            pos2(rect.max.x - pad - chevron / 2.0, center_y),
            Vec2::splat(chevron),
        ),
        if open { Icon::ArrowUp } else { Icon::ArrowDown },
        if active || hovering {
            HIGHLIGHT
        } else {
            TEXT_MUTED
        },
    );
    response
}

/// App-styled replacement for stock egui ComboBoxes: a painted form trigger
/// with hover/pressed/open/focus states and a card-styled option popup.
/// Callers add rows with [`combo_option`], [`combo_heading`] or
/// [`menu_divider`] inside `show`.
pub struct Select<'a> {
    id: egui::Id,
    selected_text: Cow<'a, str>,
    text_color: Color32,
    font: egui::FontId,
    width: f32,
    menu_width: Option<f32>,
    max_height: Option<f32>,
}

impl<'a> Select<'a> {
    pub fn new(id: egui::Id, selected_text: impl Into<Cow<'a, str>>) -> Self {
        Self {
            id,
            selected_text: selected_text.into(),
            text_color: TEXT,
            font: theme::medium(13.0),
            width: 196.0,
            menu_width: None,
            max_height: None,
        }
    }
    pub fn text_color(mut self, color: Color32) -> Self {
        self.text_color = color;
        self
    }
    pub fn font(mut self, font: egui::FontId) -> Self {
        self.font = font;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
    pub fn menu_width(mut self, width: f32) -> Self {
        self.menu_width = Some(width);
        self
    }
    pub fn max_height(mut self, height: f32) -> Self {
        self.max_height = Some(height);
        self
    }
    pub fn show(self, ui: &mut Ui, add_options: impl FnOnce(&mut Ui)) -> Response {
        let was_open = egui::Popup::is_id_open(ui.ctx(), self.id);
        let trigger = combo_trigger(
            ui,
            &self.selected_text,
            self.font,
            self.text_color,
            self.width,
            was_open,
        );
        let open_command = popup_open_command(ui, &trigger, self.id);
        let menu_width = self.menu_width.unwrap_or_else(|| self.width.max(220.0));
        let max_height = self.max_height;
        let id = self.id;
        let _ = show_dropdown_popup(
            &trigger,
            id,
            open_command,
            egui::RectAlign::BOTTOM_START,
            5.0,
            menu_width,
            |ui| {
                if let Some(height) = max_height {
                    theme::accent_scroll_area(
                        ui,
                        egui::ScrollArea::vertical()
                            .id_salt(id.with("select-scroll"))
                            .max_height(height),
                        |ui| add_options(ui),
                    );
                } else {
                    add_options(ui);
                }
            },
        );
        trigger
    }
}

/// One single-line option row in a [`Select`] popup: no leading icon (only a
/// trailing check mark for the selected entry). Clicking a row closes the
/// popup automatically.
pub fn combo_option(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label)
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        ui.close();
    }
    let active = response.hovered() || response.has_focus();
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(8);
    if active || selected {
        let fill = if active && selected {
            alpha(ACCENT, 24)
        } else if active {
            alpha(ACCENT, 16)
        } else {
            alpha(ACCENT, 12)
        };
        let stroke = if active {
            alpha(ACCENT, 85)
        } else {
            alpha(ACCENT, 55)
        };
        painter.rect_filled(rect, corner, fill);
        painter.rect_stroke(rect, corner, Stroke::new(1.0, stroke), StrokeKind::Inside);
    }
    if response.has_focus() {
        paint_focus_ring(&painter, rect, 8);
    }
    let font = theme::body(13.0);
    let text_color = if selected || active { HIGHLIGHT } else { TEXT };
    let check_w = 14.0;
    let text_x = rect.min.x + 10.0;
    let max_text_w = (rect.max.x - text_x - 8.0 - check_w - 8.0).max(40.0);
    let clipped = truncate_to_width(&painter, label, font.clone(), max_text_w);
    let galley = painter.layout_no_wrap(clipped, font, text_color);
    painter.galley(
        pos2(text_x, rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    if selected {
        paint_icon(
            &painter,
            Rect::from_center_size(
                pos2(rect.max.x - 8.0 - check_w / 2.0, rect.center().y),
                Vec2::splat(check_w),
            ),
            Icon::Check,
            HIGHLIGHT,
        );
    }
    response
}

/// Uppercase section heading inside a [`Select`] option list.
pub fn combo_heading(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::semibold(9.5), TEXT_FAINT);
    ui.painter().galley(
        pos2(rect.min.x + 10.0, rect.center().y - galley.size().y / 2.0),
        galley,
        TEXT_FAINT,
    );
}

/// Frame for app-styled dropdown menus (matches cards, with a deeper shadow).
pub fn menu_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER_STRONG))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 26,
            spread: 2,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, 150),
        })
}

/// A two-line dropdown menu row with icon tile, hover/focus fill and focus
/// ring. Returns a normal `Response` so callers can react to `clicked()`.
pub fn menu_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    description: &str,
    danger: bool,
) -> Response {
    let enabled = ui.is_enabled();
    let width = ui.available_width();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 54.0), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let active = enabled && (response.hovered() || response.has_focus());
    let tint = if !enabled {
        alpha(TEXT_FAINT, 150)
    } else if danger {
        DANGER
    } else {
        ACCENT
    };
    let painter = ui.painter_at(rect.expand(6.0));
    let corner = CornerRadius::same(10);
    if active {
        let fill = if danger {
            alpha(DANGER, 22)
        } else {
            alpha(ACCENT, 16)
        };
        let stroke = if danger {
            alpha(DANGER, 110)
        } else {
            alpha(ACCENT, 85)
        };
        painter.rect_filled(rect, corner, fill);
        painter.rect_stroke(rect, corner, Stroke::new(1.0, stroke), StrokeKind::Inside);
    }
    if enabled && response.has_focus() {
        paint_focus_ring(&painter, rect, 10);
    }
    let tile = Rect::from_center_size(pos2(rect.min.x + 24.0, rect.center().y), Vec2::splat(32.0));
    painter.rect_filled(
        tile,
        CornerRadius::same(9),
        alpha(tint, if active { 30 } else { 16 }),
    );
    paint_icon(
        &painter,
        Rect::from_center_size(tile.center(), Vec2::splat(16.0)),
        icon,
        tint,
    );
    let text_x = rect.min.x + 50.0;
    let max_text_w = (rect.max.x - text_x - 10.0).max(40.0);
    let label_color = if !enabled {
        alpha(TEXT_MUTED, 170)
    } else if danger {
        if active {
            Color32::from_rgb(255, 170, 170)
        } else {
            DANGER
        }
    } else if active {
        HIGHLIGHT
    } else {
        TEXT
    };
    let desc_color = if !enabled {
        alpha(TEXT_FAINT, 150)
    } else if danger {
        alpha(DANGER, 195)
    } else if active {
        TEXT_MUTED
    } else {
        TEXT_FAINT
    };
    let label_font = theme::semibold(13.5);
    let desc_font = theme::body(11.5);
    let label_text = truncate_to_width(&painter, label, label_font.clone(), max_text_w);
    let desc_text = truncate_to_width(&painter, description, desc_font.clone(), max_text_w);
    let label_galley = painter.layout_no_wrap(label_text, label_font, label_color);
    let desc_galley = painter.layout_no_wrap(desc_text, desc_font, desc_color);
    let label_h = label_galley.size().y;
    let desc_h = desc_galley.size().y;
    let gap = 2.0;
    let top = rect.center().y - (label_h + gap + desc_h) / 2.0;
    painter.galley(pos2(text_x, top), label_galley, label_color);
    painter.galley(pos2(text_x, top + label_h + gap), desc_galley, desc_color);
    response
}

/// Inset divider between groups of dropdown rows.
pub fn menu_divider(ui: &mut Ui) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        (rect.min.x + 6.0)..=(rect.max.x - 6.0),
        rect.center().y,
        Stroke::new(1.0, BORDER),
    );
    ui.add_space(4.0);
}

/// Truncate painted text to fit `max_width`, adding an ellipsis when needed.
/// Uses the actual font metrics instead of character-count guesses so
/// proportional and condensed text never spills out of cards or sidebars.
pub fn truncate_to_width(
    painter: &Painter,
    text: &str,
    font: egui::FontId,
    max_width: f32,
) -> String {
    if max_width <= 0.0 {
        return "…".to_string();
    }
    let full = painter.layout_no_wrap(text.to_owned(), font.clone(), TEXT);
    if full.size().x <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return "…".to_string();
    }
    // Binary-search the longest prefix that fits with the ellipsis instead of
    // laying out every one-character-shorter candidate in sequence.
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if painter
            .layout_no_wrap(candidate, font.clone(), TEXT)
            .size()
            .x
            <= max_width
        {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        "…".to_string()
    } else {
        let mut out: String = chars[..lo].iter().collect();
        out.push('…');
        out
    }
}

/// Render a path for display, replacing the user's home directory with `~`.
pub fn pretty_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && let Some(rest) = text.strip_prefix(&home)
    {
        return format!("~{rest}");
    }
    text
}

// ── Typography helpers ─────────────────────────────────────────────────────

pub fn h1(ui: &mut Ui, text: &str) -> Response {
    ui.label(RichText::new(text).font(theme::display(28.0)).color(TEXT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_cell_radius_scales_proportionally_to_the_svg() {
        let blocks: usize = PIXEL_W_ROWS
            .iter()
            .map(|row| row.count_ones() as usize)
            .sum();
        assert_eq!(blocks, 60, "pixel W has 60 blocks in the SVG");

        let sidebar = 48.0;
        let radius = logo_cell_corner_radius(sidebar);
        assert!((radius - sidebar * 6.0 / 512.0).abs() < 1e-6);
        assert!(radius < 1.0, "sidebar corner radius must stay fractional");

        let cell = Rect::from_min_size(pos2(100.0, 40.0), Vec2::splat(sidebar * 30.0 / 512.0));
        let outline = rounded_rect_outline(cell, radius);
        assert_eq!(outline.len(), 4 * 5);
        assert!(
            outline
                .iter()
                .all(|point| cell.expand(0.001).contains(*point))
        );
        assert!(
            (outline.iter().map(|p| p.x).fold(f32::INFINITY, f32::min) - cell.min.x).abs() < 0.001
        );
        assert!(
            (outline
                .iter()
                .map(|p| p.x)
                .fold(f32::NEG_INFINITY, f32::max)
                - cell.max.x)
                .abs()
                < 0.001
        );
        assert!(
            (outline.iter().map(|p| p.y).fold(f32::INFINITY, f32::min) - cell.min.y).abs() < 0.001
        );
        assert!(
            (outline
                .iter()
                .map(|p| p.y)
                .fold(f32::NEG_INFINITY, f32::max)
                - cell.max.y)
                .abs()
                < 0.001
        );

        // Convex-polygon fills expect clockwise winding (positive shoelace
        // area in egui's y-down screen coordinates).
        let mut area = 0.0;
        for pair in outline.windows(2).chain(std::iter::once(
            &[outline[outline.len() - 1], outline[0]][..],
        )) {
            let [a, b] = [pair[0], pair[1]];
            area += a.x * b.y - b.x * a.y;
        }
        assert!(area > 0.0, "rounded cell outline must wind clockwise");
    }
    #[test]
    fn truncate_to_width_uses_measured_font_width() {
        let ctx = egui::Context::default();
        let font = theme::body(14.0);
        let long = "A very long profile title that should be shortened with an ellipsis";
        let mut output = ctx.run_ui(Default::default(), |ui| {
            assert_eq!(
                truncate_to_width(ui.painter(), "Short", font.clone(), 240.0),
                "Short"
            );
            let truncated = truncate_to_width(ui.painter(), long, font.clone(), 90.0);
            assert!(truncated.ends_with('…'));
            let measured = ui
                .painter()
                .layout_no_wrap(truncated, font.clone(), TEXT)
                .size()
                .x;
            assert!(measured <= 90.0, "truncated text measured {measured}px");
        });
        output.textures_delta.clear();
    }

    struct DropdownTestState {
        trigger_rect: Option<Rect>,
        trigger_id: Option<egui::Id>,
        item_rects: Vec<Rect>,
        hovered_item: Option<usize>,
        clicked_action: Option<&'static str>,
    }

    fn run_dropdown_frame(
        ctx: &egui::Context,
        popup_id: egui::Id,
        state: &mut DropdownTestState,
        events: Vec<egui::Event>,
    ) {
        state.hovered_item = None;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let (trigger, _) = dropdown_menu(ui, popup_id, "Profile actions", 31.0, 316.0, |ui| {
                state.item_rects.clear();
                let duplicate = menu_item(ui, Icon::Plus, "Duplicate profile", "Copy setup", false);
                if duplicate.hovered() {
                    state.hovered_item = Some(0);
                }
                state.item_rects.push(duplicate.rect);
                if duplicate.clicked() {
                    state.clicked_action = Some("duplicate");
                    ui.close();
                }
                let export = menu_item(ui, Icon::Backup, "Export bundle…", "Save setup", false);
                if export.hovered() {
                    state.hovered_item = Some(1);
                }
                state.item_rects.push(export.rect);
                if export.clicked() {
                    state.clicked_action = Some("export");
                    ui.close();
                }
                let import = menu_item(ui, Icon::Restore, "Import bundle…", "Apply bundle", false);
                if import.hovered() {
                    state.hovered_item = Some(2);
                }
                state.item_rects.push(import.rect);
                if import.clicked() {
                    state.clicked_action = Some("import");
                    ui.close();
                }
                menu_divider(ui);
                let delete = menu_item(ui, Icon::Trash, "Delete profile…", "Remove it", true);
                if delete.hovered() {
                    state.hovered_item = Some(3);
                }
                state.item_rects.push(delete.rect);
                if delete.clicked() {
                    state.clicked_action = Some("delete");
                    ui.close();
                }
            });
            state.trigger_rect = Some(trigger.rect);
            state.trigger_id = Some(trigger.id);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn dropdown_menu_opens_on_press_selects_items_and_closes() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let popup_id = egui::Id::unique("test-dropdown-menu");
        let mut state = DropdownTestState {
            trigger_rect: None,
            trigger_id: None,
            item_rects: Vec::new(),
            hovered_item: None,
            clicked_action: None,
        };
        let pointer = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let key = |key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        run_dropdown_frame(&ctx, popup_id, &mut state, Vec::new());
        let trigger_rect = state.trigger_rect.expect("trigger allocated");
        let trigger_id = state.trigger_id.expect("trigger id");
        let center = trigger_rect.center();
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));

        // Hovering and pressing the trigger opens immediately on the press
        // frame; releasing keeps it open instead of toggling it back closed.
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![egui::Event::PointerMoved(center)],
        );
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, true)]);
        assert!(
            egui::Popup::is_id_open(&ctx, popup_id),
            "dropdown should open on pointer-down"
        );
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        assert_eq!(state.item_rects.len(), 4);

        // Keyboard-focused trigger toggles closed again via Enter, then opens
        // via Enter; Escape closes the menu.
        ctx.memory_mut(|memory| memory.request_focus(trigger_id));
        run_dropdown_frame(&ctx, popup_id, &mut state, Vec::new());
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![key(egui::Key::Enter)]);
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![key(egui::Key::Enter)]);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![key(egui::Key::Escape)]);
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));

        // Clicking the trigger while open closes it, and clicking outside also
        // closes it.
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![egui::Event::PointerMoved(center)],
        );
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, true)]);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, true)]);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, false)]);
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, true)]);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        let outside = pos2(560.0, 380.0);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(outside, true)]);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(outside, false)]);
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));

        // Reopen with the pointer, hover and click an item; the action fires
        // once and the menu closes after the click.
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![egui::Event::PointerMoved(center)],
        );
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, true)]);
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        let item_center = state.item_rects[0].center();
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![egui::Event::PointerMoved(item_center)],
        );
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![egui::Event::PointerMoved(item_center)],
        );
        assert_eq!(state.hovered_item, Some(0));
        run_dropdown_frame(&ctx, popup_id, &mut state, vec![pointer(item_center, true)]);
        run_dropdown_frame(
            &ctx,
            popup_id,
            &mut state,
            vec![pointer(item_center, false)],
        );
        assert_eq!(state.clicked_action, Some("duplicate"));
        run_dropdown_frame(&ctx, popup_id, &mut state, Vec::new());
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));
    }

    #[test]
    fn overflow_menu_opens_on_press_selects_item_and_closes() {
        struct State {
            trigger_rect: Option<Rect>,
            item_rect: Option<Rect>,
            clicked: bool,
        }
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let popup_id = egui::Id::unique("test-overflow-menu");
        let mut state = State {
            trigger_rect: None,
            item_rect: None,
            clicked: false,
        };
        let run = |events: Vec<egui::Event>, state: &mut State| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let (trigger, _) = overflow_menu(ui, popup_id, "Pack actions", 26.0, 280.0, |ui| {
                    let item = menu_item(ui, Icon::Trash, "Forget pack…", "Remove it", true);
                    state.item_rect = Some(item.rect);
                    if item.clicked() {
                        state.clicked = true;
                        ui.close();
                    }
                });
                state.trigger_rect = Some(trigger.rect);
            });
            output.textures_delta.clear();
        };
        let pointer = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(Vec::new(), &mut state);
        let center = state.trigger_rect.expect("trigger allocated").center();
        run(vec![egui::Event::PointerMoved(center)], &mut state);
        run(vec![pointer(center, true)], &mut state);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        run(vec![pointer(center, false)], &mut state);
        assert!(egui::Popup::is_id_open(&ctx, popup_id));
        let item_center = state.item_rect.expect("menu item allocated").center();
        run(vec![egui::Event::PointerMoved(item_center)], &mut state);
        run(vec![pointer(item_center, true)], &mut state);
        run(vec![pointer(item_center, false)], &mut state);
        assert!(state.clicked);
        run(Vec::new(), &mut state);
        assert!(!egui::Popup::is_id_open(&ctx, popup_id));
    }

    #[test]
    fn overflow_menu_width_fits_forget_map_pack_description() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let width = ui
                .painter()
                .layout_no_wrap(
                    "Remove from library, profiles and playlists; files stay on disk".into(),
                    theme::body(11.5),
                    TEXT,
                )
                .size()
                .x;
            let max_text_w = OVERFLOW_MENU_WIDTH - 50.0 - 10.0;
            assert!(
                width <= max_text_w,
                "description measures {width}px but menu allows {max_text_w}px"
            );
        });
        output.textures_delta.clear();
    }

    struct SelectTestState {
        selected: u8,
        trigger_rect: Option<Rect>,
        trigger_id: Option<egui::Id>,
        option_rects: Vec<Rect>,
        option_ids: Vec<egui::Id>,
        hovered_option: Option<usize>,
    }

    fn run_select_frame(
        ctx: &egui::Context,
        id: egui::Id,
        state: &mut SelectTestState,
        events: Vec<egui::Event>,
    ) {
        state.hovered_option = None;
        let labels = ["Auto", "Wayland", "X11 / XWayland"];
        let selected_text = labels[state.selected as usize].to_string();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let trigger = Select::new(id, selected_text.clone())
                .font(theme::medium(13.0))
                .width(190.0)
                .menu_width(220.0)
                .show(ui, |ui| {
                    state.option_rects.clear();
                    state.option_ids.clear();
                    for (index, label) in labels.into_iter().enumerate() {
                        let value = index as u8;
                        let selected = state.selected == value;
                        let response = combo_option(ui, label, selected);
                        if response.hovered() {
                            state.hovered_option = Some(index);
                        }
                        state.option_rects.push(response.rect);
                        state.option_ids.push(response.id);
                        if response.clicked() && !selected {
                            state.selected = value;
                        }
                    }
                });
            state.trigger_rect = Some(trigger.rect);
            state.trigger_id = Some(trigger.id);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn select_opens_on_press_and_picks_options_with_pointer_and_keyboard() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let select_id = egui::Id::unique("test-select-dropdown");
        let mut state = SelectTestState {
            selected: 0,
            trigger_rect: None,
            trigger_id: None,
            option_rects: Vec::new(),
            option_ids: Vec::new(),
            hovered_option: None,
        };
        let pointer = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let key = |key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        let trigger_rect = state.trigger_rect.expect("trigger allocated");
        let trigger_id = state.trigger_id.expect("trigger id");
        let center = trigger_rect.center();
        assert!(!egui::Popup::is_id_open(&ctx, select_id));

        // Pointer-down opens immediately; release keeps it open.
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![egui::Event::PointerMoved(center)],
        );
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(center, true)]);
        assert!(egui::Popup::is_id_open(&ctx, select_id));
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, select_id));
        assert_eq!(state.option_rects.len(), 3);

        // Hovering an option and clicking it updates the selection and closes.
        let option_center = state.option_rects[1].center();
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![egui::Event::PointerMoved(option_center)],
        );
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![egui::Event::PointerMoved(option_center)],
        );
        assert_eq!(state.hovered_option, Some(1));
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![pointer(option_center, true)],
        );
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![pointer(option_center, false)],
        );
        assert_eq!(state.selected, 1);
        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        assert!(!egui::Popup::is_id_open(&ctx, select_id));

        // Keyboard: Enter toggles the trigger, Escape closes.
        ctx.memory_mut(|memory| memory.request_focus(trigger_id));
        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        run_select_frame(&ctx, select_id, &mut state, vec![key(egui::Key::Enter)]);
        assert!(egui::Popup::is_id_open(&ctx, select_id));
        run_select_frame(&ctx, select_id, &mut state, vec![key(egui::Key::Escape)]);
        assert!(!egui::Popup::is_id_open(&ctx, select_id));

        // Keyboard: focus an option and activate it with Enter.
        ctx.memory_mut(|memory| memory.request_focus(trigger_id));
        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        run_select_frame(&ctx, select_id, &mut state, vec![key(egui::Key::Enter)]);
        assert!(egui::Popup::is_id_open(&ctx, select_id));
        let third_option = state.option_ids[2];
        ctx.memory_mut(|memory| memory.request_focus(third_option));
        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        run_select_frame(&ctx, select_id, &mut state, vec![key(egui::Key::Enter)]);
        assert_eq!(state.selected, 2);
        run_select_frame(&ctx, select_id, &mut state, Vec::new());
        assert!(!egui::Popup::is_id_open(&ctx, select_id));

        // Clicking outside also dismisses the popup.
        run_select_frame(
            &ctx,
            select_id,
            &mut state,
            vec![egui::Event::PointerMoved(center)],
        );
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(center, true)]);
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(center, false)]);
        assert!(egui::Popup::is_id_open(&ctx, select_id));
        let outside = pos2(560.0, 380.0);
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(outside, true)]);
        run_select_frame(&ctx, select_id, &mut state, vec![pointer(outside, false)]);
        assert!(!egui::Popup::is_id_open(&ctx, select_id));
    }
}
