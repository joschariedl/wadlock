//! Shared layout helpers for settings cards and rows.

use eframe::egui::{self, Align, Layout, RichText, Ui};

use crate::theme::{self, *};
use crate::widgets::card_frame;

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
