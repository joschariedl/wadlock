//! Shared monitor-choice UI used by onboarding and WADlock settings.

use eframe::egui::{RichText, Ui};
use wadlock_core::launch::DisplayInfo;

use crate::theme::{self, TEXT_FAINT};
use crate::widgets::{Btn, BtnKind, Icon};

/// Human-readable monitor label shown in the setup wizard and WADlock
/// settings. Avoids exposing UZDoom console cvars to the user.
pub(crate) fn display_label(display: &DisplayInfo) -> String {
    let name = display.name.trim();
    let name = if name.is_empty() { "Display" } else { name };
    let mut label = format!("{name}  ·  {} × {}", display.width, display.height);
    if display.primary {
        label.push_str("  ·  Primary");
    }
    label
}

/// Painted list of detected monitors. Returns the newly chosen adapter value
/// when the user picks a different monitor.
pub(crate) fn monitor_choice_list(
    ui: &mut Ui,
    displays: &[DisplayInfo],
    selected_adapter: u32,
) -> Option<u32> {
    if displays.is_empty() {
        ui.label(
            RichText::new(
                "No monitor list is available right now. UZDoom will use its default monitor; you can choose one later in WADlock settings.",
            )
            .font(theme::body(13.0))
            .color(TEXT_FAINT),
        );
        return None;
    }
    let mut chosen = None;
    for display in displays {
        let selected = display.adapter == selected_adapter;
        let label = display_label(display);
        let button = Btn::new(label)
            .icon(if selected { Icon::Check } else { Icon::Desktop })
            .kind(if selected {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            })
            .selected(selected)
            .font_size(13.5)
            .height(44.0)
            .fill_width();
        let response = ui.add(button).on_hover_text(if selected {
            "UZDoom opens on this monitor"
        } else {
            "Choose this monitor for UZDoom"
        });
        if response.clicked() && !selected {
            chosen = Some(display.adapter);
        }
        ui.add_space(6.0);
    }
    chosen
}
