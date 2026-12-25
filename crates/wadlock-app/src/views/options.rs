//! Full UZDoom options browser.
//!
//! One explorer is shared by the top-level "UZDoom Options" view (global
//! defaults, or any profile chosen in the scope picker) and the "All options"
//! tab on a profile. It edits the bundled engine catalog, WAD/game/mod cvars
//! discovered in the UZDoom config, and arbitrary custom cvars. Curated quick
//! settings are edited through their dedicated [`GameSettings`] fields so both
//! screens always show the same value.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use eframe::egui::{
    self, Align, Align2, ComboBox, CornerRadius, DragValue, Frame, Label, Layout, Margin, RichText,
    ScrollArea, Sense, Slider, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use wadlock_core::catalog::{self, IniValues, ManagedField, OptionDef, OptionKind, WadCvar};
use wadlock_core::keymap::{self, BindingKind, Keymap, ModKeybindSource};
use wadlock_core::mod_options::{ModOptionDef, ModOptionSource};
use wadlock_core::model::{GameFamily, GameSettings, Profile};
use wadlock_core::settings::{validate_cvar_name, validate_cvar_value};
use wadlock_core::sync;
use wadlock_core::util;

use crate::app::{KeymapCapture, OptionsUiState, WadlockApp};
use crate::keylayout;
use crate::options::row_divider;
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path,
};

const MODS_CATEGORY: &str = "mods";
const WAD_CATEGORY: &str = "wad";
const KEYMAP_CATEGORY: &str = "keymap";

/// Everything the explorer needs while editing either global defaults or one
/// profile's settings.
struct OptionsScope {
    /// `None` = global defaults, `Some(id)` = that profile's settings.
    profile_id: Option<String>,
    title: String,
    is_global: bool,
    inherit_global: bool,
    /// Working copy of the settings being edited.
    edit: GameSettings,
    /// Global defaults when this profile inherits them (used for the Global
    /// baseline label and reset semantics).
    global: Option<GameSettings>,
    config_path: std::path::PathBuf,
    config_name: String,
    /// Parsed runtime UZDoom ini for this scope (used for the WAD & custom
    /// section listing; catalog/profile values come from state layers).
    ini: Arc<IniValues>,
    /// Game section prefix (`doom`, `heretic`, ...) for a profile scope;
    /// `None` for global defaults (GlobalSettings only).
    game_prefix: Option<String>,
    snapshot_path: std::path::PathBuf,
    /// Cvars whose profile value came from an in-game change (In-game badge).
    ingame_cvars: BTreeSet<String>,
    /// Key bindings captured from in-game changes.
    ingame_bindings: BTreeSet<String>,
    /// Game family prefix for config sections / vanilla keymap defaults.
    keymap_prefix: String,
    /// Mod-defined key actions discovered from enabled mods' KEYCONF lumps.
    mod_keybinds: Arc<Vec<ModKeybindSource>>,
    mod_keybinds_loading: bool,
    wad_cvars: Arc<Vec<WadCvar>>,
    /// Custom options declared by the enabled mods (CVARINFO/MENUDEF/
    /// LANGUAGE), discovered by the profile's background scan.
    mod_options: Arc<Vec<ModOptionSource>>,
    mod_options_loading: bool,
}

impl WadlockApp {
    // ── Entry points ───────────────────────────────────────────────────────

    pub(crate) fn options_view(&mut self, ui: &mut Ui) {
        let profiles: Vec<(String, String)> = self
            .state
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.title.clone()))
            .collect();
        if let Some(selected) = &self.ui.options.scope_profile
            && !profiles.iter().any(|(id, _)| id == selected)
        {
            self.ui.options.scope_profile = None;
        }

        // Title + scope picker.
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                right: 24,
                top: 20,
                bottom: 4,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        h1(ui, "UZDoom Options");
                        ui.add_space(1.0);
                        ui.label(
                            RichText::new(
                                "Every UZDoom engine, game, mod and custom option plus key bindings. Vanilla UZDoom defaults are the baseline; Global defaults override vanilla, and profile edits or In-game changes override Global until reset.",
                            )
                            .font(theme::body(13.0))
                            .color(TEXT_FAINT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let selected_text = match &self.ui.options.scope_profile {
                            None => "Global defaults".to_string(),
                            Some(id) => profiles
                                .iter()
                                .find(|(pid, _)| pid == id)
                                .map(|(_, title)| truncate(title, 28))
                                .unwrap_or_else(|| "Profile".to_string()),
                        };
                        ComboBox::from_id_salt("options-scope-picker")
                            .selected_text(
                                RichText::new(selected_text)
                                    .font(theme::medium(13.5))
                                    .color(TEXT),
                            )
                            .width(228.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.ui.options.scope_profile.is_none(),
                                        RichText::new("Global defaults")
                                            .font(theme::body(13.5)),
                                    )
                                    .clicked()
                                {
                                    self.ui.options.scope_profile = None;
                                }
                                if !profiles.is_empty() {
                                    ui.separator();
                                    ui.label(
                                        RichText::new("PROFILES")
                                            .font(theme::semibold(10.5))
                                            .color(TEXT_FAINT),
                                    );
                                }
                                for (id, title) in &profiles {
                                    let selected = self
                                        .ui
                                        .options
                                        .scope_profile
                                        .as_deref()
                                        == Some(id.as_str());
                                    if ui
                                        .selectable_label(
                                            selected,
                                            RichText::new(truncate(title, 34))
                                                .font(theme::body(13.5)),
                                        )
                                        .clicked()
                                    {
                                        self.ui.options.scope_profile = Some(id.clone());
                                    }
                                }
                            });
                        ui.label(
                            RichText::new("Editing")
                                .font(theme::semibold(12.0))
                                .color(TEXT_FAINT),
                        )
                        .on_hover_text(
                            "Global defaults apply to every profile that inherits them. Pick a profile to edit its own options.",
                        );
                    });
                });
            });

        // Trigger the background profile scan so Mod options are discovered
        // even when this top-level view is opened directly on a profile scope
        // (the profile All options tab already does the same via detail_view).
        if let Some(id) = self.ui.options.scope_profile.clone()
            && let Some(profile) = self.state.profile(&id).cloned()
        {
            let _ = self.report_for(&profile);
        }

        let mut scope = self.build_options_scope(self.ui.options.scope_profile.clone());
        let mut local_ui = std::mem::take(&mut self.ui.options);

        // Search + filter row.
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                right: 24,
                top: 4,
                bottom: 10,
            })
            .show(ui, |ui| {
                explorer_controls(ui, &mut local_ui, &scope, false);
            });

        let category_id = local_ui.category.clone();
        let changed = if ui.available_width() >= 990.0 {
            // Wide: sticky category rail on the left, independently scrolling
            // content on the right.
            let mut wide_changed = false;
            ui.horizontal_top(|ui| {
                let body_h = ui.available_height().max(200.0);
                ui.allocate_ui_with_layout(
                    vec2(232.0, body_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(232.0);
                        theme::accent_scroll_area(
                            ui,
                            ScrollArea::vertical()
                                .id_salt("options-category-rail")
                                .auto_shrink([false, false]),
                            |ui| {
                                Frame::new()
                                    .inner_margin(Margin {
                                        left: 20,
                                        right: 0,
                                        top: 2,
                                        bottom: 22,
                                    })
                                    .show(ui, |ui| {
                                        category_rail(ui, &scope, &mut local_ui.category);
                                    });
                            },
                        );
                    },
                );
                ui.add_space(4.0);
                let right_w = ui.available_width().max(320.0);
                ui.allocate_ui_with_layout(
                    vec2(right_w, body_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        theme::accent_scroll_area(
                            ui,
                            ScrollArea::vertical()
                                .id_salt(("options-content-scroll", category_id))
                                .auto_shrink([false, false]),
                            |ui| {
                                Frame::new()
                                    .inner_margin(Margin {
                                        left: 0,
                                        right: 18,
                                        top: 2,
                                        bottom: 28,
                                    })
                                    .show(ui, |ui| {
                                        wide_changed =
                                            options_content(ui, &mut scope, &mut local_ui);
                                    });
                            },
                        );
                    },
                );
            });
            wide_changed
        } else {
            // Narrow: wrapping category chips above a vertical scroll area.
            Frame::new()
                .inner_margin(Margin {
                    left: 28,
                    right: 24,
                    top: 0,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    category_chips(ui, &scope, &mut local_ui.category);
                });
            let body_h = ui.available_height().max(200.0);
            let mut narrow_changed = false;
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    theme::accent_scroll_area(
                        ui,
                        ScrollArea::vertical()
                            .id_salt(("options-content-scroll", category_id))
                            .auto_shrink([false, false]),
                        |ui| {
                            Frame::new()
                                .inner_margin(Margin {
                                    left: 28,
                                    right: 24,
                                    top: 4,
                                    bottom: 28,
                                })
                                .show(ui, |ui| {
                                    narrow_changed = options_content(ui, &mut scope, &mut local_ui);
                                });
                        },
                    );
                },
            );
            narrow_changed
        };

        self.ui.options = local_ui;
        if changed {
            self.commit_options_scope(&scope);
        }
    }

    /// Embedded "All options" tab in the profile detail page (inside its page
    /// scroll area).
    pub(crate) fn detail_options(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut scope = self.build_options_scope(Some(profile.id.clone()));
        let mut local_ui = std::mem::take(&mut self.ui.options);
        let old_category = local_ui.category.clone();

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("All UZDoom options")
                            .font(theme::display(23.0))
                            .color(TEXT),
                    );
                    ui.add_space(1.0);
                    ui.add(
                        Label::new(
                            RichText::new(if scope.inherit_global {
                                "Rows use bundled vanilla UZDoom defaults as the baseline, overridden by your Global defaults. Profile edits and In-game changes override Global; Reset to Global removes the profile value so Global applies again. Each launch materializes a fresh per-profile config from these layers. Changes save automatically."
                            } else {
                                "Use global settings as base is off for this profile, so vanilla UZDoom defaults are the baseline. Profile edits and In-game changes override them; reset one to return to the vanilla baseline. Changes save automatically."
                            })
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let changed = total_changed_count(&scope);
                    ui.label(
                        RichText::new(format!("{changed} changed"))
                            .font(theme::semibold(12.5))
                            .color(if changed > 0 { HIGHLIGHT } else { TEXT_FAINT }),
                    );
                });
            });
            ui.add_space(10.0);
            explorer_controls(ui, &mut local_ui, &scope, true);
            ui.add_space(4.0);
            category_chips(ui, &scope, &mut local_ui.category);
        });
        ui.add_space(14.0);

        let changed = options_content(ui, &mut scope, &mut local_ui);
        if local_ui.category != old_category {
            // Ask the detail page to jump back to the top on the next frame;
            // switching category from deep in a long list should show its
            // header, not the middle of the new list.
            self.ui.reset_scroll = true;
            self.ctx.request_repaint();
        }
        self.ui.options = local_ui;
        if changed {
            self.commit_options_scope(&scope);
        }
    }

    /// Embedded "Keymap" tab in the profile detail page. Uses the same
    /// layered keymap model as the Key bindings category in the options
    /// browser and Global defaults.
    pub(crate) fn detail_keymap(&mut self, ui: &mut Ui, profile: &Profile) {
        let mut scope = self.build_options_scope(Some(profile.id.clone()));
        let mut local_ui = std::mem::take(&mut self.ui.options);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Key bindings")
                        .font(theme::display(23.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let changed = keymap_changed_count(&scope);
                    ui.label(
                        RichText::new(format!("{changed} changed"))
                            .font(theme::semibold(12.5))
                            .color(if changed > 0 { HIGHLIGHT } else { TEXT_FAINT }),
                    );
                });
            });
            ui.add_space(1.0);
            ui.add(
                Label::new(
                    RichText::new(if scope.inherit_global {
                        "Vanilla UZDoom bindings are the baseline, overridden by your Global defaults. Profile edits and In-game changes override Global; Reset to Global restores the inherited binding. Mod actions declared in enabled mods' KEYCONF lumps appear automatically below. Changes save automatically."
                    } else {
                        "Use global settings as base is off for this profile, so vanilla UZDoom bindings are the baseline. Profile edits and In-game changes override them; reset one to return to the vanilla binding. Mod actions declared in enabled mods' KEYCONF lumps appear automatically below. Changes save automatically."
                    })
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            keymap_toolbar(ui, &mut local_ui, &scope);
        });
        ui.add_space(12.0);

        let changed = keymap_content(ui, &mut scope, &mut local_ui, false, false);
        self.ui.options = local_ui;
        if changed {
            self.commit_options_scope(&scope);
        }
    }

    // ── Scope construction & persistence ──────────────────────────────────

    fn build_options_scope(&mut self, profile_id: Option<String>) -> OptionsScope {
        let profile = profile_id
            .as_deref()
            .and_then(|id| self.state.profile(id))
            .cloned();
        if let Some(profile) = profile {
            let inherit = profile.inherit_global_settings;
            let config_path = self.paths.profile_runtime_config(&profile.id);
            let snapshot_path = self.paths.profile_snapshot(&profile.id);
            let family = profile
                .iwad_id
                .as_deref()
                .and_then(|id| self.state.iwad(id))
                .map(|iwad| iwad.game)
                .unwrap_or(GameFamily::Unknown);
            let prefix = catalog::config_section_prefix(family);
            let (ini, wad_cvars) = self.cached_ini(&config_path, Some(prefix));
            let (mod_options, mod_options_loading) = self.mod_options_for(&profile);
            let (mod_keybinds, mod_keybinds_loading) = self.mod_keybinds_for(&profile);
            OptionsScope {
                profile_id: Some(profile.id.clone()),
                title: profile.title.clone(),
                is_global: false,
                inherit_global: inherit,
                edit: profile.settings.clone(),
                global: inherit.then(|| self.state.global_settings.clone()),
                config_name: "layered profile UZDoom config".to_string(),
                config_path,
                ini,
                game_prefix: Some(prefix.to_string()),
                keymap_prefix: prefix.to_string(),
                snapshot_path,
                ingame_cvars: profile.ingame_cvars.clone(),
                ingame_bindings: profile.ingame_bindings.clone(),
                wad_cvars,
                mod_keybinds,
                mod_keybinds_loading,
                mod_options,
                mod_options_loading,
            }
        } else {
            let config_path = self.paths.global_config.clone();
            let (ini, wad_cvars) = self.cached_ini(&config_path, None);
            OptionsScope {
                profile_id: None,
                title: "Global defaults".to_string(),
                is_global: true,
                inherit_global: false,
                edit: self.state.global_settings.clone(),
                global: None,
                config_name: "vanilla UZDoom catalogue defaults".to_string(),
                config_path,
                ini,
                game_prefix: None,
                keymap_prefix: "doom".to_string(),
                snapshot_path: std::path::PathBuf::new(),
                ingame_cvars: BTreeSet::new(),
                ingame_bindings: BTreeSet::new(),
                wad_cvars,
                mod_keybinds: Arc::new(Vec::new()),
                mod_keybinds_loading: false,
                mod_options: Arc::new(Vec::new()),
                mod_options_loading: false,
            }
        }
    }

    fn commit_options_scope(&mut self, scope: &OptionsScope) {
        if let Some(profile_id) = &scope.profile_id {
            if let Some(profile) = self.state.profile_mut(profile_id) {
                let settings_changed = profile.settings != scope.edit;
                let markers_changed = !scope.is_global
                    && (profile.ingame_cvars != scope.ingame_cvars
                        || profile.ingame_bindings != scope.ingame_bindings);
                if settings_changed || markers_changed {
                    profile.settings = scope.edit.clone();
                    if !scope.is_global {
                        profile.ingame_cvars = scope.ingame_cvars.clone();
                        profile.ingame_bindings = scope.ingame_bindings.clone();
                    }
                    profile.touch();
                    self.dirty();
                }
            }
        } else if self.state.global_settings != scope.edit {
            self.state.global_settings = scope.edit.clone();
            self.dirty();
        }
    }
}

fn read_ini(path: &std::path::Path) -> IniValues {
    std::fs::read_to_string(path)
        .map(|text| IniValues::parse(&text))
        .unwrap_or_default()
}

/// Remove a cvar from the profile runtime config + snapshot when resetting to
/// the Global/vanilla baseline. The next launch recomposes from layers anyway;
/// this keeps the inspected runtime file from showing a stale value.
fn clear_saved_profile_cvar(scope: &mut OptionsScope, cvar: &str) -> bool {
    if scope.is_global {
        return false;
    }
    let Some(prefix) = scope.game_prefix.as_deref() else {
        return false;
    };
    let mut changed = wadlock_core::sync::clear_runtime_cvar(
        &scope.config_path,
        &scope.snapshot_path,
        prefix,
        cvar,
    );
    if changed {
        scope.ini = Arc::new(read_ini(&scope.config_path));
        Arc::make_mut(&mut scope.wad_cvars).retain(|w| !w.cvar.eq_ignore_ascii_case(cvar));
    }
    let key = cvar.to_ascii_lowercase();
    changed |= scope.ingame_cvars.remove(&key);
    changed
}

fn clear_ingame_marker(scope: &mut OptionsScope, cvar: &str) {
    if !scope.is_global {
        scope.ingame_cvars.remove(&cvar.to_ascii_lowercase());
    }
}

fn clear_ingame_binding_marker(scope: &mut OptionsScope, kind: BindingKind, key: &str) {
    if !scope.is_global {
        scope
            .ingame_bindings
            .remove(&keymap::binding_marker(kind, key));
    }
}

// ── Header controls, rail and chips ────────────────────────────────────────

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    util::truncate_chars(text, max)
}

fn explorer_controls(
    ui: &mut Ui,
    opt_ui: &mut OptionsUiState,
    scope: &OptionsScope,
    compact: bool,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().item_spacing.y = 8.0;
        search_field(ui, &mut opt_ui.search, if compact { 250.0 } else { 320.0 });
        let mut filter_label = "Changed only".to_string();
        let changed = total_changed_count(scope);
        if opt_ui.modified_only {
            filter_label = format!("Changed only ({changed})");
        }
        if ui
            .add(
                Btn::new(filter_label)
                    .small()
                    .height(34.0)
                    .icon(if opt_ui.modified_only {
                        Icon::Check
                    } else {
                        Icon::Options
                    })
                    .kind(if opt_ui.modified_only {
                        BtnKind::Primary
                    } else {
                        BtnKind::Secondary
                    }),
            )
            .on_hover_text(
                "Show only options that are overridden or changed in-game in this scope.",
            )
            .clicked()
        {
            opt_ui.modified_only = !opt_ui.modified_only;
        }
        if !opt_ui.search.is_empty()
            && ui
                .add(Btn::ghost("Clear search").small().height(34.0))
                .clicked()
        {
            opt_ui.search.clear();
        }
        let summary = format!(
            "{changed} changed  ·  {} engine options  ·  {}",
            catalog::catalog().options.len(),
            if scope.is_global {
                "Global defaults".to_string()
            } else if scope.inherit_global {
                "inheriting global".to_string()
            } else {
                "profile only".to_string()
            }
        );
        ui.label(
            RichText::new(summary)
                .font(theme::body(12.0))
                .color(TEXT_FAINT),
        );
    });
}

fn search_field(ui: &mut Ui, text: &mut String, width: f32) {
    let field_id = egui::Id::unique("wadlock-options-search");
    let focused = ui.memory(|memory| memory.has_focus(field_id));
    Frame::new()
        .fill(if focused { alpha(ACCENT, 18) } else { INPUT })
        .stroke(Stroke::new(
            if focused { 1.5 } else { 1.0 },
            if focused { ACCENT } else { BORDER },
        ))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                let response = ui.add(
                    TextEdit::singleline(text)
                        .id(field_id)
                        .frame(Frame::NONE)
                        .align(Align2::LEFT_CENTER)
                        .hint_text(
                            RichText::new("Search options, cvars, keys, descriptions")
                                .color(TEXT_FAINT),
                        )
                        .font(theme::body(13.5))
                        .desired_width(width)
                        .margin(Margin::symmetric(2, 0)),
                );
                if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    text.clear();
                }
                if !text.is_empty()
                    && ui
                        .add(IconBtn::ghost(Icon::Close).size(24.0).icon_scale(0.38))
                        .on_hover_text("Clear search (Esc)")
                        .clicked()
                {
                    text.clear();
                }
            });
        });
}

struct CategoryEntry {
    id: String,
    name: String,
    changed: usize,
    total: usize,
}

fn category_entries(scope: &OptionsScope) -> Vec<CategoryEntry> {
    let cat = catalog::catalog();
    let mut out: Vec<CategoryEntry> = Vec::with_capacity(cat.categories.len() + 1);
    for category in &cat.categories {
        let indices = cat.options_in_category(&category.id);
        let changed = indices
            .iter()
            .filter(|&&idx| {
                let def = &cat.options[idx];
                option_modified(scope, &def.cvar, Some(def))
            })
            .count();
        out.push(CategoryEntry {
            id: category.id.clone(),
            name: category.name.clone(),
            changed,
            total: indices.len(),
        });
    }
    out.push(CategoryEntry {
        id: KEYMAP_CATEGORY.to_string(),
        name: "Key bindings".to_string(),
        changed: keymap_changed_count(scope),
        total: keymap_total_count(scope),
    });
    if scope.profile_id.is_some() {
        out.push(CategoryEntry {
            id: MODS_CATEGORY.to_string(),
            name: "Mod options".to_string(),
            changed: mods_changed_count(scope),
            total: mods_total_count(scope),
        });
    }
    let wad_total = wad_total_count(scope);
    let wad_changed = wad_changed_count(scope);
    out.push(CategoryEntry {
        id: WAD_CATEGORY.to_string(),
        name: "WAD & custom".to_string(),
        changed: wad_changed,
        total: wad_total,
    });
    out
}

fn category_rail(ui: &mut Ui, scope: &OptionsScope, selected: &mut String) {
    ui.label(
        RichText::new("CATEGORIES")
            .font(theme::semibold(10.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(6.0);
    for entry in category_entries(scope) {
        let is_selected = selected.as_str() == entry.id;
        if category_rail_item(ui, &entry, is_selected)
            .on_hover_text(format!(
                "{}  ·  {} options  ·  {} changed",
                entry.name, entry.total, entry.changed
            ))
            .clicked()
            && !is_selected
        {
            *selected = entry.id;
        }
        ui.add_space(2.0);
    }
    ui.add_space(10.0);
    ui.add(
        Label::new(
            RichText::new(
                "Search looks through every category at once. The Changed only filter shows just your overrides.",
            )
            .font(theme::body(11.5))
            .color(TEXT_FAINT),
        )
        .wrap(),
    );
}

fn category_rail_item(ui: &mut Ui, entry: &CategoryEntry, selected: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if selected {
        alpha(ACCENT, 28)
    } else if response.hovered() {
        alpha(TEXT, 14)
    } else {
        egui::Color32::TRANSPARENT
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    if selected {
        let bar = egui::Rect::from_min_size(
            pos2(rect.min.x + 3.0, rect.min.y + 7.0),
            vec2(3.0, rect.height() - 14.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), ACCENT_HOVER);
    }
    let badge_w = if entry.changed > 0 { 26.0 } else { 0.0 };
    let text_w = (rect.width() - 22.0 - badge_w - 4.0).max(40.0);
    let label = truncate_fit(painter, &entry.name, theme::medium(13.5), text_w);
    painter.text(
        pos2(rect.min.x + 13.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::medium(13.5),
        if selected { TEXT } else { TEXT_MUTED },
    );
    if entry.changed > 0 {
        let badge = egui::Rect::from_center_size(
            pos2(rect.max.x - 15.0, rect.center().y),
            vec2(24.0, 19.0),
        );
        painter.rect_filled(badge, CornerRadius::same(6), alpha(HIGHLIGHT, 32));
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            entry.changed.to_string(),
            theme::semibold(11.0),
            HIGHLIGHT,
        );
    }
    response
}

fn category_chips(ui: &mut Ui, scope: &OptionsScope, selected: &mut String) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for entry in category_entries(scope) {
            let is_selected = selected.as_str() == entry.id;
            let mut label = entry.name.clone();
            if entry.changed > 0 {
                label = format!("{}  ·  {}", entry.name, entry.changed);
            }
            if category_chip(ui, &label, is_selected)
                .on_hover_text(format!(
                    "{}  ·  {} options  ·  {} changed",
                    entry.name, entry.total, entry.changed
                ))
                .clicked()
                && !is_selected
            {
                *selected = entry.id;
            }
        }
    });
}

fn category_chip(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::medium(13.0), TEXT);
    let size = vec2(galley.size().x + 22.0, 30.0);
    let sense = Sense::click();
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (fill, stroke, fg) = if selected {
        (ACCENT, Stroke::NONE, ON_ACCENT)
    } else if response.hovered() {
        (CARD_HOVER, Stroke::new(1.0, BORDER_STRONG), TEXT)
    } else {
        (ELEVATED, Stroke::new(1.0, BORDER), TEXT_MUTED)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    if stroke.width > 0.0 {
        painter.rect_stroke(rect, CornerRadius::same(9), stroke, StrokeKind::Inside);
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        theme::medium(13.0),
        fg,
    );
    response
}

fn truncate_fit(painter: &egui::Painter, text: &str, font: egui::FontId, max_width: f32) -> String {
    if painter
        .layout_no_wrap(text.to_owned(), font.clone(), TEXT)
        .size()
        .x
        <= max_width
    {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "…";
        if painter
            .layout_no_wrap(candidate.clone(), font.clone(), TEXT)
            .size()
            .x
            <= max_width
        {
            return candidate;
        }
    }
    "…".to_string()
}

// ── Content routing ─────────────────────────────────────────────────────────

fn options_content(ui: &mut Ui, scope: &mut OptionsScope, opt_ui: &mut OptionsUiState) -> bool {
    let mut changed = false;
    if opt_ui.keymap_capture.is_some() {
        let baseline = keymap_baseline(scope);
        changed |= process_keymap_capture(ui, scope, opt_ui, &baseline);
    }
    let effective = match &scope.global {
        Some(global) if scope.inherit_global => global.overlay(&scope.edit),
        _ => scope.edit.clone(),
    };
    let errors = validate_cvar_settings(&effective);
    if !errors.is_empty() {
        widgets::callout(
            ui,
            DANGER,
            Icon::Warning,
            "Fix these options before launching",
            &errors.join("\n"),
        );
        ui.add_space(12.0);
    }

    let query = opt_ui.search.trim().to_lowercase();
    if !query.is_empty() {
        changed |= options_search_results(ui, scope, opt_ui, &query);
        return changed;
    }

    let cat = catalog::catalog();
    if opt_ui.category == KEYMAP_CATEGORY {
        changed |= keymap_content(ui, scope, opt_ui, true, true);
        return changed;
    }
    if opt_ui.category == MODS_CATEGORY {
        if scope.profile_id.is_some() {
            changed |= mods_content(ui, scope, opt_ui);
            return changed;
        }
        opt_ui.category = "video".to_string();
    }
    if opt_ui.category == WAD_CATEGORY {
        changed |= wad_content(ui, scope, opt_ui);
        return changed;
    }
    if cat.category(&opt_ui.category).is_none() {
        opt_ui.category = "video".to_string();
    }
    let Some(category) = cat.category(&opt_ui.category) else {
        return false;
    };
    let indices = cat.options_in_category(&category.id);
    let modified_flags: Vec<bool> = indices
        .iter()
        .map(|&idx| {
            let def = &cat.options[idx];
            option_modified(scope, &def.cvar, Some(def))
        })
        .collect();
    let changed_count = modified_flags.iter().filter(|m| **m).count();
    let filtered: Vec<usize> = indices
        .iter()
        .zip(modified_flags.iter())
        .filter(|(_, modified)| !opt_ui.modified_only || **modified)
        .map(|(&idx, _)| idx)
        .collect();

    content_breadcrumb(ui, scope, opt_ui);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&category.name)
                    .font(theme::display(24.0))
                    .color(TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} changed  ·  {} options",
                        changed_count,
                        indices.len()
                    ))
                    .font(theme::medium(12.5))
                    .color(if changed_count > 0 {
                        HIGHLIGHT
                    } else {
                        TEXT_FAINT
                    }),
                );
            });
        });
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(&category.desc)
                    .font(theme::body(13.0))
                    .color(TEXT_MUTED),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    if filtered.is_empty() {
        empty_changed_card(ui, opt_ui, "category");
        return false;
    }
    changed |= render_option_list(ui, scope, &filtered);
    changed
}

fn validate_cvar_settings(settings: &GameSettings) -> Vec<String> {
    wadlock_core::settings::validate_settings(settings)
}

fn content_breadcrumb(ui: &mut Ui, scope: &OptionsScope, opt_ui: &OptionsUiState) {
    let cat = catalog::catalog();
    let category_name = if opt_ui.category == KEYMAP_CATEGORY {
        "Key bindings".to_string()
    } else if opt_ui.category == MODS_CATEGORY {
        "Mod options".to_string()
    } else if opt_ui.category == WAD_CATEGORY {
        "WAD & custom".to_string()
    } else {
        cat.category(&opt_ui.category)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Options".to_string())
    };
    let base = if scope.is_global {
        match &scope.profile_id {
            Some(_) => format!("UZDoom Options  ›  {}", truncate(&scope.title, 26)),
            None => "UZDoom Options".to_string(),
        }
    } else {
        format!("{}  ›  All options", truncate(&scope.title, 30))
    };
    let label = if !opt_ui.search.trim().is_empty() {
        format!("{base}  ›  Search results")
    } else {
        format!("{base}  ›  {category_name}")
    };
    ui.label(
        RichText::new(label)
            .font(theme::medium(12.5))
            .color(ACCENT_HOVER),
    );
    ui.add_space(6.0);
}

fn empty_changed_card(ui: &mut Ui, opt_ui: &mut OptionsUiState, what: &str) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(14.0);
            ui.label(
                RichText::new(format!("No changes in this {what} yet"))
                    .font(theme::semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(
                    "Override an option to see it here, or turn off Changed only to browse everything.",
                )
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            if ui
                .add(Btn::new("Show all options").small())
                .clicked()
            {
                opt_ui.modified_only = false;
            }
            ui.add_space(14.0);
        });
    });
}

fn options_search_results(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
    query: &str,
) -> bool {
    let cat = catalog::catalog();
    let mut changed = false;
    let mut total_matches = 0usize;

    let catalog_matches: Vec<usize> = cat
        .options
        .iter()
        .enumerate()
        .filter(|(_, def)| option_matches(def, query))
        .map(|(idx, _)| idx)
        .filter(|&idx| {
            let def = &cat.options[idx];
            !opt_ui.modified_only || option_modified(scope, &def.cvar, Some(def))
        })
        .collect();
    let wad_matches: Vec<WadCvar> = scope
        .wad_cvars
        .iter()
        .filter(|w| {
            let hay = format!("{} {} {}", w.cvar, w.section_label, w.section).to_lowercase();
            hay.contains(query)
        })
        .filter(|w| !opt_ui.modified_only || wad_option_modified(scope, w))
        .cloned()
        .collect();
    let custom_matches: Vec<(String, String)> = custom_overrides(scope)
        .into_iter()
        .filter(|(key, value)| key.contains(query) || value.to_lowercase().contains(query))
        .collect();
    let mod_matches: Vec<(String, ModOptionDef)> = scope
        .mod_options
        .iter()
        .flat_map(|source| {
            source
                .options
                .iter()
                .filter(|def| mod_option_matches(def, &source.mod_name, query))
                .filter(|def| !opt_ui.modified_only || mod_option_modified(scope, def))
                .cloned()
                .map(|def| (source.mod_name.clone(), def))
        })
        .collect();
    let keymap_baseline_map = keymap_baseline(scope);
    let keymap_effective_map = keymap_effective(scope, &keymap_baseline_map);
    let keymap_matches: Vec<KeymapActionRow> = keymap_actions(scope)
        .into_iter()
        .filter(|row| keymap_row_matches(row, query, &keymap_baseline_map, &keymap_effective_map))
        .filter(|row| {
            !opt_ui.modified_only
                || keymap_row_modified(row, &keymap_baseline_map, &keymap_effective_map)
        })
        .collect();
    total_matches += catalog_matches.len()
        + wad_matches.len()
        + custom_matches.len()
        + mod_matches.len()
        + keymap_matches.len();

    content_breadcrumb(ui, scope, opt_ui);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Search results")
                    .font(theme::display(24.0))
                    .color(TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{total_matches} match{} for \u{201c}{}\u{201d}",
                        if total_matches == 1 { "" } else { "es" },
                        truncate(opt_ui.search.trim(), 40)
                    ))
                    .font(theme::medium(12.5))
                    .color(if total_matches > 0 { HIGHLIGHT } else { TEXT_FAINT }),
                );
            });
        });
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(
                    "Searching option names, cvar names, descriptions, categories and choice labels across every category.",
                )
                .font(theme::body(13.0))
                .color(TEXT_MUTED),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    if total_matches == 0 {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new("No options match your search")
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Try a shorter word or a name like vid_vsync, snd_musicvolume, +forward or Kick. If Changed only is on, turn it off to search all options.",
                    )
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
                );
                ui.add_space(10.0);
                if ui.add(Btn::new("Clear search").small()).clicked() {
                    opt_ui.search.clear();
                }
                ui.add_space(12.0);
            });
        });
        return false;
    }

    // Catalog matches grouped by category (in catalog order).
    for category in &cat.categories {
        let matches: Vec<usize> = catalog_matches
            .iter()
            .copied()
            .filter(|&idx| cat.options[idx].cat == category.id)
            .collect();
        if matches.is_empty() {
            continue;
        }
        search_section_heading(ui, &format!("{}  ·  {}", category.name, matches.len()));
        changed |= render_option_list(ui, scope, &matches);
    }

    // Custom options declared by enabled mods.
    if !mod_matches.is_empty() {
        search_section_heading(ui, &format!("Mod options  ·  {}", mod_matches.len()));
        changed |= render_mod_search_results(ui, scope, &mod_matches);
    }

    // Key bindings.
    if !keymap_matches.is_empty() {
        search_section_heading(ui, &format!("Key bindings  ·  {}", keymap_matches.len()));
        changed |= render_keymap_groups(ui, scope, &keymap_matches, opt_ui, &keymap_baseline_map);
    }

    // WAD / mod config options.
    if !wad_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("WAD, game & mod options  ·  {}", wad_matches.len()),
        );
        changed |= render_wad_option_list(ui, scope, &wad_matches);
    }

    // Custom overrides.
    if !custom_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("Custom overrides  ·  {}", custom_matches.len()),
        );
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (index, (key, value)) in custom_matches.iter().enumerate() {
                if index > 0 {
                    row_divider(ui);
                }
                changed |= custom_override_row(ui, scope, key, value);
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn search_section_heading(ui: &mut Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(text.to_uppercase())
            .font(theme::semibold(11.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(6.0);
}

// ── Catalog option list & rows ──────────────────────────────────────────────

fn option_matches(def: &OptionDef, query: &str) -> bool {
    if def.label.to_lowercase().contains(query)
        || def.cvar.to_lowercase().contains(query)
        || def.desc.to_lowercase().contains(query)
        || def.cat.to_lowercase().contains(query)
        || def.group.to_lowercase().contains(query)
    {
        return true;
    }
    if let Some(cat) = catalog::catalog().category(&def.cat)
        && cat.name.to_lowercase().contains(query)
    {
        return true;
    }
    def.choices
        .iter()
        .any(|(value, label)| label.to_lowercase().contains(query) || value.to_lowercase() == query)
}

fn render_option_list(ui: &mut Ui, scope: &mut OptionsScope, indices: &[usize]) -> bool {
    let cat = catalog::catalog();
    let mut changed = false;
    // Consecutive options sharing a menu group stay in one card.
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for &idx in indices {
        let group = cat.options[idx].group.as_str();
        match groups.last_mut() {
            Some((name, members)) if *name == group => members.push(idx),
            _ => groups.push((group, vec![idx])),
        }
    }
    for (n, (group, members)) in groups.iter().enumerate() {
        if !group.is_empty() {
            if n > 0 {
                ui.add_space(4.0);
            }
            ui.label(
                RichText::new(group.to_uppercase())
                    .font(theme::semibold(11.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(4.0);
        } else if n > 0 {
            ui.add_space(4.0);
        }
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (j, &idx) in members.iter().enumerate() {
                if j > 0 {
                    row_divider(ui);
                }
                changed |= option_row(ui, scope, &cat.options[idx]);
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn option_row(ui: &mut Ui, scope: &mut OptionsScope, def: &OptionDef) -> bool {
    ui.push_id(("option-row", def.cvar.as_str()), |ui| {
        option_row_impl(ui, scope, def)
    })
    .inner
}

fn option_row_impl(ui: &mut Ui, scope: &mut OptionsScope, def: &OptionDef) -> bool {
    let managed = catalog::managed_field(&def.cvar);
    let value_info = profile_value_info(scope, &def.cvar, Some(def), managed);
    let modified = value_info.is_some();
    let in_game = value_info.as_ref().is_some_and(|v| v.in_game);
    let current = value_info.map(|v| v.value);
    let (baseline, baseline_source) = baseline_info(scope, &def.cvar, Some(def), None);
    let baseline_word = baseline_label(scope, baseline_source);
    let baseline_note = format_reset_note(baseline_word, Some(def), &baseline);
    let mut changed = false;

    let control_w = scope_control_width(scope);
    let avail = ui.available_width();
    let stacked = avail < 610.0;
    if stacked {
        option_text_block(ui, scope, def, modified, in_game, &baseline_note);
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed |= option_control(
                ui,
                scope,
                def,
                managed,
                &current,
                &baseline,
                baseline_word,
                &baseline_note,
                modified,
                avail - 8.0,
            );
        });
    } else {
        let text_w = (avail - control_w - 18.0).max(180.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(text_w);
                option_text_block(ui, scope, def, modified, in_game, &baseline_note);
            });
            ui.allocate_ui_with_layout(
                vec2(control_w.min(ui.available_width().max(200.0)), 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(control_w);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        changed |= option_control(
                            ui,
                            scope,
                            def,
                            managed,
                            &current,
                            &baseline,
                            baseline_word,
                            &baseline_note,
                            modified,
                            control_w,
                        );
                    });
                },
            );
        });
    }
    changed
}

/// Shared width of the right-hand control column in every scope. Profiles
/// reserve room for the labelled Reset to Global/Default button; Global
/// defaults uses the same column width so labels, controls and page margins
/// stay aligned when switching between Global defaults and a profile.
const OPTION_CONTROL_WIDTH: f32 = 392.0;

fn scope_control_width(_scope: &OptionsScope) -> f32 {
    OPTION_CONTROL_WIDTH
}

/// Reset button beside a changed option. Profiles get a clear labelled button
/// ("Reset to Global"/"Reset to Default"); the Global defaults screen keeps the
/// compact icon.
fn reset_button(ui: &mut Ui, scope: &OptionsScope, tooltip: &str) -> bool {
    if !scope.is_global {
        let label = if scope.inherit_global {
            "Reset to Global"
        } else {
            "Reset to Default"
        };
        return ui
            .add(Btn::ghost(label).small().height(28.0))
            .on_hover_text(tooltip)
            .clicked();
    }
    ui.add(IconBtn::ghost(Icon::Close).size(28.0).icon_scale(0.42))
        .on_hover_text(tooltip)
        .clicked()
}

fn option_text_block(
    ui: &mut Ui,
    scope: &OptionsScope,
    def: &OptionDef,
    modified: bool,
    in_game: bool,
    baseline_note: &str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add(
            Label::new(
                RichText::new(truncate(&def.label, 58))
                    .font(theme::semibold(14.5))
                    .color(TEXT),
            )
            .wrap(),
        );
        if modified {
            let (label, tip) = if in_game {
                (
                    "In-game",
                    "Saved by UZDoom in this profile's config; overrides Global until reset.",
                )
            } else if !scope.is_global && scope.inherit_global {
                (
                    "Profile override",
                    "Set in this profile; overrides the Global default until reset.",
                )
            } else {
                ("Override", "Overrides the default until reset.")
            };
            pill(ui, label, ACCENT_HOVER, alpha(ACCENT, 36)).on_hover_text(tip);
        }
    });
    ui.add_space(1.0);
    let desc = def.desc.trim();
    if !desc.is_empty() && !desc.eq_ignore_ascii_case(&def.label) {
        ui.add(
            Label::new(
                RichText::new(capitalize_first(desc))
                    .font(theme::body(12.5))
                    .color(TEXT_MUTED),
            )
            .wrap(),
        );
    }
    if matches!(
        def.cvar.to_ascii_lowercase().as_str(),
        "m_sensitivity_x" | "m_sensitivity_y"
    ) {
        let help =
            "Mouse sensitivity sets both axes together; set one axis here to tune it separately.";
        ui.add(
            Label::new(
                RichText::new(help)
                    .font(theme::body(12.0))
                    .color(TEXT_FAINT),
            )
            .wrap(),
        );
    }
    ui.add(
        Label::new(
            RichText::new(format!("{}  ·  {}", def.cvar, baseline_note))
                .font(theme::mono(11.5))
                .color(TEXT_FAINT),
        )
        .wrap(),
    );
}

/// Single-line text control used by catalog and mod options. When the value
/// is inherited (not overridden), the edit buffer starts empty and shows a
/// muted placeholder `Global · value` / `Default · value`; typing creates an
/// override. A focused draft is kept in egui temp memory so clearing the field
/// while editing does not immediately snap back to the old value.
fn option_text_edit(
    ui: &mut Ui,
    text_id: egui::Id,
    current: Option<&str>,
    baseline_word: &str,
    baseline: &str,
    width: f32,
) -> (String, egui::Response) {
    let focused = ui.memory(|memory| memory.has_focus(text_id));
    let mut text = if focused {
        ui.data(|data| data.get_temp::<String>(text_id))
            .unwrap_or_else(|| current.unwrap_or("").to_string())
    } else {
        current.unwrap_or("").to_string()
    };
    let hint = if current.is_none() {
        let shown = if baseline.is_empty() {
            "(empty)"
        } else {
            baseline
        };
        format!("{baseline_word} · {shown}")
    } else {
        "value".to_string()
    };
    let resp = ui.add(
        TextEdit::singleline(&mut text)
            .align(egui::Align2::LEFT_CENTER)
            .id(text_id)
            .hint_text(RichText::new(hint).color(TEXT_FAINT))
            .font(theme::mono(12.5))
            .desired_width(width)
            .margin(Margin::symmetric(8, 6)),
    );
    if resp.gained_focus() || resp.changed() {
        ui.data_mut(|data| data.insert_temp(text_id, text.clone()));
    }
    if resp.lost_focus() {
        ui.data_mut(|data| data.remove_temp::<String>(text_id));
    }
    (text, resp)
}

#[allow(clippy::too_many_arguments)]
fn option_control(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &OptionDef,
    managed: Option<ManagedField>,
    current: &Option<String>,
    baseline: &Option<String>,
    baseline_word: &str,
    baseline_note: &str,
    modified: bool,
    width: f32,
) -> bool {
    let mut changed = false;
    // Controls are laid out right-to-left inside the right-aligned control
    // column; the reset button is added first so it sits at the far right.
    if modified {
        let tooltip = format!("Reset to {}", baseline_note);
        if reset_button(ui, scope, &tooltip) {
            changed |= reset_option(scope, &def.cvar);
        }
    }
    let value = current
        .clone()
        .or_else(|| baseline.clone())
        .unwrap_or_default();

    match def.kind {
        OptionKind::Enum => {
            if let Some((false_choice, true_choice)) = bool_choices(def) {
                // Use the option's own UZDoom labels (Off/On or No/Yes) and
                // map each button to its real cvar value, including inverted
                // boolean cvars such as sv_noautoaim or cl_capfps.
                for choice in ordered_toggle_choices(false_choice, true_choice)
                    .into_iter()
                    .rev()
                {
                    let selected = toggle_selected(&value, &choice);
                    if ui
                        .add(
                            Btn::new(&choice.label)
                                .small()
                                .height(30.0)
                                .kind(if selected {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Secondary
                                }),
                        )
                        .clicked()
                    {
                        changed |= set_option_value(scope, &def.cvar, &choice.value);
                    }
                }
            } else {
                let combo_w = (width - 42.0).clamp(170.0, 250.0);
                let selected_text = match current {
                    Some(v) => truncate(&choice_label(def, v), 38),
                    None => baseline
                        .as_deref()
                        .map(|b| baseline_combo_text(baseline_word, &choice_label(def, b)))
                        .unwrap_or_else(|| baseline_word.to_string()),
                };
                ComboBox::from_id_salt(("opt-enum", def.cvar.as_str()))
                    .selected_text(
                        RichText::new(selected_text)
                            .font(theme::medium(13.0))
                            .color(if current.is_some() { TEXT } else { TEXT_MUTED }),
                    )
                    .width(combo_w)
                    .show_ui(ui, |ui| {
                        let reset_label = match baseline.as_deref() {
                            Some(b) => baseline_combo_text(baseline_word, &choice_label(def, b)),
                            None => baseline_word.to_string(),
                        };
                        if ui
                            .selectable_label(
                                current.is_none(),
                                RichText::new(reset_label).font(theme::body(13.0)),
                            )
                            .clicked()
                        {
                            changed |= reset_option(scope, &def.cvar);
                        }
                        ui.separator();
                        for (choice_value, label) in &def.choices {
                            let selected = current
                                .as_deref()
                                .is_some_and(|v| catalog::values_equivalent(v, choice_value));
                            let display_label = choice_option_label(choice_value, label);
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(truncate(&display_label, 46))
                                        .font(theme::body(13.0)),
                                )
                                .clicked()
                                && !selected
                            {
                                changed |= set_option_value(scope, &def.cvar, choice_value);
                            }
                        }
                    });
            }
        }
        OptionKind::Number => {
            let (mut min, mut max, step, decimals) = number_range(def, managed);
            let mut val = value.parse::<f64>().unwrap_or_else(|_| {
                if parse_bool(&value) == Some(true) {
                    1.0
                } else {
                    0.0
                }
            });
            if val < min {
                min = val;
            }
            if val > max {
                max = val;
            }
            if max <= min {
                max = min + 1.0;
            }
            let speed = if max - min > 1000.0 {
                10.0
            } else if decimals == 0 {
                step.max(1.0)
            } else {
                step.max(0.01)
            };
            let slider_w = (width - 132.0).clamp(64.0, 130.0);
            ui.spacing_mut().slider_width = slider_w;
            // Right-to-left order: value box on the right, slider on its left.
            let text_decimals = numeric_text_decimals(decimals);
            let drag = ui.add(
                DragValue::new(&mut val)
                    .range(min..=max)
                    .speed(speed)
                    .max_decimals(text_decimals as usize),
            );
            if drag.changed() {
                changed |= set_option_value(scope, &def.cvar, &format_number(val, text_decimals));
            }
            let slider = ui.add(
                Slider::new(&mut val, min..=max)
                    .show_value(false)
                    // Keep a finer typed value intact; only user edits snap
                    // the slider back to its declared step.
                    .clamping(egui::SliderClamping::Edits)
                    .step_by(step.max(1e-6)),
            );
            if slider.changed() {
                changed |= set_option_value(scope, &def.cvar, &format_number(val, decimals));
            }
        }
        OptionKind::Text => {
            let desired = (width - 42.0).clamp(150.0, 246.0);
            let baseline_text = baseline.as_deref().unwrap_or("");
            let baseline_shown = display_value(baseline_text, Some(def));
            let text_id = ui.make_persistent_id(("text-option", def.cvar.as_str()));
            let (text, resp) = option_text_edit(
                ui,
                text_id,
                current.as_deref(),
                baseline_word,
                &baseline_shown,
                desired,
            );
            if resp.changed() {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    if baseline_text.trim().is_empty() {
                        changed |= reset_option(scope, &def.cvar);
                    }
                } else if validate_cvar_value(trimmed) {
                    changed |= set_option_value(scope, &def.cvar, trimmed);
                }
            }
        }
        OptionKind::Color => {
            let mut rgb = parse_color(&value).unwrap_or([0, 0, 0]);
            // Right-to-left: hex label on the right, colour swatch on its left.
            ui.label(
                RichText::new(format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]))
                    .font(theme::mono(11.5))
                    .color(TEXT_MUTED),
            );
            let resp = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
            if resp.changed() {
                let formatted = format!("{:02x} {:02x} {:02x}", rgb[0], rgb[1], rgb[2]);
                changed |= set_option_value(scope, &def.cvar, &formatted);
            }
        }
    }

    changed
}

#[derive(Debug, Clone)]
struct ToggleChoice {
    value: String,
    label: String,
}

fn toggle_choices(choices: &[(String, String)]) -> Option<(ToggleChoice, ToggleChoice)> {
    if choices.len() != 2 {
        return None;
    }
    let mut false_choice = None;
    let mut true_choice = None;
    for (value, label) in choices {
        let choice = ToggleChoice {
            value: value.clone(),
            label: label.clone(),
        };
        match value.as_str() {
            "false" => false_choice = Some(choice),
            "true" => true_choice = Some(choice),
            _ => return None,
        }
    }
    Some((false_choice?, true_choice?))
}

fn is_yes_label(label: &str) -> bool {
    matches!(label.trim().to_ascii_lowercase().as_str(), "on" | "yes")
}

/// Put the negative label first and the affirmative label second regardless of
/// whether the underlying cvar stores that meaning as false or true.
fn ordered_toggle_choices(
    false_choice: ToggleChoice,
    true_choice: ToggleChoice,
) -> [ToggleChoice; 2] {
    if is_yes_label(&false_choice.label) && !is_yes_label(&true_choice.label) {
        [true_choice, false_choice]
    } else {
        [false_choice, true_choice]
    }
}

fn toggle_selected(current: &str, choice: &ToggleChoice) -> bool {
    match (parse_bool(current), parse_bool(&choice.value)) {
        (Some(current), Some(choice)) => current == choice,
        _ => current.trim().eq_ignore_ascii_case(&choice.value),
    }
}

fn bool_choices(def: &OptionDef) -> Option<(ToggleChoice, ToggleChoice)> {
    toggle_choices(&def.choices)
}

fn number_range(def: &OptionDef, managed: Option<ManagedField>) -> (f64, f64, f64, u8) {
    let mut min = def.min;
    let mut max = def.max;
    let mut step = if def.step > 0.0 { def.step } else { 1.0 };
    let mut decimals = def.decimals;
    // The quick FPS cap allows 0 = uncapped up to 1000, wider than the menu
    // slider; keep the browser and quick control in the same range.
    if managed == Some(ManagedField::MaxFps) {
        min = min.min(0.0);
        max = max.max(1000.0);
        step = 1.0;
        decimals = 0;
    }
    if max < min {
        std::mem::swap(&mut min, &mut max);
    }
    (min, max, step, decimals)
}

/// Choice labels that collide with WADlock's own baseline/layer words become
/// ambiguous when paired with a baseline (`Default: Default`, `Global: Global`).
/// Keep the UZDoom label but include the real cvar value in parentheses.
fn is_reserved_choice_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "default" | "global" | "config" | "uzdoom default" | "mod default" | "engine default"
    )
}

fn choice_option_label(value: &str, label: &str) -> String {
    let label = label.trim();
    let value = value.trim();
    if is_reserved_choice_label(label) {
        let shown = if value.is_empty() { "(empty)" } else { value };
        format!("{label} ({shown})")
    } else {
        label.to_string()
    }
}

fn choice_label(def: &OptionDef, raw: &str) -> String {
    let raw = raw.trim();
    if let Some((value, label)) = def.choices.iter().find(|(value, _)| value == raw) {
        return choice_option_label(value, label);
    }
    if let Some((value, label)) = def
        .choices
        .iter()
        .find(|(value, _)| catalog::values_equivalent(value, raw))
    {
        return choice_option_label(value, label);
    }
    raw.to_string()
}

/// Fit a baseline prefix and a choice label into the combo column. A longer
/// baseline word (`UZDoom default`) leaves fewer characters for the label so
/// the selected value stays inside the control instead of clipping.
fn baseline_combo_text(baseline_word: &str, choice: &str) -> String {
    let prefix = format!("{baseline_word}  ·  ");
    let room = 40usize.saturating_sub(prefix.chars().count()).max(10);
    format!("{prefix}{}", truncate(choice, room))
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// ── Mod-declared options (CVARINFO / MENUDEF / LANGUAGE) ───────────────────

fn mods_total_count(scope: &OptionsScope) -> usize {
    scope
        .mod_options
        .iter()
        .map(|source| source.options.len())
        .sum()
}

fn mods_changed_count(scope: &OptionsScope) -> usize {
    scope
        .mod_options
        .iter()
        .flat_map(|source| source.options.iter())
        .filter(|def| mod_option_modified(scope, def))
        .count()
}

fn parse_mod_int(raw: &str) -> i64 {
    let raw = raw.trim();
    if let Ok(value) = raw.parse::<i64>() {
        return value;
    }
    if let Ok(value) = raw.parse::<f64>() {
        return value as i64;
    }
    match parse_bool(raw) {
        Some(true) => 1,
        Some(false) => 0,
        None => 0,
    }
}

fn mod_flag_bit(raw: &str, bit: u8) -> bool {
    if bit >= 63 {
        return false;
    }
    (parse_mod_int(raw) & (1i64 << bit)) != 0
}

fn mod_profile_value_info(scope: &OptionsScope, def: &ModOptionDef) -> Option<ProfileValue> {
    let key = def.cvar.to_ascii_lowercase();
    let explicit = scope.edit.overrides.get(&key)?;
    if def.flag_bit.is_none() {
        let baseline = mod_baseline_info(scope, def).0;
        if catalog::values_equivalent(explicit, &baseline) {
            return None;
        }
    }
    let in_game = !scope.is_global && scope.ingame_cvars.contains(&key);
    Some(ProfileValue {
        value: explicit.clone(),
        in_game,
    })
}

/// Reset target without the profile's own value: inherited Global override,
/// else the mod's CVARINFO default.
fn mod_baseline_info(scope: &OptionsScope, def: &ModOptionDef) -> (String, BaselineSource) {
    let key = def.cvar.to_ascii_lowercase();
    if scope.inherit_global
        && let Some(global) = &scope.global
        && let Some(value) = global.overrides.get(&key)
    {
        return (value.clone(), BaselineSource::InheritedGlobal);
    }
    (def.default.clone(), BaselineSource::ModDefault)
}

fn mod_option_baseline_raw(scope: &OptionsScope, def: &ModOptionDef) -> String {
    mod_baseline_info(scope, def).0
}

fn mod_flag_state(scope: &OptionsScope, def: &ModOptionDef) -> (bool, bool, bool) {
    let bit = def.flag_bit.unwrap_or(0);
    let baseline_raw = mod_option_baseline_raw(scope, def);
    let current_raw = mod_profile_value_info(scope, def)
        .map(|v| v.value)
        .unwrap_or_else(|| baseline_raw.clone());
    let current_on = mod_flag_bit(&current_raw, bit);
    let baseline_on = mod_flag_bit(&baseline_raw, bit);
    (current_on, baseline_on, current_on != baseline_on)
}

fn mod_option_modified(scope: &OptionsScope, def: &ModOptionDef) -> bool {
    if def.flag_bit.is_some() {
        mod_flag_state(scope, def).2
    } else {
        mod_profile_value_info(scope, def).is_some()
    }
}

fn mod_choice_label(def: &ModOptionDef, raw: &str) -> String {
    let raw = raw.trim();
    if let Some((value, label)) = def.choices.iter().find(|(value, _)| value == raw) {
        return choice_option_label(value, label);
    }
    if let Some((value, label)) = def
        .choices
        .iter()
        .find(|(value, _)| catalog::values_equivalent(value, raw))
    {
        return choice_option_label(value, label);
    }
    raw.to_string()
}

fn mod_display_value(def: &ModOptionDef, raw: &str) -> String {
    if raw.is_empty() {
        return "(empty)".to_string();
    }
    match def.kind {
        OptionKind::Enum => mod_choice_label(def, raw),
        OptionKind::Text => format!("\"{raw}\""),
        _ => raw.to_string(),
    }
}

fn mod_baseline_note(
    scope: &OptionsScope,
    def: &ModOptionDef,
    baseline_raw: &str,
    source: BaselineSource,
) -> String {
    let shown = mod_display_value(def, baseline_raw);
    format!(
        "{}: {}",
        baseline_label(scope, source),
        truncate(&shown, 34)
    )
}

fn mod_option_matches(def: &ModOptionDef, mod_name: &str, query: &str) -> bool {
    let hay = format!(
        "{} {} {} {} {}",
        mod_name, def.label, def.cvar, def.desc, def.group
    )
    .to_lowercase();
    if hay.contains(query) {
        return true;
    }
    def.choices
        .iter()
        .any(|(value, label)| label.to_lowercase().contains(query) || value.to_lowercase() == query)
}

fn set_mod_option_value(scope: &mut OptionsScope, def: &ModOptionDef, value: &str) -> bool {
    if def.flag_bit.is_some() {
        return false;
    }
    let new_value = value.trim();
    if !validate_cvar_value(new_value) {
        return false;
    }
    let key = def.cvar.to_ascii_lowercase();
    let before = mod_profile_value_info(scope, def);
    let baseline = mod_option_baseline_raw(scope, def);
    if catalog::values_equivalent(new_value, &baseline) {
        scope.edit.overrides.remove(&key);
        if !scope.is_global {
            clear_saved_profile_cvar(scope, &key);
        }
        clear_ingame_marker(scope, &key);
    } else {
        scope
            .edit
            .overrides
            .insert(key.clone(), new_value.to_string());
        clear_ingame_marker(scope, &key);
    }
    let after = mod_profile_value_info(scope, def);
    before != after
}

fn set_mod_flag_value(scope: &mut OptionsScope, def: &ModOptionDef, on: bool) -> bool {
    let Some(bit) = def.flag_bit else {
        return false;
    };
    if bit >= 63 {
        return false;
    }
    let key = def.cvar.to_ascii_lowercase();
    let baseline_raw = mod_option_baseline_raw(scope, def);
    let before_info = mod_profile_value_info(scope, def);
    let current_raw = before_info
        .as_ref()
        .map(|v| v.value.clone())
        .unwrap_or_else(|| baseline_raw.clone());
    let mask = 1i64 << bit;
    let mut number = parse_mod_int(&current_raw);
    if on {
        number |= mask;
    } else {
        number &= !mask;
    }
    let baseline_number = parse_mod_int(&baseline_raw);
    if number == baseline_number {
        scope.edit.overrides.remove(&key);
        if !scope.is_global {
            clear_saved_profile_cvar(scope, &key);
        }
        clear_ingame_marker(scope, &key);
    } else {
        scope.edit.overrides.insert(key.clone(), number.to_string());
        clear_ingame_marker(scope, &key);
    }
    let after = mod_profile_value_info(scope, def);
    before_info != after
}

fn reset_mod_option(scope: &mut OptionsScope, def: &ModOptionDef) -> bool {
    if def.flag_bit.is_some() {
        let (_, baseline_on, modified) = mod_flag_state(scope, def);
        if !modified {
            return false;
        }
        return set_mod_flag_value(scope, def, baseline_on);
    }
    let key = def.cvar.to_ascii_lowercase();
    let mut changed = scope.edit.overrides.remove(&key).is_some();
    if !scope.is_global {
        changed |= clear_saved_profile_cvar(scope, &key);
    }
    clear_ingame_marker(scope, &key);
    changed
}

fn mods_content(ui: &mut Ui, scope: &mut OptionsScope, opt_ui: &mut OptionsUiState) -> bool {
    let mut changed = false;
    content_breadcrumb(ui, scope, opt_ui);
    let total = mods_total_count(scope);
    let changed_count = mods_changed_count(scope);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Mod options")
                    .font(theme::display(24.0))
                    .color(TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let summary = if scope.mod_options_loading {
                    "Scanning enabled mods…".to_string()
                } else {
                    format!("{} changed  ·  {} options", changed_count, total)
                };
                ui.label(
                    RichText::new(summary)
                        .font(theme::medium(12.5))
                        .color(if changed_count > 0 { HIGHLIGHT } else { TEXT_FAINT }),
                );
            });
        });
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(
                    "Custom options declared by the enabled WADs and mods in this profile. WADlock reads CVARINFO (names, types, defaults), MENUDEF (labels, choices, sliders, flag toggles and menu pages) and LANGUAGE (text/tooltips) inside enabled PK3/ZIP and WAD files automatically, so these options are available before UZDoom has ever saved them to its config. Edits are passed at launch as +cvar value overrides; values saved by UZDoom in-game appear as In-game profile values, and Reset clears the saved game-section entry too. Mod files are never modified.",
                )
                .font(theme::body(13.0))
                .color(TEXT_MUTED),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    if scope.mod_options_loading {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
                    Icon::Options,
                    ACCENT_HOVER,
                );
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Looking for custom options in enabled mods…")
                            .font(theme::semibold(15.0))
                            .color(TEXT),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(
                                "Inspecting mod archives in the background. Options appear here as soon as the scan finishes.",
                            )
                            .font(theme::body(12.5))
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
            });
            ui.add_space(8.0);
            widgets::progress_bar(ui, None, ui.available_width(), 4.0);
        });
        return false;
    }

    if scope.mod_options.is_empty() || total == 0 {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("No custom mod options found")
                    .font(theme::semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "None of this profile's enabled mods declare CVARINFO/MENUDEF options yet. PK7 archives cannot be inspected; regular PK3/ZIP and WAD mods are checked automatically whenever this profile opens or its load order changes.",
                    )
                    .font(theme::body(13.0))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
        return false;
    }

    let sources = scope.mod_options.clone();
    let mut any_visible = false;
    for source in sources.iter() {
        let visible: Vec<&ModOptionDef> = source
            .options
            .iter()
            .filter(|def| !opt_ui.modified_only || mod_option_modified(scope, def))
            .collect();
        if visible.is_empty() {
            continue;
        }
        any_visible = true;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(&source.mod_name)
                    .font(theme::display(19.0))
                    .color(TEXT),
            );
            pill(
                ui,
                &format!(
                    "{} option{}",
                    source.options.len(),
                    if source.options.len() == 1 { "" } else { "s" }
                ),
                TEXT_MUTED,
                alpha(TEXT, 16),
            )
            .on_hover_text(pretty_path(&source.mod_path));
        });
        ui.add_space(6.0);

        let mut groups: Vec<(&str, Vec<&ModOptionDef>)> = Vec::new();
        for def in visible {
            match groups.last_mut() {
                Some((name, members)) if *name == def.group.as_str() => members.push(def),
                _ => groups.push((def.group.as_str(), vec![def])),
            }
        }
        for (group, members) in groups {
            ui.label(
                RichText::new(group.to_uppercase())
                    .font(theme::semibold(11.5))
                    .color(HIGHLIGHT),
            );
            ui.add_space(4.0);
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (index, def) in members.iter().enumerate() {
                    if index > 0 {
                        row_divider(ui);
                    }
                    changed |= mod_option_row(ui, scope, def);
                }
            });
            ui.add_space(12.0);
        }
    }

    if !any_visible && opt_ui.modified_only {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new("No changed mod options yet")
                        .font(theme::semibold(16.0))
                        .color(TEXT),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Toggle any mod option or turn off Changed only to browse them all.",
                    )
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
                );
                ui.add_space(10.0);
                if ui.add(Btn::new("Show all mod options").small()).clicked() {
                    opt_ui.modified_only = false;
                }
                ui.add_space(12.0);
            });
        });
    }
    changed
}

fn render_mod_search_results(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    matches: &[(String, ModOptionDef)],
) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < matches.len() {
        let (mod_name, group) = (&matches[index].0, matches[index].1.group.as_str());
        let mut members: Vec<&ModOptionDef> = Vec::new();
        while index < matches.len()
            && matches[index].0 == *mod_name
            && matches[index].1.group == group
        {
            members.push(&matches[index].1);
            index += 1;
        }
        ui.label(
            RichText::new(format!("{}  ·  {}", mod_name, group.to_uppercase()))
                .font(theme::semibold(11.5))
                .color(TEXT_FAINT),
        );
        ui.add_space(4.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, def) in members.iter().enumerate() {
                if i > 0 {
                    row_divider(ui);
                }
                changed |= mod_option_row(ui, scope, def);
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn mod_option_row(ui: &mut Ui, scope: &mut OptionsScope, def: &ModOptionDef) -> bool {
    ui.push_id(("mod-option-row", def.cvar.as_str(), def.flag_bit), |ui| {
        mod_option_row_impl(ui, scope, def)
    })
    .inner
}

fn mod_option_row_impl(ui: &mut Ui, scope: &mut OptionsScope, def: &ModOptionDef) -> bool {
    let modified = mod_option_modified(scope, def);
    let value_info = mod_profile_value_info(scope, def);
    let in_game = value_info.as_ref().is_some_and(|v| v.in_game);
    let (baseline_raw, baseline_source) = mod_baseline_info(scope, def);
    let baseline_word = baseline_label(scope, baseline_source);
    let info_line = if let Some(bit) = def.flag_bit {
        let (_, baseline_on, _) = mod_flag_state(scope, def);
        format!(
            "{}  ·  bit {}  ·  {}: {}",
            def.cvar,
            bit,
            baseline_word,
            if baseline_on { "On" } else { "Off" }
        )
    } else {
        format!(
            "{}  ·  {}",
            def.cvar,
            mod_baseline_note(scope, def, &baseline_raw, baseline_source)
        )
    };
    let pill_label = if in_game {
        "In-game"
    } else if !scope.is_global && scope.inherit_global {
        "Profile override"
    } else {
        "Override"
    };
    let desc = def.desc.trim().to_string();
    let control_w = scope_control_width(scope);
    let avail = ui.available_width();
    let stacked = avail < 610.0;
    let mut changed = false;

    if stacked {
        mod_option_text_block(ui, def, modified, pill_label, &desc, &info_line);
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed |= mod_control_and_reset(ui, scope, def, control_w);
        });
    } else {
        let text_w = (avail - control_w - 18.0).max(180.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(text_w);
                mod_option_text_block(ui, def, modified, pill_label, &desc, &info_line);
            });
            ui.allocate_ui_with_layout(vec2(control_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(control_w);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    changed |= mod_control_and_reset(ui, scope, def, control_w);
                });
            });
        });
    }
    changed
}

fn mod_option_text_block(
    ui: &mut Ui,
    def: &ModOptionDef,
    modified: bool,
    pill_label: &str,
    desc: &str,
    info_line: &str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add(
            Label::new(
                RichText::new(truncate(&def.label, 58))
                    .font(theme::semibold(14.5))
                    .color(TEXT),
            )
            .wrap(),
        );
        if modified {
            pill(ui, pill_label, ACCENT_HOVER, alpha(ACCENT, 36));
        }
    });
    ui.add_space(1.0);
    if !desc.is_empty() {
        ui.add(
            Label::new(
                RichText::new(desc)
                    .font(theme::body(12.5))
                    .color(TEXT_MUTED),
            )
            .wrap(),
        );
    }
    ui.add(
        Label::new(
            RichText::new(info_line)
                .font(theme::mono(11.5))
                .color(TEXT_FAINT),
        )
        .wrap(),
    );
}

fn mod_control_and_reset(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &ModOptionDef,
    width: f32,
) -> bool {
    let mut changed = false;
    // Right-to-left column: reset button first (far right).
    if mod_option_modified(scope, def) {
        let reset_tip = if let Some(bit) = def.flag_bit {
            let (_, baseline_on, _) = mod_flag_state(scope, def);
            let (_, source) = mod_baseline_info(scope, def);
            format!(
                "Reset bit {} to {}: {}",
                bit,
                baseline_label(scope, source),
                if baseline_on { "On" } else { "Off" }
            )
        } else {
            let (baseline, source) = mod_baseline_info(scope, def);
            format!(
                "Reset to {}",
                mod_baseline_note(scope, def, &baseline, source)
            )
        };
        if reset_button(ui, scope, &reset_tip) {
            changed |= reset_mod_option(scope, def);
        }
    }
    if def.flag_bit.is_some() {
        let (current_on, _, _) = mod_flag_state(scope, def);
        // Right-to-left: On added first (right), then Off (left).
        if ui
            .add(Btn::new("On").small().height(30.0).kind(if current_on {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            }))
            .clicked()
        {
            changed |= set_mod_flag_value(scope, def, true);
        }
        if ui
            .add(Btn::new("Off").small().height(30.0).kind(if !current_on {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            }))
            .clicked()
        {
            changed |= set_mod_flag_value(scope, def, false);
        }
    } else {
        let (baseline, source) = mod_baseline_info(scope, def);
        let current = mod_profile_value_info(scope, def).map(|v| v.value);
        changed |= mod_value_control(
            ui,
            scope,
            def,
            current.as_deref(),
            &baseline,
            baseline_label(scope, source),
            width,
        );
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn mod_value_control(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &ModOptionDef,
    current: Option<&str>,
    baseline: &str,
    baseline_word: &str,
    width: f32,
) -> bool {
    let mut changed = false;
    let value = current.unwrap_or(baseline).to_string();
    match def.kind {
        OptionKind::Enum => {
            if let Some((false_choice, true_choice)) = toggle_choices(&def.choices) {
                for choice in ordered_toggle_choices(false_choice, true_choice)
                    .into_iter()
                    .rev()
                {
                    let selected = toggle_selected(&value, &choice);
                    if ui
                        .add(
                            Btn::new(&choice.label)
                                .small()
                                .height(30.0)
                                .kind(if selected {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Secondary
                                }),
                        )
                        .clicked()
                    {
                        changed |= set_mod_option_value(scope, def, &choice.value);
                    }
                }
            } else {
                let combo_w = (width - 42.0).clamp(170.0, 250.0);
                let selected_text = match current {
                    Some(v) => truncate(&mod_choice_label(def, v), 38),
                    None => baseline_combo_text(baseline_word, &mod_choice_label(def, baseline)),
                };
                ComboBox::from_id_salt(("mod-enum", def.cvar.as_str(), def.flag_bit))
                    .selected_text(
                        RichText::new(selected_text)
                            .font(theme::medium(13.0))
                            .color(if current.is_some() { TEXT } else { TEXT_MUTED }),
                    )
                    .width(combo_w)
                    .show_ui(ui, |ui| {
                        let reset_label =
                            baseline_combo_text(baseline_word, &mod_choice_label(def, baseline));
                        if ui
                            .selectable_label(
                                current.is_none(),
                                RichText::new(reset_label).font(theme::body(13.0)),
                            )
                            .clicked()
                        {
                            changed |= reset_mod_option(scope, def);
                        }
                        ui.separator();
                        for (choice_value, label) in &def.choices {
                            let selected = current
                                .is_some_and(|v| catalog::values_equivalent(v, choice_value));
                            let display_label = choice_option_label(choice_value, label);
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(truncate(&display_label, 46))
                                        .font(theme::body(13.0)),
                                )
                                .clicked()
                                && !selected
                            {
                                changed |= set_mod_option_value(scope, def, choice_value);
                            }
                        }
                    });
            }
        }
        OptionKind::Number => {
            let step = if def.step > 0.0 { def.step } else { 1.0 };
            let mut min = def.min.min(def.max);
            let mut max = def.max.max(def.min);
            let mut val = value
                .parse::<f64>()
                .unwrap_or_else(|_| baseline.parse::<f64>().unwrap_or(min));
            if val < min {
                min = val;
            }
            if val > max {
                max = val;
            }
            if max <= min {
                max = min + 1.0;
            }
            let speed = if max - min > 1000.0 {
                10.0
            } else if def.decimals == 0 {
                step.max(1.0)
            } else {
                step.max(0.01)
            };
            let slider_w = (width - 132.0).clamp(64.0, 130.0);
            ui.spacing_mut().slider_width = slider_w;
            let text_decimals = numeric_text_decimals(def.decimals);
            if ui
                .add(
                    DragValue::new(&mut val)
                        .range(min..=max)
                        .speed(speed)
                        .max_decimals(text_decimals as usize),
                )
                .changed()
            {
                changed |= set_mod_option_value(scope, def, &format_number(val, text_decimals));
            }
            if ui
                .add(
                    Slider::new(&mut val, min..=max)
                        .show_value(false)
                        // Typed values can be finer than the slider step;
                        // clamping here would round them before display.
                        .clamping(egui::SliderClamping::Edits)
                        .step_by(step.max(1e-6)),
                )
                .changed()
            {
                changed |= set_mod_option_value(scope, def, &format_number(val, def.decimals));
            }
        }
        OptionKind::Text => {
            let desired = (width - 42.0).clamp(150.0, 246.0);
            let text_id =
                ui.make_persistent_id(("mod-text-option", def.cvar.as_str(), def.flag_bit));
            let baseline_shown = mod_display_value(def, baseline);
            let (text, resp) = option_text_edit(
                ui,
                text_id,
                current,
                baseline_word,
                &baseline_shown,
                desired,
            );
            if resp.changed() {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    if baseline.trim().is_empty() {
                        changed |= reset_mod_option(scope, def);
                    }
                } else if validate_cvar_value(trimmed) {
                    changed |= set_mod_option_value(scope, def, trimmed);
                }
            }
        }
        OptionKind::Color => {
            let mut rgb = parse_color(&value).unwrap_or([0, 0, 0]);
            ui.label(
                RichText::new(format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]))
                    .font(theme::mono(11.5))
                    .color(TEXT_MUTED),
            );
            let resp = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
            if resp.changed() {
                let formatted = format!("{:02x} {:02x} {:02x}", rgb[0], rgb[1], rgb[2]);
                changed |= set_mod_option_value(scope, def, &formatted);
            }
        }
    }
    changed
}

// ── WAD, game, mod and custom options ───────────────────────────────────────

fn custom_overrides(scope: &OptionsScope) -> Vec<(String, String)> {
    let cat = catalog::catalog();
    let dynamic: HashSet<&str> = scope.wad_cvars.iter().map(|w| w.cvar.as_str()).collect();
    scope
        .edit
        .overrides
        .iter()
        .filter(|(key, _)| !cat.has_cvar(key) && !dynamic.contains(key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn wad_total_count(scope: &OptionsScope) -> usize {
    scope.wad_cvars.len() + custom_overrides(scope).len()
}

fn wad_option_modified(scope: &OptionsScope, cvar: &WadCvar) -> bool {
    if scope.is_global {
        return scope.edit.overrides.contains_key(&cvar.cvar);
    }
    if let Some(def) = catalog::catalog().option(&cvar.cvar) {
        return profile_value_info(
            scope,
            &cvar.cvar,
            Some(def),
            catalog::managed_field(&cvar.cvar),
        )
        .is_some();
    }
    if scope.inherit_global
        && let Some(global) = &scope.global
        && let Some(global_value) = global.overrides.get(&cvar.cvar)
    {
        return scope.edit.overrides.contains_key(&cvar.cvar)
            || !catalog::values_equivalent(&cvar.value, global_value);
    }
    scope.edit.overrides.contains_key(&cvar.cvar)
}

fn wad_changed_count(scope: &OptionsScope) -> usize {
    let cat = catalog::catalog();
    let dynamic_changed = scope
        .wad_cvars
        .iter()
        .filter(|w| wad_option_modified(scope, w))
        .count();
    let extra_custom = scope
        .edit
        .overrides
        .keys()
        .filter(|key| !cat.has_cvar(key) && !scope.wad_cvars.iter().any(|w| w.cvar == **key))
        .count();
    dynamic_changed + extra_custom
}

fn wad_content(ui: &mut Ui, scope: &mut OptionsScope, opt_ui: &mut OptionsUiState) -> bool {
    let mut changed = false;
    content_breadcrumb(ui, scope, opt_ui);
    let cat = catalog::catalog();
    let dynamic_keys: HashSet<&str> = scope.wad_cvars.iter().map(|w| w.cvar.as_str()).collect();
    let dynamic_changed = scope
        .wad_cvars
        .iter()
        .filter(|w| wad_option_modified(scope, w))
        .count();
    let custom_changed = scope
        .edit
        .overrides
        .keys()
        .filter(|key| !cat.has_cvar(key) && !dynamic_keys.contains(key.as_str()))
        .count();

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("WAD, game & mod options")
                    .font(theme::display(24.0))
                    .color(TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} {}  ·  {} discovered {}  ·  {} custom",
                        dynamic_changed + custom_changed,
                        if dynamic_changed + custom_changed == 1 {
                            "override"
                        } else {
                            "overrides"
                        },
                        scope.wad_cvars.len(),
                        if scope.wad_cvars.len() == 1 {
                            "option"
                        } else {
                            "options"
                        },
                        custom_changed
                    ))
                    .font(theme::medium(12.5))
                    .color(if dynamic_changed + custom_changed > 0 {
                        HIGHLIGHT
                    } else {
                        TEXT_FAINT
                    }),
                );
            });
        });
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(
                    "Each launch materializes a per-profile runtime UZDoom config from the bundled vanilla baseline + Global defaults + profile settings. UZDoom saves per-game, per-WAD and per-mod values in game sections like [Doom.Player], [Doom.Player.Mod] and [Doom.ConsoleVariables]. In-game changes are diffed after UZDoom saves and become In-game profile values that override Global. Resetting removes the profile value and clears that cvar from the runtime config so the Global/vanilla baseline applies again.",
                )
                .font(theme::body(12.5))
                .color(TEXT_MUTED),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        ui.add(
            Label::new(
                RichText::new(format!(
                    "Reading {}: {}",
                    scope.config_name,
                    pretty_path(&scope.config_path)
                ))
                .font(theme::mono(11.5))
                .color(TEXT_FAINT),
            )
            .wrap(),
        );
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(
                    "The per-profile runtime config is created on first launch from the bundled vanilla baseline; mod cvars and saved values then appear here automatically and sync back into the profile after UZDoom saves.",
                )
                .font(theme::body(12.0))
                .color(TEXT_FAINT),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    let filtered_wad: Vec<WadCvar> = scope
        .wad_cvars
        .iter()
        .filter(|w| !opt_ui.modified_only || wad_option_modified(scope, w))
        .cloned()
        .collect();
    if !filtered_wad.is_empty() {
        changed |= render_wad_option_list(ui, scope, &filtered_wad);
    } else if scope.wad_cvars.is_empty() {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("No game or mod sections found yet")
                    .font(theme::semibold(15.5))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Once UZDoom has saved options for a game or mod in the config above, they will be listed here grouped by section. You can still add any cvar manually below.",
                    )
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
                )
                .wrap(),
            );
        });
        ui.add_space(12.0);
    } else if opt_ui.modified_only && custom_changed == 0 {
        empty_changed_card(ui, opt_ui, "config section");
    }

    changed |= custom_overrides_card(ui, scope, opt_ui);
    changed
}

fn render_wad_option_list(ui: &mut Ui, scope: &mut OptionsScope, wad_cvars: &[WadCvar]) -> bool {
    let mut changed = false;
    // Group consecutive entries by their ini section.
    let mut groups: Vec<(&str, &str, Vec<&WadCvar>)> = Vec::new();
    for cvar in wad_cvars {
        match groups.last_mut() {
            Some((section, _, members)) if *section == cvar.section => members.push(cvar),
            _ => groups.push((&cvar.section, cvar.section_label, vec![cvar])),
        }
    }
    for (section, label, members) in groups {
        ui.label(
            RichText::new(format!("{}  ·  [{}]", label.to_uppercase(), section))
                .font(theme::semibold(11.5))
                .color(TEXT_FAINT),
        );
        ui.add_space(4.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (j, cvar) in members.iter().enumerate() {
                if j > 0 {
                    row_divider(ui);
                }
                changed |= wad_option_row(ui, scope, cvar);
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn wad_option_row(ui: &mut Ui, scope: &mut OptionsScope, cvar: &WadCvar) -> bool {
    ui.push_id(("wad-row", cvar.cvar.as_str()), |ui| {
        let mut changed = false;
        let def = if scope.is_global {
            None
        } else {
            catalog::catalog().option(&cvar.cvar)
        };
        let managed = catalog::managed_field(&cvar.cvar);
        let inherited = if !scope.is_global && scope.inherit_global {
            scope
                .global
                .as_ref()
                .and_then(|g| g.overrides.get(&cvar.cvar).cloned())
        } else {
            None
        };
        let has_known_baseline = def.is_some() || inherited.is_some();
        let (baseline, baseline_source, baseline_note) = if let Some(def) = def {
            let (baseline_opt, source) = baseline_info(scope, &cvar.cvar, Some(def), None);
            let label = baseline_label(scope, source);
            let note = format!(
                "{}  ·  [{}]",
                format_reset_note(label, Some(def), &baseline_opt),
                cvar.section
            );
            (baseline_opt.unwrap_or_default(), source, note)
        } else if let Some(global_value) = &inherited {
            let note = format!(
                "{}: {}  ·  global override  ·  [{}]",
                baseline_label(scope, BaselineSource::InheritedGlobal),
                truncate(global_value, 28),
                cvar.section
            );
            (global_value.clone(), BaselineSource::InheritedGlobal, note)
        } else {
            let note = format!(
                "{}: {}  ·  saved in [{}]",
                baseline_label(scope, BaselineSource::SavedConfig),
                truncate(&cvar.value, 28),
                cvar.section
            );
            (cvar.value.clone(), BaselineSource::SavedConfig, note)
        };
        let _ = baseline_source;
        let value_info = if let Some(def) = def {
            profile_value_info(scope, &cvar.cvar, Some(def), managed)
        } else if has_known_baseline {
            if let Some(explicit) = scope.edit.overrides.get(&cvar.cvar).cloned() {
                Some(ProfileValue {
                    value: explicit,
                    in_game: false,
                })
            } else if !catalog::values_equivalent(&cvar.value, &baseline) {
                Some(ProfileValue {
                    value: cvar.value.clone(),
                    in_game: true,
                })
            } else {
                None
            }
        } else {
            scope
                .edit
                .overrides
                .get(&cvar.cvar)
                .cloned()
                .map(|value| ProfileValue {
                    value,
                    in_game: false,
                })
        };
        let modified = value_info.is_some();
        let in_game = value_info.as_ref().is_some_and(|v| v.in_game);
        let current = value_info
            .as_ref()
            .map(|v| v.value.clone())
            .unwrap_or_else(|| baseline.clone());
        let control_w = scope_control_width(scope);
        let avail = ui.available_width();
        let stacked = avail < 610.0;
        let override_pill = if in_game {
            "In-game"
        } else if !scope.is_global && scope.inherit_global {
            "Profile override"
        } else {
            "Override"
        };
        let text_block = |ui: &mut Ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add(
                    Label::new(
                        RichText::new(&cvar.cvar)
                            .font(theme::semibold(14.0))
                            .color(TEXT),
                    )
                    .wrap(),
                );
                if modified {
                    pill(ui, override_pill, ACCENT_HOVER, alpha(ACCENT, 36));
                }
            });
            ui.add(
                Label::new(
                    RichText::new(format!("{}  ·  {}", cvar.section_label, baseline_note))
                        .font(theme::mono(11.5))
                        .color(TEXT_FAINT),
                )
                .wrap(),
            );
        };
        let baseline_for_edit = baseline.clone();
        let mut control_block = |ui: &mut Ui| {
            if modified {
                let tooltip = format!("Reset to {}", baseline_note);
                if reset_button(ui, scope, &tooltip) {
                    if has_known_baseline {
                        changed |= reset_option(scope, &cvar.cvar);
                    } else {
                        changed |= scope.edit.overrides.remove(&cvar.cvar).is_some();
                    }
                }
            }
            let mut text = current.clone();
            let desired = (control_w - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
                    .align(egui::Align2::LEFT_CENTER)
                    .hint_text(RichText::new("value").color(TEXT_FAINT))
                    .font(theme::mono(12.5))
                    .desired_width(desired)
                    .margin(Margin::symmetric(8, 6)),
            );
            if resp.changed() {
                let new_value = text.trim();
                if validate_cvar_value(new_value) {
                    if has_known_baseline {
                        changed |= set_option_value(scope, &cvar.cvar, new_value);
                    } else {
                        let key = cvar.cvar.clone();
                        if catalog::values_equivalent(&baseline_for_edit, new_value) {
                            changed |= scope.edit.overrides.remove(&key).is_some();
                        } else {
                            let previous = scope.edit.overrides.insert(key, new_value.to_string());
                            changed |= previous.as_deref() != Some(new_value);
                        }
                    }
                }
            }
        };
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| control_block(ui));
        } else {
            let text_w = (avail - control_w - 18.0).max(180.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(text_w);
                    text_block(ui);
                });
                ui.allocate_ui_with_layout(
                    vec2(control_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(control_w);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            control_block(ui);
                        });
                    },
                );
            });
        }
        changed
    })
    .inner
}

fn custom_overrides_card(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
) -> bool {
    let mut changed = false;
    let overrides = custom_overrides(scope);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Custom launch overrides")
                .font(theme::display(21.0))
                .color(TEXT),
        );
        ui.add_space(1.0);
        ui.add(
            Label::new(
                RichText::new(
                    "Any other cvar can be passed to UZDoom at launch as +name value. Names use letters, digits, underscores and dots. Values must be a single non-empty line and cannot start with '+'. Useful for mod cvars not yet saved in the config or recent engine options that are not in UZDoom's menus.",
                )
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
            )
            .wrap(),
        );
        ui.add_space(8.0);

        if overrides.is_empty() {
            ui.label(
                RichText::new("No custom overrides in this scope.")
                    .font(theme::body(13.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(6.0);
        } else {
            for (index, (key, value)) in overrides.iter().enumerate() {
                if index > 0 {
                    row_divider(ui);
                }
                changed |= custom_override_row(ui, scope, key, value);
            }
            ui.add_space(8.0);
        }

        ui.add_space(2.0);
        ui.label(
            RichText::new("ADD A CUSTOM CVAR")
                .font(theme::semibold(11.0))
                .color(TEXT_FAINT),
        );
        ui.add_space(3.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add(
                TextEdit::singleline(&mut opt_ui.custom_name)
                .align(egui::Align2::LEFT_CENTER)
                    .hint_text("cvar_name")
                    .font(theme::mono(12.5))
                    .desired_width(170.0)
                    .margin(Margin::symmetric(8, 6)),
            );
            ui.add(
                TextEdit::singleline(&mut opt_ui.custom_value)
                .align(egui::Align2::LEFT_CENTER)
                    .hint_text("value")
                    .font(theme::mono(12.5))
                    .desired_width(130.0)
                    .margin(Margin::symmetric(8, 6)),
            );
            if ui
                .add(Btn::new("Add override").small().icon(Icon::Plus))
                .clicked()
            {
                let name = opt_ui.custom_name.trim().to_ascii_lowercase();
                let value = opt_ui.custom_value.trim().to_string();
                let cat = catalog::catalog();
                let dynamic = scope.wad_cvars.iter().any(|w| w.cvar == name);
                let error = if name.is_empty() || !validate_cvar_name(&name) {
                    Some(
                        "Enter a cvar name using letters, digits, '_' and '.' (for example pb_setting).".to_string(),
                    )
                } else if !validate_cvar_value(&value) {
                    Some(
                        "Enter a single non-empty value that does not start with '+'.".to_string(),
                    )
                } else if cat.has_cvar(&name) {
                    Some(format!(
                        "'{name}' is a standard UZDoom option. Edit it in its category instead of adding it as a custom cvar."
                    ))
                } else if dynamic {
                    Some(format!(
                        "'{name}' is already listed under the WAD, game and mod options above."
                    ))
                } else if scope.edit.overrides.contains_key(&name) {
                    Some(format!(
                        "'{name}' already has a custom override. Edit it in the list above."
                    ))
                } else {
                    None
                };
                if let Some(error) = error {
                    opt_ui.custom_error = Some(error);
                } else {
                    scope.edit.overrides.insert(name, value);
                    opt_ui.custom_name.clear();
                    opt_ui.custom_value.clear();
                    opt_ui.custom_error = None;
                    changed = true;
                }
            }
        });
        if let Some(error) = &opt_ui.custom_error {
            ui.add_space(4.0);
            ui.label(
                RichText::new(error)
                    .font(theme::body(12.0))
                    .color(WARNING),
            );
        }
        ui.add_space(4.0);
        ui.add(
            Label::new(
                RichText::new(
                    "Custom cvars are layered into this profile's materialized config and launch arguments. In-game changes are captured as profile values after UZDoom saves its runtime config.",
                )
                .font(theme::body(11.5))
                .color(TEXT_FAINT),
            )
            .wrap(),
        );
    });
    ui.add_space(12.0);
    changed
}

fn custom_override_row(ui: &mut Ui, scope: &mut OptionsScope, key: &str, value: &str) -> bool {
    ui.push_id(("custom-row", key), |ui| {
        let mut changed = false;
        let avail = ui.available_width();
        let stacked = avail < 610.0;
        let control_w: f32 = 304.0;
        let mut text = value.to_string();
        let text_block = |ui: &mut Ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(key).font(theme::mono(13.5)).color(TEXT));
                pill(ui, "Override", ACCENT_HOVER, alpha(ACCENT, 36));
            });
            ui.label(
                RichText::new("Custom launch override  ·  +name value")
                    .font(theme::mono(11.5))
                    .color(TEXT_FAINT),
            );
        };
        let mut control_block = |ui: &mut Ui| {
            if ui
                .add(IconBtn::ghost(Icon::Trash).size(28.0))
                .on_hover_text("Remove this custom override")
                .clicked()
            {
                scope.edit.overrides.remove(key);
                changed = true;
            }
            let desired = (control_w - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
                    .align(egui::Align2::LEFT_CENTER)
                    .hint_text(RichText::new("value").color(TEXT_FAINT))
                    .font(theme::mono(12.5))
                    .desired_width(desired)
                    .margin(Margin::symmetric(8, 6)),
            );
            if resp.changed() && validate_cvar_value(text.trim()) {
                let new_value = text.trim().to_string();
                if new_value != value {
                    scope.edit.overrides.insert(key.to_string(), new_value);
                    changed = true;
                }
            }
        };
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| control_block(ui));
        } else {
            let text_w = (avail - control_w - 18.0).max(180.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(text_w);
                    text_block(ui);
                });
                ui.allocate_ui_with_layout(
                    vec2(control_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(control_w);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            control_block(ui);
                        });
                    },
                );
            });
        }
        changed
    })
    .inner
}

// ── Settings/cvar value helpers ─────────────────────────────────────────────

fn bool_text(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn format_float(value: f32) -> String {
    let s = format!("{value:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sliders snap to the declared step, while the numeric text field beside
/// them always accepts finer precision (up to six decimals for non-integer
/// options). Integer options stay integer-only.
fn numeric_text_decimals(slider_decimals: u8) -> u8 {
    if slider_decimals == 0 { 0 } else { 6 }
}

fn format_number(value: f64, decimals: u8) -> String {
    if decimals == 0 {
        format!("{:.0}", value.round())
    } else {
        let s = format!("{:.*}", decimals as usize, value);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed.is_empty() || trimmed == "-" || trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

fn parse_color(value: &str) -> Option<[u8; 3]> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() == 3 {
        let r = u8::from_str_radix(parts[0], 16).ok()?;
        let g = u8::from_str_radix(parts[1], 16).ok()?;
        let b = u8::from_str_radix(parts[2], 16).ok()?;
        return Some([r, g, b]);
    }
    None
}

/// Value stored in the dedicated managed field for an option.
fn managed_get(settings: &GameSettings, field: ManagedField) -> Option<String> {
    match field {
        ManagedField::Fullscreen => settings.fullscreen.map(bool_text).map(str::to_string),
        ManagedField::ResolutionWidth => settings.width.map(|v| v.to_string()),
        ManagedField::ResolutionHeight => settings.height.map(|v| v.to_string()),
        ManagedField::Vsync => settings.vsync.map(bool_text).map(str::to_string),
        ManagedField::MaxFps => settings.max_fps.map(|v| v.to_string()),
        ManagedField::TextureFilter => settings.texture_filter.map(|v| v.to_string()),
        ManagedField::MusicVolume => settings.music_volume.map(format_float),
        ManagedField::SfxVolume => settings.sfx_volume.map(format_float),
        ManagedField::AlwaysRun => settings.always_run.map(bool_text).map(str::to_string),
        ManagedField::DynamicLights => settings.dynamic_lights.map(bool_text).map(str::to_string),
        ManagedField::Crosshair => {
            if let Some(value) = settings.overrides.get("crosshair") {
                Some(value.clone())
            } else {
                settings
                    .crosshair
                    .map(|on| if on { "1".to_string() } else { "0".to_string() })
            }
        }
    }
}

/// Effective value of a cvar in `settings` alone, honouring launch order:
/// generic overrides win over curated managed fields.
fn effective_in_settings(
    settings: &GameSettings,
    cvar: &str,
    managed: Option<ManagedField>,
) -> Option<String> {
    let key = cvar.to_ascii_lowercase();
    if let Some(value) = settings.overrides.get(&key) {
        return Some(value.clone());
    }
    if let Some(field) = managed {
        return managed_get(settings, field);
    }
    if matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y")
        && let Some(value) = settings.mouse_sensitivity
    {
        return Some(format_float(value));
    }
    None
}

/// Value shown in the control: override if present, otherwise the managed
/// field, otherwise the scope's baseline.
#[cfg(test)]
fn current_value(
    settings: &GameSettings,
    cvar: &str,
    managed: Option<ManagedField>,
) -> Option<String> {
    effective_in_settings(settings, cvar, managed)
}

/// Whether the option is overridden in this scope (explicit quick setting or
/// generic override).
#[cfg(test)]
fn row_modified(settings: &GameSettings, cvar: &str, managed: Option<ManagedField>) -> bool {
    let key = cvar.to_ascii_lowercase();
    if settings.overrides.contains_key(&key) {
        return true;
    }
    match managed {
        None => false,
        Some(ManagedField::ResolutionWidth | ManagedField::ResolutionHeight) => {
            settings.width.is_some() || settings.height.is_some()
        }
        Some(ManagedField::Crosshair) => settings.crosshair.is_some(),
        Some(field) => managed_get(settings, field).is_some(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaselineSource {
    /// Explicit WADlock Global default inherited by a profile.
    InheritedGlobal,
    /// Bundled UZDoom engine default or WADlock scope default.
    EngineDefault,
    /// Mod-declared CVARINFO default.
    ModDefault,
    /// Fallback saved runtime value for unknown custom/mod cvars.
    SavedConfig,
}

/// Human-readable prefix for a baseline note.
fn baseline_label(_scope: &OptionsScope, source: BaselineSource) -> &'static str {
    match source {
        BaselineSource::InheritedGlobal => "Global",
        BaselineSource::SavedConfig => "Config",
        BaselineSource::EngineDefault => "UZDoom default",
        BaselineSource::ModDefault => "Mod default",
    }
}

/// A profile-specific value that overrides the Global/engine baseline. It was
/// either edited in WADlock (`in_game == false`) or captured from an in-game
/// change (`in_game == true`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileValue {
    value: String,
    in_game: bool,
}

fn engine_default(def: Option<&OptionDef>) -> Option<String> {
    def.map(|d| d.default.clone())
}

/// The profile's own explicit value (WADlock managed option, including
/// in-game values captured from the runtime config). `None` means inherit the
/// scope baseline. On the Global defaults screen only explicit edits count.
fn profile_value_info(
    scope: &OptionsScope,
    cvar: &str,
    _def: Option<&OptionDef>,
    managed: Option<ManagedField>,
) -> Option<ProfileValue> {
    let explicit = effective_in_settings(&scope.edit, cvar, managed)?;
    if let Some(baseline) = baseline_info(scope, cvar, _def, None).0
        && catalog::values_equivalent(&explicit, &baseline)
    {
        return None;
    }
    let key = cvar.to_ascii_lowercase();
    let in_game = !scope.is_global
        && (scope.ingame_cvars.contains(&key)
            || (matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y")
                && scope.ingame_cvars.contains("mouse_sensitivity")));
    Some(ProfileValue {
        value: explicit,
        in_game,
    })
}

fn option_modified(scope: &OptionsScope, cvar: &str, def: Option<&OptionDef>) -> bool {
    profile_value_info(scope, cvar, def, catalog::managed_field(cvar)).is_some()
}

fn baseline_info(
    scope: &OptionsScope,
    cvar: &str,
    def: Option<&OptionDef>,
    wad: Option<&WadCvar>,
) -> (Option<String>, BaselineSource) {
    let managed = catalog::managed_field(cvar);
    if !scope.is_global
        && scope.inherit_global
        && let Some(global) = &scope.global
        && let Some(value) = effective_in_settings(global, cvar, managed)
    {
        return (Some(value), BaselineSource::InheritedGlobal);
    }
    if def.is_none()
        && let Some(wad) = wad
    {
        return (Some(wad.value.clone()), BaselineSource::SavedConfig);
    }
    (engine_default(def), BaselineSource::EngineDefault)
}

#[cfg(test)]
fn baseline_value(
    scope: &OptionsScope,
    cvar: &str,
    def: Option<&OptionDef>,
    wad: Option<&WadCvar>,
) -> Option<String> {
    baseline_info(scope, cvar, def, wad).0
}

fn display_value(raw: &str, def: Option<&OptionDef>) -> String {
    if raw.is_empty() {
        return "(empty)".to_string();
    }
    if let Some(def) = def {
        match def.kind {
            OptionKind::Enum => return choice_label(def, raw),
            OptionKind::Text => return format!("\"{raw}\""),
            _ => {}
        }
    }
    raw.to_string()
}

fn format_reset_note(label: &str, def: Option<&OptionDef>, baseline: &Option<String>) -> String {
    match baseline {
        Some(raw) => {
            let displayed = display_value(raw, def);
            format!("{label}: {}", truncate(&displayed, 34))
        }
        None => format!("{label}: value not recorded"),
    }
}

/// Drop a managed field when its explicit value matches the current
/// Global/Default baseline, so the row is treated as inherited/default again
/// and does not show an unnecessary reset button.
fn normalize_managed_baseline(scope: &mut OptionsScope, field: ManagedField) -> bool {
    let mut cleared = false;
    if matches!(
        field,
        ManagedField::ResolutionWidth | ManagedField::ResolutionHeight
    ) {
        let mut eq_all = true;
        for cvar in catalog::managed_cvars(field) {
            let def = catalog::catalog().option(cvar);
            let current = wadlock_core::sync::explicit_cvar_value(&scope.edit, cvar);
            let baseline = baseline_info(scope, cvar, def, None).0;
            let eq = match (&current, &baseline) {
                (Some(cur), Some(base)) => catalog::values_equivalent(cur, base),
                _ => false,
            };
            if !eq {
                eq_all = false;
                break;
            }
        }
        if eq_all {
            let width_cleared = scope.edit.width.take().is_some();
            let height_cleared = scope.edit.height.take().is_some();
            let override_w = scope.edit.overrides.remove("vid_defwidth").is_some();
            let override_h = scope.edit.overrides.remove("vid_defheight").is_some();
            cleared = width_cleared || height_cleared || override_w || override_h;
            for cvar in catalog::managed_cvars(field) {
                clear_ingame_marker(scope, cvar);
            }
        }
        return cleared;
    }
    let Some(cvar) = catalog::managed_cvars(field).first().copied() else {
        return false;
    };
    let def = catalog::catalog().option(cvar);
    let current = wadlock_core::sync::explicit_cvar_value(&scope.edit, cvar);
    let baseline = baseline_info(scope, cvar, def, None).0;
    if let (Some(cur), Some(base)) = (current, baseline)
        && catalog::values_equivalent(&cur, &base)
    {
        let before = scope.edit.clone();
        wadlock_core::sync::clear_cvar_from_settings(&mut scope.edit, cvar);
        if scope.edit != before {
            cleared = true;
        }
        clear_ingame_marker(scope, cvar);
    }
    cleared
}

/// Apply a new value to the managed field or override map, keeping paired
/// settings valid. Returns true when anything changed.
fn set_option_value(scope: &mut OptionsScope, cvar: &str, value: &str) -> bool {
    let key = cvar.to_ascii_lowercase();
    let managed = catalog::managed_field(&key);
    let def = catalog::catalog().option(&key);
    let new_value = value.trim().to_string();
    if managed.is_none() && !validate_cvar_value(&new_value) {
        return false;
    }
    let before = profile_value_info(scope, &key, def, managed);

    if let Some(field) = managed {
        match field {
            ManagedField::ResolutionWidth | ManagedField::ResolutionHeight => {
                let Ok(num) = new_value.parse::<u32>() else {
                    return false;
                };
                let num = num.clamp(320, 16_384);
                let (w, h) = resolution_pair(scope, field, num);
                scope.edit.overrides.remove("vid_defwidth");
                scope.edit.overrides.remove("vid_defheight");
                scope.edit.width = Some(w);
                scope.edit.height = Some(h);
                for cvar in catalog::managed_cvars(field) {
                    clear_ingame_marker(scope, cvar);
                }
                let _ = normalize_managed_baseline(scope, field);
                let after = profile_value_info(scope, &key, def, managed);
                return before != after;
            }
            ManagedField::Crosshair => {
                let Ok(number) = new_value.parse::<i64>() else {
                    return false;
                };
                let number = number.clamp(0, 100);
                scope.edit.overrides.remove("crosshair");
                if number == 0 {
                    scope.edit.crosshair = Some(false);
                } else if number == 1 {
                    scope.edit.crosshair = Some(true);
                } else {
                    scope.edit.crosshair = None;
                    scope
                        .edit
                        .overrides
                        .insert("crosshair".to_string(), number.to_string());
                }
            }
            _ => {
                match field {
                    ManagedField::Fullscreen => {
                        let Some(v) = parse_bool(&new_value) else {
                            return false;
                        };
                        scope.edit.fullscreen = Some(v);
                    }
                    ManagedField::Vsync => {
                        let Some(v) = parse_bool(&new_value) else {
                            return false;
                        };
                        scope.edit.vsync = Some(v);
                    }
                    ManagedField::MaxFps => {
                        let Ok(v) = new_value.parse::<u32>() else {
                            return false;
                        };
                        scope.edit.max_fps = Some(v.clamp(0, 1000));
                    }
                    ManagedField::TextureFilter => {
                        let Ok(v) = new_value.parse::<u8>() else {
                            return false;
                        };
                        if !(0..=6).contains(&v) {
                            return false;
                        }
                        scope.edit.texture_filter = Some(v);
                    }
                    ManagedField::MusicVolume => {
                        let Ok(v) = new_value.parse::<f32>() else {
                            return false;
                        };
                        scope.edit.music_volume = Some(v.clamp(0.0, 1.0));
                    }
                    ManagedField::SfxVolume => {
                        let Ok(v) = new_value.parse::<f32>() else {
                            return false;
                        };
                        scope.edit.sfx_volume = Some(v.clamp(0.0, 1.0));
                    }
                    ManagedField::AlwaysRun => {
                        let Some(v) = parse_bool(&new_value) else {
                            return false;
                        };
                        scope.edit.always_run = Some(v);
                    }
                    ManagedField::DynamicLights => {
                        let Some(v) = parse_bool(&new_value) else {
                            return false;
                        };
                        scope.edit.dynamic_lights = Some(v);
                    }
                    ManagedField::ResolutionWidth
                    | ManagedField::ResolutionHeight
                    | ManagedField::Crosshair => unreachable!(),
                }
                scope.edit.overrides.remove(&key);
            }
        }
        for cvar in catalog::managed_cvars(field) {
            clear_ingame_marker(scope, cvar);
        }
        let _ = normalize_managed_baseline(scope, field);
        let after = profile_value_info(scope, &key, def, managed);
        return before != after;
    }

    // Generic override. If the new value matches the Global/engine baseline,
    // drop the profile override and runtime value so the baseline applies.
    let wad = if def.is_none() {
        scope.wad_cvars.iter().find(|w| w.cvar == key)
    } else {
        None
    };
    let baseline = baseline_info(scope, &key, def, wad).0;
    if baseline
        .as_deref()
        .is_some_and(|b| catalog::values_equivalent(b, &new_value))
    {
        let mut cleared = scope.edit.overrides.remove(&key).is_some();
        if !scope.is_global {
            cleared |= clear_saved_profile_cvar(scope, &key);
        }
        clear_ingame_marker(scope, &key);
        return cleared;
    }
    scope.edit.overrides.insert(key.clone(), new_value);
    clear_ingame_marker(scope, &key);
    let after = profile_value_info(scope, cvar, def, managed);
    before != after
}

/// Reset a profile option to its Global/engine baseline: remove the profile
/// value and clear its runtime/snapshot entry.
fn reset_option(scope: &mut OptionsScope, cvar: &str) -> bool {
    let key = cvar.to_ascii_lowercase();
    let managed = catalog::managed_field(&key);
    let mut changed = false;
    match managed {
        Some(ManagedField::ResolutionWidth | ManagedField::ResolutionHeight) => {
            changed |= scope.edit.width.take().is_some();
            changed |= scope.edit.height.take().is_some();
            changed |= scope.edit.overrides.remove("vid_defwidth").is_some();
            changed |= scope.edit.overrides.remove("vid_defheight").is_some();
        }
        Some(ManagedField::Fullscreen) => changed |= scope.edit.fullscreen.take().is_some(),
        Some(ManagedField::Vsync) => changed |= scope.edit.vsync.take().is_some(),
        Some(ManagedField::MaxFps) => changed |= scope.edit.max_fps.take().is_some(),
        Some(ManagedField::TextureFilter) => changed |= scope.edit.texture_filter.take().is_some(),
        Some(ManagedField::MusicVolume) => changed |= scope.edit.music_volume.take().is_some(),
        Some(ManagedField::SfxVolume) => changed |= scope.edit.sfx_volume.take().is_some(),
        Some(ManagedField::AlwaysRun) => changed |= scope.edit.always_run.take().is_some(),
        Some(ManagedField::DynamicLights) => changed |= scope.edit.dynamic_lights.take().is_some(),
        Some(ManagedField::Crosshair) => changed |= scope.edit.crosshair.take().is_some(),
        None => {}
    }
    changed |= scope.edit.overrides.remove(&key).is_some();
    if let Some(field) = managed {
        for cvar in catalog::managed_cvars(field) {
            if !scope.is_global {
                changed |= clear_saved_profile_cvar(scope, cvar);
            }
            clear_ingame_marker(scope, cvar);
        }
    } else if !scope.is_global {
        changed |= clear_saved_profile_cvar(scope, &key);
        clear_ingame_marker(scope, &key);
    }
    changed
}

/// Keep the resolution width/height pair valid: setting one dimension picks a
/// sensible companion from the existing value, inherited global value, the
/// detected single display or 1920×1080.
fn resolution_pair(scope: &OptionsScope, field: ManagedField, num: u32) -> (u32, u32) {
    let detected = wadlock_core::launch::detect_single_display_size();
    let fallback_w = detected.map(|(w, _)| w).unwrap_or(1920);
    let fallback_h = detected.map(|(_, h)| h).unwrap_or(1080);
    let global = if scope.inherit_global {
        scope.global.as_ref()
    } else {
        None
    };
    let current_w = scope.edit.width.or_else(|| global.and_then(|g| g.width));
    let current_h = scope.edit.height.or_else(|| global.and_then(|g| g.height));
    match field {
        ManagedField::ResolutionWidth => (num, current_h.unwrap_or(fallback_h)),
        ManagedField::ResolutionHeight => (current_w.unwrap_or(fallback_w), num),
        _ => (num, current_h.unwrap_or(fallback_h)),
    }
}

fn total_changed_count(scope: &OptionsScope) -> usize {
    let cat = catalog::catalog();
    let catalog_changed = cat
        .options
        .iter()
        .filter(|def| option_modified(scope, &def.cvar, Some(def)))
        .count();
    let other_overrides = scope
        .edit
        .overrides
        .keys()
        .filter(|key| !cat.has_cvar(key))
        .count();
    catalog_changed + other_overrides + keymap_changed_count(scope)
}

// ── Keymap editor ──────────────────────────────────────────────────────────

#[derive(Clone)]
struct KeymapActionRow {
    kind: BindingKind,
    command: String,
    label: String,
    group: String,
    mod_default_key: Option<String>,
    from_mod: bool,
}

fn keymap_baseline(scope: &OptionsScope) -> Keymap {
    let mut base = sync::vanilla_keymap(&scope.keymap_prefix);
    if !scope.is_global
        && scope.inherit_global
        && let Some(global) = &scope.global
    {
        base = base.overlaid(&global.keymap);
    }
    base
}

fn keymap_effective(scope: &OptionsScope, baseline: &Keymap) -> Keymap {
    baseline.overlaid(&scope.edit.keymap)
}

fn keymap_actions(scope: &OptionsScope) -> Vec<KeymapActionRow> {
    let mut rows: Vec<KeymapActionRow> = Vec::new();
    let mut push_or_merge = |row: KeymapActionRow| {
        if let Some(existing) = rows
            .iter_mut()
            .find(|r| r.kind == row.kind && keymap::commands_equal(&r.command, &row.command))
        {
            if row.from_mod {
                if !existing.from_mod {
                    existing.label = row.label;
                    existing.group = row.group;
                    existing.mod_default_key = row.mod_default_key;
                    existing.from_mod = true;
                } else if existing.mod_default_key.is_none() {
                    existing.mod_default_key = row.mod_default_key;
                }
            }
            return;
        }
        rows.push(row);
    };
    for action in keymap::builtin_key_actions() {
        push_or_merge(KeymapActionRow {
            kind: action.kind,
            command: action.command.to_string(),
            label: action.label.to_string(),
            group: action.group.to_string(),
            mod_default_key: None,
            from_mod: false,
        });
    }
    for source in scope.mod_keybinds.iter() {
        for action in &source.actions {
            let group = if action.group.trim().is_empty()
                || action.group.eq_ignore_ascii_case(&source.mod_name)
            {
                source.mod_name.clone()
            } else {
                format!("{} · {}", source.mod_name, action.group)
            };
            push_or_merge(KeymapActionRow {
                kind: BindingKind::Game,
                command: action.command.clone(),
                label: action.label.clone(),
                group,
                mod_default_key: action.default_key.clone(),
                from_mod: true,
            });
        }
    }
    // Any additional commands already present in the layers (for example
    // hand-written cvars/config bindings or unknown mod commands) remain
    // visible and editable as custom bindings.
    let baseline = keymap_baseline(scope);
    let effective = keymap_effective(scope, &baseline);
    let mut commands = baseline.commands();
    for command in effective.commands() {
        if !commands.iter().any(|(kind, existing)| {
            *kind == command.0 && keymap::commands_equal(existing, &command.1)
        }) {
            commands.push(command);
        }
    }
    for (kind, command) in commands {
        if rows
            .iter()
            .any(|r| r.kind == kind && keymap::commands_equal(&r.command, &command))
        {
            continue;
        }
        rows.push(KeymapActionRow {
            kind,
            label: command.clone(),
            command,
            group: "Custom bindings".to_string(),
            mod_default_key: None,
            from_mod: false,
        });
    }
    rows
}

fn keymap_row_matches(
    row: &KeymapActionRow,
    query: &str,
    baseline: &Keymap,
    effective: &Keymap,
) -> bool {
    let query = query.to_lowercase();
    if row.label.to_lowercase().contains(&query)
        || row.command.to_lowercase().contains(&query)
        || row.group.to_lowercase().contains(&query)
        || row.kind.label().to_lowercase().contains(&query)
    {
        return true;
    }
    if let Some(key) = &row.mod_default_key
        && keylayout::display_key_label(key)
            .to_lowercase()
            .contains(&query)
    {
        return true;
    }
    let keys = baseline
        .keys_for_command(row.kind, &row.command)
        .into_iter()
        .chain(effective.keys_for_command(row.kind, &row.command));
    for key in keys {
        if keylayout::display_key_label(&key)
            .to_lowercase()
            .contains(&query)
        {
            return true;
        }
    }
    false
}

fn keymap_row_modified(row: &KeymapActionRow, baseline: &Keymap, effective: &Keymap) -> bool {
    baseline.keys_for_command(row.kind, &row.command)
        != effective.keys_for_command(row.kind, &row.command)
}

fn keymap_row_in_game(scope: &OptionsScope, row: &KeymapActionRow, baseline: &Keymap) -> bool {
    if scope.is_global {
        return false;
    }
    let mut keys: BTreeSet<String> = baseline
        .keys_for_command(row.kind, &row.command)
        .into_iter()
        .collect();
    if let Some(layer) = scope.edit.keymap.section(row.kind) {
        for (key, command) in layer {
            if keymap::commands_equal(command, &row.command)
                || (command.is_empty()
                    && baseline
                        .get(row.kind, key)
                        .is_some_and(|b| keymap::commands_equal(b, &row.command)))
            {
                keys.insert(key.clone());
            }
        }
    }
    keys.iter().any(|key| {
        scope
            .ingame_bindings
            .contains(&keymap::binding_marker(row.kind, key))
    })
}

fn keymap_changed_count(scope: &OptionsScope) -> usize {
    let baseline = keymap_baseline(scope);
    let effective = keymap_effective(scope, &baseline);
    keymap_actions(scope)
        .iter()
        .filter(|row| keymap_row_modified(row, &baseline, &effective))
        .count()
}

fn keymap_total_count(scope: &OptionsScope) -> usize {
    keymap_actions(scope).len()
}

fn keymap_toolbar(ui: &mut Ui, opt_ui: &mut OptionsUiState, scope: &OptionsScope) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().item_spacing.y = 8.0;
        search_field(ui, &mut opt_ui.search, 260.0);
        let changed = keymap_changed_count(scope);
        let mut filter_label = "Changed only".to_string();
        if opt_ui.modified_only {
            filter_label = format!("Changed only ({changed})");
        }
        if ui
            .add(
                Btn::new(filter_label)
                    .small()
                    .height(34.0)
                    .icon(if opt_ui.modified_only {
                        Icon::Check
                    } else {
                        Icon::Options
                    })
                    .kind(if opt_ui.modified_only {
                        BtnKind::Primary
                    } else {
                        BtnKind::Secondary
                    }),
            )
            .on_hover_text("Show only actions whose keys differ from the baseline.")
            .clicked()
        {
            opt_ui.modified_only = !opt_ui.modified_only;
        }
        if !opt_ui.search.is_empty()
            && ui
                .add(Btn::ghost("Clear search").small().height(34.0))
                .clicked()
        {
            opt_ui.search.clear();
        }
        ui.label(
            RichText::new(format!(
                "{} changed  ·  {} actions  ·  {}",
                changed,
                keymap_total_count(scope),
                if scope.is_global {
                    "Global defaults".to_string()
                } else if scope.inherit_global {
                    "inheriting global".to_string()
                } else {
                    "profile only".to_string()
                }
            ))
            .font(theme::body(12.0))
            .color(TEXT_FAINT),
        );
    });
}

fn keymap_default_conflict(row: &KeymapActionRow, effective: &Keymap) -> Option<String> {
    let key = row.mod_default_key.as_ref()?;
    let bound = effective.get(row.kind, key)?;
    if bound.trim().is_empty() || keymap::commands_equal(bound, &row.command) {
        return None;
    }
    Some(bound.to_string())
}

fn keymap_bind_conflict_warning(
    scope: &OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    key: &str,
    command: &str,
) -> Option<String> {
    let effective = keymap_effective(scope, baseline);
    let existing = effective.get(kind, key)?;
    if existing.trim().is_empty() || keymap::commands_equal(existing, command) {
        return None;
    }
    let owner = keymap_actions(scope)
        .into_iter()
        .find(|row| row.kind == kind && keymap::commands_equal(&row.command, existing))
        .map(|row| row.label)
        .unwrap_or_else(|| existing.to_string());
    Some(format!(
        "{} was already bound to {} — binding {} replaces it.",
        keylayout::display_key_label(key),
        owner,
        command
    ))
}

fn keymap_content(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
    show_header: bool,
    show_breadcrumb: bool,
) -> bool {
    let mut changed = false;
    let baseline = keymap_baseline(scope);
    if opt_ui.keymap_capture.is_some() {
        changed |= process_keymap_capture(ui, scope, opt_ui, &baseline);
    }
    if show_breadcrumb {
        content_breadcrumb(ui, scope, opt_ui);
    }
    if show_header {
        let effective = keymap_effective(scope, &baseline);
        let actions = keymap_actions(scope);
        let changed_count = actions
            .iter()
            .filter(|row| keymap_row_modified(row, &baseline, &effective))
            .count();
        let conflict_count = actions
            .iter()
            .filter(|row| keymap_default_conflict(row, &effective).is_some())
            .count();
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Key bindings")
                        .font(theme::display(24.0))
                        .color(TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let summary = if conflict_count > 0 {
                        format!(
                            "{} changed  ·  {} actions  ·  {} conflict{}",
                            changed_count,
                            actions.len(),
                            conflict_count,
                            if conflict_count == 1 { "" } else { "s" }
                        )
                    } else {
                        format!("{} changed  ·  {} actions", changed_count, actions.len())
                    };
                    ui.label(
                        RichText::new(summary)
                            .font(theme::medium(12.5))
                            .color(if conflict_count > 0 {
                                WARNING
                            } else if changed_count > 0 {
                                HIGHLIGHT
                            } else {
                                TEXT_FAINT
                            }),
                    );
                });
            });
            ui.add_space(2.0);
            ui.add(
                Label::new(
                    RichText::new(
                        "Click a key chip to rebind it, use × to unbind, or press + Key and then the key or mouse button you want. Vanilla UZDoom bindings < Global defaults < profile and In-game changes. Mods that declare KEYCONF actions appear here automatically; use Custom binding for any other console command.",
                    )
                    .font(theme::body(13.0))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
            if conflict_count > 0 {
                ui.add_space(8.0);
                widgets::callout(
                    ui,
                    WARNING,
                    Icon::Warning,
                    "Mod default key conflicts",
                    &format!(
                        "{conflict_count} mod action{} suggest{} a key that is already bound to another command in this scope. Free the key (unbind it or change the other action) to let the mod default apply; the mod default never silently overwrites your binding.",
                        if conflict_count == 1 { "" } else { "s" },
                        if conflict_count == 1 { "s" } else { "" },
                    ),
                );
            }
        });
        ui.add_space(14.0);
    }
    if opt_ui.keymap_capture.is_some() {
        keymap_capture_banner(ui, opt_ui);
        ui.add_space(10.0);
    }
    if let Some(warning) = opt_ui.keymap_warning.clone() {
        widgets::callout(ui, WARNING, Icon::Warning, "Key already in use", &warning);
        ui.add_space(10.0);
    }
    if scope.mod_keybinds_loading && !scope.is_global {
        ui.label(
            RichText::new("Looking for mod key actions in the background…")
                .font(theme::body(12.5))
                .color(INFO),
        );
        ui.add_space(8.0);
    }
    let effective = keymap_effective(scope, &baseline);
    let query = opt_ui.search.trim().to_lowercase();
    let actions: Vec<KeymapActionRow> = keymap_actions(scope)
        .into_iter()
        .filter(|row| {
            (query.is_empty() || keymap_row_matches(row, &query, &baseline, &effective))
                && (!opt_ui.modified_only || keymap_row_modified(row, &baseline, &effective))
        })
        .collect();
    if actions.is_empty() {
        if query.is_empty() {
            empty_changed_card(ui, opt_ui, "keymap");
        } else {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("No key actions match your search")
                            .font(theme::semibold(16.0))
                            .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Try an action name, a command like +use, or a key name like G or Mouse4.",
                        )
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                    );
                    ui.add_space(10.0);
                    if ui.add(Btn::new("Clear search").small()).clicked() {
                        opt_ui.search.clear();
                    }
                    ui.add_space(12.0);
                });
            });
        }
    } else {
        changed |= render_keymap_groups(ui, scope, &actions, opt_ui, &baseline);
    }
    if query.is_empty() && !opt_ui.modified_only {
        ui.add_space(2.0);
        changed |= keymap_custom_binding_card(ui, scope, opt_ui, &baseline);
    }
    changed
}

fn keymap_capture_banner(ui: &mut Ui, opt_ui: &OptionsUiState) {
    if let Some(capture) = &opt_ui.keymap_capture {
        let text = if let Some(old) = &capture.replace_key {
            format!(
                "Press a new key or mouse button for \u{201c}{}\u{201d} (replacing {}) — Esc cancels.",
                capture.action_label,
                keylayout::display_key_label(old)
            )
        } else {
            format!(
                "Press a key or mouse button for \u{201c}{}\u{201d} — Esc cancels.",
                capture.action_label
            )
        };
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint_icon(ui.painter(), rect, Icon::Keyboard, ACCENT_HOVER);
                ui.label(
                    RichText::new(text)
                        .font(theme::semibold(13.5))
                        .color(HIGHLIGHT),
                );
            });
        });
    }
}

fn render_keymap_groups(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    rows: &[KeymapActionRow],
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < rows.len() {
        let group = rows[index].group.as_str();
        let mut end = index + 1;
        while end < rows.len() && rows[end].group == group {
            end += 1;
        }
        if index > 0 {
            ui.add_space(4.0);
        }
        ui.label(
            RichText::new(group.to_uppercase())
                .font(theme::semibold(11.5))
                .color(TEXT_FAINT),
        );
        ui.add_space(4.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (offset, row) in rows[index..end].iter().enumerate() {
                if offset > 0 {
                    row_divider(ui);
                }
                changed |= keymap_row(ui, scope, row, opt_ui, baseline);
            }
        });
        ui.add_space(12.0);
        index = end;
    }
    changed
}

fn keymap_row(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    row: &KeymapActionRow,
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
) -> bool {
    ui.push_id(
        (
            "keymap-row",
            row.kind.section_suffix(),
            row.command.as_str(),
        ),
        |ui| keymap_row_impl(ui, scope, row, opt_ui, baseline),
    )
    .inner
}

fn keymap_row_impl(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    row: &KeymapActionRow,
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
) -> bool {
    let effective = keymap_effective(scope, baseline);
    let effective_keys = effective.keys_for_command(row.kind, &row.command);
    let modified = keymap_row_modified(row, baseline, &effective);
    let in_game = keymap_row_in_game(scope, row, baseline);
    let mut changed = false;
    let control_w = scope_control_width(scope);
    let avail = ui.available_width();
    let stacked = avail < 610.0;
    if stacked {
        keymap_row_text(ui, scope, row, modified, in_game, &effective);
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(
            vec2(avail, 28.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                changed |= keymap_row_controls(
                    ui,
                    scope,
                    row,
                    opt_ui,
                    baseline,
                    &effective_keys,
                    modified,
                    avail - 8.0,
                );
            },
        );
    } else {
        let text_w = (avail - control_w - 18.0).max(180.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(text_w);
                keymap_row_text(ui, scope, row, modified, in_game, &effective);
            });
            let controls_w = control_w.min(ui.available_width().max(200.0));
            ui.allocate_ui_with_layout(
                vec2(
                    controls_w,
                    ui.ctx().fonts_mut(|fonts| {
                        fonts.row_height(&theme::semibold(14.5))
                            + 1.0
                            + fonts.row_height(&theme::mono(11.5))
                    }),
                ),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.set_width(controls_w);
                    changed |= keymap_row_controls(
                        ui,
                        scope,
                        row,
                        opt_ui,
                        baseline,
                        &effective_keys,
                        modified,
                        controls_w,
                    );
                },
            );
        });
    }
    changed
}

fn keymap_row_text(
    ui: &mut Ui,
    scope: &OptionsScope,
    row: &KeymapActionRow,
    modified: bool,
    in_game: bool,
    effective: &Keymap,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add(
            Label::new(
                RichText::new(truncate(&row.label, 56))
                    .font(theme::semibold(14.5))
                    .color(TEXT),
            )
            .wrap(),
        );
        if let Some(key) = &row.mod_default_key {
            pill(
                ui,
                &format!("Mod default · {}", keylayout::display_key_label(key)),
                TEXT_MUTED,
                alpha(TEXT, 16),
            )
            .on_hover_text(
                "Suggested by the mod's KEYCONF. UZDoom applies it at runtime when the key and command are free; it is captured into this profile after you play.",
            );
            if let Some(bound) = keymap_default_conflict(row, effective) {
                pill(ui, "Key conflict", WARNING, alpha(WARNING, 26)).on_hover_text(format!(
                    "The mod suggests {} but {} is already bound to {} in this scope. Free that key to let the mod default apply.",
                    keylayout::display_key_label(key),
                    keylayout::display_key_label(key),
                    bound
                ));
            }
        }
        if modified {
            let (label, tip) = if in_game {
                (
                    "In-game",
                    "Changed in UZDoom and saved into this profile's runtime config; overrides Global until reset.",
                )
            } else if !scope.is_global && scope.inherit_global {
                (
                    "Profile override",
                    "Set in this profile; overrides the Global default until reset.",
                )
            } else {
                ("Override", "Overrides the default until reset.")
            };
            pill(ui, label, ACCENT_HOVER, alpha(ACCENT, 36)).on_hover_text(tip);
        }
    });
    ui.add_space(1.0);
    ui.add(
        Label::new(
            RichText::new(format!("{}  ·  {}", row.kind.label(), row.command))
                .font(theme::mono(11.5))
                .color(TEXT_FAINT),
        )
        .wrap(),
    );
}

#[allow(clippy::too_many_arguments)]
fn keymap_row_controls(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    row: &KeymapActionRow,
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
    effective_keys: &[String],
    modified: bool,
    width: f32,
) -> bool {
    let mut changed = false;
    if modified {
        let tooltip = if scope.is_global {
            "Reset this action to vanilla UZDoom defaults".to_string()
        } else if scope.inherit_global {
            "Reset this action to the Global binding".to_string()
        } else {
            "Reset this action to the default binding".to_string()
        };
        if reset_button(ui, scope, &tooltip) {
            changed |= keymap_reset_action(scope, baseline, row.kind, &row.command);
        }
    }
    let capture_button = ui
        .add(Btn::new("Key").icon(Icon::Plus).small().height(28.0))
        .on_hover_text("Capture a key or mouse button for this action");
    if capture_button.clicked() {
        opt_ui.keymap_warning = None;
        opt_ui.keymap_capture = Some(KeymapCapture {
            kind: row.kind,
            command: row.command.clone(),
            action_label: row.label.clone(),
            replace_key: None,
            started_frame: ui.ctx().cumulative_frame_nr(),
        });
    }
    let _ = width;
    if effective_keys.is_empty() {
        ui.label(
            RichText::new("Not bound")
                .font(theme::body(12.5))
                .color(TEXT_FAINT),
        );
    }
    for key in effective_keys {
        let label = keylayout::display_key_label(key);
        // Inside the RTL control slot, add the remove button before the key
        // chip so the visual pair reads [Key] [×]. All controls are direct
        // children of the fixed-height RTL row, so their centres align exactly.
        if ui
            .add(IconBtn::ghost(Icon::Close).size(22.0).icon_scale(0.34))
            .on_hover_text("Unbind this key")
            .clicked()
        {
            changed |= keymap_unbind_key(scope, baseline, row.kind, key, &row.command);
        }
        let key_button = ui
            .add(Btn::new(label).small().height(28.0))
            .on_hover_text("Click to capture a replacement key (Esc cancels)");
        if key_button.clicked() {
            opt_ui.keymap_warning = None;
            opt_ui.keymap_capture = Some(KeymapCapture {
                kind: row.kind,
                command: row.command.clone(),
                action_label: row.label.clone(),
                replace_key: Some(key.clone()),
                started_frame: ui.ctx().cumulative_frame_nr(),
            });
        }
    }
    changed
}

fn keymap_bind_key(
    scope: &mut OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    key: &str,
    command: &str,
) -> bool {
    let command = command.trim();
    if command.is_empty() || !keymap::validate_binding_command(command, false) {
        return false;
    }
    if baseline
        .get(kind, key)
        .is_some_and(|existing| keymap::commands_equal(existing, command))
    {
        if scope.edit.keymap.get(kind, key).is_some() {
            scope.edit.keymap.remove(kind, key);
            clear_ingame_binding_marker(scope, kind, key);
            return true;
        }
        return false;
    }
    if scope
        .edit
        .keymap
        .get(kind, key)
        .is_some_and(|existing| keymap::commands_equal(existing, command))
    {
        return false;
    }
    scope.edit.keymap.set(kind, key, command);
    clear_ingame_binding_marker(scope, kind, key);
    true
}

fn keymap_unbind_key(
    scope: &mut OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    key: &str,
    command: &str,
) -> bool {
    if baseline
        .get(kind, key)
        .is_some_and(|existing| keymap::commands_equal(existing, command))
    {
        if scope.edit.keymap.get(kind, key) == Some("") {
            return false;
        }
        scope.edit.keymap.set(kind, key, "");
        clear_ingame_binding_marker(scope, kind, key);
        return true;
    }
    if scope
        .edit
        .keymap
        .get(kind, key)
        .is_some_and(|existing| keymap::commands_equal(existing, command))
    {
        scope.edit.keymap.remove(kind, key);
        clear_ingame_binding_marker(scope, kind, key);
        return true;
    }
    false
}

fn keymap_reset_action(
    scope: &mut OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    command: &str,
) -> bool {
    let mut keys: BTreeSet<String> = baseline
        .keys_for_command(kind, command)
        .into_iter()
        .collect();
    if let Some(layer) = scope.edit.keymap.section(kind) {
        for (key, value) in layer {
            if keymap::commands_equal(value, command) {
                keys.insert(key.clone());
            }
        }
    }
    let mut changed = false;
    for key in keys {
        let base_has = baseline
            .get(kind, &key)
            .is_some_and(|v| keymap::commands_equal(v, command));
        let layer_has = scope
            .edit
            .keymap
            .get(kind, &key)
            .is_some_and(|v| keymap::commands_equal(v, command));
        if (base_has || layer_has) && scope.edit.keymap.get(kind, &key).is_some() {
            scope.edit.keymap.remove(kind, &key);
            clear_ingame_binding_marker(scope, kind, &key);
            changed = true;
        }
    }
    changed
}

fn keymap_custom_binding_card(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
) -> bool {
    let mut changed = false;
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Custom binding")
                        .font(theme::display(18.0))
                        .color(TEXT),
                );
                ui.add_space(1.0);
                ui.label(
                    RichText::new(
                        "Bind any UZDoom console command or mod action to a key — for example +user1 or a mod's netevent command.",
                    )
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Btn::new(if opt_ui.keymap_custom_open {
                            "Close"
                        } else {
                            "Add custom binding"
                        })
                        .icon(if opt_ui.keymap_custom_open {
                            Icon::Close
                        } else {
                            Icon::Plus
                        })
                        .small()
                        .height(30.0),
                    )
                    .clicked()
                {
                    opt_ui.keymap_custom_open = !opt_ui.keymap_custom_open;
                    opt_ui.keymap_custom_error = None;
                }
            });
        });
        if !opt_ui.keymap_custom_open {
            return;
        }
        ui.add_space(8.0);
        row_divider(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.spacing_mut().item_spacing.y = 6.0;
            ComboBox::from_id_salt("keymap-custom-kind")
                .selected_text(
                    RichText::new(opt_ui.keymap_custom_kind.label())
                        .font(theme::medium(13.0))
                        .color(TEXT),
                )
                .width(135.0)
                .show_ui(ui, |ui| {
                    for kind in BindingKind::ALL {
                        if ui
                            .selectable_label(
                                opt_ui.keymap_custom_kind == kind,
                                RichText::new(kind.label()).font(theme::body(13.0)),
                            )
                            .clicked()
                        {
                            opt_ui.keymap_custom_kind = kind;
                        }
                    }
                });
            ui.add(
                TextEdit::singleline(&mut opt_ui.keymap_custom_key)
                    .align(Align2::LEFT_CENTER)
                    .hint_text("Key (e.g. G, Mouse4, KP+)")
                    .font(theme::mono(12.5))
                    .desired_width(170.0)
                    .margin(Margin::symmetric(8, 7)),
            );
            ui.add(
                TextEdit::singleline(&mut opt_ui.keymap_custom_command)
                    .align(Align2::LEFT_CENTER)
                    .hint_text("Command (e.g. +user1)")
                    .font(theme::mono(12.5))
                    .desired_width(260.0)
                    .margin(Margin::symmetric(8, 7)),
            );
            if ui
                .add(
                    Btn::primary("Bind key")
                        .icon(Icon::Check)
                        .small()
                        .height(32.0),
                )
                .clicked()
            {
                let key = keymap::normalize_key_input(&opt_ui.keymap_custom_key);
                let command = opt_ui.keymap_custom_command.trim().to_string();
                match key {
                    None => {
                        opt_ui.keymap_custom_error = Some(
                            "Enter a valid key name such as G, Mouse4, KP+ or Space.".to_string(),
                        );
                    }
                    Some(_) if !keymap::validate_binding_command(&command, false) => {
                        opt_ui.keymap_custom_error =
                            Some("Enter a single-line command (up to 512 characters).".to_string());
                    }
                    Some(key) => {
                        let kind = opt_ui.keymap_custom_kind;
                        let warning =
                            keymap_bind_conflict_warning(scope, baseline, kind, &key, &command);
                        let _ = keymap_bind_key(scope, baseline, kind, &key, &command);
                        opt_ui.keymap_warning = warning;
                        changed = true;
                        opt_ui.keymap_custom_key.clear();
                        opt_ui.keymap_custom_command.clear();
                        opt_ui.keymap_custom_error = None;
                    }
                }
            }
        });
        if let Some(error) = &opt_ui.keymap_custom_error {
            ui.add_space(4.0);
            ui.label(
                RichText::new(error)
                    .font(theme::body(12.5))
                    .color(DANGER),
            );
        }
    });
    changed
}

fn egui_key_to_binding_id(key: egui::Key) -> Option<String> {
    use egui::Key;
    let id = match key {
        Key::ArrowUp => "uparrow",
        Key::ArrowDown => "downarrow",
        Key::ArrowLeft => "leftarrow",
        Key::ArrowRight => "rightarrow",
        Key::Escape => "escape",
        Key::Tab => "tab",
        Key::Backspace => "backspace",
        Key::Enter => "enter",
        Key::Space => "space",
        Key::Insert => "ins",
        Key::Delete => "del",
        Key::Home => "home",
        Key::End => "end",
        Key::PageUp => "pgup",
        Key::PageDown => "pgdn",
        Key::Minus => "-",
        Key::Equals => "equals",
        Key::OpenBracket => "leftbracket",
        Key::CloseBracket => "rightbracket",
        Key::Backslash => "\\",
        Key::Slash => "/",
        Key::Backtick => "`",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::Comma => ",",
        Key::Period => ".",
        Key::CapsLock => "capslock",
        Key::NumLock => "numlock",
        Key::ScrollLock => "scroll",
        Key::PrintScreen => "sysrq",
        Key::Pause => "pause",
        Key::ControlLeft => "ctrl",
        Key::ControlRight => "rctrl",
        Key::ShiftLeft => "shift",
        Key::ShiftRight => "rshift",
        Key::AltLeft => "alt",
        Key::AltRight => "ralt",
        Key::SuperLeft => "lwin",
        Key::SuperRight => "rwin",
        Key::Menu => "apps",
        Key::IntlBackslash => "oem102",
        _ => {
            let name = key.name();
            if name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Some(name.to_ascii_lowercase());
            }
            if let Some(rest) = name.strip_prefix('F')
                && rest.parse::<u8>().is_ok_and(|n| (1..=35).contains(&n))
            {
                return Some(name.to_ascii_lowercase());
            }
            return None;
        }
    };
    Some(id.to_string())
}

/// UZDoom's SDL input maps keys whose symbols are in its keysym table logically
/// (letters, digits and the US punctuation set); other symbols fall back to the
/// physical scancode. Use this when the system keyboard layout produces a
/// printable symbol that UZDoom understands directly.
fn binding_id_from_text(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    match ch {
        'a'..='z' | 'A'..='Z' => Some(ch.to_ascii_lowercase().to_string()),
        '0'..='9' => Some(ch.to_string()),
        '-' => Some("-".to_string()),
        '=' => Some("equals".to_string()),
        '[' => Some("leftbracket".to_string()),
        ']' => Some("rightbracket".to_string()),
        ';' => Some(";".to_string()),
        '\'' => Some("'".to_string()),
        '`' => Some("`".to_string()),
        '\\' => Some("\\".to_string()),
        ',' => Some(",".to_string()),
        '.' => Some(".".to_string()),
        '/' => Some("/".to_string()),
        ' ' => Some("space".to_string()),
        _ => None,
    }
}

/// Resolve a captured key press to the UZDoom key id that UZDoom will receive
/// under the current system layout. The event's system-layout text wins when
/// UZDoom maps that symbol logically; otherwise the physical key position wins
/// (which is what UZDoom uses as its fallback, e.g. `#` on a German keyboard
/// lands on the US backslash position).
fn capture_key_id(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    text: Option<&str>,
) -> Option<String> {
    if let Some(text) = text
        && let Some(id) = binding_id_from_text(text)
    {
        return Some(id);
    }
    if text.is_some() {
        return physical_key
            .and_then(egui_key_to_binding_id)
            .or_else(|| egui_key_to_binding_id(key));
    }
    egui_key_to_binding_id(key).or_else(|| physical_key.and_then(egui_key_to_binding_id))
}

fn process_keymap_capture(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
    baseline: &Keymap,
) -> bool {
    let Some(capture) = opt_ui.keymap_capture.clone() else {
        return false;
    };
    let frame = ui.ctx().cumulative_frame_nr();
    if capture.started_frame >= frame {
        return false;
    }
    let events = ui.input_mut(|input| std::mem::take(&mut input.events));
    let mut consumed = vec![false; events.len()];
    let mut captured: Option<String> = None;
    let mut cancel = false;
    let mut trigger: Option<(usize, egui::Key, Option<egui::Key>)> = None;
    let mut pointer_capture: Option<(usize, String)> = None;

    for (idx, event) in events.iter().enumerate() {
        match event {
            egui::Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                ..
            } => {
                if *key == egui::Key::Escape {
                    cancel = true;
                    consumed[idx] = true;
                    break;
                }
                if trigger.is_none() {
                    trigger = Some((idx, *key, *physical_key));
                }
            }
            egui::Event::PointerButton {
                button,
                pressed: true,
                ..
            } if trigger.is_none() => {
                let id = match button {
                    egui::PointerButton::Primary => "mouse1",
                    egui::PointerButton::Secondary => "mouse2",
                    egui::PointerButton::Middle => "mouse3",
                    egui::PointerButton::Extra1 => "mouse4",
                    egui::PointerButton::Extra2 => "mouse5",
                };
                pointer_capture = Some((idx, id.to_string()));
                break;
            }
            _ => {}
        }
    }

    if !cancel
        && captured.is_none()
        && let Some((_, id)) = &pointer_capture
    {
        captured = Some(id.clone());
        if let Some((idx, _)) = pointer_capture {
            consumed[idx] = true;
        }
    }

    if !cancel
        && captured.is_none()
        && let Some((key_idx, key, physical_key)) = trigger
    {
        // Find the printable character emitted for this key in the same frame.
        let mut text_idx: Option<(usize, &str)> = None;
        for (idx, event) in events.iter().enumerate().skip(key_idx + 1) {
            match event {
                egui::Event::Text(text) => {
                    text_idx = Some((idx, text.as_str()));
                    break;
                }
                egui::Event::Key { pressed: true, .. } => break,
                _ => {}
            }
        }
        let text = text_idx.map(|(_, text)| text);
        if let Some(id) = capture_key_id(key, physical_key, text) {
            captured = Some(id);
            consumed[key_idx] = true;
            if let Some((idx, _)) = text_idx {
                consumed[idx] = true;
            }
        }
    }

    let mut keep = Vec::with_capacity(events.len());
    for (idx, event) in events.into_iter().enumerate() {
        if !consumed[idx] {
            keep.push(event);
        }
    }
    ui.input_mut(|input| input.events = keep);

    if cancel {
        opt_ui.keymap_capture = None;
        return false;
    }
    let Some(key) = captured else {
        return false;
    };
    let mut changed = false;
    let warning =
        keymap_bind_conflict_warning(scope, baseline, capture.kind, &key, &capture.command);
    if let Some(old) = capture.replace_key.as_deref()
        && old != key
    {
        changed |= keymap_unbind_key(scope, baseline, capture.kind, old, &capture.command);
    }
    changed |= keymap_bind_key(scope, baseline, capture.kind, &key, &capture.command);
    opt_ui.keymap_warning = warning;
    opt_ui.keymap_capture = None;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(global: Option<GameSettings>) -> OptionsScope {
        OptionsScope {
            profile_id: Some("p1".into()),
            title: "Test".into(),
            is_global: false,
            inherit_global: global.is_some(),
            edit: GameSettings::default(),
            global,
            config_path: std::path::PathBuf::new(),
            config_name: String::new(),
            ini: Arc::new(IniValues::default()),
            game_prefix: None,
            keymap_prefix: "doom".into(),
            snapshot_path: std::path::PathBuf::new(),
            ingame_cvars: BTreeSet::new(),
            ingame_bindings: BTreeSet::new(),
            wad_cvars: Arc::new(Vec::new()),
            mod_keybinds: Arc::new(Vec::new()),
            mod_keybinds_loading: false,
            mod_options: Arc::new(Vec::new()),
            mod_options_loading: false,
        }
    }

    fn global_scope() -> OptionsScope {
        OptionsScope {
            profile_id: None,
            title: "Global defaults".into(),
            is_global: true,
            inherit_global: false,
            edit: GameSettings::default(),
            global: None,
            config_path: std::path::PathBuf::new(),
            config_name: String::new(),
            ini: Arc::new(IniValues::default()),
            game_prefix: None,
            keymap_prefix: "doom".into(),
            snapshot_path: std::path::PathBuf::new(),
            ingame_cvars: BTreeSet::new(),
            ingame_bindings: BTreeSet::new(),
            wad_cvars: Arc::new(Vec::new()),
            mod_keybinds: Arc::new(Vec::new()),
            mod_keybinds_loading: false,
            mod_options: Arc::new(Vec::new()),
            mod_options_loading: false,
        }
    }

    #[test]
    fn global_defaults_use_vanilla_baseline_and_explicit_overrides() {
        let mut g = global_scope();
        let cat = catalog::catalog();
        let fov = cat.option("fov").unwrap();
        let filter = cat.option("gl_texture_filter").unwrap();
        // Global defaults baseline is the bundled vanilla/engine default, not
        // anything saved in a runtime/game config file.
        assert_eq!(
            baseline_value(&g, "fov", Some(fov), None).as_deref(),
            Some("90")
        );
        assert_eq!(
            baseline_value(&g, "gl_texture_filter", Some(filter), None).as_deref(),
            Some("6")
        );
        assert!(set_option_value(&mut g, "fov", "105"));
        assert_eq!(g.edit.overrides.get("fov").map(String::as_str), Some("105"));
        assert_eq!(current_value(&g.edit, "fov", None).as_deref(), Some("105"));
        assert!(reset_option(&mut g, "fov"));
        assert!(!g.edit.overrides.contains_key("fov"));
    }

    #[test]
    fn profile_baselines_and_values_use_layers_not_runtime_ini() {
        let cat = catalog::catalog();
        let fov = cat.option("fov").unwrap();
        let mut profile = scope(None);
        profile.game_prefix = Some("doom".into());
        // Runtime ini contents are not consulted for profile values/baselines.
        profile.ini = Arc::new(IniValues::parse("[Doom.Player]\nfov=105\n"));
        let (value, source) = baseline_info(&profile, "fov", Some(fov), None);
        assert_eq!(value.as_deref(), Some("90"));
        assert_eq!(baseline_label(&profile, source), "UZDoom default");
        assert!(profile_value_info(&profile, "fov", Some(fov), None).is_none());

        // Global defaults provide the baseline when inherited.
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "120".into());
        let mut inherited = scope(Some(global));
        inherited.game_prefix = Some("doom".into());
        let (value, source) = baseline_info(&inherited, "fov", Some(fov), None);
        assert_eq!(value.as_deref(), Some("120"));
        assert_eq!(baseline_label(&inherited, source), "Global");

        // An explicit profile value overrides Global; the ingame marker shows
        // that the value was captured from UZDoom instead of edited in WADlock.
        inherited.edit.overrides.insert("fov".into(), "130".into());
        inherited.ingame_cvars.insert("fov".into());
        let info = profile_value_info(&inherited, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "130");
        assert!(info.in_game);
        assert!(option_modified(&inherited, "fov", Some(fov)));

        // Editing in WADlock updates the value and clears the In-game source.
        assert!(set_option_value(&mut inherited, "fov", "140"));
        let info = profile_value_info(&inherited, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "140");
        assert!(!info.in_game);
        assert!(!inherited.ingame_cvars.contains("fov"));

        // Global scope never shows profile values/pills.
        let g = global_scope();
        assert!(profile_value_info(&g, "fov", Some(fov), None).is_none());
    }

    #[test]
    fn setting_profile_value_to_global_default_does_not_show_reset() {
        let mut global = GameSettings {
            fullscreen: Some(true),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        };
        global.overrides.insert("fov".into(), "100".into());
        let mut s = scope(Some(global));
        let fov = catalog::catalog().option("fov").unwrap();
        // Matching Global via generic option: no profile override.
        assert!(!set_option_value(&mut s, "fov", "100"));
        assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
        // Matching Global via managed toggle: no profile field/override.
        assert!(!set_option_value(&mut s, "vid_fullscreen", "true"));
        assert_eq!(s.edit.fullscreen, None);
        assert!(
            profile_value_info(
                &s,
                "vid_fullscreen",
                catalog::catalog().option("vid_fullscreen"),
                Some(ManagedField::Fullscreen)
            )
            .is_none()
        );
        // Matching Global resolution pair: no profile resolution override.
        assert!(!set_option_value(&mut s, "vid_defwidth", "1920"));
        assert_eq!((s.edit.width, s.edit.height), (None, None));
        // A value differing from Global creates an override and reset button.
        assert!(set_option_value(&mut s, "vid_fullscreen", "false"));
        assert_eq!(s.edit.fullscreen, Some(false));
        assert!(
            profile_value_info(
                &s,
                "vid_fullscreen",
                catalog::catalog().option("vid_fullscreen"),
                Some(ManagedField::Fullscreen)
            )
            .is_some()
        );
    }

    #[test]
    fn profile_reset_clears_override_marker_and_runtime_value() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("uzdoom.runtime.ini");
        let snapshot = dir.path().join("uzdoom.runtime.snapshot.json");
        std::fs::write(&runtime, "[Doom.Player]\nfov=105\nautoaim=0\n").unwrap();
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "100".into());
        let mut s = scope(Some(global));
        s.game_prefix = Some("doom".into());
        s.config_path = runtime.clone();
        s.snapshot_path = snapshot;
        s.ini = Arc::new(IniValues::parse("[Doom.Player]\nfov=105\nautoaim=0\n"));
        s.wad_cvars = Arc::new(catalog::wad_section_cvars(&s.ini, "doom"));
        s.edit.overrides.insert("fov".into(), "105".into());
        s.ingame_cvars.insert("fov".into());
        let fov = catalog::catalog().option("fov").unwrap();
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Changing Global does not touch profile values.
        s.global
            .as_mut()
            .unwrap()
            .overrides
            .insert("fov".into(), "110".into());
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Reset to Global removes override, marker and runtime entry.
        assert!(reset_option(&mut s, "fov"));
        assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
        assert!(!s.ingame_cvars.contains("fov"));
        let text = std::fs::read_to_string(&runtime).unwrap();
        assert!(!text.contains("fov="));
        assert!(text.contains("autoaim=0"));
    }

    #[test]
    fn option_control_column_width_is_consistent_across_scopes() {
        let global = global_scope();
        let profile = scope(None);
        assert_eq!(scope_control_width(&global), OPTION_CONTROL_WIDTH);
        assert_eq!(scope_control_width(&profile), OPTION_CONTROL_WIDTH);
    }

    #[test]
    fn enum_defaults_display_matching_choice_labels() {
        let cat = catalog::catalog();
        for def in &cat.options {
            if def.kind != OptionKind::Enum {
                continue;
            }
            assert!(!def.default.is_empty(), "{} has no default", def.cvar);
            let matched = def
                .choices
                .iter()
                .find(|(value, _)| catalog::values_equivalent(value, &def.default));
            assert!(
                matched.is_some(),
                "{} default {:?} has no equivalent choice in {:?}",
                def.cvar,
                def.default,
                def.choices
            );
            let (matched_value, matched_label) = matched.unwrap();
            assert_eq!(
                display_value(&def.default, Some(def)),
                choice_option_label(matched_value, matched_label),
                "{} default display",
                def.cvar
            );
        }
        let cat = catalog::catalog();
        let quality = cat.option("gl_seamless").unwrap();
        assert_eq!(display_value("true", Some(quality)), "Quality");
        assert_eq!(display_value("1", Some(quality)), "Quality");
        let speed = cat.option("gl_seamless").unwrap();
        assert_eq!(choice_label(speed, "false"), "Speed");
        let hud = cat.option("hud_showtimestat").unwrap();
        assert_eq!(display_value("0", Some(hud)), "Off");
        let rocket = cat.option("addrocketexplosion").unwrap();
        assert_eq!(display_value("true", Some(rocket)), "Additive");
        let crop = cat.option("vid_cropaspect").unwrap();
        assert_eq!(display_value("false", Some(crop)), "Stretch");
    }

    #[test]
    fn every_catalog_default_and_choice_label_is_unambiguous() {
        let cat = catalog::catalog();
        for def in &cat.options {
            let shown = display_value(&def.default, Some(def));
            assert!(
                !matches!(
                    shown.trim().to_ascii_lowercase().as_str(),
                    "default" | "global" | "config" | "uzdoom default" | "mod default"
                ),
                "{} default displays ambiguously as {shown:?}",
                def.cvar
            );
            let note = format_reset_note("UZDoom default", Some(def), &Some(def.default.clone()));
            assert!(
                !matches!(
                    note.to_ascii_lowercase().as_str(),
                    "uzdoom default: default" | "uzdoom default: global"
                ),
                "{} note is ambiguous: {note}",
                def.cvar
            );
            if def.kind == OptionKind::Enum {
                let mut seen = std::collections::BTreeSet::new();
                for (value, label) in &def.choices {
                    let display = choice_label(def, value);
                    let lower = display.trim().to_ascii_lowercase();
                    assert!(
                        !matches!(
                            lower.as_str(),
                            "default" | "global" | "config" | "uzdoom default" | "mod default"
                        ),
                        "{} choice {value:?} displays ambiguously as {display:?}",
                        def.cvar
                    );
                    assert!(
                        seen.insert(lower.clone()),
                        "{} has duplicate display choice {display:?}",
                        def.cvar
                    );
                    if is_reserved_choice_label(label) {
                        assert!(
                            display.contains(value),
                            "{} reserved choice {label:?} must include raw value {value:?}, got {display:?}",
                            def.cvar
                        );
                    }
                }
            }
        }

        // Literal text defaults are quoted so `Default` reads as a value.
        let device = cat.option("snd_aldevice").unwrap();
        assert_eq!(display_value("Default", Some(device)), "\"Default\"");
        assert_eq!(
            format_reset_note("UZDoom default", Some(device), &Some("Default".into())),
            "UZDoom default: \"Default\""
        );
        // Empty text defaults are explicit in Global and profile rows.
        let midi = cat.option("midi_config").unwrap();
        assert_eq!(
            format_reset_note("UZDoom default", Some(midi), &Some(String::new())),
            "UZDoom default: (empty)"
        );

        // Vague UZDoom choices are explained by the catalog clarification
        // layer instead of showing bare "Default"/"Global".
        let jump = cat.option("sv_jump").unwrap();
        assert_eq!(choice_label(jump, "0"), "Map default (On)");
        assert_eq!(choice_label(jump, "1"), "Force Off");
        assert_eq!(choice_label(jump, "2"), "Force On");
        assert_eq!(display_value("0", Some(jump)), "Map default (On)");
        assert_eq!(
            format_reset_note("UZDoom default", Some(jump), &Some("0".into())),
            "UZDoom default: Map default (On)"
        );
        assert!(jump.desc.contains("allowed by default"));
        let chat = cat.option("cl_showchat").unwrap();
        assert_eq!(choice_label(chat, "2"), "Everyone");
        assert_eq!(
            format_reset_note("UZDoom default", Some(chat), &Some("2".into())),
            "UZDoom default: Everyone"
        );
        let color = cat.option("msg0color").unwrap();
        assert_eq!(choice_label(color, "11"), "Original colors");
        let reverb = cat.option("timidity_reverb").unwrap();
        assert_eq!(choice_label(reverb, "2"), "Global reverb");
        assert_eq!(
            choice_label(cat.option("r_actorspriteshadow").unwrap(), "1"),
            "Actor flag only"
        );
        assert_eq!(
            choice_label(cat.option("compatmode").unwrap(), "0"),
            "Off (no compat fixes)"
        );

        // Generic reserved words on mod-declared choices still carry the raw
        // cvar value so they never read as WADlock's own baseline words.
        assert_eq!(choice_option_label("2", "Global"), "Global (2)");
        assert_eq!(choice_option_label("0", "Default"), "Default (0)");

        // Profile rows keep the explained value with the inherited layer.
        let mut global = GameSettings::default();
        global
            .overrides
            .insert("timidity_reverb".into(), "2".into());
        let profile = scope(Some(global));
        let (raw, source) = baseline_info(&profile, "timidity_reverb", Some(reverb), None);
        assert_eq!(raw.as_deref(), Some("2"));
        assert_eq!(baseline_label(&profile, source), "Global");
        assert_eq!(
            choice_label(reverb, raw.as_deref().unwrap()),
            "Global reverb"
        );
        assert_eq!(
            format_reset_note("Global", Some(reverb), &raw),
            "Global: Global reverb"
        );
        let profile_default = scope(None);
        let (raw, source) = baseline_info(&profile_default, "sv_jump", Some(jump), None);
        assert_eq!(raw.as_deref(), Some("0"));
        assert_eq!(baseline_label(&profile_default, source), "UZDoom default");
        assert_eq!(
            choice_label(jump, raw.as_deref().unwrap()),
            "Map default (On)"
        );

        assert_eq!(
            baseline_label(&profile_default, BaselineSource::InheritedGlobal),
            "Global"
        );
        assert_eq!(
            baseline_label(&profile_default, BaselineSource::EngineDefault),
            "UZDoom default"
        );
        assert_eq!(
            baseline_label(&profile_default, BaselineSource::ModDefault),
            "Mod default"
        );
        assert_eq!(
            baseline_label(&profile_default, BaselineSource::SavedConfig),
            "Config"
        );
    }

    #[test]
    fn toggle_controls_keep_uzdoom_labels_and_polarity() {
        let cat = catalog::catalog();
        let labels_and_selected = |cvar: &str, raw: &str| {
            let def = cat.option(cvar).unwrap();
            let (false_choice, true_choice) = bool_choices(def).unwrap();
            let ordered = ordered_toggle_choices(false_choice, true_choice);
            let labels: Vec<String> = ordered.iter().map(|c| c.label.clone()).collect();
            let selected: Vec<bool> = ordered
                .iter()
                .map(|choice| toggle_selected(raw, choice))
                .collect();
            (labels, selected)
        };
        // Defaults must highlight the button matching the real UZDoom value.
        assert_eq!(
            labels_and_selected("vid_fullscreen", "true"),
            (vec!["No".to_string(), "Yes".to_string()], vec![false, true])
        );
        assert_eq!(
            labels_and_selected("sv_fastmonsters", "false"),
            (vec!["No".to_string(), "Yes".to_string()], vec![true, false])
        );
        // Inverted cvars (false = Yes/On, true = No/Off).
        assert_eq!(
            labels_and_selected("sv_noautoaim", "false"),
            (vec!["No".to_string(), "Yes".to_string()], vec![false, true])
        );
        assert_eq!(
            labels_and_selected("cl_capfps", "false"),
            (vec!["Off".to_string(), "On".to_string()], vec![false, true])
        );
        assert_eq!(
            labels_and_selected("screenshot_quiet", "false"),
            (vec!["Off".to_string(), "On".to_string()], vec![false, true])
        );
        // Catalog bool defaults stored as 0/1 still select correctly.
        assert_eq!(
            labels_and_selected("hud_showtimestat", "0"),
            (vec!["Off".to_string(), "On".to_string()], vec![true, false])
        );
    }

    #[test]
    fn managed_fields_are_shared_with_the_browser() {
        let mut s = global_scope();
        assert!(!row_modified(
            &s.edit,
            "vid_fullscreen",
            Some(ManagedField::Fullscreen)
        ));
        // Setting the engine default does not create a redundant override.
        assert!(!set_option_value(&mut s, "vid_fullscreen", "true"));
        assert_eq!(s.edit.fullscreen, None);
        assert!(set_option_value(&mut s, "vid_fullscreen", "false"));
        assert_eq!(s.edit.fullscreen, Some(false));
        assert_eq!(
            current_value(&s.edit, "vid_fullscreen", Some(ManagedField::Fullscreen)).as_deref(),
            Some("false")
        );
        assert!(row_modified(
            &s.edit,
            "vid_fullscreen",
            Some(ManagedField::Fullscreen)
        ));
        assert!(reset_option(&mut s, "vid_fullscreen"));
        assert_eq!(s.edit.fullscreen, None);

        assert!(set_option_value(&mut s, "vid_maxfps", "0"));
        assert_eq!(s.edit.max_fps, Some(0));
        assert!(set_option_value(&mut s, "vid_maxfps", "1000"));
        assert_eq!(s.edit.max_fps, Some(1000));

        assert!(set_option_value(&mut s, "gl_texture_filter", "5"));
        assert_eq!(s.edit.texture_filter, Some(5));
        assert!(!set_option_value(&mut s, "gl_texture_filter", "7"));
        assert_eq!(s.edit.texture_filter, Some(5));

        assert!(set_option_value(&mut s, "snd_musicvolume", "0.5"));
        assert_eq!(s.edit.music_volume, Some(0.5));
        assert!(set_option_value(&mut s, "r_dynlights", "false"));
        assert_eq!(s.edit.dynamic_lights, Some(false));
    }

    #[test]
    fn resolution_is_edited_as_a_valid_pair() {
        let mut global = GameSettings {
            width: Some(3840),
            height: Some(2160),
            ..Default::default()
        };
        let mut s = scope(Some(global.clone()));
        // A profile inheriting the global 3840x2160 pair keeps its height when
        // only the width is changed, and stores both dimensions for launch.
        assert!(set_option_value(&mut s, "vid_defwidth", "2560"));
        assert_eq!((s.edit.width, s.edit.height), (Some(2560), Some(2160)));
        assert!(!s.edit.overrides.contains_key("vid_defwidth"));
        assert!(reset_option(&mut s, "vid_defwidth"));
        assert_eq!((s.edit.width, s.edit.height), (None, None));

        let mut g = global_scope();
        g.edit.height = Some(1440);
        assert!(set_option_value(&mut g, "vid_defwidth", "2560"));
        assert_eq!((g.edit.width, g.edit.height), (Some(2560), Some(1440)));
        global.height = Some(1440);
        let _ = global;
    }

    #[test]
    fn crosshair_and_override_semantics() {
        // Profiles inheriting global values fall back to the global override.
        let mut global = GameSettings::default();
        global.overrides.insert("gl_tonemap".into(), "1".into());
        let mut s = scope(Some(global));
        let def = catalog::catalog().option("gl_tonemap").unwrap();
        assert_eq!(
            baseline_value(&s, "gl_tonemap", Some(def), None).as_deref(),
            Some("1")
        );
        assert!(set_option_value(&mut s, "gl_tonemap", "3"));
        assert_eq!(
            s.edit.overrides.get("gl_tonemap").map(String::as_str),
            Some("3")
        );
        assert!(reset_option(&mut s, "gl_tonemap"));
        assert!(!s.edit.overrides.contains_key("gl_tonemap"));
        // Setting an unmanaged option back to its inherited baseline removes
        // the override instead of storing a redundant value.
        assert!(set_option_value(&mut s, "gl_tonemap", "3"));
        assert!(set_option_value(&mut s, "gl_tonemap", "1"));
        assert!(!s.edit.overrides.contains_key("gl_tonemap"));

        // Crosshair 0/1 uses the quick bool field; other styles become an
        // override so the engine receives the style number.
        let mut g = global_scope();
        assert!(set_option_value(&mut g, "crosshair", "5"));
        assert_eq!(g.edit.crosshair, None);
        assert_eq!(
            g.edit.overrides.get("crosshair").map(String::as_str),
            Some("5")
        );
        assert!(set_option_value(&mut g, "crosshair", "0"));
        assert_eq!(g.edit.crosshair, Some(false));
        assert!(!g.edit.overrides.contains_key("crosshair"));
        // The catalog default is crosshair=1; selecting it clears the override.
        assert!(set_option_value(&mut g, "crosshair", "1"));
        assert_eq!(g.edit.crosshair, None);
        assert!(set_option_value(&mut g, "crosshair", "0"));
        assert!(reset_option(&mut g, "crosshair"));
        assert_eq!(g.edit.crosshair, None);
    }

    #[test]
    fn wad_config_value_is_used_as_reset_baseline() {
        let mut s = global_scope();
        Arc::make_mut(&mut s.wad_cvars).push(WadCvar {
            cvar: "pb_setting".into(),
            value: "5".into(),
            section: "doom.player.mod".into(),
            section_label: "Player · mod",
        });
        // No override yet: the saved config value is the effective baseline.
        assert_eq!(current_value(&s.edit, "pb_setting", None), None);
        let def = None;
        let wad = s.wad_cvars.first();
        assert_eq!(
            baseline_value(&s, "pb_setting", def, wad).as_deref(),
            Some("5")
        );
        assert!(set_option_value(&mut s, "pb_setting", "7"));
        assert_eq!(
            s.edit.overrides.get("pb_setting").map(String::as_str),
            Some("7")
        );
        assert!(set_option_value(&mut s, "pb_setting", "5"));
        assert!(!s.edit.overrides.contains_key("pb_setting"));
        assert!(!set_option_value(&mut s, "pb_setting", "+quit"));
        assert!(!s.edit.overrides.contains_key("pb_setting"));
    }

    #[test]
    fn custom_cvar_validation_and_counts() {
        let mut s = global_scope();
        assert!(validate_cvar_name("pb_setting"));
        assert!(!validate_cvar_name("bad name"));
        assert!(validate_cvar_value("5"));
        assert!(!validate_cvar_value(""));
        assert!(!validate_cvar_value("+quit"));
        s.edit.overrides.insert("pb_setting".into(), "5".into());
        s.edit.overrides.insert("gl_tonemap".into(), "2".into());
        assert_eq!(custom_overrides(&s).len(), 1);
        assert_eq!(wad_changed_count(&s), 1);
        assert_eq!(total_changed_count(&s), 2);
    }

    #[test]
    fn color_parsing_and_search_match() {
        assert_eq!(parse_color("ff 00 1a"), Some([255, 0, 26]));
        assert_eq!(parse_color("nope"), None);
        let cat = catalog::catalog();
        let def = cat.option("cl_run").unwrap();
        assert!(option_matches(def, "always run"));
        assert!(option_matches(def, "cl_run"));
        let snd = cat.option("snd_musicvolume").unwrap();
        assert!(option_matches(snd, "controls music volume"));
        assert!(!option_matches(def, "no-such-thing-xyz"));
    }
}

#[cfg(test)]
mod mod_option_tests {
    use super::*;

    fn mod_scope(global: Option<GameSettings>) -> OptionsScope {
        OptionsScope {
            profile_id: Some("p1".into()),
            title: "Test".into(),
            is_global: false,
            inherit_global: global.is_some(),
            edit: GameSettings::default(),
            global,
            config_path: std::path::PathBuf::new(),
            config_name: String::new(),
            ini: Arc::new(IniValues::default()),
            game_prefix: None,
            keymap_prefix: "doom".into(),
            snapshot_path: std::path::PathBuf::new(),
            ingame_cvars: BTreeSet::new(),
            ingame_bindings: BTreeSet::new(),
            wad_cvars: Arc::new(Vec::new()),
            mod_keybinds: Arc::new(Vec::new()),
            mod_keybinds_loading: false,
            mod_options: Arc::new(Vec::new()),
            mod_options_loading: false,
        }
    }

    fn mod_def(cvar: &str, flag_bit: Option<u8>) -> ModOptionDef {
        ModOptionDef {
            cvar: cvar.to_string(),
            label: "Cool option".to_string(),
            desc: "A custom mod option.".to_string(),
            group: "Spawn Settings".to_string(),
            kind: OptionKind::Enum,
            choices: bool_choices_for_test(),
            min: 0.0,
            max: 1.0,
            step: 1.0,
            decimals: 0,
            default: "false".to_string(),
            flag_bit,
        }
    }

    fn bool_choices_for_test() -> Vec<(String, String)> {
        vec![
            ("false".to_string(), "Off".to_string()),
            ("true".to_string(), "On".to_string()),
        ]
    }

    #[test]
    fn mod_option_edits_and_inherits_baseline() {
        let mut global = GameSettings::default();
        global
            .overrides
            .insert("pb_cool".to_string(), "true".to_string());
        let mut s = mod_scope(Some(global));
        let def = mod_def("pb_cool", None);
        assert_eq!(mod_option_baseline_raw(&s, &def), "true");
        assert!(!mod_option_modified(&s, &def));

        assert!(set_mod_option_value(&mut s, &def, "false"));
        assert!(mod_option_modified(&s, &def));
        assert_eq!(
            s.edit.overrides.get("pb_cool").map(String::as_str),
            Some("false")
        );
        assert!(reset_mod_option(&mut s, &def));
        assert!(s.edit.overrides.is_empty());

        // Setting the inherited baseline value does not create an override.
        assert!(!set_mod_option_value(&mut s, &def, "true"));
        assert!(s.edit.overrides.is_empty());
    }

    #[test]
    fn mod_in_game_marker_comes_from_profile_layer() {
        let mut s = mod_scope(None);
        let def = ModOptionDef {
            kind: OptionKind::Number,
            default: "1".to_string(),
            ..mod_def("pb_cool", None)
        };
        s.edit.overrides.insert("pb_cool".into(), "5".into());
        s.ingame_cvars.insert("pb_cool".into());
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "5");
        assert!(info.in_game);
        assert!(mod_option_modified(&s, &def));
        // Editing in WADlock replaces it and clears the In-game marker.
        assert!(set_mod_option_value(&mut s, &def, "7"));
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "7");
        assert!(!info.in_game);
        // Setting the baseline again drops the override.
        assert!(mod_profile_value_info(&s, &def).is_some());
        assert!(set_mod_option_value(&mut s, &def, "1"));
        assert!(!s.edit.overrides.contains_key("pb_cool"));
        assert!(mod_profile_value_info(&s, &def).is_none());
    }

    #[test]
    fn resetting_mod_option_clears_runtime_value() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("uzdoom.runtime.ini");
        std::fs::write(&runtime, "[Doom.Player.Mod]\npb_cool=5\nother=1\n").unwrap();
        let mut s = mod_scope(None);
        s.game_prefix = Some("doom".into());
        s.config_path = runtime.clone();
        s.snapshot_path = dir.path().join("snapshot.json");
        s.ini = Arc::new(IniValues::parse("[Doom.Player.Mod]\npb_cool=5\nother=1\n"));
        s.wad_cvars = Arc::new(catalog::wad_section_cvars(&s.ini, "doom"));
        let def = ModOptionDef {
            kind: OptionKind::Number,
            default: "1".to_string(),
            ..mod_def("pb_cool", None)
        };
        assert!(set_mod_option_value(&mut s, &def, "7"));
        assert!(reset_mod_option(&mut s, &def));
        assert!(mod_profile_value_info(&s, &def).is_none());
        assert_eq!(mod_option_baseline_raw(&s, &def), "1");
        let text = std::fs::read_to_string(&runtime).unwrap();
        assert!(!text.contains("pb_cool"));
        assert!(text.contains("other=1\n"));
    }

    #[test]
    fn mod_flag_options_toggle_shared_bitmask() {
        let mut s = mod_scope(None);
        let bit0 = mod_def("pb_filter", Some(0));
        let bit1 = mod_def("pb_filter", Some(1));
        assert!(!mod_option_modified(&s, &bit0));
        assert!(!mod_option_modified(&s, &bit1));

        assert!(set_mod_flag_value(&mut s, &bit0, true));
        assert_eq!(
            s.edit.overrides.get("pb_filter").map(String::as_str),
            Some("1")
        );
        assert!(mod_option_modified(&s, &bit0));
        assert!(!mod_option_modified(&s, &bit1));

        assert!(set_mod_flag_value(&mut s, &bit1, true));
        assert_eq!(
            s.edit.overrides.get("pb_filter").map(String::as_str),
            Some("3")
        );
        assert!(mod_option_modified(&s, &bit1));

        // Resetting bit 0 leaves bit 1 on (value 2).
        assert!(reset_mod_option(&mut s, &bit0));
        assert_eq!(
            s.edit.overrides.get("pb_filter").map(String::as_str),
            Some("2")
        );
        assert!(!mod_option_modified(&s, &bit0));
        assert!(mod_option_modified(&s, &bit1));

        // Turning the last changed bit back to the baseline drops the override.
        assert!(set_mod_flag_value(&mut s, &bit1, false));
        assert!(s.edit.overrides.is_empty());
        assert!(!mod_option_modified(&s, &bit1));
    }

    #[test]
    fn mod_baseline_labels_use_global_override_or_cvarinfo_default() {
        let mut s = mod_scope(None);
        let mut def = mod_def("pb_cool", None);
        def.default = "7".to_string();
        let (raw, source) = mod_baseline_info(&s, &def);
        assert_eq!(raw, "7");
        assert_eq!(baseline_label(&s, source), "Mod default");
        let mut global = GameSettings::default();
        global.overrides.insert("pb_cool".into(), "5".into());
        s.inherit_global = true;
        s.global = Some(global);
        let (raw, source) = mod_baseline_info(&s, &def);
        assert_eq!(raw, "5");
        assert_eq!(baseline_label(&s, source), "Global");
        s.edit.overrides.insert("pb_cool".into(), "9".into());
        s.ingame_cvars.insert("pb_cool".into());
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "9");
        assert!(info.in_game);

        // Mod choices with reserved labels are disambiguated too.
        let mut enum_def = mod_def("pb_mode", None);
        enum_def.choices = vec![
            ("0".into(), "Default".into()),
            ("1".into(), "Off".into()),
            ("2".into(), "Global".into()),
        ];
        enum_def.default = "0".into();
        assert_eq!(mod_choice_label(&enum_def, "0"), "Default (0)");
        assert_eq!(mod_choice_label(&enum_def, "2"), "Global (2)");
        assert_eq!(
            mod_baseline_note(&s, &enum_def, "0", BaselineSource::ModDefault),
            "Mod default: Default (0)"
        );
    }

    #[test]
    fn numeric_text_precision_keeps_finer_values_than_slider_step() {
        assert_eq!(numeric_text_decimals(0), 0);
        assert_eq!(numeric_text_decimals(1), 6);
        assert_eq!(format_number(0.16, 1), "0.2");
        assert_eq!(format_number(0.16, numeric_text_decimals(1)), "0.16");
        assert_eq!(
            format_number(0.123456, numeric_text_decimals(2)),
            "0.123456"
        );
        assert_eq!(format_number(2.0, numeric_text_decimals(1)), "2");
        assert_eq!(format_number(-0.0000001, numeric_text_decimals(1)), "0");
    }

    #[test]
    fn mod_options_match_search_terms() {
        let def = mod_def("pb_cool", None);
        assert!(mod_option_matches(&def, "project-brutality.zip", "cool"));
        assert!(mod_option_matches(&def, "Project Brutality", "brutality"));
        assert!(mod_option_matches(&def, "mod", "spawn settings"));
        assert!(mod_option_matches(&def, "mod", "custom mod"));
        assert!(!mod_option_matches(&def, "mod", "unrelated"));
    }
}

#[cfg(test)]
mod keymap_ui_tests {
    use super::*;

    fn keymap_scope(global: Option<GameSettings>) -> OptionsScope {
        OptionsScope {
            profile_id: Some("p1".into()),
            title: "Test".into(),
            is_global: false,
            inherit_global: global.is_some(),
            edit: GameSettings::default(),
            global,
            config_path: std::path::PathBuf::new(),
            config_name: String::new(),
            ini: Arc::new(IniValues::default()),
            game_prefix: None,
            keymap_prefix: "doom".into(),
            snapshot_path: std::path::PathBuf::new(),
            ingame_cvars: BTreeSet::new(),
            ingame_bindings: BTreeSet::new(),
            wad_cvars: Arc::new(Vec::new()),
            mod_keybinds: Arc::new(Vec::new()),
            mod_keybinds_loading: false,
            mod_options: Arc::new(Vec::new()),
            mod_options_loading: false,
        }
    }

    #[test]
    fn keymap_bind_unbind_reset_and_layer_inheritance() {
        let mut global_settings = GameSettings::default();
        global_settings.keymap.set(BindingKind::Game, "w", "+use");
        let mut s = keymap_scope(Some(global_settings));
        let baseline = keymap_baseline(&s);
        assert_eq!(baseline.get(BindingKind::Game, "w"), Some("+use"));
        assert_eq!(baseline.get(BindingKind::Game, "e"), Some("+use"));
        assert_eq!(baseline.get(BindingKind::Game, "q"), None);

        // Rebinding an inherited Global key creates a profile override; adding
        // another key to the action works without clearing the first.
        assert!(keymap_bind_key(
            &mut s,
            &baseline,
            BindingKind::Game,
            "q",
            "+forward"
        ));
        assert_eq!(s.edit.keymap.get(BindingKind::Game, "q"), Some("+forward"));
        assert!(keymap_bind_key(
            &mut s,
            &baseline,
            BindingKind::Game,
            "w",
            "+forward"
        ));
        assert_eq!(s.edit.keymap.get(BindingKind::Game, "w"), Some("+forward"));

        // Removing a key that exists in the baseline stores a tombstone so the
        // inherited binding does not come back.
        assert!(keymap_unbind_key(
            &mut s,
            &baseline,
            BindingKind::Game,
            "w",
            "+use"
        ));
        assert_eq!(s.edit.keymap.get(BindingKind::Game, "w"), Some(""));
        assert!(keymap_unbind_key(
            &mut s,
            &baseline,
            BindingKind::Game,
            "q",
            "+forward"
        ));
        assert_eq!(s.edit.keymap.get(BindingKind::Game, "q"), None);

        // Set an in-game marker and make sure resetting the action clears both
        // the override and the marker.
        s.edit.keymap.set(BindingKind::Game, "y", "+jump");
        s.ingame_bindings
            .insert(keymap::binding_marker(BindingKind::Game, "y"));
        assert!(keymap_reset_action(
            &mut s,
            &baseline,
            BindingKind::Game,
            "+jump"
        ));
        assert!(!s.ingame_bindings.contains("bindings:y"));
    }

    #[test]
    fn keymap_capture_maps_keys_and_mouse_buttons() {
        assert_eq!(egui_key_to_binding_id(egui::Key::W).as_deref(), Some("w"));
        assert_eq!(
            egui_key_to_binding_id(egui::Key::OpenBracket).as_deref(),
            Some("leftbracket")
        );
        assert_eq!(
            egui_key_to_binding_id(egui::Key::ControlLeft).as_deref(),
            Some("ctrl")
        );
        assert_eq!(
            egui_key_to_binding_id(egui::Key::F12).as_deref(),
            Some("f12")
        );
        assert_eq!(keylayout::display_key_label("mouse1"), "Mouse 1");
        assert_eq!(keymap::config_key_name("equals"), "Equals");
    }

    #[test]
    fn capture_uses_system_layout_text_and_physical_fallback() {
        use egui::Key;
        // German layout: '#' is the physical US backslash key; UZDoom receives
        // it through its scancode fallback, so the stored key id is backslash
        // (the UI layout label displays '#').
        assert_eq!(
            capture_key_id(Key::Backslash, Some(Key::Backslash), Some("#")).as_deref(),
            Some("\\")
        );
        // German '+' is the physical US right-bracket key.
        assert_eq!(
            capture_key_id(Key::CloseBracket, Some(Key::CloseBracket), Some("+")).as_deref(),
            Some("rightbracket")
        );
        // German 'ü' is the physical US left-bracket key.
        assert_eq!(
            capture_key_id(Key::OpenBracket, Some(Key::OpenBracket), Some("ü")).as_deref(),
            Some("leftbracket")
        );
        // Letters follow the system layout logically (QWERTZ Z).
        assert_eq!(
            capture_key_id(Key::Z, Some(Key::Y), Some("z")).as_deref(),
            Some("z")
        );
        // '/' is in UZDoom's keysym table, so the logical symbol wins even
        // though it sits on another physical key.
        assert_eq!(
            capture_key_id(Key::Slash, Some(Key::Num7), Some("/")).as_deref(),
            Some("/")
        );
        assert_eq!(
            capture_key_id(Key::Minus, Some(Key::Slash), Some("-")).as_deref(),
            Some("-")
        );
    }

    #[test]
    fn keymap_capture_consumes_the_key_event_and_replaces_the_key() {
        let mut scope = keymap_scope(None);
        let baseline = keymap_baseline(&scope);
        let mut opt_ui = OptionsUiState {
            keymap_capture: Some(KeymapCapture {
                kind: BindingKind::Game,
                command: "+reload".into(),
                action_label: "Reload".into(),
                replace_key: Some("r".into()),
                started_frame: 0,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut changed = false;
        let mut events_left = 0;
        for frame in 0..2 {
            let mut raw = egui::RawInput::default();
            if frame == 1 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::K,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut output = ctx.run_ui(raw, |ui| {
                changed = process_keymap_capture(ui, &mut scope, &mut opt_ui, &baseline);
                events_left = ui.input(|i| i.events.len());
            });
            output.textures_delta.clear();
        }
        assert!(changed);
        assert!(opt_ui.keymap_capture.is_none());
        assert_eq!(events_left, 0);
        assert_eq!(
            scope.edit.keymap.get(BindingKind::Game, "k"),
            Some("+reload")
        );
        // R was the vanilla reload key, so replacing it stores an unbind tombstone.
        assert_eq!(scope.edit.keymap.get(BindingKind::Game, "r"), Some(""));
    }

    #[test]
    fn keymap_capture_consumes_printed_text_for_layout_symbols() {
        let mut scope = keymap_scope(None);
        let baseline = keymap_baseline(&scope);
        let mut opt_ui = OptionsUiState {
            keymap_capture: Some(KeymapCapture {
                kind: BindingKind::Game,
                command: "+use".into(),
                action_label: "Use".into(),
                replace_key: None,
                started_frame: 0,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut changed = false;
        let mut events_left = 0;
        for frame in 0..2 {
            let mut raw = egui::RawInput::default();
            if frame == 1 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Backslash,
                    physical_key: Some(egui::Key::Backslash),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
                raw.events.push(egui::Event::Text("#".into()));
            }
            let mut output = ctx.run_ui(raw, |ui| {
                changed = process_keymap_capture(ui, &mut scope, &mut opt_ui, &baseline);
                events_left = ui.input(|i| i.events.len());
            });
            output.textures_delta.clear();
        }
        assert!(changed);
        assert!(opt_ui.keymap_capture.is_none());
        assert_eq!(events_left, 0);
        assert_eq!(scope.edit.keymap.get(BindingKind::Game, "\\"), Some("+use"));
    }

    #[test]
    fn keymap_actions_include_mod_keyconf_actions() {
        let mut s = keymap_scope(None);
        Arc::make_mut(&mut s.mod_keybinds).push(ModKeybindSource {
            mod_name: "Cool Mod".into(),
            mod_path: std::path::PathBuf::from("/tmp/cool.pk3"),
            actions: vec![wadlock_core::keymap::ModKeybindAction {
                label: "Kick".into(),
                command: "+kick".into(),
                group: "Cool Controls".into(),
                default_key: Some("q".into()),
            }],
        });
        let actions = keymap_actions(&s);
        let kick = actions
            .iter()
            .find(|row| row.command == "+kick")
            .expect("kick action");
        assert_eq!(kick.label, "Kick");
        assert_eq!(kick.group, "Cool Mod · Cool Controls");
        assert_eq!(kick.mod_default_key.as_deref(), Some("q"));
    }

    #[test]
    fn keymap_conflict_warnings_detect_overwrites_and_mod_defaults() {
        let mut s = keymap_scope(None);
        let baseline = keymap_baseline(&s);
        let effective = keymap_effective(&s, &baseline);
        let (key, existing) = effective
            .section(BindingKind::Game)
            .and_then(|map| map.iter().next())
            .map(|(key, command)| (key.clone(), command.clone()))
            .expect("vanilla gameplay binding");
        let warning = keymap_bind_conflict_warning(&s, &baseline, BindingKind::Game, &key, "+use")
            .expect("overwriting a bound key warns");
        assert!(warning.contains("+use"));
        assert!(
            keymap_bind_conflict_warning(&s, &baseline, BindingKind::Game, &key, &existing)
                .is_none()
        );
        let free_key = ["kpenter", "f12", "f11", "pause", "scroll"]
            .into_iter()
            .find(|key| effective.get(BindingKind::Game, key).is_none())
            .expect("an unbound vanilla key");
        assert!(
            keymap_bind_conflict_warning(&s, &baseline, BindingKind::Game, free_key, "+use")
                .is_none()
        );

        Arc::make_mut(&mut s.mod_keybinds).push(ModKeybindSource {
            mod_name: "Cool Mod".into(),
            mod_path: std::path::PathBuf::from("/tmp/cool.pk3"),
            actions: vec![wadlock_core::keymap::ModKeybindAction {
                label: "Kick".into(),
                command: "+kick".into(),
                group: String::new(),
                default_key: Some(key.clone()),
            }],
        });
        let effective = keymap_effective(&s, &baseline);
        let kick = keymap_actions(&s)
            .into_iter()
            .find(|row| row.command == "+kick")
            .expect("mod action");
        assert_eq!(keymap_default_conflict(&kick, &effective), Some(existing));
    }
}
