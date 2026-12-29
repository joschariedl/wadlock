//! Key-binding model, UZDoom key-name helpers and built-in action metadata.
//!
//! Bindings are stored in [`Keymap`] layers on [`crate::model::GameSettings`],
//! with the same vanilla < Global defaults < profile/in-game precedence as
//! cvars. Each layer maps a UZDoom config key name to the console command it
//! runs; an empty command in a layer is an explicit unbind (the baseline key
//! is removed when layers are combined). Mods can declare additional actions
//! in their `KEYCONF` lumps; those are discovered alongside mod options.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The three binding sections UZDoom loads for every game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingKind {
    Game,
    Automap,
    Double,
}

impl BindingKind {
    pub const ALL: [Self; 3] = [Self::Game, Self::Automap, Self::Double];

    /// Lower-case config section suffix (`<game>.Bindings`, ...).
    pub fn section_suffix(self) -> &'static str {
        match self {
            Self::Game => "bindings",
            Self::Automap => "automapbindings",
            Self::Double => "doublebindings",
        }
    }

    /// Pretty section suffix used in the config file header.
    pub fn config_suffix(self) -> &'static str {
        match self {
            Self::Game => "Bindings",
            Self::Automap => "AutomapBindings",
            Self::Double => "DoubleBindings",
        }
    }

    pub fn from_section_suffix(suffix: &str) -> Option<Self> {
        match suffix.trim().to_ascii_lowercase().as_str() {
            "bindings" => Some(Self::Game),
            "automapbindings" => Some(Self::Automap),
            "doublebindings" => Some(Self::Double),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Game => "Gameplay",
            Self::Automap => "Automap",
            Self::Double => "Double-tap",
        }
    }
}

/// A layered key map. Section keys are [`BindingKind::section_suffix`] values;
/// key ids are normalised with [`key_id_from_config`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keymap {
    #[serde(default)]
    pub sections: BTreeMap<String, BTreeMap<String, String>>,
}

impl Keymap {
    pub fn is_empty(&self) -> bool {
        self.sections.values().all(BTreeMap::is_empty)
    }

    pub fn section(&self, kind: BindingKind) -> Option<&BTreeMap<String, String>> {
        self.sections.get(kind.section_suffix())
    }

    pub fn section_mut(&mut self, kind: BindingKind) -> &mut BTreeMap<String, String> {
        self.sections
            .entry(kind.section_suffix().to_string())
            .or_default()
    }

    pub fn get(&self, kind: BindingKind, key_id: &str) -> Option<&str> {
        self.section(kind)?.get(key_id).map(String::as_str)
    }

    /// Store a layer entry. An empty `command` is an explicit unbind tombstone.
    pub fn set(&mut self, kind: BindingKind, key_id: &str, command: &str) {
        let map = self.section_mut(kind);
        map.insert(key_id.to_string(), command.trim().to_string());
    }

    pub fn remove(&mut self, kind: BindingKind, key_id: &str) {
        if let Some(map) = self.sections.get_mut(kind.section_suffix())
            && map.remove(key_id).is_some()
            && map.is_empty()
        {
            self.sections.remove(kind.section_suffix());
        }
    }

    /// Combine `self` (lower layer) with `top` (higher layer). Tombstones in
    /// `top` remove bindings from the result. The result has no empty values
    /// and is suitable for writing to the runtime config / snapshot.
    pub fn overlaid(&self, top: &Keymap) -> Keymap {
        let mut out = self.clone();
        for (section, entries) in &top.sections {
            for (key, command) in entries {
                if command.is_empty() {
                    if let Some(map) = out.sections.get_mut(section) {
                        map.remove(key);
                        if map.is_empty() {
                            out.sections.remove(section);
                        }
                    }
                } else {
                    out.sections
                        .entry(section.clone())
                        .or_default()
                        .insert(key.clone(), command.clone());
                }
            }
        }
        out
    }

    /// Merge `top` into `self` as a layer (keeping tombstones).
    pub fn merge_layer(&mut self, top: &Keymap) {
        for (section, entries) in &top.sections {
            let target = self.sections.entry(section.clone()).or_default();
            for (key, command) in entries {
                target.insert(key.clone(), command.clone());
            }
        }
    }

    /// Keys bound to `command` in an effective (no-tombstone) map, in stable
    /// key-display order.
    pub fn keys_for_command(&self, kind: BindingKind, command: &str) -> Vec<String> {
        let Some(map) = self.section(kind) else {
            return Vec::new();
        };
        let mut keys: Vec<String> = map
            .iter()
            .filter(|(_, bound)| command_eq(bound, command))
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort_by_key(|a| key_sort_key(a));
        keys
    }

    /// Every distinct command present in the effective maps.
    pub fn commands(&self) -> Vec<(BindingKind, String)> {
        let mut out: Vec<(BindingKind, String)> = Vec::new();
        for kind in BindingKind::ALL {
            if let Some(map) = self.section(kind) {
                for command in map.values() {
                    if !out
                        .iter()
                        .any(|(k, c)| *k == kind && command_eq(c, command))
                    {
                        out.push((kind, command.clone()));
                    }
                }
            }
        }
        out
    }
}

/// Compare two binding commands case-insensitively (UZDoom command names are
/// case-insensitive).
pub fn commands_equal(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn command_eq(a: &str, b: &str) -> bool {
    commands_equal(a, b)
}

/// Marker stored in `Profile::ingame_bindings` for a key changed in-game.
pub fn binding_marker(kind: BindingKind, key_id: &str) -> String {
    format!("{}:{}", kind.section_suffix(), key_id)
}

/// Validate a binding command stored in a layer. Empty is allowed only as an
/// explicit tombstone when `allow_empty` is true.
pub fn validate_binding_command(command: &str, allow_empty: bool) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return allow_empty;
    }
    trimmed.len() <= 512 && !trimmed.chars().any(|c| c.is_control() || c == '\0')
}

pub fn is_valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= 32
        && key_id.chars().all(|c| c.is_ascii_graphic() && c != '=')
}

/// Test both `Keymap` layers for any obviously invalid key or command.
pub fn validate_keymap(keymap: &Keymap) -> Vec<String> {
    let mut errors = Vec::new();
    for (section, entries) in &keymap.sections {
        if BindingKind::from_section_suffix(section).is_none() {
            errors.push(format!("Unknown key-binding section '{section}'."));
            continue;
        }
        for (key, command) in entries {
            if !is_valid_key_id(key) && key != "kp=" {
                errors.push(format!("Invalid key name '{key}' in key bindings."));
            }
            if !validate_binding_command(command, true) {
                errors.push(format!(
                    "Invalid command for key '{key}' (single line, at most 512 characters)."
                ));
            }
        }
    }
    errors
}

/// Built-in UZDoom actions shown in the keymap editor. Commands match the
/// vanilla UZDoom 5.0.4 binding table.
pub struct BuiltinKeyAction {
    pub command: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub kind: BindingKind,
}

macro_rules! ka {
    ($command:literal, $label:literal, $group:literal) => {
        BuiltinKeyAction {
            command: $command,
            label: $label,
            group: $group,
            kind: BindingKind::Game,
        }
    };
}

macro_rules! am {
    ($command:literal, $label:literal) => {
        BuiltinKeyAction {
            command: $command,
            label: $label,
            group: "Automap",
            kind: BindingKind::Automap,
        }
    };
}

const BUILTIN_ACTIONS: &[BuiltinKeyAction] = &[
    // Movement
    ka!("+forward", "Move forward", "Movement"),
    ka!("+back", "Move backward", "Movement"),
    ka!("+moveleft", "Strafe left", "Movement"),
    ka!("+moveright", "Strafe right", "Movement"),
    ka!("+jump", "Jump", "Movement"),
    ka!("+crouch", "Crouch (hold)", "Movement"),
    ka!("crouch", "Toggle crouch", "Movement"),
    ka!("+speed", "Run / walk", "Movement"),
    ka!("+moveup", "Swim / fly up", "Movement"),
    ka!("+movedown", "Swim / fly down", "Movement"),
    ka!("+lookup", "Look up", "Movement"),
    ka!("+lookdown", "Look down", "Movement"),
    ka!("centerview", "Center view", "Movement"),
    ka!("land", "Land", "Movement"),
    ka!("+right", "Turn right (stick)", "Movement"),
    ka!("+left", "Turn left (stick)", "Movement"),
    ka!("+zoom", "Zoom", "Movement"),
    ka!("toggle cl_run", "Toggle always run", "Movement"),
    // Combat & interaction
    ka!("+attack", "Fire", "Combat & interaction"),
    ka!("+altattack", "Alternate attack", "Combat & interaction"),
    ka!("+use", "Use / open", "Combat & interaction"),
    ka!("+reload", "Reload", "Combat & interaction"),
    ka!("+showscores", "Show scores", "Combat & interaction"),
    ka!("slot 1", "Weapon slot 1", "Weapons & inventory"),
    ka!("slot 2", "Weapon slot 2", "Weapons & inventory"),
    ka!("slot 3", "Weapon slot 3", "Weapons & inventory"),
    ka!("slot 4", "Weapon slot 4", "Weapons & inventory"),
    ka!("slot 5", "Weapon slot 5", "Weapons & inventory"),
    ka!("slot 6", "Weapon slot 6", "Weapons & inventory"),
    ka!("slot 7", "Weapon slot 7", "Weapons & inventory"),
    ka!("slot 8", "Weapon slot 8", "Weapons & inventory"),
    ka!("slot 9", "Weapon slot 9", "Weapons & inventory"),
    ka!("slot 0", "Weapon slot 0", "Weapons & inventory"),
    ka!("invprev", "Previous inventory item", "Weapons & inventory"),
    ka!("invnext", "Next inventory item", "Weapons & inventory"),
    ka!("invuse", "Use inventory item", "Weapons & inventory"),
    ka!("weapprev", "Previous weapon", "Weapons & inventory"),
    ka!("weapnext", "Next weapon", "Weapons & inventory"),
    // Interface
    ka!("togglemap", "Toggle automap", "Interface"),
    ka!("messagemode", "Messaging mode", "Interface"),
    ka!("toggleconsole", "Toggle console", "Interface"),
    ka!("togglemessages", "Toggle messages", "Interface"),
    ka!("menu_help", "Help menu", "Interface"),
    ka!("menu_save", "Save menu", "Interface"),
    ka!("menu_load", "Load menu", "Interface"),
    ka!("menu_options", "Options menu", "Interface"),
    ka!("menu_display", "Display options", "Interface"),
    ka!("menu_endgame", "End game menu", "Interface"),
    ka!("menu_quit", "Quit menu", "Interface"),
    ka!("menu_main", "Main menu", "Interface"),
    ka!("quicksave", "Quick save", "Interface"),
    ka!("quickload", "Quick load", "Interface"),
    ka!("screenshot", "Screenshot", "Interface"),
    ka!("pause", "Pause", "Interface"),
    ka!("bumplight", "Adjust gamma", "Interface"),
    ka!("spynext", "Cycle spy target", "Interface"),
    ka!("sizedown", "Decrease screen size", "Interface"),
    ka!("sizeup", "Increase screen size", "Interface"),
    // Automap
    am!("am_gobig", "Zoom automap to fit"),
    am!("+am_zoomout", "Zoom automap out"),
    am!("+am_zoomin", "Zoom automap in"),
    am!("am_toggletexture", "Toggle automap textures"),
    am!("am_togglefollow", "Toggle automap follow"),
    am!("am_togglegrid", "Toggle automap grid"),
    am!("am_clearmarks", "Clear automap marks"),
    am!("am_setmark", "Set automap mark"),
    am!("+am_panup", "Pan automap up"),
    am!("+am_pandown", "Pan automap down"),
    am!("+am_panleft", "Pan automap left"),
    am!("+am_panright", "Pan automap right"),
    am!("am_zoom 1.2", "Zoom automap in (wheel)"),
    am!("am_zoom -1.2", "Zoom automap out (wheel)"),
];

pub fn builtin_key_actions() -> &'static [BuiltinKeyAction] {
    BUILTIN_ACTIONS
}

// ── UZDoom key names ──────────────────────────────────────────────────────

const KEY_NAME_WORDS: &[&str] = &[
    "Escape",
    "Backspace",
    "Tab",
    "Enter",
    "Ctrl",
    "RCtrl",
    "Shift",
    "RShift",
    "Alt",
    "RAlt",
    "Space",
    "CapsLock",
    "NumLock",
    "Scroll",
    "Pause",
    "SysRq",
    "Home",
    "UpArrow",
    "PgUp",
    "LeftArrow",
    "RightArrow",
    "End",
    "DownArrow",
    "PgDn",
    "Ins",
    "Del",
    "OEM102",
    "Kana",
    "Convert",
    "NoConvert",
    "Yen",
    "Abnt_C1",
    "Abnt_C2",
    "Circumflex",
    "Kanji",
    "Stop",
    "Ax",
    "Unlabeled",
    "PrevTrack",
    "Mute",
    "Calculator",
    "Play",
    "VolDown",
    "VolUp",
    "WebHome",
    "SysRq",
    "Sleep",
    "Power",
    "Apps",
    "LWin",
    "RWin",
    "Wake",
    "Search",
    "Favorites",
    "Refresh",
    "WebStop",
    "WebForward",
    "WebBack",
    "MyComputer",
    "Mail",
    "MediaSelect",
    "Command",
    "KP-Enter",
    "KP-Equals",
    "LStickRight",
    "LStickLeft",
    "LStickDown",
    "LStickUp",
    "RStickRight",
    "RStickLeft",
    "RStickDown",
    "RStickUp",
    "DPadUp",
    "DPadDown",
    "DPadLeft",
    "DPadRight",
    "Pad_Start",
    "Pad_Back",
    "LThumb",
    "RThumb",
    "LShoulder",
    "RShoulder",
    "LTrigger",
    "RTrigger",
    "Pad_A",
    "Pad_B",
    "Pad_X",
    "Pad_Y",
    "Paddle_1",
    "Paddle_2",
    "Paddle_3",
    "Paddle_4",
    "Guide",
    "Pad_Misc",
    "Pad_Touchpad",
];

fn config_key_name_known(id: &str) -> Option<String> {
    match id {
        "leftbracket" | "[" => return Some("LeftBracket".into()),
        "rightbracket" | "]" => return Some("RightBracket".into()),
        "equals" | "=" => return Some("Equals".into()),
        "kp=" | "kp-equals" => return Some("KP-Equals".into()),
        "kp*" => return Some("KP*".into()),
        "kp-" => return Some("KP-".into()),
        "kp+" => return Some("KP+".into()),
        "kp." => return Some("KP.".into()),
        "kp/" => return Some("KP/".into()),
        "kp," => return Some("KP,".into()),
        "mwheelup" => return Some("MWheelUp".into()),
        "mwheeldown" => return Some("MWheelDown".into()),
        "mwheelleft" => return Some("MWheelLeft".into()),
        "mwheelright" => return Some("MWheelRight".into()),
        _ => {}
    }
    if let Some(rest) = id.strip_prefix("mouse")
        && let Ok(n) = rest.parse::<u8>()
        && (1..=8).contains(&n)
    {
        return Some(format!("Mouse{n}"));
    }
    if let Some(rest) = id.strip_prefix("joy")
        && let Ok(n) = rest.parse::<u16>()
        && (1..=128).contains(&n)
    {
        return Some(format!("Joy{n}"));
    }
    if let Some(rest) = id.strip_prefix("pov")
        && rest.len() >= 4
    {
        let (num, dir) = rest.split_at(1);
        if let Ok(n) = num.parse::<u8>()
            && (1..=4).contains(&n)
        {
            let suffix = match dir {
                "up" => Some("Up"),
                "right" => Some("Right"),
                "down" => Some("Down"),
                "left" => Some("Left"),
                _ => None,
            };
            if let Some(suffix) = suffix {
                return Some(format!("POV{n}{suffix}"));
            }
        }
    }
    if let Some(rest) = id.strip_prefix("axis")
        && let Some(num) = rest.chars().next().and_then(|c| c.to_digit(10))
        && (1..=8).contains(&num)
    {
        let suffix = &rest[1..];
        if suffix.eq_ignore_ascii_case("plus") {
            return Some(format!("Axis{num}Plus"));
        }
        if suffix.eq_ignore_ascii_case("minus") {
            return Some(format!("Axis{num}Minus"));
        }
    }
    if let Some(rest) = id.strip_prefix("f")
        && let Ok(n) = rest.parse::<u8>()
        && (1..=35).contains(&n)
    {
        return Some(format!("F{n}"));
    }
    KEY_NAME_WORDS
        .iter()
        .find(|word| word.eq_ignore_ascii_case(id))
        .map(|word| (*word).to_string())
}

/// UZDoom config-safe spelling for a normalised key id.
pub fn config_key_name(id: &str) -> String {
    if let Some(known) = config_key_name_known(id) {
        return known;
    }
    let mut chars = id.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return c.to_ascii_uppercase().to_string();
        }
        return c.to_string();
    }
    id.to_string()
}

/// Friendly compact label for a key chip in the UI.
pub fn display_key_label(id: &str) -> String {
    match id {
        "leftbracket" => "[".into(),
        "rightbracket" => "]".into(),
        "equals" => "=".into(),
        "kp=" => "KP =".into(),
        "mouse1" => "Mouse 1".into(),
        "mouse2" => "Mouse 2".into(),
        "mouse3" => "Mouse 3".into(),
        "mouse4" => "Mouse 4".into(),
        "mouse5" => "Mouse 5".into(),
        "mouse6" => "Mouse 6".into(),
        "mouse7" => "Mouse 7".into(),
        "mouse8" => "Mouse 8".into(),
        "mwheelup" => "Wheel up".into(),
        "mwheeldown" => "Wheel down".into(),
        "mwheelleft" => "Wheel left".into(),
        "mwheelright" => "Wheel right".into(),
        "uparrow" => "Up".into(),
        "downarrow" => "Down".into(),
        "leftarrow" => "Left".into(),
        "rightarrow" => "Right".into(),
        "space" => "Space".into(),
        "enter" => "Enter".into(),
        "backspace" => "Backspace".into(),
        "escape" => "Esc".into(),
        "capslock" => "Caps".into(),
        "pgup" => "PgUp".into(),
        "pgdn" => "PgDn".into(),
        "ins" => "Ins".into(),
        "del" => "Del".into(),
        "rshift" => "RShift".into(),
        "rctrl" => "RCtrl".into(),
        "ralt" => "RAlt".into(),
        "pad_a" => "Pad A".into(),
        "pad_b" => "Pad B".into(),
        "pad_x" => "Pad X".into(),
        "pad_y" => "Pad Y".into(),
        "pad_start" => "Start".into(),
        "pad_back" => "Back".into(),
        "pad_misc" => "Misc".into(),
        "pad_touchpad" => "Touchpad".into(),
        "guide" => "Guide".into(),
        "lthumb" => "L3".into(),
        "rthumb" => "R3".into(),
        "lshoulder" => "L Shoulder".into(),
        "rshoulder" => "R Shoulder".into(),
        "ltrigger" => "L Trigger".into(),
        "rtrigger" => "R Trigger".into(),
        "lstickup" => "L Stick Up".into(),
        "lstickdown" => "L Stick Down".into(),
        "lstickleft" => "L Stick Left".into(),
        "lstickright" => "L Stick Right".into(),
        "rstickup" => "R Stick Up".into(),
        "rstickdown" => "R Stick Down".into(),
        "rstickleft" => "R Stick Left".into(),
        "rstickright" => "R Stick Right".into(),
        "dpadup" => "D-Pad Up".into(),
        "dpaddown" => "D-Pad Down".into(),
        "dpadleft" => "D-Pad Left".into(),
        "dpadright" => "D-Pad Right".into(),
        "paddle_1" => "Paddle 1".into(),
        "paddle_2" => "Paddle 2".into(),
        "paddle_3" => "Paddle 3".into(),
        "paddle_4" => "Paddle 4".into(),
        _ => {
            let name = config_key_name(id);
            if name.starts_with("KP") {
                format!("KP {}", name.trim_start_matches("KP"))
            } else {
                name
            }
        }
    }
}

/// Normalise a key name from a config file or text field to a key id.
pub fn key_id_from_config(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let id = match lower.as_str() {
        "[" | "leftbracket" | "openbracket" => "leftbracket".to_string(),
        "]" | "rightbracket" | "closebracket" => "rightbracket".to_string(),
        "=" | "equals" | "equal" => "equals".to_string(),
        "kp=" | "kp-equals" | "kp-equal" => "kp=".to_string(),
        "semicolon" => ";".to_string(),
        "backtick" | "backquote" | "grave" => "`".to_string(),
        "backslash" => "\\".to_string(),
        "slash" => "/".to_string(),
        "comma" => ",".to_string(),
        "period" | "dot" => ".".to_string(),
        "minus" => "-".to_string(),
        "plus" => "+".to_string(),
        "quote" | "apostrophe" => "'".to_string(),
        "esc" => "escape".to_string(),
        "return" => "enter".to_string(),
        "up" => "uparrow".to_string(),
        "down" => "downarrow".to_string(),
        "left" => "leftarrow".to_string(),
        "right" => "rightarrow".to_string(),
        "pageup" => "pgup".to_string(),
        "pagedown" => "pgdn".to_string(),
        "insert" => "ins".to_string(),
        "delete" => "del".to_string(),
        "printscreen" | "sysrq" => "sysrq".to_string(),
        "control" => "ctrl".to_string(),
        "controlleft" => "ctrl".to_string(),
        "controlright" => "rctrl".to_string(),
        "shiftleft" => "shift".to_string(),
        "shiftright" => "rshift".to_string(),
        "altleft" => "alt".to_string(),
        "altright" => "ralt".to_string(),
        "superleft" | "meta" | "super" => "lwin".to_string(),
        "superright" => "rwin".to_string(),
        "menu" => "apps".to_string(),
        "intlbackslash" => "oem102".to_string(),
        "scrolllock" => "scroll".to_string(),
        "numlock" => "numlock".to_string(),
        "capslock" => "capslock".to_string(),
        _ => lower,
    };
    if id == "kp=" || is_valid_key_id(&id) {
        Some(id)
    } else {
        None
    }
}

/// Normalise free-form key text typed by the user.
pub fn normalize_key_input(raw: &str) -> Option<String> {
    if raw.contains('=')
        && !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "=" | "equals" | "kp=" | "kp-equals"
        )
    {
        return None;
    }
    key_id_from_config(raw)
}

fn key_sort_key(id: &str) -> (u8, String) {
    let rank = if id.starts_with("mouse") {
        2
    } else if id.starts_with("mwheel") {
        3
    } else if id.starts_with("joy")
        || id.starts_with("pad")
        || id.starts_with("pov")
        || id.starts_with("axis")
        || id.starts_with("dpad")
        || id.starts_with("lstick")
        || id.starts_with("rstick")
        || id.starts_with("lshoulder")
        || id.starts_with("rshoulder")
        || id.starts_with("ltrigger")
        || id.starts_with("rtrigger")
        || id.starts_with("guide")
        || id.starts_with("paddle")
        || id.starts_with("lthumb")
        || id.starts_with("rthumb")
    {
        4
    } else {
        1
    };
    (rank, display_key_label(id).to_ascii_lowercase())
}

// ── Mod KEYCONF action metadata ───────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModKeybindAction {
    pub label: String,
    pub command: String,
    /// `addkeysection` title / mod name shown as the group heading.
    pub group: String,
    /// Suggested key from `defaultbind` (not applied automatically; UZDoom
    /// applies it at runtime and the profile scan captures it on save).
    pub default_key: Option<String>,
    /// True for MENUDEF `MapControl` / `OptionMenuItemMapControl` rows, which
    /// edit automap bindings rather than gameplay bindings.
    #[serde(default)]
    pub automap: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModKeybindSource {
    pub mod_name: String,
    pub mod_path: std::path::PathBuf,
    pub actions: Vec<ModKeybindAction>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_roundtrip_through_config_ids() {
        let cases = [
            ("W", "w", "W"),
            ("LeftBracket", "leftbracket", "LeftBracket"),
            ("[", "leftbracket", "LeftBracket"),
            ("Equals", "equals", "Equals"),
            ("KP-Equals", "kp=", "KP-Equals"),
            ("Mouse1", "mouse1", "Mouse1"),
            ("MWheelUp", "mwheelup", "MWheelUp"),
            ("Joy128", "joy128", "Joy128"),
            ("POV2Left", "pov2left", "POV2Left"),
            ("Axis3Minus", "axis3minus", "Axis3Minus"),
            ("F12", "f12", "F12"),
            ("UpArrow", "uparrow", "UpArrow"),
            ("Pad_A", "pad_a", "Pad_A"),
            ("Pad_Start", "pad_start", "Pad_Start"),
            ("LShoulder", "lshoulder", "LShoulder"),
            ("LTrigger", "ltrigger", "LTrigger"),
            ("DPadUp", "dpadup", "DPadUp"),
            ("LStickLeft", "lstickleft", "LStickLeft"),
            ("Paddle_2", "paddle_2", "Paddle_2"),
        ];
        for (config, id, back) in cases {
            assert_eq!(key_id_from_config(config).as_deref(), Some(id), "{config}");
            assert_eq!(config_key_name(id), back, "{id}");
        }
        assert!(normalize_key_input("Space").is_some());
        assert!(normalize_key_input("").is_none());
        assert!(normalize_key_input("bad key").is_none());
        assert!(normalize_key_input("bad=key").is_none());
    }

    #[test]
    fn controller_key_labels_are_readable() {
        assert_eq!(display_key_label("pad_a"), "Pad A");
        assert_eq!(display_key_label("pad_y"), "Pad Y");
        assert_eq!(display_key_label("lshoulder"), "L Shoulder");
        assert_eq!(display_key_label("rtrigger"), "R Trigger");
        assert_eq!(display_key_label("lstickleft"), "L Stick Left");
        assert_eq!(display_key_label("dpadup"), "D-Pad Up");
        assert_eq!(display_key_label("lthumb"), "L3");
        assert_eq!(display_key_label("paddle_2"), "Paddle 2");
    }

    #[test]
    fn keymap_layers_apply_tombstones_and_normalise() {
        let mut vanilla = Keymap::default();
        vanilla.set(BindingKind::Game, "w", "+forward");
        vanilla.set(BindingKind::Game, "e", "+use");
        vanilla.set(BindingKind::Automap, "p", "am_toggletexture");

        let mut global = Keymap::default();
        global.set(BindingKind::Game, "e", "+reload");
        global.set(BindingKind::Game, "f", "+use");
        let effective_global = vanilla.overlaid(&global);
        assert_eq!(
            effective_global.get(BindingKind::Game, "e"),
            Some("+reload")
        );
        assert_eq!(effective_global.get(BindingKind::Game, "f"), Some("+use"));

        let mut profile = Keymap::default();
        profile.set(BindingKind::Game, "e", "");
        profile.set(BindingKind::Game, "x", "+forward");
        profile.set(BindingKind::Automap, "p", "");
        let effective = effective_global.overlaid(&profile);
        assert_eq!(effective.get(BindingKind::Game, "e"), None);
        assert_eq!(effective.get(BindingKind::Game, "x"), Some("+forward"));
        assert_eq!(effective.get(BindingKind::Automap, "p"), None);
        // Layer preserves tombstones for later commits.
        assert_eq!(profile.get(BindingKind::Game, "e"), Some(""));
    }

    #[test]
    fn builtin_actions_cover_vanilla_commands() {
        let text = crate::sync::VANILLA_CONFIG;
        let actions = builtin_key_actions();
        for (section, kind) in [
            ("Doom.Bindings", BindingKind::Game),
            ("Doom.AutomapBindings", BindingKind::Automap),
        ] {
            let start = text.find(&format!("[{section}]")).expect(section);
            let end = text[start + 1..]
                .find("\n[")
                .map(|i| start + 1 + i)
                .unwrap_or(text.len());
            for line in text[start..end].lines().skip(1) {
                let Some((_, command)) = line.split_once('=') else {
                    continue;
                };
                assert!(
                    actions
                        .iter()
                        .any(|a| a.kind == kind && a.command.eq_ignore_ascii_case(command.trim())),
                    "{section} command '{command}' missing from built-in actions"
                );
            }
        }
        assert!(
            actions
                .iter()
                .all(|a| !a.label.is_empty() && !a.group.is_empty())
        );
        assert!(
            validate_keymap(&{
                let mut m = Keymap::default();
                m.set(BindingKind::Game, "w", "+forward");
                m.set(BindingKind::Game, "e", "");
                m
            })
            .is_empty()
        );
        let mut bad = Keymap::default();
        bad.set(BindingKind::Game, "bad key", "+forward");
        assert!(!validate_keymap(&bad).is_empty());
    }

    #[test]
    fn settings_overlay_layers_keymaps() {
        let mut global = crate::model::GameSettings::default();
        global.keymap.set(BindingKind::Game, "w", "+back");
        global.keymap.set(BindingKind::Game, "e", "+use");
        let mut profile = crate::model::GameSettings::default();
        profile.keymap.set(BindingKind::Game, "w", "+forward");
        profile.keymap.set(BindingKind::Game, "e", "");
        let merged = global.overlay(&profile);
        assert_eq!(merged.keymap.get(BindingKind::Game, "w"), Some("+forward"));
        assert_eq!(merged.keymap.get(BindingKind::Game, "e"), None);
    }
}
