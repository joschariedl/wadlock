//! Layered UZDoom config management.
//!
//! WADlock keeps two setting layers in `state.json`:
//! * Global defaults (`AppState::global_settings`)
//! * Profile settings (`Profile::settings`, including in-game changes)
//!
//! Before every launch it materializes a merged UZDoom config per profile from
//! an immutable vanilla UZDoom 5.0.4 baseline plus those two layers, passes it
//! with `-config`, and records the expected values. After UZDoom saves on exit,
//! the runtime config is diffed against the expected values; changes are stored
//! as profile-level values (or removed when the in-game value returned to the
//! Global/vanilla baseline). This gives vanilla < Global < Profile/in-game
//! precedence without sharing mutable config files between profiles.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::catalog::{self, ManagedField};
use crate::keymap::{self, BindingKind, Keymap};
use crate::model::{AppState, GameSettings, Profile};
use crate::paths::AppPaths;
use crate::util;

pub const VANILLA_CONFIG: &str = include_str!("../assets/vanilla-uzdoom.ini");

/// Snapshot of what the game was expected to start with, stored beside the
/// runtime config. Used to extract in-game changes after UZDoom saves.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeSnapshot {
    #[serde(default)]
    pub runtime_mtime: Option<u64>,
    #[serde(default)]
    pub prefix: String,
    /// Effective values after vanilla + Global + profile layers (+ launch args).
    #[serde(default)]
    pub expected: BTreeMap<String, String>,
    /// Effective values after vanilla + Global layers only (no profile layer).
    #[serde(default)]
    pub baseline: BTreeMap<String, String>,
    /// Whether key bindings were part of this snapshot. Older snapshots lack
    /// it and are migrated once from the existing runtime config.
    #[serde(default)]
    pub keymap_initialized: bool,
    /// Effective key bindings after vanilla + Global + profile layers.
    #[serde(default)]
    pub expected_keymap: Keymap,
    /// Effective key bindings after vanilla + Global layers only.
    #[serde(default)]
    pub baseline_keymap: Keymap,
}

#[derive(Debug, Clone)]
pub struct PreparedRuntime {
    pub config_path: PathBuf,
    pub snapshot_path: PathBuf,
}

#[derive(Debug, Clone)]
struct Section {
    name: String,
    header: String,
    lines: Vec<String>,
}

#[derive(Debug, Clone)]
struct ConfigDoc {
    preamble: Vec<String>,
    sections: Vec<Section>,
}

fn vanilla_doc() -> &'static ConfigDoc {
    static DOC: OnceLock<ConfigDoc> = OnceLock::new();
    DOC.get_or_init(|| ConfigDoc::parse(VANILLA_CONFIG))
}

fn section_display_name(prefix: &str, suffix: &str) -> String {
    let prefix_name = match prefix.to_ascii_lowercase().as_str() {
        "heretic" => "Heretic",
        "hexen" => "Hexen",
        "strife" => "Strife",
        "chex" => "Chex",
        _ => "Doom",
    };
    let suffix_lower = suffix.to_ascii_lowercase();
    let suffix_name = match suffix_lower.as_str() {
        "player" => "Player",
        "player.mod" => "Player.Mod",
        "consolevariables" => "ConsoleVariables",
        "localserverinfo" => "LocalServerInfo",
        "localserverinfo.mod" => "LocalServerInfo.Mod",
        "configonlyvariables" => "ConfigOnlyVariables",
        "configonlyvariables.mod" => "ConfigOnlyVariables.Mod",
        "unknownconsolevariables" => "UnknownConsoleVariables",
        other => other,
    };
    format!("{prefix_name}.{suffix_name}")
}

impl ConfigDoc {
    fn parse(text: &str) -> Self {
        let mut preamble = Vec::new();
        let mut sections: Vec<Section> = Vec::new();
        for raw in text.lines() {
            let line = raw.trim_end_matches('\r').to_string();
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
                let name = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
                sections.push(Section {
                    name,
                    header: line,
                    lines: Vec::new(),
                });
            } else if let Some(section) = sections.last_mut() {
                section.lines.push(line);
            } else {
                preamble.push(line);
            }
        }
        Self { preamble, sections }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.preamble {
            out.push_str(line);
            out.push('\n');
        }
        for section in &self.sections {
            out.push_str(&section.header);
            out.push('\n');
            for line in &section.lines {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }

    fn section(&self, name: &str) -> Option<&Section> {
        let name = name.to_ascii_lowercase();
        self.sections.iter().find(|s| s.name == name)
    }

    fn upsert_section(&mut self, name: &str, display_name: &str, lines: Vec<String>, create: bool) {
        let lookup = name.to_ascii_lowercase();
        if let Some(section) = self.sections.iter_mut().find(|s| s.name == lookup) {
            section.lines = lines;
        } else if create {
            self.sections.push(Section {
                name: lookup,
                header: format!("[{display_name}]"),
                lines,
            });
        }
    }
}

fn section_entries(section: &Section) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in &section.lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim().to_ascii_lowercase();
            if !key.is_empty() {
                out.push((key, value.trim().to_string()));
            }
        }
    }
    out
}

fn section_keys(section: &Section) -> BTreeSet<String> {
    section_entries(section)
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

fn update_entry_lines(lines: &[String], values: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    for raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with(';')
            && !trimmed.starts_with('#')
            && let Some((key, _)) = trimmed.split_once('=')
        {
            let key_lower = key.trim().to_ascii_lowercase();
            if let Some(value) = values.get(&key_lower) {
                out.push(format!("{key_lower}={value}"));
                continue;
            }
        }
        out.push(line.to_string());
    }
    out
}

/// Effective cvar values from a config document for one game family:
/// `[GlobalSettings]` first, then the game sections in UZDoom load order.
pub fn effective_values(doc_text: &str, prefix: &str) -> BTreeMap<String, String> {
    let doc = ConfigDoc::parse(doc_text);
    effective_values_from_doc(&doc, prefix)
}

fn effective_values_from_doc(doc: &ConfigDoc, prefix: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(section) = doc.section("globalsettings") {
        for (key, value) in section_entries(section) {
            out.insert(key, value);
        }
    }
    for suffix in catalog::game_cvar_sections() {
        let section_name = format!("{}.{}", prefix.to_ascii_lowercase(), suffix);
        if let Some(section) = doc.section(&section_name) {
            for (key, value) in section_entries(section) {
                out.insert(key, value);
            }
        }
    }
    out
}

fn game_prefix_display(prefix: &str) -> String {
    match prefix.to_ascii_lowercase().as_str() {
        "doom" => "Doom".to_string(),
        "heretic" => "Heretic".to_string(),
        "hexen" => "Hexen".to_string(),
        "strife" => "Strife".to_string(),
        "chex" => "Chex".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Doom".to_string(),
            }
        }
    }
}

fn parse_binding_section(section: &Section, kind: BindingKind, out: &mut Keymap) {
    for (raw_key, value) in section_entries(section) {
        let Some(key_id) = keymap::key_id_from_config(&raw_key) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            if let Some(map) = out.sections.get_mut(kind.section_suffix()) {
                map.remove(&key_id);
            }
        } else {
            out.sections
                .entry(kind.section_suffix().to_string())
                .or_default()
                .insert(key_id, value.to_string());
        }
    }
}

fn parse_base_keymap_from_doc(doc: &ConfigDoc, prefix: &str) -> Keymap {
    let prefix = prefix.to_ascii_lowercase();
    let mut out = Keymap::default();
    for kind in BindingKind::ALL {
        let name = format!("{prefix}.{}", kind.section_suffix());
        if let Some(section) = doc.section(&name) {
            parse_binding_section(section, kind, &mut out);
        }
    }
    out
}

/// Parse the effective key bindings for `prefix` from config text. UZDoom
/// stores normal bindings in `<game>.Bindings` and mod-key-section bindings in
/// `<game>.<Section>.Bindings`; the latter are loaded after the base section
/// and override matching keys. Both are normalised into one effective map.
pub fn effective_keymap(doc_text: &str, prefix: &str) -> Keymap {
    let doc = ConfigDoc::parse(doc_text);
    effective_keymap_from_doc(&doc, prefix)
}

fn effective_keymap_from_doc(doc: &ConfigDoc, prefix: &str) -> Keymap {
    let prefix = prefix.to_ascii_lowercase();
    let mut out = parse_base_keymap_from_doc(doc, &prefix);
    let prefix_dot = format!("{prefix}.");
    for section in &doc.sections {
        let Some(rest) = section.name.strip_prefix(&prefix_dot) else {
            continue;
        };
        let kind = if rest == "bindings"
            || (!rest.starts_with("bindings") && rest.ends_with(".bindings"))
        {
            Some(BindingKind::Game)
        } else if rest == "doublebindings"
            || (!rest.starts_with("doublebindings") && rest.ends_with(".doublebindings"))
        {
            Some(BindingKind::Double)
        } else if rest == "automapbindings" {
            Some(BindingKind::Automap)
        } else {
            None
        };
        if let Some(kind) = kind {
            parse_binding_section(section, kind, &mut out);
        }
    }
    out
}

/// Immutable vanilla key bindings for a game family. The bundled vanilla
/// config was generated from Doom, whose binding sections are the generic
/// fallback for other families; any family-specific section present wins.
pub fn vanilla_keymap(prefix: &str) -> Keymap {
    static CACHE: OnceLock<Vec<(String, Keymap)>> = OnceLock::new();
    let prefix = prefix.to_ascii_lowercase();
    let cache = CACHE.get_or_init(|| {
        ["doom", "heretic", "hexen", "strife", "chex"]
            .iter()
            .map(|name| {
                let doc = vanilla_doc();
                let mut out = parse_base_keymap_from_doc(doc, "doom");
                if *name != "doom" {
                    let family = parse_base_keymap_from_doc(doc, name);
                    out = out.overlaid(&family);
                }
                ((*name).to_string(), out)
            })
            .collect()
    });
    cache
        .iter()
        .find(|(name, _)| *name == prefix)
        .or_else(|| cache.first())
        .map(|(_, map)| map.clone())
        .unwrap_or_default()
}

fn is_mod_binding_section(section_name: &str, prefix: &str) -> bool {
    let prefix_dot = format!("{}.", prefix.to_ascii_lowercase());
    let Some(rest) = section_name.strip_prefix(&prefix_dot) else {
        return false;
    };
    if rest == "bindings" || rest == "doublebindings" || rest == "automapbindings" {
        return false;
    }
    rest.ends_with(".bindings") || rest.ends_with(".doublebindings")
}

fn binding_section_lines(keymap: &Keymap, kind: BindingKind) -> Vec<String> {
    let Some(entries) = keymap.section(kind) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort_by(|a, b| {
        keymap_display_order(a)
            .cmp(&keymap_display_order(b))
            .then_with(|| a.cmp(b))
    });
    keys.into_iter()
        .filter_map(|key| {
            let command = entries.get(key)?.trim();
            if command.is_empty() {
                return None;
            }
            Some(format!("{}={}", keymap::config_key_name(key), command))
        })
        .collect()
}

fn keymap_display_order(id: &str) -> (u8, String) {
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
    (rank, keymap::display_key_label(id).to_ascii_lowercase())
}

pub fn parse_bool_value(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn float_text(value: f32) -> String {
    let s = format!("{value:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn managed_is_set(settings: &GameSettings, field: ManagedField) -> bool {
    match field {
        ManagedField::Fullscreen => settings.fullscreen.is_some(),
        ManagedField::VideoAdapter => settings.video_adapter.is_some(),
        ManagedField::ResolutionWidth => settings.width.is_some(),
        ManagedField::ResolutionHeight => settings.height.is_some(),
        ManagedField::Vsync => settings.vsync.is_some(),
        ManagedField::MaxFps => settings.max_fps.is_some(),
        ManagedField::TextureFilter => settings.texture_filter.is_some(),
        ManagedField::MusicVolume => settings.music_volume.is_some(),
        ManagedField::SfxVolume => settings.sfx_volume.is_some(),
        ManagedField::AlwaysRun => settings.always_run.is_some(),
        ManagedField::DynamicLights => settings.dynamic_lights.is_some(),
        ManagedField::Crosshair => settings.crosshair.is_some(),
    }
}

/// Cvars currently explicitly set in `settings` (managed fields, mouse
/// axis aliases and generic overrides).
pub fn explicit_cvars(settings: &GameSettings) -> Vec<String> {
    let mut out = BTreeSet::new();
    for key in settings.overrides.keys() {
        out.insert(key.to_ascii_lowercase());
    }
    if settings.mouse_sensitivity.is_some() {
        out.insert("m_sensitivity_x".to_string());
        out.insert("m_sensitivity_y".to_string());
    }
    for field in [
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
        if managed_is_set(settings, field) {
            for cvar in catalog::managed_cvars(field) {
                out.insert((*cvar).to_string());
            }
        }
    }
    out.into_iter().collect()
}

/// Explicit value of `cvar` in `settings`, including mouse sensitivity aliases.
pub fn explicit_cvar_value(settings: &GameSettings, cvar: &str) -> Option<String> {
    let key = cvar.to_ascii_lowercase();
    if let Some(value) = settings.overrides.get(&key) {
        return Some(value.clone());
    }
    if matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y") {
        return settings.mouse_sensitivity.map(float_text);
    }
    let field = catalog::managed_field(&key)?;
    match field {
        ManagedField::Fullscreen => settings.fullscreen.map(|v| v.to_string()),
        ManagedField::VideoAdapter => settings.video_adapter.map(|v| v.to_string()),
        ManagedField::ResolutionWidth => settings.width.map(|v| v.to_string()),
        ManagedField::ResolutionHeight => settings.height.map(|v| v.to_string()),
        ManagedField::Vsync => settings.vsync.map(|v| v.to_string()),
        ManagedField::MaxFps => settings.max_fps.map(|v| v.to_string()),
        ManagedField::TextureFilter => settings.texture_filter.map(|v| v.to_string()),
        ManagedField::MusicVolume => settings.music_volume.map(float_text),
        ManagedField::SfxVolume => settings.sfx_volume.map(float_text),
        ManagedField::AlwaysRun => settings.always_run.map(|v| v.to_string()),
        ManagedField::DynamicLights => settings.dynamic_lights.map(|v| v.to_string()),
        ManagedField::Crosshair => settings
            .crosshair
            .map(|v| if v { "1".to_string() } else { "0".to_string() }),
    }
}

fn apply_layer(values: &mut BTreeMap<String, String>, settings: &GameSettings) {
    for cvar in explicit_cvars(settings) {
        if let Some(value) = explicit_cvar_value(settings, &cvar) {
            values.insert(cvar, value);
        }
    }
}

fn catalog_default_map() -> BTreeMap<String, String> {
    static DEFAULTS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    DEFAULTS
        .get_or_init(|| {
            let mut out = BTreeMap::new();
            for def in &catalog::catalog().options {
                if !def.default.trim().is_empty() {
                    out.insert(def.cvar.to_ascii_lowercase(), def.default.clone());
                }
            }
            out
        })
        .clone()
}

fn vanilla_baseline_map(prefix: &str) -> BTreeMap<String, String> {
    let doc = vanilla_doc();
    let mut out = BTreeMap::new();
    if let Some(section) = doc.section("globalsettings") {
        for (key, value) in section_entries(section) {
            out.insert(key, value);
        }
    }
    // Doom was used to generate the vanilla template; use its game sections as
    // generic fallback defaults and overlay the actual family sections if any.
    for suffix in catalog::game_cvar_sections() {
        let doom_section = format!("doom.{suffix}");
        if let Some(section) = doc.section(&doom_section) {
            for (key, value) in section_entries(section) {
                out.insert(key, value);
            }
        }
    }
    if prefix != "doom" {
        for suffix in catalog::game_cvar_sections() {
            let family_section = format!("{}.{}", prefix.to_ascii_lowercase(), suffix);
            if let Some(section) = doc.section(&family_section) {
                for (key, value) in section_entries(section) {
                    out.insert(key, value);
                }
            }
        }
    }
    for (key, value) in catalog_default_map() {
        out.entry(key).or_insert(value);
    }
    out
}

fn merge_base_and_existing(
    base_lines: &[String],
    existing_section: Option<&Section>,
    expected: &BTreeMap<String, String>,
) -> Vec<String> {
    let base_keys: BTreeSet<String> = {
        let temp = Section {
            name: String::new(),
            header: String::new(),
            lines: base_lines.to_vec(),
        };
        section_keys(&temp)
    };
    let mut lines = base_lines.to_vec();
    if let Some(existing) = existing_section {
        for (key, value) in section_entries(existing) {
            if base_keys.contains(&key) {
                continue;
            }
            let value = expected.get(&key).cloned().unwrap_or(value);
            lines.push(format!("{key}={value}"));
        }
    }
    update_entry_lines(&lines, expected)
}

struct ComposedRuntime {
    text: String,
    expected_cvars: BTreeMap<String, String>,
    baseline_cvars: BTreeMap<String, String>,
    expected_keymap: Keymap,
    baseline_keymap: Keymap,
}

fn compose_runtime_doc(
    existing_text: Option<&str>,
    prefix: &str,
    global_layer: Option<&GameSettings>,
    profile_layer: &GameSettings,
) -> ComposedRuntime {
    let existing_doc = existing_text.map(ConfigDoc::parse);
    let mut baseline = vanilla_baseline_map(prefix);
    if let Some(doc) = &existing_doc {
        // Preserve runtime-only mod/custom cvars as part of the engine base.
        for (key, value) in effective_values_from_doc(doc, prefix) {
            baseline.entry(key).or_insert(value);
        }
    }
    if let Some(global) = global_layer {
        apply_layer(&mut baseline, global);
    }
    let mut expected = baseline.clone();
    apply_layer(&mut expected, profile_layer);

    let mut keymap_baseline = vanilla_keymap(prefix);
    if let Some(global) = global_layer {
        keymap_baseline = keymap_baseline.overlaid(&global.keymap);
    }
    let keymap_expected = keymap_baseline.overlaid(&profile_layer.keymap);

    let mut doc = existing_doc
        .clone()
        .unwrap_or_else(|| vanilla_doc().clone());
    // [GlobalSettings]
    {
        let base_lines = vanilla_doc()
            .section("globalsettings")
            .map(|s| s.lines.clone())
            .unwrap_or_default();
        let existing = doc.section("globalsettings").cloned();
        let lines = merge_base_and_existing(&base_lines, existing.as_ref(), &expected);
        doc.upsert_section("globalsettings", "GlobalSettings", lines, true);
    }
    // Game sections for this profile's family.
    for suffix in catalog::game_cvar_sections() {
        let name = format!("{}.{}", prefix.to_ascii_lowercase(), suffix);
        let existing = doc.section(&name).cloned();
        let vanilla_section = vanilla_doc().section(&name).cloned();
        let display = vanilla_section
            .as_ref()
            .map(|s| {
                s.header
                    .trim()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_string()
            })
            .unwrap_or_else(|| section_display_name(prefix, suffix));
        if suffix.ends_with(".mod") {
            if let Some(existing) = existing {
                let lines = update_entry_lines(&existing.lines, &expected);
                doc.upsert_section(&name, &display, lines, false);
            }
            continue;
        }
        let base_lines = vanilla_section
            .as_ref()
            .map(|s| s.lines.clone())
            .or_else(|| existing.as_ref().map(|s| s.lines.clone()))
            .unwrap_or_default();
        let lines = merge_base_and_existing(&base_lines, existing.as_ref(), &expected);
        doc.upsert_section(
            &name,
            &display,
            lines,
            vanilla_section.is_some() || existing.is_some(),
        );
    }
    // Key bindings: UZDoom writes mod-key-section bindings into separate
    // `<game>.<Section>.Bindings` sections on save; normalise by removing those
    // stale sections and writing the composed layers into the three canonical
    // sections. UZDoom still loads mod actions from these base bindings and
    // re-applies mod-specific sections only when it saves again.
    let prefix_lower = prefix.to_ascii_lowercase();
    doc.sections
        .retain(|section| !is_mod_binding_section(&section.name, &prefix_lower));
    let prefix_display = game_prefix_display(prefix);
    for kind in BindingKind::ALL {
        let name = format!("{prefix_lower}.{}", kind.section_suffix());
        let display = format!("{prefix_display}.{}", kind.config_suffix());
        let lines = binding_section_lines(&keymap_expected, kind);
        doc.upsert_section(&name, &display, lines, true);
    }
    ComposedRuntime {
        text: doc.render(),
        expected_cvars: expected,
        baseline_cvars: baseline,
        expected_keymap: keymap_expected,
        baseline_keymap: keymap_baseline,
    }
}

fn read_snapshot(path: &Path) -> Option<RuntimeSnapshot> {
    let data = fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

fn write_snapshot(path: &Path, snapshot: &RuntimeSnapshot) -> Result<()> {
    util::atomic_write_json(path, snapshot)
}

fn profile_layer_for_launch(state: &AppState, profile: &Profile) -> Option<GameSettings> {
    profile
        .inherit_global_settings
        .then(|| state.global_settings.clone())
}

/// Materialize the per-profile runtime config from vanilla + Global defaults +
/// profile settings and write the expected-value snapshot for later in-game
/// change extraction.
pub fn prepare_runtime_config(
    state: &AppState,
    profile: &Profile,
    paths: &AppPaths,
) -> Result<PreparedRuntime> {
    let prefix = profile
        .iwad_id
        .as_deref()
        .and_then(|id| state.iwad(id))
        .map(|iwad| catalog::config_section_prefix(iwad.game))
        .unwrap_or("doom");
    let config_path = paths.profile_runtime_config(&profile.id);
    let snapshot_path = paths.profile_snapshot(&profile.id);
    util::ensure_dir(
        config_path
            .parent()
            .context("Runtime config path has no parent")?,
    )?;
    let existing_text = fs::read_to_string(&config_path).ok();
    let global_layer = profile_layer_for_launch(state, profile);
    let composed = compose_runtime_doc(
        existing_text.as_deref(),
        prefix,
        global_layer.as_ref(),
        &profile.settings,
    );
    util::atomic_write(&config_path, composed.text.as_bytes())?;
    let snapshot = RuntimeSnapshot {
        runtime_mtime: util::file_mtime_nanos(&config_path),
        prefix: prefix.to_string(),
        expected: composed.expected_cvars,
        baseline: composed.baseline_cvars,
        keymap_initialized: true,
        expected_keymap: composed.expected_keymap,
        baseline_keymap: composed.baseline_keymap,
    };
    write_snapshot(&snapshot_path, &snapshot)?;
    Ok(PreparedRuntime {
        config_path,
        snapshot_path,
    })
}

/// Add launch-argument overrides (window fix, mute, extra args) to the snapshot
/// so they are not mistaken for in-game changes when UZDoom saves.
pub fn add_snapshot_overrides(
    paths: &AppPaths,
    profile: &Profile,
    overrides: &BTreeMap<String, String>,
) -> Result<()> {
    if overrides.is_empty() {
        return Ok(());
    }
    let snapshot_path = paths.profile_snapshot(&profile.id);
    let Some(mut snapshot) = read_snapshot(&snapshot_path) else {
        return Ok(());
    };
    for (key, value) in overrides {
        snapshot
            .expected
            .insert(key.to_ascii_lowercase(), value.trim().to_string());
    }
    write_snapshot(&snapshot_path, &snapshot)
}

/// Set a cvar in `GameSettings`, routing managed cvars to their
/// structured fields where possible.
pub fn apply_cvar_to_settings(settings: &mut GameSettings, cvar: &str, value: &str) {
    let key = cvar.to_ascii_lowercase();
    let value = value.trim();
    match catalog::managed_field(&key) {
        Some(ManagedField::Fullscreen) => {
            if let Some(flag) = parse_bool_value(value) {
                settings.fullscreen = Some(flag);
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::VideoAdapter) => {
            if let Ok(num) = value.parse::<u32>() {
                settings.video_adapter = Some(num.min(64));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::ResolutionWidth) => {
            if let Ok(num) = value.parse::<u32>() {
                settings.width = Some(num.clamp(320, 16_384));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::ResolutionHeight) => {
            if let Ok(num) = value.parse::<u32>() {
                settings.height = Some(num.clamp(320, 16_384));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::Vsync) => {
            if let Some(flag) = parse_bool_value(value) {
                settings.vsync = Some(flag);
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::MaxFps) => {
            if let Ok(num) = value.parse::<u32>() {
                settings.max_fps = Some(num.min(1000));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::TextureFilter) => {
            if let Ok(num) = value.parse::<u8>()
                && num <= 6
            {
                settings.texture_filter = Some(num);
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::MusicVolume) => {
            if let Ok(num) = value.parse::<f32>() {
                settings.music_volume = Some(num.clamp(0.0, 1.0));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::SfxVolume) => {
            if let Ok(num) = value.parse::<f32>() {
                settings.sfx_volume = Some(num.clamp(0.0, 1.0));
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::AlwaysRun) => {
            if let Some(flag) = parse_bool_value(value) {
                settings.always_run = Some(flag);
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::DynamicLights) => {
            if let Some(flag) = parse_bool_value(value) {
                settings.dynamic_lights = Some(flag);
                settings.overrides.remove(&key);
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        Some(ManagedField::Crosshair) => {
            if let Ok(number) = value.parse::<i64>() {
                settings.overrides.remove(&key);
                if number == 0 {
                    settings.crosshair = Some(false);
                } else if number == 1 {
                    settings.crosshair = Some(true);
                } else {
                    settings.crosshair = None;
                    settings
                        .overrides
                        .insert(key, number.clamp(0, 100).to_string());
                }
            } else {
                settings.overrides.insert(key, value.to_string());
            }
        }
        None => {
            settings.overrides.insert(key, value.to_string());
        }
    }
}

/// Remove an explicit cvar value from `GameSettings`.
pub fn clear_cvar_from_settings(settings: &mut GameSettings, cvar: &str) {
    let key = cvar.to_ascii_lowercase();
    match catalog::managed_field(&key) {
        Some(ManagedField::Fullscreen) => settings.fullscreen = None,
        Some(ManagedField::VideoAdapter) => settings.video_adapter = None,
        Some(ManagedField::ResolutionWidth) => settings.width = None,
        Some(ManagedField::ResolutionHeight) => settings.height = None,
        Some(ManagedField::Vsync) => settings.vsync = None,
        Some(ManagedField::MaxFps) => settings.max_fps = None,
        Some(ManagedField::TextureFilter) => settings.texture_filter = None,
        Some(ManagedField::MusicVolume) => settings.music_volume = None,
        Some(ManagedField::SfxVolume) => settings.sfx_volume = None,
        Some(ManagedField::AlwaysRun) => settings.always_run = None,
        Some(ManagedField::DynamicLights) => settings.dynamic_lights = None,
        Some(ManagedField::Crosshair) => settings.crosshair = None,
        None => {}
    }
    settings.overrides.remove(&key);
}

fn apply_profile_changes(
    profile: &mut Profile,
    changes: &BTreeMap<String, Option<String>>,
    final_map: &BTreeMap<String, String>,
    baseline_map: &BTreeMap<String, String>,
) -> bool {
    let mut changed = false;
    let mut handled: BTreeSet<String> = BTreeSet::new();

    // Resolution is a paired managed field: compare both final values to the
    // baseline and set/clear the pair together.
    if changes.contains_key("vid_defwidth") || changes.contains_key("vid_defheight") {
        handled.insert("vid_defwidth".to_string());
        handled.insert("vid_defheight".to_string());
        let final_w = final_map.get("vid_defwidth").map(String::as_str);
        let final_h = final_map.get("vid_defheight").map(String::as_str);
        let base_w = baseline_map.get("vid_defwidth").map(String::as_str);
        let base_h = baseline_map.get("vid_defheight").map(String::as_str);
        let same_w = match (final_w, base_w) {
            (Some(a), Some(b)) => catalog::values_equivalent(a, b),
            _ => false,
        };
        let same_h = match (final_h, base_h) {
            (Some(a), Some(b)) => catalog::values_equivalent(a, b),
            _ => false,
        };
        if same_w && same_h {
            changed |= profile.settings.width.take().is_some();
            changed |= profile.settings.height.take().is_some();
            changed |= profile.settings.overrides.remove("vid_defwidth").is_some();
            changed |= profile.settings.overrides.remove("vid_defheight").is_some();
            changed |= profile.ingame_cvars.remove("vid_defwidth");
            changed |= profile.ingame_cvars.remove("vid_defheight");
        } else {
            if let (Some(w), Some(h)) = (final_w, final_h)
                && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
            {
                if profile.settings.width != Some(w) || profile.settings.height != Some(h) {
                    changed = true;
                }
                profile.settings.width = Some(w);
                profile.settings.height = Some(h);
                profile.settings.overrides.remove("vid_defwidth");
                profile.settings.overrides.remove("vid_defheight");
                changed |= profile.ingame_cvars.insert("vid_defwidth".to_string());
                changed |= profile.ingame_cvars.insert("vid_defheight".to_string());
            }
        }
    }

    // Mouse sensitivity: if both final axes are equal, keep it in the shared
    // mouse_sensitivity managed field; otherwise store per-axis overrides.
    if changes.contains_key("m_sensitivity_x") || changes.contains_key("m_sensitivity_y") {
        handled.insert("m_sensitivity_x".to_string());
        handled.insert("m_sensitivity_y".to_string());
        let final_x = final_map.get("m_sensitivity_x").cloned();
        let final_y = final_map.get("m_sensitivity_y").cloned();
        let base_x = baseline_map.get("m_sensitivity_x").cloned();
        let base_y = baseline_map.get("m_sensitivity_y").cloned();
        let same_x = match (&final_x, &base_x) {
            (Some(a), Some(b)) => catalog::values_equivalent(a, b),
            _ => false,
        };
        let same_y = match (&final_y, &base_y) {
            (Some(a), Some(b)) => catalog::values_equivalent(a, b),
            _ => false,
        };
        if same_x && same_y {
            changed |= profile.settings.mouse_sensitivity.take().is_some();
            changed |= profile
                .settings
                .overrides
                .remove("m_sensitivity_x")
                .is_some();
            changed |= profile
                .settings
                .overrides
                .remove("m_sensitivity_y")
                .is_some();
            changed |= profile.ingame_cvars.remove("m_sensitivity_x");
            changed |= profile.ingame_cvars.remove("m_sensitivity_y");
        } else if let (Some(x), Some(y)) = (final_x.as_deref(), final_y.as_deref())
            && catalog::values_equivalent(x, y)
            && let Ok(num) = x.parse::<f32>()
        {
            if profile.settings.mouse_sensitivity != Some(num) {
                changed = true;
            }
            profile.settings.mouse_sensitivity = Some(num);
            changed |= profile
                .settings
                .overrides
                .remove("m_sensitivity_x")
                .is_some();
            changed |= profile
                .settings
                .overrides
                .remove("m_sensitivity_y")
                .is_some();
            changed |= profile.ingame_cvars.insert("m_sensitivity_x".to_string());
            changed |= profile.ingame_cvars.insert("m_sensitivity_y".to_string());
        } else if let (Some(x), Some(y)) = (final_x.as_deref(), final_y.as_deref()) {
            changed |= profile.settings.mouse_sensitivity.take().is_some();
            for (key, final_val, base_val, same) in [
                ("m_sensitivity_x", x, base_x.as_deref(), same_x),
                ("m_sensitivity_y", y, base_y.as_deref(), same_y),
            ] {
                if same {
                    changed |= profile.settings.overrides.remove(key).is_some();
                    changed |= profile.ingame_cvars.remove(key);
                } else {
                    let previous = profile
                        .settings
                        .overrides
                        .insert(key.to_string(), final_val.to_string());
                    if previous.as_deref() != Some(final_val) {
                        changed = true;
                    }
                    changed |= profile.ingame_cvars.insert(key.to_string());
                }
                let _ = base_val;
            }
        }
    }

    for (key, target) in changes {
        if handled.contains(key) {
            continue;
        }
        match target {
            None => {
                let before = profile.settings.clone();
                clear_cvar_from_settings(&mut profile.settings, key);
                if profile.settings != before {
                    changed = true;
                }
                changed |= profile.ingame_cvars.remove(key);
            }
            Some(value) => {
                let before = explicit_cvar_value(&profile.settings, key);
                apply_cvar_to_settings(&mut profile.settings, key, value);
                let after = explicit_cvar_value(&profile.settings, key);
                if before != after {
                    changed = true;
                }
                changed |= profile.ingame_cvars.insert(key.clone());
            }
        }
    }
    changed
}

fn apply_profile_binding_changes(
    profile: &mut Profile,
    baseline: &Keymap,
    final_map: &Keymap,
    expected: &Keymap,
) -> bool {
    let mut changed = false;
    for kind in BindingKind::ALL {
        let base = baseline.section(kind).cloned().unwrap_or_default();
        let exp = expected.section(kind).cloned().unwrap_or_default();
        let fin = final_map.section(kind).cloned().unwrap_or_default();
        let mut keys: BTreeSet<String> = base.keys().cloned().collect();
        keys.extend(exp.keys().cloned());
        keys.extend(fin.keys().cloned());
        for key in keys {
            let exp_val = exp.get(&key).map(String::as_str);
            let fin_val = fin.get(&key).map(String::as_str);
            let unchanged = match (exp_val, fin_val) {
                (None, None) => true,
                (Some(a), Some(b)) => keymap::commands_equal(a, b),
                _ => false,
            };
            if unchanged {
                continue;
            }
            let base_val = base.get(&key).map(String::as_str);
            let marker = keymap::binding_marker(kind, &key);
            match fin_val {
                None | Some("") => {
                    if base_val.is_some() {
                        if profile.settings.keymap.get(kind, &key) != Some("") {
                            profile.settings.keymap.set(kind, &key, "");
                            changed = true;
                        }
                        changed |= profile.ingame_bindings.insert(marker);
                    } else {
                        if profile.settings.keymap.get(kind, &key).is_some() {
                            profile.settings.keymap.remove(kind, &key);
                            changed = true;
                        }
                        changed |= profile.ingame_bindings.remove(&marker);
                    }
                }
                Some(command) => {
                    if base_val.is_some_and(|b| keymap::commands_equal(b, command)) {
                        if profile.settings.keymap.get(kind, &key).is_some() {
                            profile.settings.keymap.remove(kind, &key);
                            changed = true;
                        }
                        changed |= profile.ingame_bindings.remove(&marker);
                    } else {
                        if profile.settings.keymap.get(kind, &key) != Some(command) {
                            profile.settings.keymap.set(kind, &key, command);
                            changed = true;
                        }
                        changed |= profile.ingame_bindings.insert(marker);
                    }
                }
            }
        }
    }
    changed
}

/// Read the runtime config saved by UZDoom and fold any changes versus the
/// pre-launch expected values into the profile settings layer.
pub fn extract_profile_changes(profile: &mut Profile, paths: &AppPaths) -> Result<bool> {
    let runtime_path = paths.profile_runtime_config(&profile.id);
    let snapshot_path = paths.profile_snapshot(&profile.id);
    let Some(mut snapshot) = read_snapshot(&snapshot_path) else {
        return Ok(false);
    };
    let Some(runtime_mtime) = util::file_mtime_nanos(&runtime_path) else {
        return Ok(false);
    };
    if snapshot.runtime_mtime == Some(runtime_mtime) {
        return Ok(false);
    }
    let text = fs::read_to_string(&runtime_path)
        .with_context(|| format!("Couldn't read {}", runtime_path.display()))?;
    let final_map = effective_values(&text, &snapshot.prefix);
    let mut changes: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (key, final_val) in &final_map {
        // Window geometry is managed dynamically by launch args/engine and
        // should never become a profile setting.
        if matches!(key.as_str(), "win_w" | "win_h" | "win_x" | "win_y") {
            continue;
        }
        if let Some(expected) = snapshot.expected.get(key)
            && catalog::values_equivalent(final_val, expected)
        {
            continue;
        }
        if let Some(baseline) = snapshot.baseline.get(key) {
            if catalog::values_equivalent(final_val, baseline) {
                changes.insert(key.clone(), None);
            } else {
                changes.insert(key.clone(), Some(final_val.clone()));
            }
        } else if snapshot.expected.contains_key(key) {
            // A profile-layer cvar absent from the vanilla baseline (for
            // example a mod cvar): keep its new in-game value.
            changes.insert(key.clone(), Some(final_val.clone()));
        }
    }
    let changed = apply_profile_changes(profile, &changes, &final_map, &snapshot.baseline);
    let final_keymap = effective_keymap(&text, &snapshot.prefix);
    let bindings_changed = apply_profile_binding_changes(
        profile,
        &snapshot.baseline_keymap,
        &final_keymap,
        &snapshot.expected_keymap,
    );
    snapshot.runtime_mtime = Some(runtime_mtime);
    snapshot.expected = final_map;
    snapshot.keymap_initialized = true;
    snapshot.expected_keymap = final_keymap;
    write_snapshot(&snapshot_path, &snapshot)?;
    Ok(changed || bindings_changed)
}

/// One-time migration for runtimes created before WADlock managed key bindings:
/// import any binding differences already present in each profile's runtime
/// config into its profile keymap layer, then mark the snapshot as migrated.
pub fn migrate_runtime_keybinds(state: &mut AppState, paths: &AppPaths) -> bool {
    let mut changed = false;
    for index in 0..state.profiles.len() {
        let profile_id = state.profiles[index].id.clone();
        let runtime_path = paths.profile_runtime_config(&profile_id);
        let Ok(text) = fs::read_to_string(&runtime_path) else {
            continue;
        };
        let snapshot_path = paths.profile_snapshot(&profile_id);
        let mut snapshot = read_snapshot(&snapshot_path).unwrap_or_default();
        if snapshot.keymap_initialized {
            continue;
        }
        let prefix = state.profiles[index]
            .iwad_id
            .as_deref()
            .and_then(|id| state.iwads.iter().find(|w| w.id == id))
            .map(|iwad| catalog::config_section_prefix(iwad.game).to_string())
            .unwrap_or_else(|| "doom".to_string());
        let existing = effective_keymap(&text, &prefix);
        let vanilla = vanilla_keymap(&prefix);
        let profile = &mut state.profiles[index];
        for kind in BindingKind::ALL {
            let base = vanilla.section(kind).cloned().unwrap_or_default();
            let current = existing.section(kind).cloned().unwrap_or_default();
            let mut keys: BTreeSet<String> = base.keys().cloned().collect();
            keys.extend(current.keys().cloned());
            for key in keys {
                let base_val = base.get(&key).map(String::as_str);
                let cur_val = current.get(&key).map(String::as_str);
                if match (base_val, cur_val) {
                    (None, None) => true,
                    (Some(a), Some(b)) => keymap::commands_equal(a, b),
                    _ => false,
                } {
                    continue;
                }
                match cur_val {
                    None => {
                        if base_val.is_some() && profile.settings.keymap.get(kind, &key) != Some("")
                        {
                            profile.settings.keymap.set(kind, &key, "");
                            changed = true;
                        }
                    }
                    Some(command) => {
                        if profile.settings.keymap.get(kind, &key) != Some(command) {
                            profile.settings.keymap.set(kind, &key, command);
                            changed = true;
                        }
                    }
                }
            }
        }
        snapshot.prefix = prefix;
        snapshot.runtime_mtime = util::file_mtime_nanos(&runtime_path);
        snapshot.keymap_initialized = true;
        snapshot.baseline_keymap = vanilla;
        snapshot.expected_keymap = existing;
        let _ = write_snapshot(&snapshot_path, &snapshot);
    }
    changed
}

/// Remove a cvar from the profile runtime config and its snapshot so an
/// explicit profile value can fall back to the Global/vanilla baseline before
/// the next launch. Returns true when anything was removed.
pub fn clear_runtime_cvar(
    config_path: &Path,
    snapshot_path: &Path,
    prefix: &str,
    cvar: &str,
) -> bool {
    let key = cvar.to_ascii_lowercase();
    let mut changed = false;
    if let Ok(text) = fs::read_to_string(config_path) {
        let (updated_game, game_removed) = catalog::remove_game_cvar_from_ini(&text, prefix, cvar);
        let doc = ConfigDoc::parse(&updated_game);
        let mut new_doc = doc.clone();
        let mut global_removed = false;
        if let Some(section) = new_doc.section("globalsettings").cloned() {
            let original_len = section.lines.len();
            let lines: Vec<String> = section
                .lines
                .into_iter()
                .filter(|line| {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                        return true;
                    }
                    match trimmed.split_once('=') {
                        Some((name, _)) => name.trim().to_ascii_lowercase() != key,
                        None => true,
                    }
                })
                .collect();
            if lines.len() != original_len {
                global_removed = true;
                new_doc.upsert_section("globalsettings", "GlobalSettings", lines, false);
            }
        }
        if game_removed || global_removed {
            let final_text = new_doc.render();
            if util::atomic_write(config_path, final_text.as_bytes()).is_ok() {
                changed = true;
            }
        }
    }
    if let Some(mut snapshot) = read_snapshot(snapshot_path) {
        let mut snapshot_changed = false;
        if snapshot.expected.remove(&key).is_some() {
            snapshot_changed = true;
        }
        if snapshot.baseline.remove(&key).is_some() {
            snapshot_changed = true;
        }
        if changed {
            snapshot.runtime_mtime = util::file_mtime_nanos(config_path);
            snapshot_changed = true;
        }
        if snapshot_changed {
            let _ = write_snapshot(snapshot_path, &snapshot);
        }
    }
    changed
}

fn collapse_equal_mouse_axes(settings: &mut GameSettings) -> bool {
    let Some(x) = settings.overrides.get("m_sensitivity_x").cloned() else {
        return false;
    };
    let Some(y) = settings.overrides.get("m_sensitivity_y").cloned() else {
        return false;
    };
    if !catalog::values_equivalent(&x, &y) {
        return false;
    }
    let Ok(num) = x.parse::<f32>() else {
        return false;
    };
    let changed = settings.mouse_sensitivity != Some(num);
    settings.mouse_sensitivity = Some(num);
    settings.overrides.remove("m_sensitivity_x");
    settings.overrides.remove("m_sensitivity_y");
    changed
}

/// One-time migration from the legacy shared `global.ini` model: saved
/// `[GlobalSettings]` differences become Global defaults, and non-default
/// game-section values are assigned to the most recently played profile for
/// each game family.
pub fn migrate_legacy_layered(state: &mut AppState, paths: &AppPaths) -> bool {
    if state.layered_configs_migrated {
        return false;
    }
    if let Ok(text) = fs::read_to_string(&paths.global_config)
        && !text.trim().is_empty()
    {
        let legacy_doc = ConfigDoc::parse(&text);
        // Migrate non-vanilla [GlobalSettings] values into Global defaults.
        let vanilla_global: BTreeMap<String, String> = vanilla_doc()
            .section("globalsettings")
            .map(section_entries)
            .unwrap_or_default()
            .into_iter()
            .collect();
        if let Some(section) = legacy_doc.section("globalsettings") {
            for (key, value) in section_entries(section) {
                if matches!(key.as_str(), "win_w" | "win_h" | "win_x" | "win_y") {
                    continue;
                }
                let base = vanilla_global
                    .get(&key)
                    .cloned()
                    .or_else(|| catalog_default_map().get(&key).cloned());
                if base
                    .as_deref()
                    .is_some_and(|b| catalog::values_equivalent(b, &value))
                {
                    continue;
                }
                // Never overwrite an explicit WADlock Global default with an
                // older legacy ini value; only fill settings not stored in state.
                if explicit_cvar_value(&state.global_settings, &key).is_some() {
                    continue;
                }
                apply_cvar_to_settings(&mut state.global_settings, &key, &value);
            }
        }
        collapse_equal_mouse_axes(&mut state.global_settings);
        // Assign non-baseline game-section values to the last-played profile
        // per game family.
        let mut families: BTreeMap<String, String> = BTreeMap::new();
        for profile in &state.profiles {
            let prefix = profile
                .iwad_id
                .as_deref()
                .and_then(|id| state.iwads.iter().find(|iwad| iwad.id == id))
                .map(|iwad| catalog::config_section_prefix(iwad.game).to_string())
                .unwrap_or_else(|| "doom".to_string());
            let played = profile.last_played.unwrap_or(0);
            let entry = families.entry(prefix).or_default();
            if entry.is_empty() {
                *entry = profile.id.clone();
            } else if let Some(current) = state.profile(entry)
                && played > current.last_played.unwrap_or(0)
            {
                *entry = profile.id.clone();
            }
        }
        for (prefix, owner_id) in families {
            if owner_id.is_empty() {
                continue;
            }
            let mut baseline = vanilla_baseline_map(&prefix);
            apply_layer(&mut baseline, &state.global_settings);
            let legacy_map = effective_values_from_doc(&legacy_doc, &prefix);
            let mut keys: BTreeSet<String> = legacy_map.keys().cloned().collect();
            keys.retain(|key| baseline.contains_key(key));
            for key in keys {
                if matches!(key.as_str(), "win_w" | "win_h" | "win_x" | "win_y") {
                    continue;
                }
                let Some(value) = legacy_map.get(&key) else {
                    continue;
                };
                let base = baseline.get(&key);
                let Some(base) = base else {
                    continue;
                };
                if catalog::values_equivalent(base, value) {
                    continue;
                }
                if let Some(profile) = state.profile_mut(&owner_id) {
                    // Existing explicit WADlock profile values stay as they
                    // are; legacy game-section values only fill missing ones.
                    if explicit_cvar_value(&profile.settings, &key).is_some() {
                        continue;
                    }
                    apply_cvar_to_settings(&mut profile.settings, &key, value);
                    profile.ingame_cvars.insert(key);
                }
            }
            if let Some(profile) = state.profile_mut(&owner_id) {
                collapse_equal_mouse_axes(&mut profile.settings);
            }
        }
    }
    state.layered_configs_migrated = true;
    true
}

/// Parse `+cvar value` pairs from arbitrary launch args for snapshot tracking.
pub fn extra_arg_cvars_os(args: &[std::ffi::OsString]) -> BTreeMap<String, String> {
    let strings: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    extra_arg_cvars(&strings)
}

pub fn extra_arg_cvars(args: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut index = 0;
    while index + 1 < args.len() {
        let arg = args[index].trim();
        if let Some(name) = arg.strip_prefix('+')
            && !name.is_empty()
            && !name.eq_ignore_ascii_case("map")
            && !args[index + 1].starts_with('+')
        {
            out.insert(name.to_ascii_lowercase(), args[index + 1].clone());
            index += 2;
            continue;
        }
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppState, GameFamily, GameSettings, Iwad, IwadSource, Profile};

    fn profile(id: &str, title: &str) -> Profile {
        Profile {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            iwad_id: Some("iwad".into()),
            mods: Vec::new(),
            map_files: Vec::new(),
            banner: None,
            icon: None,
            background: None,
            artwork_auto: true,
            icon_auto: true,
            icon_bg_shortcut: true,
            icon_bg_header: false,
            icon_bg_quick_launch: true,
            icon_bg_profile_card: true,
            background_auto: true,
            banner_choices: Vec::new(),
            selected_banner: None,
            background_choices: Vec::new(),
            selected_background: None,
            banner_choices_scanned: false,
            artwork_version: 0,
            inherit_global_settings: true,
            settings: GameSettings::default(),
            launch: Default::default(),
            desktop: Default::default(),
            favorite: false,
            tags: Vec::new(),
            source: Default::default(),
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        }
    }

    fn state_with_iwad() -> AppState {
        let mut state = AppState {
            layered_configs_migrated: true,
            ..Default::default()
        };
        state.iwads.push(Iwad {
            id: "iwad".into(),
            name: "Test".into(),
            path: PathBuf::from("/tmp/iwad.wad"),
            game: GameFamily::Doom2,
            standalone: false,
            source: IwadSource::Imported,
            version: None,
            size: 12,
            sha256: None,
            banner: None,
            icon: None,
            artwork_version: 0,
            added_at: 0,
        });
        state
    }

    #[test]
    fn layered_runtime_config_orders_vanilla_global_profile() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = state_with_iwad();
        state
            .global_settings
            .overrides
            .insert("fov".into(), "100".into());
        let mut prof = profile("p1", "Test");
        prof.settings.overrides.insert("fov".into(), "110".into());
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let values = effective_values(&text, "doom");
        // Profile > Global > vanilla engine default.
        assert_eq!(values.get("fov").map(String::as_str), Some("110"));
        assert_eq!(values.get("snd_musicvolume").map(String::as_str), Some("1"));
        assert_eq!(values.get("vid_vsync").map(String::as_str), Some("false"));

        // Removing the profile layer reveals the Global default while keeping
        // the vanilla baseline for everything else.
        prof.settings.overrides.remove("fov");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let values = effective_values(&text, "doom");
        assert_eq!(values.get("fov").map(String::as_str), Some("100"));

        // Dropping the Global layer returns to the vanilla default.
        state.global_settings.overrides.remove("fov");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let values = effective_values(&text, "doom");
        assert_eq!(values.get("fov").map(String::as_str), Some("90"));
    }

    #[test]
    fn extraction_updates_profile_and_restores_baseline_when_changed_back() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = state_with_iwad();
        state
            .global_settings
            .overrides
            .insert("fov".into(), "100".into());
        let mut prof = profile("p1", "Test");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let original = fs::read_to_string(&prepared.config_path).unwrap();
        let edited = original.replace("fov=100", "fov=120");
        assert_ne!(original, edited);
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&prepared.config_path, &edited).unwrap();
        assert!(extract_profile_changes(&mut prof, &paths).unwrap());
        assert_eq!(
            prof.settings.overrides.get("fov").map(String::as_str),
            Some("120")
        );
        assert!(prof.ingame_cvars.contains("fov"));

        // Re-materialize with the captured profile value, then change it back
        // in-game to the Global baseline: the profile override is removed.
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let rendered = fs::read_to_string(&prepared.config_path).unwrap();
        let reverted = rendered.replace("fov=120", "fov=100");
        assert_ne!(rendered, reverted);
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&prepared.config_path, reverted).unwrap();
        assert!(extract_profile_changes(&mut prof, &paths).unwrap());
        assert!(!prof.settings.overrides.contains_key("fov"));
        assert!(!prof.ingame_cvars.contains("fov"));
    }

    #[test]
    fn extraction_routes_mouse_sensitivity_to_shared_quick_field() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let state = state_with_iwad();
        let mut prof = profile("p1", "Test");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let original = fs::read_to_string(&prepared.config_path).unwrap();
        let edited = original
            .replace("m_sensitivity_x=2", "m_sensitivity_x=0.5")
            .replace("m_sensitivity_y=2", "m_sensitivity_y=0.5");
        assert_ne!(original, edited);
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&prepared.config_path, edited).unwrap();
        assert!(extract_profile_changes(&mut prof, &paths).unwrap());
        assert_eq!(prof.settings.mouse_sensitivity, Some(0.5));
        assert!(prof.ingame_cvars.contains("m_sensitivity_x"));
        assert!(prof.ingame_cvars.contains("m_sensitivity_y"));
    }

    #[test]
    fn keymap_layers_order_vanilla_global_profile_and_remove_stale_mod_sections() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = state_with_iwad();
        state
            .global_settings
            .keymap
            .set(BindingKind::Game, "e", "+reload");
        state
            .global_settings
            .keymap
            .set(BindingKind::Game, "f", "+use");
        let mut prof = profile("p1", "Test");
        prof.settings.keymap.set(BindingKind::Game, "e", "");
        prof.settings.keymap.set(BindingKind::Game, "x", "+forward");

        // Seed a stale UZDoom mod-section binding to make sure composition
        // normalises it away into the base bindings section.
        let config_path = paths.profile_runtime_config(&prof.id);
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let mut seeded = VANILLA_CONFIG.to_string();
        seeded.push_str("\n[Doom.OldMod.Bindings]\nG=+oldmod\n");
        fs::write(&config_path, seeded).unwrap();

        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let bindings = effective_keymap(&text, "doom");
        // Vanilla W/forward survives; Global rebinds E and adds F; profile
        // unbinds E and adds X.
        assert_eq!(bindings.get(BindingKind::Game, "w"), Some("+forward"));
        assert_eq!(bindings.get(BindingKind::Game, "e"), None);
        assert_eq!(bindings.get(BindingKind::Game, "f"), Some("+use"));
        assert_eq!(bindings.get(BindingKind::Game, "x"), Some("+forward"));
        assert!(!text.contains("[Doom.OldMod.Bindings]"));
        // Base bindings were written into the canonical section.
        assert!(text.contains("[Doom.Bindings]"));
        assert!(text.contains("F=+use"));
        assert!(text.contains("X=+forward"));

        // Removing the profile tombstone lets the Global binding apply again.
        prof.settings.keymap.remove(BindingKind::Game, "e");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let bindings = effective_keymap(&text, "doom");
        assert_eq!(bindings.get(BindingKind::Game, "e"), Some("+reload"));

        // Without inherit_global_settings the Global keymap is ignored.
        prof.inherit_global_settings = false;
        prof.settings.keymap.remove(BindingKind::Game, "x");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let text = fs::read_to_string(&prepared.config_path).unwrap();
        let bindings = effective_keymap(&text, "doom");
        assert_eq!(bindings.get(BindingKind::Game, "e"), Some("+use"));
        assert_eq!(bindings.get(BindingKind::Game, "f"), None);
        assert_eq!(bindings.get(BindingKind::Game, "x"), Some("crouch"));
    }

    #[test]
    fn extraction_captures_and_reverts_in_game_key_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let state = state_with_iwad();
        let mut prof = profile("p1", "Test");
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let original = fs::read_to_string(&prepared.config_path).unwrap();

        let edited = original
            .replace("W=+forward", "W=+back")
            .replace("E=+use\n", "")
            .to_string();
        // UZDoom archives mod-key bindings in their own section on save.
        let edited = format!("{edited}\n[Doom.TestMod.Bindings]\nG=+testaction\n");
        assert_ne!(original, edited);
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&prepared.config_path, &edited).unwrap();

        assert!(extract_profile_changes(&mut prof, &paths).unwrap());
        assert_eq!(
            prof.settings.keymap.get(BindingKind::Game, "w"),
            Some("+back")
        );
        assert_eq!(prof.settings.keymap.get(BindingKind::Game, "e"), Some(""));
        assert_eq!(
            prof.settings.keymap.get(BindingKind::Game, "g"),
            Some("+testaction")
        );
        assert!(
            prof.ingame_bindings
                .contains(&keymap::binding_marker(BindingKind::Game, "w"))
        );
        assert!(
            prof.ingame_bindings
                .contains(&keymap::binding_marker(BindingKind::Game, "e"))
        );

        // Re-materialise with the captured values, then put every binding
        // back to the vanilla baseline in-game: the profile keymap returns to
        // empty and all in-game markers disappear.
        let prepared = prepare_runtime_config(&state, &prof, &paths).unwrap();
        let rendered = fs::read_to_string(&prepared.config_path).unwrap();
        let reverted = rendered
            .replace("W=+back", "W=+forward")
            .replace("G=+testaction\n", "")
            .replace("[Doom.Bindings]\n", "[Doom.Bindings]\nE=+use\n");
        assert_ne!(rendered, reverted);
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&prepared.config_path, reverted).unwrap();
        assert!(extract_profile_changes(&mut prof, &paths).unwrap());
        assert!(prof.settings.keymap.is_empty());
        assert!(prof.ingame_bindings.is_empty());
    }

    #[test]
    fn migration_imports_existing_runtime_key_bindings_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let mut state = state_with_iwad();
        state.profiles.push(profile("p1", "Test"));
        let runtime_path = paths.profile_runtime_config("p1");
        fs::create_dir_all(runtime_path.parent().unwrap()).unwrap();
        let old = VANILLA_CONFIG
            .replace("\r\n", "\n")
            .replace("W=+forward", "W=+back")
            .replace("E=+use\n", "");
        fs::write(&runtime_path, old).unwrap();

        assert!(migrate_runtime_keybinds(&mut state, &paths));
        let prof = &state.profiles[0];
        assert_eq!(
            prof.settings.keymap.get(BindingKind::Game, "w"),
            Some("+back")
        );
        assert_eq!(prof.settings.keymap.get(BindingKind::Game, "e"), Some(""));
        assert!(!migrate_runtime_keybinds(&mut state, &paths));

        let snapshot_path = paths.profile_snapshot("p1");
        let snapshot: RuntimeSnapshot =
            serde_json::from_str(&fs::read_to_string(snapshot_path).unwrap()).unwrap();
        assert!(snapshot.keymap_initialized);
        assert_eq!(
            snapshot.expected_keymap.get(BindingKind::Game, "w"),
            Some("+back")
        );
    }

    #[test]
    fn video_adapter_is_a_managed_cvar() {
        let mut settings = GameSettings::default();
        apply_cvar_to_settings(&mut settings, "vid_adapter", "2");
        assert_eq!(settings.video_adapter, Some(2));
        assert!(!settings.overrides.contains_key("vid_adapter"));
        assert!(explicit_cvars(&settings).contains(&"vid_adapter".to_string()));
        assert_eq!(
            explicit_cvar_value(&settings, "vid_adapter").as_deref(),
            Some("2")
        );
        // Invalid values stay as a generic override so nothing is lost.
        apply_cvar_to_settings(&mut settings, "vid_adapter", "not-a-number");
        assert_eq!(
            settings.overrides.get("vid_adapter").map(String::as_str),
            Some("not-a-number")
        );
        // A valid value replaces the generic override again.
        apply_cvar_to_settings(&mut settings, "vid_adapter", "1");
        assert_eq!(settings.video_adapter, Some(1));
        assert!(!settings.overrides.contains_key("vid_adapter"));
        clear_cvar_from_settings(&mut settings, "vid_adapter");
        assert_eq!(settings.video_adapter, None);
        assert!(!settings.overrides.contains_key("vid_adapter"));
    }

    #[test]
    fn legacy_migration_splits_global_and_last_played_profile_values() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        fs::create_dir_all(paths.global_config.parent().unwrap()).unwrap();
        fs::write(
            &paths.global_config,
            "[GlobalSettings]\ngl_texture_filter=0\nwin_w=3840\nm_sensitivity_x=0.25\nm_sensitivity_y=0.25\n[Doom.Player]\nfov=105\nautoaim=0\n",
        )
        .unwrap();
        let mut state = state_with_iwad();
        state.layered_configs_migrated = false;
        state
            .global_settings
            .overrides
            .insert("autoaim".into(), "0".into());
        let mut older = profile("p1", "Older");
        older.last_played = Some(1);
        let mut newer = profile("p2", "Newer");
        newer.last_played = Some(2);
        state.profiles = vec![older, newer];

        assert!(migrate_legacy_layered(&mut state, &paths));
        assert_eq!(state.global_settings.texture_filter, Some(0));
        assert_eq!(state.global_settings.mouse_sensitivity, Some(0.25));
        assert!(!state.global_settings.overrides.contains_key("win_w"));
        assert!(
            !state
                .global_settings
                .overrides
                .contains_key("m_sensitivity_x")
        );
        assert!(!state.profiles[0].settings.overrides.contains_key("fov"));
        let owner = &state.profiles[1];
        assert_eq!(
            owner.settings.overrides.get("fov").map(String::as_str),
            Some("105")
        );
        assert!(owner.ingame_cvars.contains("fov"));
        // autoaim=0 matches the migrated Global default, so it does not become
        // a redundant profile override.
        assert!(!owner.settings.overrides.contains_key("autoaim"));
        assert!(!owner.settings.overrides.contains_key("win_w"));
        assert!(state.layered_configs_migrated);
        assert!(!migrate_legacy_layered(&mut state, &paths));
    }
}
