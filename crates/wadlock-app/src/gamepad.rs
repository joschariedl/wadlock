//! Gamepad/controller input for key-binding capture.
//!
//! A small background thread owns `gilrs` and listens for gamepad events via
//! libudev/evdev, mapping them to the same UZDoom key ids used by the keymap
//! editor (`pad_a`, `lshoulder`, `ltrigger`, `dpadup`, `lstickleft`, …).
//! The UI only polls while a capture is active, so controller input never
//! wakes or costs work while navigating WADlock normally.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use gilrs::{Axis, Button, EventType};

const AXIS_PRESS_THRESHOLD: f32 = 0.65;
const TRIGGER_PRESS_THRESHOLD: f32 = 0.5;

pub struct GamepadInput {
    queue: Arc<Mutex<VecDeque<String>>>,
    active: Arc<AtomicBool>,
}

impl GamepadInput {
    pub fn new(ctx: egui::Context) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let active = Arc::new(AtomicBool::new(false));
        let thread_queue = Arc::clone(&queue);
        let thread_active = Arc::clone(&active);
        let _ = std::thread::Builder::new()
            .name("wadlock-gamepad".into())
            .spawn(move || {
                let Ok(mut gilrs) = gilrs::GilrsBuilder::new()
                    .with_force_feedback(false)
                    .build()
                else {
                    return;
                };
                loop {
                    let Some(event) = gilrs.next_event_blocking(None) else {
                        continue;
                    };
                    if !thread_active.load(Ordering::Relaxed) {
                        continue;
                    }
                    let Some(id) = binding_id_for_event(&event.event) else {
                        continue;
                    };
                    if let Ok(mut queue) = thread_queue.lock() {
                        if queue.len() >= 8 {
                            queue.pop_front();
                        }
                        queue.push_back(id);
                    }
                    ctx.request_repaint();
                }
            });
        Self { queue, active }
    }

    /// Enable/disable controller listening. Disabling discards any queued press
    /// so an old controller event can never bind when capture next opens.
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Relaxed);
        if !active && let Ok(mut queue) = self.queue.lock() {
            queue.clear();
        }
    }

    pub fn pop_press(&self) -> Option<String> {
        self.queue.lock().ok()?.pop_front()
    }
}

/// Map a gilrs event to a UZDoom key id. Note that gilrs' misleading names
/// `LeftTrigger`/`RightTrigger` are the shoulder buttons (`BTN_TL`/`BTN_TR`),
/// while `LeftTrigger2`/`RightTrigger2` are the analog triggers (`BTN_TL2`/`BTN_TR2`).
fn binding_id_for_event(event: &EventType) -> Option<String> {
    match event {
        EventType::ButtonPressed(button, _) => button_binding_id(*button),
        EventType::ButtonChanged(button, value, _)
            if *value >= AXIS_PRESS_THRESHOLD && is_trigger_button(*button) =>
        {
            button_binding_id(*button)
        }
        EventType::AxisChanged(axis, value, _) => axis_binding_id(*axis, *value),
        _ => None,
    }
}

fn is_trigger_button(button: Button) -> bool {
    matches!(
        button,
        Button::LeftTrigger | Button::LeftTrigger2 | Button::RightTrigger | Button::RightTrigger2
    )
}

fn button_binding_id(button: Button) -> Option<String> {
    let id = match button {
        Button::South => "pad_a",
        Button::East => "pad_b",
        Button::West => "pad_x",
        Button::North => "pad_y",
        Button::LeftTrigger => "lshoulder",
        Button::RightTrigger => "rshoulder",
        Button::LeftTrigger2 => "ltrigger",
        Button::RightTrigger2 => "rtrigger",
        Button::Select => "pad_back",
        Button::Start => "pad_start",
        Button::Mode => "guide",
        Button::LeftThumb => "lthumb",
        Button::RightThumb => "rthumb",
        Button::DPadUp => "dpadup",
        Button::DPadDown => "dpaddown",
        Button::DPadLeft => "dpadleft",
        Button::DPadRight => "dpadright",
        _ => return None,
    };
    Some(id.to_string())
}

fn axis_binding_id(axis: Axis, value: f32) -> Option<String> {
    let dir = |positive: &str, negative: &str| {
        if value >= AXIS_PRESS_THRESHOLD {
            Some(positive.to_string())
        } else if value <= -AXIS_PRESS_THRESHOLD {
            Some(negative.to_string())
        } else {
            None
        }
    };
    match axis {
        Axis::LeftStickX => dir("lstickright", "lstickleft"),
        Axis::LeftStickY => dir("lstickup", "lstickdown"),
        Axis::RightStickX => dir("rstickright", "rstickleft"),
        Axis::RightStickY => dir("rstickup", "rstickdown"),
        Axis::DPadX => dir("dpadright", "dpadleft"),
        Axis::DPadY => dir("dpadup", "dpaddown"),
        Axis::LeftZ if value >= TRIGGER_PRESS_THRESHOLD => Some("ltrigger".to_string()),
        Axis::RightZ if value >= TRIGGER_PRESS_THRESHOLD => Some("rtrigger".to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gilrs::ev::Code;

    fn code() -> Code {
        // Any real native code is fine; the mapping does not inspect it.
        Button::South.to_nec().expect("South has an evdev code")
    }

    #[test]
    fn maps_controller_buttons_and_triggers_to_uzdoom_key_ids() {
        let cases = [
            (Button::South, "pad_a"),
            (Button::East, "pad_b"),
            (Button::West, "pad_x"),
            (Button::North, "pad_y"),
            (Button::LeftTrigger, "lshoulder"),
            (Button::RightTrigger, "rshoulder"),
            (Button::LeftTrigger2, "ltrigger"),
            (Button::RightTrigger2, "rtrigger"),
            (Button::Select, "pad_back"),
            (Button::Start, "pad_start"),
            (Button::Mode, "guide"),
            (Button::LeftThumb, "lthumb"),
            (Button::RightThumb, "rthumb"),
            (Button::DPadUp, "dpadup"),
            (Button::DPadDown, "dpaddown"),
            (Button::DPadLeft, "dpadleft"),
            (Button::DPadRight, "dpadright"),
        ];
        for (button, expected) in cases {
            let event = EventType::ButtonPressed(button, code());
            assert_eq!(binding_id_for_event(&event).as_deref(), Some(expected));
        }
        assert_eq!(
            binding_id_for_event(&EventType::ButtonPressed(Button::Unknown, code())),
            None
        );
    }

    #[test]
    fn maps_stick_directions_dpad_axes_and_trigger_axes() {
        assert_eq!(
            axis_binding_id(Axis::LeftStickX, 0.8).as_deref(),
            Some("lstickright")
        );
        assert_eq!(
            axis_binding_id(Axis::LeftStickX, -0.8).as_deref(),
            Some("lstickleft")
        );
        assert_eq!(
            axis_binding_id(Axis::LeftStickY, 0.8).as_deref(),
            Some("lstickup")
        );
        assert_eq!(
            axis_binding_id(Axis::LeftStickY, -0.8).as_deref(),
            Some("lstickdown")
        );
        assert_eq!(
            axis_binding_id(Axis::RightStickX, 0.8).as_deref(),
            Some("rstickright")
        );
        assert_eq!(
            axis_binding_id(Axis::RightStickY, -0.8).as_deref(),
            Some("rstickdown")
        );
        assert_eq!(
            axis_binding_id(Axis::DPadX, -0.8).as_deref(),
            Some("dpadleft")
        );
        assert_eq!(axis_binding_id(Axis::DPadY, 0.8).as_deref(), Some("dpadup"));
        assert_eq!(
            axis_binding_id(Axis::LeftZ, 0.7).as_deref(),
            Some("ltrigger")
        );
        assert_eq!(
            axis_binding_id(Axis::RightZ, 0.7).as_deref(),
            Some("rtrigger")
        );
        assert_eq!(axis_binding_id(Axis::LeftStickX, 0.2), None);
        assert_eq!(axis_binding_id(Axis::LeftZ, 0.1), None);
        assert_eq!(axis_binding_id(Axis::Unknown, 1.0), None);
    }

    #[test]
    fn ignores_releases_and_trigger_changes_below_threshold() {
        assert_eq!(
            binding_id_for_event(&EventType::ButtonReleased(Button::South, code())),
            None
        );
        assert_eq!(
            binding_id_for_event(&EventType::ButtonChanged(Button::LeftTrigger2, 0.2, code())),
            None
        );
        assert_eq!(
            binding_id_for_event(&EventType::ButtonChanged(Button::LeftTrigger2, 0.9, code()))
                .as_deref(),
            Some("ltrigger")
        );
    }
}
