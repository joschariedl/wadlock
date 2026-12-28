//! Bundled UZDoom options catalog and helpers for reading UZDoom ini files.
//!
//! The catalog is generated from UZDoom's own menu definitions, English
//! language table and a `+cvarsearch` dump (`tools/gen_uzdoom_options.py`). It
//! powers the full options browser in the GUI and also tells us which cvars
//! are stored in curated managed fields on `GameSettings`. The JSON asset is
//! compiled into the binary, so no UZDoom installation is needed at runtime.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::model::GameFamily;

const CATALOG_JSON: &str = include_str!("../assets/uzdoom-options.json");

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct OptionCategory {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub desc: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OptionKind {
    Enum,
    Number,
    Text,
    Color,
}

/// A single UZDoom option (cvar) with presentation metadata.
#[derive(Debug, Clone, Deserialize)]
pub struct OptionDef {
    pub cvar: String,
    pub label: String,
    #[serde(default)]
    pub desc: String,
    pub cat: String,
    #[serde(default)]
    pub group: String,
    pub kind: OptionKind,
    /// For `Enum`: `[value, display label]` pairs. Values are stored exactly as
    /// they must be passed to UZDoom (`true`/`false`, numeric strings, ...).
    #[serde(default)]
    pub choices: Vec<(String, String)>,
    #[serde(default)]
    pub min: f64,
    #[serde(default)]
    pub max: f64,
    #[serde(default)]
    pub step: f64,
    #[serde(default)]
    pub decimals: u8,
    /// Engine default value from a fresh UZDoom config (`+cvarsearch`), if known.
    #[serde(default)]
    pub default: String,
}

#[derive(Deserialize)]
struct CatalogRaw {
    source: String,
    categories: Vec<OptionCategory>,
    options: Vec<OptionDef>,
}

pub struct Catalog {
    pub source: String,
    pub categories: Vec<OptionCategory>,
    pub options: Vec<OptionDef>,
    by_cvar: HashMap<String, usize>,
    by_cat: HashMap<String, Vec<usize>>,
}

impl Catalog {
    pub fn option(&self, cvar: &str) -> Option<&OptionDef> {
        let key = cvar.trim().to_ascii_lowercase();
        self.by_cvar.get(&key).map(|&index| &self.options[index])
    }

    pub fn category(&self, id: &str) -> Option<&OptionCategory> {
        self.categories.iter().find(|c| c.id == id)
    }

    pub fn options_in_category(&self, id: &str) -> &[usize] {
        self.by_cat.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn has_cvar(&self, cvar: &str) -> bool {
        self.by_cvar.contains_key(&cvar.trim().to_ascii_lowercase())
    }
}

/// The bundled UZDoom options catalog (parsed once on first use).
pub fn catalog() -> &'static Catalog {
    static CELL: OnceLock<Catalog> = OnceLock::new();
    CELL.get_or_init(|| {
        let mut raw: CatalogRaw = serde_json::from_str(CATALOG_JSON)
            .expect("bundled UZDoom options catalog is valid JSON");
        clarify_options(&mut raw.options);
        let mut by_cvar = HashMap::with_capacity(raw.options.len());
        let mut by_cat: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, option) in raw.options.iter().enumerate() {
            by_cvar.insert(option.cvar.to_ascii_lowercase(), index);
            by_cat.entry(option.cat.clone()).or_default().push(index);
        }
        Catalog {
            source: raw.source,
            categories: raw.categories,
            options: raw.options,
            by_cvar,
            by_cat,
        }
    })
}

fn set_choice_label(option: &mut OptionDef, value: &str, label: &str) {
    if let Some((_, current)) = option
        .choices
        .iter_mut()
        .find(|(choice_value, _)| choice_value == value)
    {
        *current = label.to_string();
    }
}

/// WADlock presentation clarifications layered over UZDoom's own menu data.
/// The bundled JSON stays a faithful dump of UZDoom's labels/descriptions;
/// here we expand vague names that collide with WADlock's baseline words or
/// hide what the choice really does (`Default` for Allow jump means MAPINFO
/// with jumping on unless the map turns it off, `Global` for Chat Type means
/// everyone, color `Default` is untranslated/original colors, and so on).
fn clarify_options(options: &mut [OptionDef]) {
    for option in options.iter_mut() {
        // UZDoom uses color 11 (`Default`) for untranslated/original text
        // colors. Name what it actually does instead of leaving a bare Default.
        if option.kind == OptionKind::Enum
            && option
                .choices
                .iter()
                .any(|(value, label)| value == "11" && label.eq_ignore_ascii_case("Default"))
        {
            set_choice_label(option, "11", "Original colors");
            if option.desc.trim().is_empty() {
                option.desc = "Original colors (untranslated) keeps the original palette/font colors; the other choices pick a named color.".to_string();
            }
        }
        match option.cvar.as_str() {
            "sv_jump" => {
                option.desc = "Follows the map or mod's MAPINFO setting: jumping is allowed by default unless the map turns it off. Force Off and Force On override MAPINFO.".to_string();
                set_choice_label(option, "0", "Map default (On)");
                set_choice_label(option, "1", "Force Off");
                set_choice_label(option, "2", "Force On");
            }
            "sv_crouch" => {
                option.desc = "Follows the map or mod's MAPINFO setting: crouching is allowed by default unless the map turns it off. Force Off and Force On override MAPINFO.".to_string();
                set_choice_label(option, "0", "Map default (On)");
                set_choice_label(option, "1", "Force Off");
                set_choice_label(option, "2", "Force On");
            }
            "sv_freelook" => {
                option.desc = "Follows the map or mod's MAPINFO setting: looking up and down is allowed by default unless the map turns it off. Force Off and Force On override MAPINFO.".to_string();
                set_choice_label(option, "0", "Map default (On)");
                set_choice_label(option, "1", "Force Off");
                set_choice_label(option, "2", "Force On");
            }
            "r_actorspriteshadow" => {
                option.desc = "Off draws no sprite shadows. Actor flag only draws shadows only for actors with the CASTSPRITESHADOW flag. Monsters and players draws them for all monsters and players.".to_string();
                set_choice_label(option, "1", "Actor flag only");
            }
            "cl_showchat" => {
                option.desc = "Who can see your chat messages: Disabled, Teammates Only, or Everyone in the game.".to_string();
                set_choice_label(option, "2", "Everyone");
            }
            "timidity_reverb" => {
                option.desc = "TiMidity++ MIDI reverb mode: Off, Standard MIDI reverb, Global reverb, Freeverb, or Global Freeverb.".to_string();
                set_choice_label(option, "2", "Global reverb");
            }
            "am_colorset" => {
                option.desc = "Game default chooses the traditional automap color set for the active game (Doom, Strife, or Heretic/Hexen). Custom uses your own automap colors below.".to_string();
                set_choice_label(option, "-1", "Game default");
            }
            "am_markfont" => {
                option.desc = "AMMNUM graphics uses the original AMMNUM(0-9) number graphics. Small, Large and Console use the named menu fonts.".to_string();
                set_choice_label(option, "AMMNUMx", "AMMNUM graphics");
            }
            "snd_samplerate" => {
                option.desc = "Audio mixing rate. System default uses the output device's default sample rate; fixed rates may improve compatibility or quality.".to_string();
                set_choice_label(option, "0", "System default");
            }
            "mod_samplerate" => {
                option.desc = "Sample rate for module (MOD) music. Match sound system uses the same rate as the rest of the sound system.".to_string();
                set_choice_label(option, "0", "Match sound system");
            }
            "vid_cursor" => {
                option.desc = "Game default cursor uses the cursor defined by the game/mod (MAPINFO CursorPic). The other choices override it; System cursor uses your desktop pointer.".to_string();
                set_choice_label(option, "None", "Game default cursor");
            }
            "compatmode" => {
                option.desc = "Off (no compat fixes) disables every compatibility option. The other modes enable compatibility flag groups that emulate Doom, Boom, MBF, MBF21 or ZDoom 2.0.63 behavior.".to_string();
                set_choice_label(option, "0", "Off (no compat fixes)");
            }
            "gl_menu_blur" => {
                // UZDoom stores -1 (map/game-info default) outside its 0..5
                // menu slider range; include the sentinel in the control range
                // so the default value is valid and can be returned to.
                option.min = option.min.min(-1.0);
                option.desc = "Blur strength behind in-game menus. Map default (-1) uses the map or game-info blur; 0 disables it, higher values blur more.".to_string();
            }
            "snd_aldevice" => {
                option.desc = "OpenAL playback device. The value Default uses the system's default output device; enter a device name to override it.".to_string();
            }
            "snd_alresampler" => {
                option.desc = "OpenAL resampler. The value Default uses OpenAL's default resampler; enter a resampler name to override it.".to_string();
            }
            _ => {}
        }
    }
}

// ── Curated settings mapping ───────────────────────────────────────────────

/// Catalog cvars whose value is stored in a dedicated [`GameSettings`] field
/// and edited through the managed option controls. Everything else in the
/// catalog is stored in `GameSettings::overrides`.
///
/// [`GameSettings`]: crate::model::GameSettings
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedField {
    Fullscreen,
    VideoAdapter,
    ResolutionWidth,
    ResolutionHeight,
    Vsync,
    MaxFps,
    TextureFilter,
    MusicVolume,
    SfxVolume,
    AlwaysRun,
    DynamicLights,
    Crosshair,
}

/// Cvars owned by a managed field. Resolution fields own both
/// paired cvars; every other field maps one-to-one.
pub fn managed_cvars(field: ManagedField) -> &'static [&'static str] {
    match field {
        ManagedField::Fullscreen => &["vid_fullscreen"],
        ManagedField::VideoAdapter => &["vid_adapter"],
        ManagedField::ResolutionWidth | ManagedField::ResolutionHeight => {
            &["vid_defwidth", "vid_defheight"]
        }
        ManagedField::Vsync => &["vid_vsync"],
        ManagedField::MaxFps => &["vid_maxfps"],
        ManagedField::TextureFilter => &["gl_texture_filter"],
        ManagedField::MusicVolume => &["snd_musicvolume"],
        ManagedField::SfxVolume => &["snd_sfxvolume"],
        ManagedField::AlwaysRun => &["cl_run"],
        ManagedField::DynamicLights => &["r_dynlights"],
        ManagedField::Crosshair => &["crosshair"],
    }
}

/// Returns which managed field owns `cvar`, if any.
pub fn managed_field(cvar: &str) -> Option<ManagedField> {
    match cvar.trim().to_ascii_lowercase().as_str() {
        "vid_fullscreen" => Some(ManagedField::Fullscreen),
        "vid_adapter" => Some(ManagedField::VideoAdapter),
        "vid_defwidth" => Some(ManagedField::ResolutionWidth),
        "vid_defheight" => Some(ManagedField::ResolutionHeight),
        "vid_vsync" => Some(ManagedField::Vsync),
        "vid_maxfps" => Some(ManagedField::MaxFps),
        "gl_texture_filter" => Some(ManagedField::TextureFilter),
        "snd_musicvolume" => Some(ManagedField::MusicVolume),
        "snd_sfxvolume" => Some(ManagedField::SfxVolume),
        "cl_run" => Some(ManagedField::AlwaysRun),
        "r_dynlights" => Some(ManagedField::DynamicLights),
        "crosshair" => Some(ManagedField::Crosshair),
        _ => None,
    }
}

// ── UZDoom ini parsing ─────────────────────────────────────────────────────

/// Lower-cased view of a UZDoom ini file, preserving entry order per section.
#[derive(Debug, Clone, Default)]
pub struct IniValues {
    sections: BTreeMap<String, Vec<(String, String)>>,
}

impl IniValues {
    pub fn parse(text: &str) -> Self {
        let mut sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut current = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
                current = line[1..line.len() - 1].trim().to_ascii_lowercase();
                sections.entry(current.clone()).or_default();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            sections
                .entry(current.clone())
                .or_default()
                .push((key, value.trim().to_string()));
        }
        Self { sections }
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let section = section.to_ascii_lowercase();
        let key = key.to_ascii_lowercase();
        self.sections
            .get(&section)?
            .iter()
            .rev()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn section(&self, section: &str) -> &[(String, String)] {
        self.sections
            .get(&section.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }
}

/// Game section suffix order used by UZDoom's `FGameConfigFile`: base game
/// sections are read in `DoGameSetup`, then mod sections after WADs load, so
/// later entries in this list win.
const GAME_CVAR_SECTIONS: &[&str] = &[
    "unknownconsolevariables",
    "configonlyvariables",
    "consolevariables",
    "localserverinfo",
    "player",
    "player.mod",
    "localserverinfo.mod",
    "configonlyvariables.mod",
];

/// Game-section suffix order used by UZDoom's config loader (later entries win).
pub fn game_cvar_sections() -> &'static [&'static str] {
    GAME_CVAR_SECTIONS
}

/// Config section prefix UZDoom uses for a game family (`[Doom.Player]`, ...).
pub fn config_section_prefix(family: GameFamily) -> &'static str {
    match family {
        GameFamily::Heretic => "heretic",
        GameFamily::Hexen => "hexen",
        GameFamily::Strife => "strife",
        GameFamily::Chex => "chex",
        // Doom 1, Doom 2, Final Doom, Freedoom and unknown Doom-engine games.
        _ => "doom",
    }
}

/// Value saved by UZDoom in `[GlobalSettings]` for an archived cvar.
pub fn ini_global_value(ini: &IniValues, cvar: &str) -> Option<String> {
    ini.get("globalsettings", &cvar.to_ascii_lowercase())
        .map(str::to_string)
}

/// Value saved by UZDoom in game/mod-specific sections for `prefix` (never
/// `[GlobalSettings]`). Later-loaded sections win, matching the engine.
pub fn ini_game_value(ini: &IniValues, prefix: Option<&str>, cvar: &str) -> Option<String> {
    let prefix = prefix?.to_ascii_lowercase();
    let key = cvar.to_ascii_lowercase();
    let mut value = None;
    for suffix in GAME_CVAR_SECTIONS {
        let section = format!("{prefix}.{suffix}");
        if let Some(found) = ini.get(&section, &key) {
            value = Some(found.to_string());
        }
    }
    value
}

/// Effective value of an archived cvar according to UZDoom's loading order:
/// `[GlobalSettings]` first, then the game sections for `prefix` (which win).
/// `prefix = None` reads only `[GlobalSettings]`.
pub fn ini_baseline(ini: &IniValues, prefix: Option<&str>, cvar: &str) -> Option<String> {
    ini_game_value(ini, prefix, cvar).or_else(|| ini_global_value(ini, cvar))
}

/// UZDoom/catalog values are equivalent when they differ only in boolean or
/// numeric spelling (`true`/`1`, `0.6`/`0.60`, case/whitespace).
pub fn values_equivalent(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let bool_value = |raw: &str| match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    };
    if let (Some(x), Some(y)) = (bool_value(a), bool_value(b)) {
        return x == y;
    }
    if let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) {
        return (x - y).abs() < 1e-9;
    }
    false
}

/// Remove `cvar` from the game-specific sections for `prefix` while leaving
/// `[GlobalSettings]`, other games, comments and formatting untouched.
pub fn remove_game_cvar_from_ini(text: &str, prefix: &str, cvar: &str) -> (String, bool) {
    let prefix = prefix.trim().to_ascii_lowercase();
    let key = cvar.trim().to_ascii_lowercase();
    if prefix.is_empty() || key.is_empty() {
        return (text.to_string(), false);
    }
    let game_sections: Vec<String> = GAME_CVAR_SECTIONS
        .iter()
        .map(|suffix| format!("{prefix}.{suffix}"))
        .collect();
    let mut current_section = String::new();
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
            current_section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            out.push_str(line);
            continue;
        }
        if game_sections.iter().any(|s| s == &current_section)
            && !trimmed.is_empty()
            && !trimmed.starts_with(';')
            && !trimmed.starts_with('#')
            && let Some((name, _)) = trimmed.split_once('=')
            && name.trim().to_ascii_lowercase() == key
        {
            changed = true;
            continue;
        }
        out.push_str(line);
    }
    (out, changed)
}

/// A cvar stored in one of a game's per-game/per-mod config sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WadCvar {
    /// Lower-case cvar name as written by UZDoom.
    pub cvar: String,
    /// Value saved in the ini (the current baseline for this option).
    pub value: String,
    /// Lower-case section name, e.g. `doom.player.mod`.
    pub section: String,
    /// Friendly label for the section ("Game cvars", "Player · mod", ...).
    pub section_label: &'static str,
}

/// Collect cvars saved for `prefix` under UZDoom's game-specific and
/// mod-specific sections. These are the WAD/mod options that UZDoom discovers
/// at runtime (including cvars added by mods via CVARINFO/GAMEINFO).
pub fn wad_section_cvars(ini: &IniValues, prefix: &str) -> Vec<WadCvar> {
    let prefix = prefix.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // Iterate in UZDoom's effective precedence (later-loaded sections first,
    // matching the reverse of GAME_CVAR_SECTIONS) so duplicate cvars show and
    // compare with the value the engine actually uses.
    for (suffix, label) in [
        ("configonlyvariables.mod", "Config only · mod"),
        ("localserverinfo.mod", "Server info · mod"),
        ("player.mod", "Player · mod"),
        ("player", "Player"),
        ("localserverinfo", "Server info"),
        ("consolevariables", "Game cvars"),
        ("configonlyvariables", "Config only"),
        ("unknownconsolevariables", "Other game cvars"),
    ] {
        let section = format!("{prefix}.{suffix}");
        for (key, value) in ini.section(&section) {
            if seen.insert(key.clone()) {
                out.push(WadCvar {
                    cvar: key.clone(),
                    value: value.clone(),
                    section: section.clone(),
                    section_label: label,
                });
            }
        }
    }
    out
}

/// Collect game- and mod-specific cvars from every game prefix present in
/// `ini` (used by Global options, where several games may share one config).
pub fn all_wad_section_cvars(ini: &IniValues) -> Vec<WadCvar> {
    let mut out = Vec::new();
    for prefix in ["doom", "heretic", "hexen", "strife", "chex"] {
        for cvar in wad_section_cvars(ini, prefix) {
            if !out.iter().any(|c: &WadCvar| c.cvar == cvar.cvar) {
                out.push(cvar);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::GameFamily;

    #[test]
    fn bundled_catalog_is_usable() {
        let cat = catalog();
        assert!(cat.source.starts_with("UZDoom "));
        assert!(cat.categories.len() >= 14);
        assert!(cat.options.len() >= 500);
        for category in &cat.categories {
            assert!(
                !cat.options_in_category(&category.id).is_empty(),
                "category {} has no options",
                category.id
            );
        }
        for option in &cat.options {
            assert!(
                !option.label.trim().is_empty(),
                "{} has no label",
                option.cvar
            );
            assert!(
                cat.category(&option.cat).is_some(),
                "{} has unknown category",
                option.cvar
            );
            match option.kind {
                OptionKind::Enum => assert!(
                    !option.choices.is_empty(),
                    "{} enum has no choices",
                    option.cvar
                ),
                OptionKind::Number => {
                    assert!(option.step > 0.0, "{} has invalid step", option.cvar);
                    assert!(
                        option.min <= option.max,
                        "{} has invalid range",
                        option.cvar
                    );
                }
                OptionKind::Text | OptionKind::Color => {}
            }
        }
    }

    #[test]
    fn key_options_have_expected_metadata() {
        let cat = catalog();
        let fullscreen = cat.option("vid_fullscreen").expect("vid_fullscreen");
        assert_eq!(fullscreen.kind, OptionKind::Enum);
        assert_eq!(fullscreen.default, "true");
        assert!(fullscreen.choices.iter().any(|(v, _)| v == "true"));
        assert!(fullscreen.choices.iter().any(|(v, _)| v == "false"));

        let maxfps = cat.option("vid_maxfps").expect("vid_maxfps");
        assert_eq!(maxfps.kind, OptionKind::Number);
        assert!(maxfps.max >= 500.0);

        let filter = cat.option("gl_texture_filter").expect("gl_texture_filter");
        assert_eq!(filter.kind, OptionKind::Enum);
        // UZDoom's FilterModes has seven values (0, 1, 5, 6, 2, 3, 4).
        assert_eq!(filter.choices.len(), 7);
        assert!(filter.choices.iter().any(|(v, _)| v == "6"));

        let music = cat.option("snd_musicvolume").expect("snd_musicvolume");
        assert_eq!(music.kind, OptionKind::Number);
        assert_eq!(music.step, 0.01);
        assert_eq!(music.decimals, 2);

        // The resolution cvars are synthesized because UZDoom drives them from a
        // custom picker rather than plain MenuDef rows.
        assert!(cat.has_cvar("vid_defwidth"));
        assert!(cat.has_cvar("vid_defheight"));
        assert!(cat.option("vid_defwidth").unwrap().kind == OptionKind::Number);
    }

    #[test]
    fn vague_uzdoom_choice_labels_are_explained() {
        let cat = catalog();
        let jump = cat.option("sv_jump").unwrap();
        assert_eq!(jump.default, "0");
        let labels: Vec<&str> = jump
            .choices
            .iter()
            .map(|(_, label)| label.as_str())
            .collect();
        assert_eq!(labels, vec!["Map default (On)", "Force Off", "Force On"]);
        assert!(jump.desc.contains("allowed by default"));
        assert!(cat.option("sv_crouch").unwrap().choices[0].1 == "Map default (On)");
        assert!(cat.option("sv_freelook").unwrap().choices[0].1 == "Map default (On)");

        let shadow = cat.option("r_actorspriteshadow").unwrap();
        assert_eq!(shadow.choices[1].1, "Actor flag only");
        assert!(shadow.desc.contains("CASTSPRITESHADOW"));

        let color = cat.option("msg0color").unwrap();
        assert_eq!(color.default, "11");
        assert_eq!(
            color.choices.iter().find(|(v, _)| v == "11").unwrap().1,
            "Original colors"
        );
        assert!(color.desc.contains("untranslated"));
        assert_eq!(
            cat.option("hud_timecolor")
                .unwrap()
                .choices
                .iter()
                .find(|(v, _)| v == "11")
                .unwrap()
                .1,
            "Original colors"
        );

        assert_eq!(
            cat.option("cl_showchat")
                .unwrap()
                .choices
                .iter()
                .find(|(v, _)| v == "2")
                .unwrap()
                .1,
            "Everyone"
        );
        assert_eq!(
            cat.option("timidity_reverb")
                .unwrap()
                .choices
                .iter()
                .find(|(v, _)| v == "2")
                .unwrap()
                .1,
            "Global reverb"
        );
        assert_eq!(
            cat.option("am_colorset")
                .unwrap()
                .choices
                .iter()
                .find(|(v, _)| v == "-1")
                .unwrap()
                .1,
            "Game default"
        );
        assert_eq!(
            cat.option("am_markfont").unwrap().choices[0].1,
            "AMMNUM graphics"
        );
        assert_eq!(
            cat.option("snd_samplerate").unwrap().choices[0].1,
            "System default"
        );
        assert_eq!(
            cat.option("mod_samplerate").unwrap().choices[0].1,
            "Match sound system"
        );
        assert_eq!(
            cat.option("vid_cursor").unwrap().choices[0].1,
            "Game default cursor"
        );
        assert_eq!(
            cat.option("compatmode").unwrap().choices[0].1,
            "Off (no compat fixes)"
        );
        assert!(
            cat.option("snd_aldevice")
                .unwrap()
                .desc
                .contains("default output device")
        );
        assert!(
            cat.option("snd_alresampler")
                .unwrap()
                .desc
                .contains("default resampler")
        );

        // No catalog choice is left with a bare baseline word.
        for option in &cat.options {
            for (value, label) in &option.choices {
                assert!(
                    !matches!(
                        label.to_ascii_lowercase().as_str(),
                        "default" | "global" | "config"
                    ),
                    "{} choice {value} still has vague label {label:?}",
                    option.cvar
                );
            }
        }
    }

    #[test]
    fn every_catalog_option_has_description() {
        let cat = catalog();
        let missing: Vec<&str> = cat
            .options
            .iter()
            .filter(|option| option.desc.trim().is_empty())
            .map(|option| option.cvar.as_str())
            .collect();
        assert!(
            missing.is_empty(),
            "options without descriptions: {missing:?}"
        );
    }

    #[test]
    fn curated_mapping_covers_quick_settings() {
        let cat = catalog();
        for managed in [
            ManagedField::Fullscreen,
            ManagedField::VideoAdapter,
            ManagedField::ResolutionWidth,
            ManagedField::ResolutionHeight,
            ManagedField::Vsync,
            ManagedField::MaxFps,
            ManagedField::TextureFilter,
            ManagedField::MusicVolume,
            ManagedField::SfxVolume,
            ManagedField::AlwaysRun,
            ManagedField::DynamicLights,
            ManagedField::Crosshair,
        ] {
            let cvar = match managed {
                ManagedField::Fullscreen => "vid_fullscreen",
                ManagedField::VideoAdapter => "vid_adapter",
                ManagedField::ResolutionWidth => "vid_defwidth",
                ManagedField::ResolutionHeight => "vid_defheight",
                ManagedField::Vsync => "vid_vsync",
                ManagedField::MaxFps => "vid_maxfps",
                ManagedField::TextureFilter => "gl_texture_filter",
                ManagedField::MusicVolume => "snd_musicvolume",
                ManagedField::SfxVolume => "snd_sfxvolume",
                ManagedField::AlwaysRun => "cl_run",
                ManagedField::DynamicLights => "r_dynlights",
                ManagedField::Crosshair => "crosshair",
            };
            assert_eq!(managed_field(cvar), Some(managed));
            assert!(cat.has_cvar(cvar), "{cvar} missing from catalog");
        }
        assert_eq!(managed_field("m_sensitivity_x"), None);
        assert_eq!(managed_field("crosshair"), Some(ManagedField::Crosshair));
    }

    #[test]
    fn ini_parsing_and_baseline_order() {
        let ini = IniValues::parse(
            "; comment\n[GlobalSettings]\nvid_vsync=false\ncl_run=true\n[Doom.Player]\ncl_run=false\n[Doom.Player.Mod]\npb_setting = 5\n[Heretic.Player]\ncl_run=true\n",
        );
        assert_eq!(ini.get("globalsettings", "vid_vsync"), Some("false"));
        assert_eq!(ini.get("doom.player", "CL_RUN"), Some("false"));
        // GlobalSettings first, then game sections override it.
        assert_eq!(
            ini_baseline(&ini, Some("doom"), "cl_run").as_deref(),
            Some("false")
        );
        assert_eq!(
            ini_baseline(&ini, Some("heretic"), "cl_run").as_deref(),
            Some("true")
        );
        // Without a game prefix only GlobalSettings is consulted.
        assert_eq!(ini_baseline(&ini, None, "cl_run").as_deref(), Some("true"));
        assert_eq!(
            ini_baseline(&ini, Some("doom"), "vid_vsync").as_deref(),
            Some("false")
        );
        assert_eq!(ini_baseline(&ini, Some("doom"), "missing"), None);
    }

    #[test]
    fn wad_sections_are_collected_in_order_without_duplicates() {
        let ini = IniValues::parse(
            "[GlobalSettings]\nvid_vsync=false\n[Doom.Player]\ncl_run=false\nautoaim=35\n[Doom.Player.Mod]\nPB_Setting=5\n[Doom.ConsoleVariables]\ncompatmode=0\n[Doom.LocalServerInfo.Mod]\nSpawnBalance=666\n[Heretic.Player]\ncl_run=true\n",
        );
        let cvars = wad_section_cvars(&ini, "doom");
        let names: Vec<&str> = cvars.iter().map(|c| c.cvar.as_str()).collect();
        assert!(names.contains(&"cl_run"));
        assert!(names.contains(&"pb_setting"));
        assert!(names.contains(&"compatmode"));
        assert!(names.contains(&"spawnbalance"));
        assert!(!names.contains(&"vid_vsync"));
        assert!(names.contains(&"autoaim"));
        assert_eq!(names.iter().filter(|n| **n == "cl_run").count(), 1);
        let pb = cvars.iter().find(|c| c.cvar == "pb_setting").unwrap();
        assert_eq!(pb.value, "5");
        assert_eq!(pb.section_label, "Player · mod");
        // Heretic sections never leak into the Doom list.
        assert!(!names.contains(&"heretic"));
    }

    #[test]
    fn wad_sections_use_uzdoom_precedence_for_duplicate_cvars() {
        let ini = IniValues::parse(
            "[Doom.ConsoleVariables]\nfov=90\ncl_run=false\n[Doom.Player]\nfov=105\n[Doom.Player.Mod]\ncl_run=true\nfov=110\n[Doom.ConfigOnlyVariables.Mod]\ncl_run=false\n",
        );
        let cvars = wad_section_cvars(&ini, "doom");
        let fov = cvars.iter().find(|c| c.cvar == "fov").unwrap();
        assert_eq!(fov.value, "110");
        assert_eq!(fov.section, "doom.player.mod");
        let run = cvars.iter().find(|c| c.cvar == "cl_run").unwrap();
        assert_eq!(run.value, "false");
        assert_eq!(run.section, "doom.configonlyvariables.mod");
    }

    #[test]
    fn ini_global_and_game_values_are_separate() {
        let ini = IniValues::parse(
            "[GlobalSettings]\nfov=120\ngl_texture_filter=0\n[Doom.Player]\nfov=105\n[Doom.ConsoleVariables]\nhud_scalefactor=0.6\n",
        );
        assert_eq!(ini_global_value(&ini, "fov").as_deref(), Some("120"));
        assert_eq!(
            ini_global_value(&ini, "gl_texture_filter").as_deref(),
            Some("0")
        );
        assert_eq!(
            ini_game_value(&ini, Some("doom"), "fov").as_deref(),
            Some("105")
        );
        assert_eq!(
            ini_game_value(&ini, Some("doom"), "gl_texture_filter"),
            None
        );
        assert_eq!(ini_game_value(&ini, None, "fov"), None);
        assert!(values_equivalent("true", "1"));
        assert!(values_equivalent("0.60", "0.6"));
        assert!(!values_equivalent("105", "90"));
    }

    #[test]
    fn remove_game_cvar_only_touches_target_game_sections() {
        let text = "[GlobalSettings]\nfov=120\n[Doom.Player]\nfov=105\ncl_run=false\n[Doom.Player.Mod]\nfov=110\n[Heretic.Player]\nfov=85\n";
        let (out, changed) = remove_game_cvar_from_ini(text, "doom", "FOV");
        assert!(changed);
        assert!(out.contains("[GlobalSettings]\nfov=120\n"));
        assert!(out.contains("[Doom.Player]\ncl_run=false\n"));
        assert!(out.contains("[Doom.Player.Mod]\n"));
        assert!(out.contains("[Heretic.Player]\nfov=85\n"));
        assert!(!out.contains("fov=105"));
        assert!(!out.contains("fov=110"));
        let (again, changed) = remove_game_cvar_from_ini(&out, "doom", "fov");
        assert!(!changed);
        assert_eq!(again, out);
    }

    #[test]
    fn section_prefixes() {
        assert_eq!(config_section_prefix(GameFamily::Doom1), "doom");
        assert_eq!(config_section_prefix(GameFamily::Doom2), "doom");
        assert_eq!(config_section_prefix(GameFamily::Unknown), "doom");
        assert_eq!(config_section_prefix(GameFamily::Heretic), "heretic");
        assert_eq!(config_section_prefix(GameFamily::Hexen), "hexen");
        assert_eq!(config_section_prefix(GameFamily::Strife), "strife");
        assert_eq!(config_section_prefix(GameFamily::Chex), "chex");
    }
}
