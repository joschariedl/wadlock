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
    self, Align, Align2, CornerRadius, DragValue, Frame, Label, Layout, Margin, RichText,
    ScrollArea, Sense, Slider, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use wadlock_core::catalog::{self, IniValues, ManagedField, OptionDef, OptionKind, WadCvar};
use wadlock_core::keymap::{self, BindingKind, Keymap, ModKeybindSource};
use wadlock_core::mod_options::{ModActionDef, ModOptionDef, ModOptionSource};
use wadlock_core::model::{GameFamily, GameSettings, Profile};
use wadlock_core::settings::{validate_cvar_name, validate_cvar_value};
use wadlock_core::sync;
use wadlock_core::util;

use crate::app::{KeymapBindNotice, KeymapCapture, OptionsUiState, WadlockApp};
use crate::keylayout;
use crate::options::row_divider;
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path,
};

const MODS_CATEGORY: &str = "mods";
const WAD_CATEGORY: &str = "wad";
const KEYMAP_CATEGORY: &str = "keymap";

/// Sticky category rail width on wide layouts. Includes the 13 px allocated
/// solid-scrollbar gutter (6 px inner margin + 6 px bar + 1 px outer) so
/// labels/badges keep the previous 232 px content width and the scrollbar
/// never sits on top of them.
const OPTIONS_CATEGORY_RAIL_WIDTH: f32 = 245.0;

/// Everything the explorer needs while editing either global defaults or one
/// profile's settings.
pub(crate) struct OptionsScope {
    /// `None` = global defaults, `Some(id)` = that profile's settings.
    profile_id: Option<String>,
    title: String,
    is_global: bool,
    inherit_global: bool,
    /// Working copy of the settings being edited.
    edit: GameSettings,
    /// Working copy of Global defaults for profile scopes. It is used for
    /// the inherited-Global baseline (when `inherit_global` is true), and can
    /// also be updated by Set as Global even when the profile is standalone.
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
    /// Validation errors for the effective layered settings, computed once
    /// per scope build instead of cloning/overlaying settings every frame.
    validation_errors: Arc<Vec<String>>,
    /// Per-scope filtered/grouped row caches. Rebuilt only when this scope is
    /// rebuilt or a view filter changes; edits consume the scope on commit.
    derived: OptionsDerivedCache,
    /// Success message queued by Set as Global and shown after the scope is
    /// committed to application state.
    pending_toast: Option<String>,
}

#[derive(Default)]
struct OptionsDerivedCache {
    categories: Option<Arc<Vec<CategoryEntry>>>,
    total_changed: Option<usize>,
    catalog_rows: Option<Arc<CatalogRowsCache>>,
    mod_rows: Option<Arc<ModRowsCache>>,
    wad_rows: Option<Arc<WadRowsCache>>,
    search: Option<Arc<SearchResultsCache>>,
}

type RowHeightKey = (u64, u32);

/// Stable, allocation-free key hash for virtualized row height caches.
fn row_hash(parts: &[&str]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Clone, Copy)]
struct CatalogRow {
    option_index: usize,
    key: u64,
}

fn catalog_row(option_index: usize, def: &OptionDef) -> CatalogRow {
    CatalogRow {
        option_index,
        key: row_hash(&["option", &def.cvar]),
    }
}

struct CatalogRowsCache {
    category: String,
    modified_only: bool,
    changed_count: usize,
    total: usize,
    groups: Vec<(String, Vec<CatalogRow>)>,
}

#[derive(Clone, Copy)]
enum ModRowIndex {
    Option(usize),
    Action(usize),
}

#[derive(Clone, Copy)]
struct ModRow {
    index: ModRowIndex,
    key: u64,
}

fn mod_option_height_key(prefix: &str, mod_name: &str, def: &ModOptionDef) -> u64 {
    let flag = def.flag_bit.map(|bit| bit.to_string());
    row_hash(&[
        prefix,
        mod_name,
        &def.group,
        &def.cvar,
        &def.label,
        flag.as_deref().unwrap_or(""),
    ])
}

fn mod_action_height_key(prefix: &str, mod_name: &str, action: &ModActionDef) -> u64 {
    row_hash(&[prefix, mod_name, &action.group, &action.command])
}

struct ModSourceRows {
    source_index: usize,
    groups: Vec<(String, Vec<ModRow>)>,
}

struct ModRowsCache {
    modified_only: bool,
    options_ptr: usize,
    total: usize,
    total_actions: usize,
    changed_count: usize,
    sources: Vec<ModSourceRows>,
    any_visible: bool,
}

struct WadRow {
    cvar: WadCvar,
    key: u64,
}

fn wad_row(cvar: WadCvar) -> WadRow {
    let key = row_hash(&["wad", &cvar.section, &cvar.cvar]);
    WadRow { cvar, key }
}

struct WadRowsCache {
    modified_only: bool,
    wad_ptr: usize,
    dynamic_changed: usize,
    custom_changed: usize,
    filtered: Vec<WadRow>,
}

struct SearchCatalogSection {
    heading: String,
    groups: Vec<(String, Vec<CatalogRow>)>,
}

struct SearchModOption {
    mod_name: String,
    def: ModOptionDef,
    key: u64,
}

struct SearchModAction {
    mod_name: String,
    action: ModActionDef,
    key: u64,
}

struct SearchResultsCache {
    query: String,
    modified_only: bool,
    wad_ptr: usize,
    options_ptr: usize,
    catalog_sections: Vec<SearchCatalogSection>,
    wad_matches: Vec<WadRow>,
    custom_matches: Vec<(String, String)>,
    mod_matches: Vec<SearchModOption>,
    mod_action_matches: Vec<SearchModAction>,
    keymap_matches: Vec<KeymapActionRow>,
    keymap_baseline: Keymap,
    total_matches: usize,
}

impl OptionsScope {
    fn cached_category_entries(&mut self) -> Arc<Vec<CategoryEntry>> {
        if let Some(entries) = &self.derived.categories {
            return Arc::clone(entries);
        }
        let entries = Arc::new(category_entries(self));
        self.derived.categories = Some(Arc::clone(&entries));
        entries
    }

    fn cached_total_changed_count(&mut self) -> usize {
        if let Some(changed) = self.derived.total_changed {
            return changed;
        }
        let changed = total_changed_count(self);
        self.derived.total_changed = Some(changed);
        changed
    }

    fn cached_catalog_rows(
        &mut self,
        category_id: &str,
        modified_only: bool,
    ) -> Option<Arc<CatalogRowsCache>> {
        if let Some(cached) = &self.derived.catalog_rows
            && cached.category == category_id
            && cached.modified_only == modified_only
        {
            return Some(Arc::clone(cached));
        }
        let rows = Arc::new(build_catalog_rows(self, category_id, modified_only)?);
        self.derived.catalog_rows = Some(Arc::clone(&rows));
        Some(rows)
    }

    fn cached_mod_rows(&mut self, modified_only: bool) -> Arc<ModRowsCache> {
        let options_ptr = Arc::as_ptr(&self.mod_options) as usize;
        if let Some(cached) = &self.derived.mod_rows
            && cached.modified_only == modified_only
            && cached.options_ptr == options_ptr
        {
            return Arc::clone(cached);
        }
        let rows = Arc::new(build_mod_rows(self, modified_only, options_ptr));
        self.derived.mod_rows = Some(Arc::clone(&rows));
        rows
    }

    fn cached_wad_rows(&mut self, modified_only: bool) -> Arc<WadRowsCache> {
        let wad_ptr = Arc::as_ptr(&self.wad_cvars) as usize;
        if let Some(cached) = &self.derived.wad_rows
            && cached.modified_only == modified_only
            && cached.wad_ptr == wad_ptr
        {
            return Arc::clone(cached);
        }
        let rows = Arc::new(build_wad_rows(self, modified_only, wad_ptr));
        self.derived.wad_rows = Some(Arc::clone(&rows));
        rows
    }

    fn cached_search_results(
        &mut self,
        query: &str,
        modified_only: bool,
    ) -> Arc<SearchResultsCache> {
        let wad_ptr = Arc::as_ptr(&self.wad_cvars) as usize;
        let options_ptr = Arc::as_ptr(&self.mod_options) as usize;
        if let Some(cached) = &self.derived.search
            && cached.query == query
            && cached.modified_only == modified_only
            && cached.wad_ptr == wad_ptr
            && cached.options_ptr == options_ptr
        {
            return Arc::clone(cached);
        }
        let results = Arc::new(build_search_results(self, query, modified_only));
        self.derived.search = Some(Arc::clone(&results));
        results
    }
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
        let old_scope = self.ui.options.scope_profile.clone();
        if let Some(selected) = &self.ui.options.scope_profile
            && !profiles.iter().any(|(id, _)| id == selected)
        {
            self.ui.options.scope_profile = None;
        }

        // Title + scope picker. Stack the picker under the title on narrower
        // windows and constrain the heading column beside it at wide widths so
        // the subtitle wraps instead of running beneath the dropdown.
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                right: 24,
                top: 20,
                bottom: 4,
            })
            .show(ui, |ui| {
                let subtitle = "Browse every UZDoom engine, game, mod and custom option, plus key bindings. Vanilla UZDoom defaults are the baseline; Global defaults override them, and profile or in-game edits override Global until reset. Set as Global copies a profile value up to Global defaults.";
                if ui.available_width() < 880.0 {
                    h1(ui, "UZDoom Options");
                    ui.add_space(1.0);
                    ui.add(
                        Label::new(
                            RichText::new(subtitle)
                                .font(theme::body(13.0))
                                .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    options_scope_picker(
                        ui,
                        &mut self.ui.options.scope_profile,
                        &profiles,
                    );
                } else {
                    ui.horizontal_top(|ui| {
                        let left_w = (ui.available_width() - 292.0).max(280.0);
                        ui.allocate_ui_with_layout(
                            vec2(left_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(left_w);
                                h1(ui, "UZDoom Options");
                                ui.add_space(1.0);
                                ui.add(
                                    Label::new(
                                        RichText::new(subtitle)
                                            .font(theme::body(13.0))
                                            .color(TEXT_FAINT),
                                    )
                                    .wrap(),
                                );
                            },
                        );
                        options_scope_picker(
                            ui,
                            &mut self.ui.options.scope_profile,
                            &profiles,
                        );
                    });
                }
            });

        if self.ui.options.scope_profile != old_scope {
            self.ui.options.keymap_capture = None;
            self.ui.options.keymap_capture_gamepad = None;
            self.ui.options.keymap_warning = None;
        }

        // Trigger the background profile scan so Mod options are discovered
        // even when this top-level view is opened directly on a profile scope
        // (the profile All options tab already does the same via detail_view).
        if let Some(id) = self.ui.options.scope_profile.clone()
            && let Some(profile) = self.state.profile(&id).cloned()
        {
            let _ = self.report_for(&profile);
        }

        let scope_key = self.ui.options.scope_profile.clone();
        let mut scope = self.cached_options_scope(scope_key.clone());
        let mut local_ui = std::mem::take(&mut self.ui.options);
        let categories = scope.cached_category_entries();
        let total_changed = scope.cached_total_changed_count();

        // Search + filter row.
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                right: 24,
                top: 4,
                bottom: 10,
            })
            .show(ui, |ui| {
                explorer_controls(ui, &mut local_ui, &scope, false, total_changed);
            });

        let category_id = local_ui.category.clone();
        let changed = if ui.available_width() >= 990.0 {
            // Wide: sticky category rail on the left, independently scrolling
            // content on the right.
            let mut wide_changed = false;
            ui.horizontal_top(|ui| {
                let body_h = ui.available_height().max(200.0);
                // The category rail uses a solid, subtle scrollbar so egui
                // reserves its width and never draws the bar over category
                // names or change badges. The rail is wider by the allocated
                // gutter (6 + 6 + 1 px) so labels keep their original 232 px
                // content width.
                ui.allocate_ui_with_layout(
                    vec2(OPTIONS_CATEGORY_RAIL_WIDTH, body_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(OPTIONS_CATEGORY_RAIL_WIDTH);
                        category_rail_scroll_area(ui, |ui| {
                            Frame::new()
                                .inner_margin(Margin {
                                    left: 20,
                                    right: 0,
                                    top: 2,
                                    bottom: 22,
                                })
                                .show(ui, |ui| {
                                    category_rail(ui, &categories, &mut local_ui.category);
                                });
                        });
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
                            {
                                let mut area = ScrollArea::vertical()
                                    .id_salt(("options-content-scroll", category_id))
                                    .auto_shrink([false, false]);
                                if let Some(y) = crate::screenshots::options_scroll_y() {
                                    area = area.vertical_scroll_offset(y);
                                }
                                area
                            },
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
                    category_chips(ui, &categories, &mut local_ui.category);
                });
            let body_h = ui.available_height().max(200.0);
            let mut narrow_changed = false;
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    theme::accent_scroll_area(
                        ui,
                        {
                            let mut area = ScrollArea::vertical()
                                .id_salt(("options-content-scroll", category_id))
                                .auto_shrink([false, false]);
                            if let Some(y) = crate::screenshots::options_scroll_y() {
                                area = area.vertical_scroll_offset(y);
                            }
                            area
                        },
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
            self.commit_options_scope(scope);
        } else {
            self.options_scope_cache = Some((scope_key, self.state_revision, scope));
        }
    }

    /// Embedded "All options" tab in the profile detail page (inside its page
    /// scroll area).
    pub(crate) fn detail_options(&mut self, ui: &mut Ui, profile: &Profile) {
        let scope_key = Some(profile.id.clone());
        let mut scope = self.cached_options_scope(scope_key.clone());
        let mut local_ui = std::mem::take(&mut self.ui.options);
        let old_category = local_ui.category.clone();
        let categories = scope.cached_category_entries();
        let total_changed = scope.cached_total_changed_count();

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let changed = total_changed;
            let changed_label = RichText::new(format!("{changed} changed"))
                .font(theme::semibold(12.5))
                .color(if changed > 0 { HIGHLIGHT } else { TEXT_FAINT });
            let subtitle = if scope.inherit_global {
                "Rows start from built-in vanilla UZDoom defaults, then Global defaults. Profile edits and in-game changes override Global; Set as Global copies a profile value up to Global defaults, and Reset to Global removes the profile value so Global applies again. Each launch writes a fresh profile config, and changes save automatically."
            } else {
                "This profile doesn't inherit Global defaults, so vanilla UZDoom defaults are the baseline. Profile edits and in-game changes override them; Set as Global copies a profile value to Global defaults without changing this profile, and reset returns an option to vanilla. Each launch writes a fresh profile config, and changes save automatically."
            };
            if ui.available_width() < 840.0 {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("All UZDoom options")
                            .font(theme::display(23.0))
                            .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(changed_label);
                    });
                });
                ui.add_space(1.0);
                ui.add(
                    Label::new(
                        RichText::new(subtitle)
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
            } else {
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
                                RichText::new(subtitle)
                                    .font(theme::body(12.5))
                                    .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(changed_label);
                    });
                });
            }
            ui.add_space(10.0);
            explorer_controls(ui, &mut local_ui, &scope, true, total_changed);
            ui.add_space(4.0);
            category_chips(ui, &categories, &mut local_ui.category);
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
            self.commit_options_scope(scope);
        } else {
            self.options_scope_cache = Some((scope_key, self.state_revision, scope));
        }
    }

    /// Embedded "Keymap" tab in the profile detail page. Uses the same
    /// layered keymap model as the Key bindings category in the options
    /// browser and Global defaults.
    pub(crate) fn detail_keymap(&mut self, ui: &mut Ui, profile: &Profile) {
        let scope_key = Some(profile.id.clone());
        let mut scope = self.cached_options_scope(scope_key.clone());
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
                        "Bindings start from vanilla UZDoom defaults, then Global defaults. Profile edits and in-game changes override Global; Set as Global copies a profile binding to Global defaults, and Reset to Global restores the inherited binding. Mod key actions appear below automatically. Changes save automatically."
                    } else {
                        "This profile doesn't inherit Global defaults, so vanilla UZDoom bindings are the baseline. Profile edits and in-game changes override them; Set as Global copies a binding to Global defaults without changing this profile, and reset returns an action to vanilla. Mod key actions appear below automatically. Changes save automatically."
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
            self.commit_options_scope(scope);
        } else {
            self.options_scope_cache = Some((scope_key, self.state_revision, scope));
        }
    }

    // ── Scope construction & persistence ──────────────────────────────────

    fn cached_options_scope(&mut self, profile_id: Option<String>) -> OptionsScope {
        if let Some((cached_key, revision, scope)) = self.options_scope_cache.take()
            && cached_key == profile_id
            && revision == self.state_revision
        {
            return scope;
        }
        self.ui.options.option_row_heights.clear();
        let timing_started = std::time::Instant::now();
        let scope = self.build_options_scope(profile_id);
        wadlock_core::util::log_timing(
            &format!(
                "options scope build {}",
                scope.profile_id.as_deref().unwrap_or("global")
            ),
            timing_started,
        );
        scope
    }

    fn build_options_scope(&mut self, profile_id: Option<String>) -> OptionsScope {
        let Some(profile_id) = profile_id.as_deref() else {
            return self.global_options_scope();
        };
        let Some((id, title, inherit, settings, iwad_id, ingame_cvars, ingame_bindings)) =
            self.state.profile(profile_id).map(|profile| {
                (
                    profile.id.clone(),
                    profile.title.clone(),
                    profile.inherit_global_settings,
                    profile.settings.clone(),
                    profile.iwad_id.clone(),
                    profile.ingame_cvars.clone(),
                    profile.ingame_bindings.clone(),
                )
            })
        else {
            return self.global_options_scope();
        };
        let config_path = self.paths.profile_runtime_config(&id);
        let snapshot_path = self.paths.profile_snapshot(&id);
        let family = iwad_id
            .as_deref()
            .and_then(|iwad_id| self.state.iwad(iwad_id))
            .map(|iwad| iwad.game)
            .unwrap_or(GameFamily::Unknown);
        let prefix = catalog::config_section_prefix(family);
        let (ini, wad_cvars) = self.cached_ini(&config_path, Some(prefix));
        let (mod_options, mod_options_loading) = self.mod_options_for_id(&id);
        let (mod_keybinds, mod_keybinds_loading) = self.mod_keybinds_for_id(&id);
        let global = Some(self.state.global_settings.clone());
        let validation_errors = {
            let effective = match &global {
                Some(global) if inherit => global.overlay(&settings),
                _ => settings.clone(),
            };
            Arc::new(validate_cvar_settings(&effective))
        };
        OptionsScope {
            profile_id: Some(id),
            title,
            is_global: false,
            inherit_global: inherit,
            edit: settings,
            global,
            config_name: "layered profile UZDoom config".to_string(),
            config_path,
            ini,
            game_prefix: Some(prefix.to_string()),
            keymap_prefix: prefix.to_string(),
            snapshot_path,
            ingame_cvars,
            ingame_bindings,
            wad_cvars,
            mod_keybinds,
            mod_keybinds_loading,
            mod_options,
            mod_options_loading,
            validation_errors,
            derived: OptionsDerivedCache::default(),
            pending_toast: None,
        }
    }

    fn global_options_scope(&mut self) -> OptionsScope {
        let config_path = self.paths.global_config.clone();
        let (ini, wad_cvars) = self.cached_ini(&config_path, None);
        let edit = self.state.global_settings.clone();
        let validation_errors = Arc::new(validate_cvar_settings(&edit));
        OptionsScope {
            profile_id: None,
            title: "Global defaults".to_string(),
            is_global: true,
            inherit_global: false,
            edit,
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
            validation_errors,
            derived: OptionsDerivedCache::default(),
            pending_toast: None,
        }
    }

    fn commit_options_scope(&mut self, scope: OptionsScope) {
        let is_global = scope.is_global;
        let profile_id = scope.profile_id;
        let OptionsScope {
            mut edit,
            ingame_cvars,
            ingame_bindings,
            global,
            pending_toast,
            ..
        } = scope;
        let mut changed = false;
        if let Some(profile_id) = profile_id {
            if let Some(profile) = self.state.profile_mut(&profile_id) {
                let settings_changed = profile.settings != edit;
                let markers_changed = !is_global
                    && (profile.ingame_cvars != ingame_cvars
                        || profile.ingame_bindings != ingame_bindings);
                if settings_changed || markers_changed {
                    if settings_changed {
                        profile.settings = std::mem::take(&mut edit);
                    }
                    if !is_global {
                        profile.ingame_cvars = ingame_cvars;
                        profile.ingame_bindings = ingame_bindings;
                    }
                    profile.touch();
                    changed = true;
                }
            }
            if let Some(global) = global
                && self.state.global_settings != global
            {
                self.state.global_settings = global;
                changed = true;
            }
        } else if self.state.global_settings != edit {
            self.state.global_settings = edit;
            changed = true;
        }
        if changed {
            self.dirty();
        }
        if let Some(text) = pending_toast {
            self.toast_success(text);
            self.ctx.request_repaint();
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

fn options_scope_picker(ui: &mut Ui, selected: &mut Option<String>, profiles: &[(String, String)]) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let selected_text = match selected {
                None => "Global defaults".to_string(),
                Some(id) => profiles
                    .iter()
                    .find(|(pid, _)| pid == id)
                    .map(|(_, title)| truncate(title, 28))
                    .unwrap_or_else(|| "Profile".to_string()),
            };
            widgets::Select::new(egui::Id::unique("options-scope-picker"), selected_text)
                .font(theme::medium(13.5))
                .width(228.0)
                .menu_width(320.0)
                .show(ui, |ui| {
                    if widgets::combo_option(ui, "Global defaults", selected.is_none()).clicked() {
                        *selected = None;
                    }
                    if !profiles.is_empty() {
                        widgets::menu_divider(ui);
                        widgets::combo_heading(ui, "PROFILES");
                    }
                    for (id, title) in profiles {
                        let is_selected = selected.as_deref() == Some(id.as_str());
                        if widgets::combo_option(ui, &truncate(title, 34), is_selected).clicked() {
                            *selected = Some(id.clone());
                        }
                    }
                });
            ui.label(
                RichText::new("Editing")
                    .font(theme::semibold(14.0))
                    .color(TEXT_MUTED),
            )
            .on_hover_text(
                "Global defaults apply to every profile that inherits them. Pick a profile to edit its own options.",
            );
        });
    });
}

fn explorer_controls(
    ui: &mut Ui,
    opt_ui: &mut OptionsUiState,
    scope: &OptionsScope,
    compact: bool,
    changed: usize,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().item_spacing.y = 8.0;
        search_field(ui, &mut opt_ui.search, if compact { 250.0 } else { 320.0 });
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
                "inherits Global".to_string()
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
                            RichText::new(if width >= 300.0 {
                                "Search options, cvars, keys, descriptions"
                            } else {
                                "Search options, cvars, keys"
                            })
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
                        .add(
                            IconBtn::ghost(Icon::Close)
                                .size(24.0)
                                .icon_scale(0.38)
                                .label("Clear search"),
                        )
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
            total: mods_total_count(scope) + mods_action_count(scope),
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

/// Solid (space-reserving) scroll area for the category rail. Floating
/// scrollbars overlay egui content, which covered category names and change
/// badges on shorter Windows displays; a narrow muted bar with its own gutter
/// keeps the rail readable while staying visually quiet.
fn category_rail_scroll_area<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let base_style = ui.style().clone();
    {
        let style = ui.style_mut();
        style.spacing.scroll.floating = false;
        style.spacing.scroll.foreground_color = true;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.bar_inner_margin = 6.0;
        style.spacing.scroll.bar_outer_margin = 1.0;
        style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, alpha(TEXT_FAINT, 140));
        style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, ACCENT_HOVER);
        style.visuals.widgets.active.fg_stroke = Stroke::new(1.0, HIGHLIGHT);
    }
    let inner = ScrollArea::vertical()
        .id_salt("options-category-rail")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_style(base_style.clone());
            add(ui)
        })
        .inner;
    ui.set_style(base_style);
    inner
}

fn category_rail(ui: &mut Ui, entries: &[CategoryEntry], selected: &mut String) {
    ui.label(
        RichText::new("CATEGORIES")
            .font(theme::semibold(10.5))
            .color(TEXT_FAINT),
    );
    ui.add_space(6.0);
    for entry in entries {
        let is_selected = selected.as_str() == entry.id;
        if category_rail_item(ui, entry, is_selected)
            .on_hover_text(format!(
                "{}  ·  {} total  ·  {} changed",
                entry.name, entry.total, entry.changed
            ))
            .clicked()
            && !is_selected
        {
            *selected = entry.id.clone();
        }
        ui.add_space(2.0);
    }
    ui.add_space(10.0);
    ui.add(
        Label::new(
            RichText::new(
                "Search looks across every category; Changed only narrows results to your overrides.",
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
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, selected, &entry.name)
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if selected {
        alpha(ACCENT, 28)
    } else if response.hovered() || response.has_focus() {
        alpha(TEXT, 14)
    } else {
        egui::Color32::TRANSPARENT
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    if response.has_focus() {
        crate::widgets::paint_focus_ring(painter, rect, 9);
    }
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

fn category_chips(ui: &mut Ui, entries: &[CategoryEntry], selected: &mut String) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for entry in entries {
            let is_selected = selected.as_str() == entry.id;
            let mut label = entry.name.clone();
            if entry.changed > 0 {
                label = format!("{}  ·  {}", entry.name, entry.changed);
            }
            if category_chip(ui, &label, is_selected)
                .on_hover_text(format!(
                    "{}  ·  {} total  ·  {} changed",
                    entry.name, entry.total, entry.changed
                ))
                .clicked()
                && !is_selected
            {
                *selected = entry.id.clone();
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
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (fill, stroke, fg) = if selected {
        (ACCENT, Stroke::NONE, ON_ACCENT)
    } else if response.hovered() || response.has_focus() {
        (CARD_HOVER, Stroke::new(1.0, BORDER_STRONG), TEXT)
    } else {
        (ELEVATED, Stroke::new(1.0, BORDER), TEXT_MUTED)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    if stroke.width > 0.0 {
        painter.rect_stroke(rect, CornerRadius::same(9), stroke, StrokeKind::Inside);
    }
    if response.has_focus() {
        crate::widgets::paint_focus_ring(painter, rect, 9);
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
        let before = changed;
        changed |= process_keymap_capture(ui, scope, opt_ui, &baseline);
        if changed && !before {
            scope.derived.search = None;
        }
    }
    if !scope.validation_errors.is_empty() {
        widgets::callout(
            ui,
            DANGER,
            Icon::Warning,
            "Fix these options before launching",
            &scope.validation_errors.join("\n"),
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
            if changed {
                opt_ui.option_row_heights.clear();
            }
            return changed;
        }
        opt_ui.category = "video".to_string();
    }
    if opt_ui.category == WAD_CATEGORY {
        changed |= wad_content(ui, scope, opt_ui);
        if changed {
            opt_ui.option_row_heights.clear();
        }
        return changed;
    }
    if cat.category(&opt_ui.category).is_none() {
        opt_ui.category = "video".to_string();
    }
    let Some(category) = cat.category(&opt_ui.category) else {
        return false;
    };
    let Some(rows) = scope.cached_catalog_rows(&category.id, opt_ui.modified_only) else {
        return false;
    };
    let changed_count = rows.changed_count;
    let total = rows.total;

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
                    RichText::new(format!("{} changed  ·  {} options", changed_count, total))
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

    if rows.groups.is_empty() {
        empty_changed_card(ui, opt_ui, "category");
        return false;
    }
    changed |= render_catalog_groups(ui, scope, &rows.groups, &mut opt_ui.option_row_heights);
    if changed {
        opt_ui.option_row_heights.clear();
    }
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
                    "Make a change here to see it, or turn off Changed only to see everything.",
                )
                .font(theme::body(13.0))
                .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            if ui.add(Btn::new("Show everything").small()).clicked() {
                opt_ui.modified_only = false;
            }
            ui.add_space(14.0);
        });
    });
}

fn build_search_results(
    scope: &OptionsScope,
    query: &str,
    modified_only: bool,
) -> SearchResultsCache {
    let cat = catalog::catalog();
    let catalog_matches: Vec<usize> = cat
        .options
        .iter()
        .enumerate()
        .filter(|(_, def)| option_matches(def, query))
        .map(|(idx, _)| idx)
        .filter(|&idx| {
            let def = &cat.options[idx];
            !modified_only || option_modified(scope, &def.cvar, Some(def))
        })
        .collect();
    let catalog_match_count = catalog_matches.len();
    let mut catalog_sections = Vec::new();
    for category in &cat.categories {
        let matches: Vec<usize> = catalog_matches
            .iter()
            .copied()
            .filter(|&idx| cat.options[idx].cat == category.id)
            .collect();
        if matches.is_empty() {
            continue;
        }
        let mut groups: Vec<(String, Vec<CatalogRow>)> = Vec::new();
        for &idx in &matches {
            let def = &cat.options[idx];
            let row = catalog_row(idx, def);
            match groups.last_mut() {
                Some((group, rows)) if group == &def.group => rows.push(row),
                _ => groups.push((def.group.clone(), vec![row])),
            }
        }
        catalog_sections.push(SearchCatalogSection {
            heading: format!("{}  ·  {}", category.name, matches.len()),
            groups,
        });
    }
    let wad_matches: Vec<WadRow> = scope
        .wad_cvars
        .iter()
        .filter(|w| {
            let hay = format!("{} {} {}", w.cvar, w.section_label, w.section).to_lowercase();
            hay.contains(query)
        })
        .filter(|w| !modified_only || wad_option_modified(scope, w))
        .cloned()
        .map(wad_row)
        .collect();
    let custom_matches: Vec<(String, String)> = custom_overrides(scope)
        .into_iter()
        .filter(|(key, value)| key.contains(query) || value.to_lowercase().contains(query))
        .collect();
    let mod_matches: Vec<SearchModOption> = scope
        .mod_options
        .iter()
        .flat_map(|source| {
            source
                .options
                .iter()
                .filter(|def| mod_option_matches(def, &source.mod_name, query))
                .filter(|def| !modified_only || mod_option_modified(scope, def))
                .map(|def| SearchModOption {
                    mod_name: source.mod_name.clone(),
                    key: mod_option_height_key("mod-search", &source.mod_name, def),
                    def: def.clone(),
                })
        })
        .collect();
    let mod_action_matches: Vec<SearchModAction> = scope
        .mod_options
        .iter()
        .flat_map(|source| {
            source
                .actions
                .iter()
                .filter(|action| mod_action_matches(action, &source.mod_name, query))
                .filter(|action| !modified_only || mod_action_modified(scope, action))
                .map(|action| SearchModAction {
                    mod_name: source.mod_name.clone(),
                    key: mod_action_height_key("mod-action-search", &source.mod_name, action),
                    action: action.clone(),
                })
        })
        .collect();
    let keymap_baseline_map = keymap_baseline(scope);
    let keymap_effective_map = keymap_effective(scope, &keymap_baseline_map);
    let keymap_matches: Vec<KeymapActionRow> = keymap_actions(scope)
        .into_iter()
        .filter(|row| keymap_row_matches(row, query, &keymap_baseline_map, &keymap_effective_map))
        .filter(|row| {
            !modified_only || keymap_row_modified(row, &keymap_baseline_map, &keymap_effective_map)
        })
        .collect();
    let total_matches = catalog_match_count
        + wad_matches.len()
        + custom_matches.len()
        + mod_matches.len()
        + mod_action_matches.len()
        + keymap_matches.len();
    SearchResultsCache {
        query: query.to_string(),
        modified_only,
        wad_ptr: Arc::as_ptr(&scope.wad_cvars) as usize,
        options_ptr: Arc::as_ptr(&scope.mod_options) as usize,
        catalog_sections,
        wad_matches,
        custom_matches,
        mod_matches,
        mod_action_matches,
        keymap_matches,
        keymap_baseline: keymap_baseline_map,
        total_matches,
    }
}

fn options_search_results(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    opt_ui: &mut OptionsUiState,
    query: &str,
) -> bool {
    let mut changed = false;
    let results = scope.cached_search_results(query, opt_ui.modified_only);
    let total_matches = results.total_matches;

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
                    "Searching every category, including option names, cvars, descriptions, mod options, key bindings and custom overrides.",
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
                        "Try a shorter term, a cvar like vid_vsync, or an action like +forward or Kick. If Changed only is on, turn it off to search everything.",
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
    for section in &results.catalog_sections {
        search_section_heading(ui, &section.heading);
        changed |=
            render_catalog_groups(ui, scope, &section.groups, &mut opt_ui.option_row_heights);
    }

    // Custom options declared by enabled mods.
    if !results.mod_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("Mod options  ·  {}", results.mod_matches.len()),
        );
        changed |= render_mod_search_results(
            ui,
            scope,
            &results.mod_matches,
            &mut opt_ui.option_row_heights,
        );
    }
    if !results.mod_action_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("Mod menu actions  ·  {}", results.mod_action_matches.len()),
        );
        changed |= render_mod_action_search_results(
            ui,
            scope,
            &results.mod_action_matches,
            &mut opt_ui.option_row_heights,
        );
    }

    // Key bindings.
    if !results.keymap_matches.is_empty() {
        if opt_ui.keymap_capture.is_some() {
            keymap_capture_banner(ui, opt_ui);
            ui.add_space(10.0);
        }
        search_section_heading(
            ui,
            &format!("Key bindings  ·  {}", results.keymap_matches.len()),
        );
        changed |= render_keymap_groups(
            ui,
            scope,
            &results.keymap_matches,
            opt_ui,
            &results.keymap_baseline,
        );
    }

    // WAD / mod config options.
    if !results.wad_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("WAD, game & mod options  ·  {}", results.wad_matches.len()),
        );
        changed |= render_wad_option_list(
            ui,
            scope,
            &results.wad_matches,
            &mut opt_ui.option_row_heights,
        );
    }

    // Custom overrides.
    if !results.custom_matches.is_empty() {
        search_section_heading(
            ui,
            &format!("Custom overrides  ·  {}", results.custom_matches.len()),
        );
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (index, (key, value)) in results.custom_matches.iter().enumerate() {
                if index > 0 {
                    row_divider(ui);
                }
                changed |= custom_override_row(ui, scope, key, value);
            }
        });
        ui.add_space(12.0);
    }
    if changed {
        opt_ui.option_row_heights.clear();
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

fn virtual_row(
    ui: &mut Ui,
    heights: &mut std::collections::HashMap<RowHeightKey, f32>,
    key: RowHeightKey,
    clip: egui::Rect,
    render: impl FnOnce(&mut Ui) -> bool,
) -> bool {
    let row_top = ui.cursor().min.y;
    if let Some(&advance) = heights.get(&key)
        && (row_top > clip.max.y + 80.0 || row_top + advance < clip.min.y - 80.0)
    {
        ui.add_space(advance);
        return false;
    }
    let changed = render(ui);
    let advance = ui.cursor().min.y - row_top;
    heights.insert(key, advance);
    changed
}

fn build_catalog_rows(
    scope: &OptionsScope,
    category_id: &str,
    modified_only: bool,
) -> Option<CatalogRowsCache> {
    let cat = catalog::catalog();
    let category = cat.category(category_id)?;
    let indices = cat.options_in_category(&category.id);
    let mut changed_count = 0usize;
    let mut groups: Vec<(String, Vec<CatalogRow>)> = Vec::new();
    for &idx in indices {
        let def = &cat.options[idx];
        let modified = option_modified(scope, &def.cvar, Some(def));
        if modified {
            changed_count += 1;
        }
        if modified_only && !modified {
            continue;
        }
        let row = catalog_row(idx, def);
        match groups.last_mut() {
            Some((group, members)) if group == &def.group => members.push(row),
            _ => groups.push((def.group.clone(), vec![row])),
        }
    }
    Some(CatalogRowsCache {
        category: category.id.clone(),
        modified_only,
        changed_count,
        total: indices.len(),
        groups,
    })
}

fn render_catalog_groups(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    groups: &[(String, Vec<CatalogRow>)],
    heights: &mut std::collections::HashMap<RowHeightKey, f32>,
) -> bool {
    let cat = catalog::catalog();
    let mut changed = false;
    let clip = ui.clip_rect();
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
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            for (j, row) in members.iter().enumerate() {
                if j > 0 {
                    row_divider(ui);
                }
                let key = (row.key, width_bucket);
                changed |= virtual_row(ui, heights, key, clip, |ui| {
                    option_row(ui, scope, &cat.options[row.option_index])
                });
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
    let profile_modified = !scope.is_global && modified;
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
        if profile_modified {
            ui.add_space(4.0);
            changed |= catalog_option_actions(ui, scope, def, &baseline_note);
        }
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
                    if profile_modified {
                        ui.add_space(4.0);
                        changed |= catalog_option_actions(ui, scope, def, &baseline_note);
                    }
                },
            );
        });
    }
    changed
}

/// Actions for a changed profile catalog row: Set as Global on the left and
/// Reset to Global/Default on the right. Both live on their own line inside the
/// fixed-width control column so the card never widens.
fn catalog_option_actions(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &OptionDef,
    baseline_note: &str,
) -> bool {
    let mut changed = false;
    let reset_tip = format!("Reset to {}", baseline_note);
    let promote_tip = promote_tooltip(scope);
    ui.spacing_mut().item_spacing.x = 6.0;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if reset_button(ui, scope, &reset_tip) {
            changed |= reset_option(scope, &def.cvar);
        }
        if promote_button(ui, scope, promote_tip) {
            changed |= promote_catalog_option(scope, &def.cvar, &def.label);
        }
    });
    changed
}

/// Shared width of the right-hand control column in every scope. Profiles
/// reserve room for the coloured action buttons; Global defaults uses the
/// same column width so labels, controls and page margins stay aligned when
/// switching between Global defaults and a profile.
const OPTION_CONTROL_WIDTH: f32 = 392.0;

fn scope_control_width(_scope: &OptionsScope) -> f32 {
    OPTION_CONTROL_WIDTH
}

/// Reset button beside a changed option. Profiles get a clear labelled coloured
/// button ("Reset to Global"/"Reset to Default") with an icon; the Global
/// defaults screen keeps the compact icon.
fn reset_button(ui: &mut Ui, scope: &OptionsScope, tooltip: &str) -> bool {
    if !scope.is_global {
        let label = if scope.inherit_global {
            "Reset to Global"
        } else {
            "Reset to Default"
        };
        return ui
            .add(
                Btn::new(label)
                    .icon(Icon::Refresh)
                    .kind(BtnKind::Danger)
                    .small()
                    .height(28.0),
            )
            .on_hover_text(tooltip)
            .clicked();
    }
    ui.add(
        IconBtn::ghost(Icon::Close)
            .size(28.0)
            .icon_scale(0.42)
            .label(tooltip.to_owned()),
    )
    .on_hover_text(tooltip)
    .clicked()
}

/// Promote-to-Global button shown on changed profile option rows.
fn promote_button(ui: &mut Ui, scope: &OptionsScope, tooltip: &str) -> bool {
    if scope.is_global {
        return false;
    }
    ui.add(
        Btn::new("Set as Global")
            .icon(Icon::Globe)
            .kind(BtnKind::Accent)
            .small()
            .height(28.0),
    )
    .on_hover_text(tooltip)
    .clicked()
}

fn promote_tooltip(scope: &OptionsScope) -> &'static str {
    if scope.inherit_global {
        "Copy this profile's value to Global defaults. Profiles that inherit Global use it, and this profile will inherit it too."
    } else {
        "Copy this profile's value to Global defaults. Profiles that inherit Global use it; this profile keeps its own value."
    }
}

fn promote_mod_tooltip(scope: &OptionsScope) -> &'static str {
    if scope.inherit_global {
        "Copy this mod option's profile value to Global defaults. Profiles that load this mod and inherit Global use it, and this profile will inherit it too."
    } else {
        "Copy this mod option's profile value to Global defaults. Profiles that load this mod and inherit Global use it; this profile keeps its own value."
    }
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
    // column. Profile rows render their Reset/Set as Global action line
    // separately below the control; Global defaults keeps the compact reset
    // icon at the far right of the control line.
    if modified && scope.is_global {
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
                widgets::Select::new(
                    egui::Id::unique("opt-enum").with(def.cvar.as_str()),
                    selected_text,
                )
                .font(theme::medium(13.0))
                .text_color(if current.is_some() { TEXT } else { TEXT_MUTED })
                .width(combo_w)
                .menu_width(combo_w.max(270.0))
                .show(ui, |ui| {
                    let reset_label = match baseline.as_deref() {
                        Some(b) => baseline_combo_text(baseline_word, &choice_label(def, b)),
                        None => baseline_word.to_string(),
                    };
                    if widgets::combo_option(ui, &reset_label, current.is_none()).clicked() {
                        changed |= reset_option(scope, &def.cvar);
                    }
                    widgets::menu_divider(ui);
                    for (choice_value, label) in &def.choices {
                        let selected = current
                            .as_deref()
                            .is_some_and(|v| catalog::values_equivalent(v, choice_value));
                        let display_label = choice_option_label(choice_value, label);
                        if widgets::combo_option(ui, &truncate(&display_label, 46), selected)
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
            let mut drag = DragValue::new(&mut val)
                .range(min..=max)
                .speed(speed)
                .update_while_editing(false)
                .max_decimals(text_decimals as usize);
            if def.cvar.eq_ignore_ascii_case("gl_menu_blur") {
                let shown_decimals = decimals;
                drag = drag.custom_formatter(move |value, _| {
                    if value < 0.0 {
                        "Map default".to_string()
                    } else {
                        format_number(value, shown_decimals)
                    }
                });
            }
            let drag = ui.add(drag);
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
            // Right-to-left: editable hex field on the right, colour swatch
            // on its left; both share the same 34 px height so they centre.
            let field_id = ui.make_persistent_id(("option-color-hex", def.cvar.as_str()));
            changed |= color_option_control(ui, field_id, &value, &mut |hex_value| {
                set_option_value(scope, &def.cvar, hex_value)
            });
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

fn mods_action_count(scope: &OptionsScope) -> usize {
    scope
        .mod_options
        .iter()
        .map(|source| source.actions.len())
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

fn mod_action_matches(action: &ModActionDef, mod_name: &str, query: &str) -> bool {
    let hay = format!(
        "{} {} {} {} {}",
        mod_name, action.label, action.command, action.desc, action.group
    )
    .to_lowercase();
    hay.contains(query)
}

fn mod_action_modified(scope: &OptionsScope, action: &ModActionDef) -> bool {
    action.reset_cvars.iter().any(|cvar| {
        scope
            .edit
            .overrides
            .contains_key(&cvar.to_ascii_lowercase())
    })
}

fn apply_mod_reset_action(scope: &mut OptionsScope, action: &ModActionDef) -> bool {
    let mut changed = false;
    for cvar in &action.reset_cvars {
        let key = cvar.to_ascii_lowercase();
        changed |= scope.edit.overrides.remove(&key).is_some();
        if !scope.is_global {
            changed |= clear_saved_profile_cvar(scope, &key);
        }
        clear_ingame_marker(scope, &key);
    }
    changed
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

fn build_mod_rows(scope: &OptionsScope, modified_only: bool, options_ptr: usize) -> ModRowsCache {
    let total = mods_total_count(scope);
    let total_actions = mods_action_count(scope);
    let changed_count = mods_changed_count(scope);
    let mut any_visible = false;
    let mut sources = Vec::new();
    fn push_row(groups: &mut Vec<(String, Vec<ModRow>)>, group: &str, row: ModRow) {
        if let Some((_, rows)) = groups.iter_mut().find(|(name, _)| name == group) {
            rows.push(row);
        } else {
            groups.push((group.to_string(), vec![row]));
        }
    }
    for (source_index, source) in scope.mod_options.iter().enumerate() {
        let mod_path = source.mod_path.to_string_lossy();
        let mut groups: Vec<(String, Vec<ModRow>)> = Vec::new();
        let mut source_visible = false;
        for (index, def) in source.options.iter().enumerate() {
            if modified_only && !mod_option_modified(scope, def) {
                continue;
            }
            source_visible = true;
            push_row(
                &mut groups,
                &def.group,
                ModRow {
                    index: ModRowIndex::Option(index),
                    key: mod_option_height_key("mod-option", &mod_path, def),
                },
            );
        }
        for (index, action) in source.actions.iter().enumerate() {
            if modified_only && !mod_action_modified(scope, action) {
                continue;
            }
            source_visible = true;
            push_row(
                &mut groups,
                &action.group,
                ModRow {
                    index: ModRowIndex::Action(index),
                    key: mod_action_height_key("mod-action", &mod_path, action),
                },
            );
        }
        if !source_visible {
            continue;
        }
        any_visible = true;
        sources.push(ModSourceRows {
            source_index,
            groups,
        });
    }
    ModRowsCache {
        modified_only,
        options_ptr,
        total,
        total_actions,
        changed_count,
        sources,
        any_visible,
    }
}

fn mods_content(ui: &mut Ui, scope: &mut OptionsScope, opt_ui: &mut OptionsUiState) -> bool {
    let mut changed = false;
    content_breadcrumb(ui, scope, opt_ui);
    let loading = scope.mod_options_loading;
    let rows_cache = (!loading).then(|| scope.cached_mod_rows(opt_ui.modified_only));
    let (total, total_actions, changed_count) = match &rows_cache {
        Some(cache) => (cache.total, cache.total_actions, cache.changed_count),
        None => (0, 0, 0),
    };
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Mod options")
                    .font(theme::display(24.0))
                    .color(TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let summary = if loading {
                    "Scanning enabled mods…".to_string()
                } else if total_actions > 0 {
                    format!(
                        "{} changed  ·  {} options  ·  {} actions",
                        changed_count, total, total_actions
                    )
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
                    "Options declared by this profile's enabled mods. WADlock reads CVARINFO, MENUDEF and LANGUAGE from PK3/ZIP, PK7 and WAD files automatically, even before UZDoom saves them. Edits are passed at launch as +cvar value overrides; values UZDoom saves in-game show as In-game profile values, and Reset also clears the saved game entry. Menu reset actions reset those options here; other commands can only be copied to the clipboard. Mod files are never modified.",
                )
                .font(theme::body(13.0))
                .color(TEXT_MUTED),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    if loading {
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
                                "Scanning mod files in the background — options appear here when the scan finishes.",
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

    let Some(cache) = rows_cache else {
        return false;
    };
    if scope.mod_options.is_empty() || (total == 0 && total_actions == 0) {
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
                        "None of this profile's enabled mods declare options yet. WAD, PK3/ZIP and PK7 mods are scanned automatically when a profile opens or its load order changes.",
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
    for source_rows in &cache.sources {
        let source = &sources[source_rows.source_index];
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(&source.mod_name)
                    .font(theme::display(19.0))
                    .color(TEXT),
            );
            let mut summary = format!(
                "{} option{}",
                source.options.len(),
                if source.options.len() == 1 { "" } else { "s" }
            );
            if !source.actions.is_empty() {
                summary.push_str(&format!(
                    "  ·  {} action{}",
                    source.actions.len(),
                    if source.actions.len() == 1 { "" } else { "s" }
                ));
            }
            pill(ui, &summary, TEXT_MUTED, alpha(TEXT, 16))
                .on_hover_text(pretty_path(&source.mod_path));
        });
        ui.add_space(6.0);

        for (group, rows) in &source_rows.groups {
            ui.label(
                RichText::new(group.to_uppercase())
                    .font(theme::semibold(11.5))
                    .color(HIGHLIGHT),
            );
            ui.add_space(4.0);
            let clip = ui.clip_rect();
            let heights = &mut opt_ui.option_row_heights;
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                let width_bucket = ui.available_width().max(1.0).round() as u32;
                for (index, row) in rows.iter().enumerate() {
                    if index > 0 {
                        row_divider(ui);
                    }
                    let key = (row.key, width_bucket);
                    changed |= virtual_row(ui, heights, key, clip, |ui| match row.index {
                        ModRowIndex::Option(option_index) => {
                            mod_option_row(ui, scope, &source.options[option_index])
                        }
                        ModRowIndex::Action(action_index) => {
                            mod_action_row(ui, scope, &source.actions[action_index])
                        }
                    });
                }
            });
            ui.add_space(12.0);
        }
    }

    if !cache.any_visible && opt_ui.modified_only {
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
    matches: &[SearchModOption],
    heights: &mut std::collections::HashMap<RowHeightKey, f32>,
) -> bool {
    let mut changed = false;
    let mut index = 0;
    let clip = ui.clip_rect();
    while index < matches.len() {
        let mod_name = &matches[index].mod_name;
        let group = matches[index].def.group.as_str();
        let start = index;
        while index < matches.len()
            && matches[index].mod_name == *mod_name
            && matches[index].def.group == group
        {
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
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            for (i, row) in matches[start..index].iter().enumerate() {
                if i > 0 {
                    row_divider(ui);
                }
                let key = (row.key, width_bucket);
                changed |= virtual_row(ui, heights, key, clip, |ui| {
                    mod_option_row(ui, scope, &row.def)
                });
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn render_mod_action_search_results(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    matches: &[SearchModAction],
    heights: &mut std::collections::HashMap<RowHeightKey, f32>,
) -> bool {
    let mut changed = false;
    let mut index = 0;
    let clip = ui.clip_rect();
    while index < matches.len() {
        let mod_name = &matches[index].mod_name;
        let group = matches[index].action.group.as_str();
        let start = index;
        while index < matches.len()
            && matches[index].mod_name == *mod_name
            && matches[index].action.group == group
        {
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
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            for (i, row) in matches[start..index].iter().enumerate() {
                if i > 0 {
                    row_divider(ui);
                }
                let key = (row.key, width_bucket);
                changed |= virtual_row(ui, heights, key, clip, |ui| {
                    mod_action_row(ui, scope, &row.action)
                });
            }
        });
        ui.add_space(12.0);
    }
    changed
}

fn mod_action_row(ui: &mut Ui, scope: &mut OptionsScope, action: &ModActionDef) -> bool {
    ui.push_id(
        (
            "mod-action-row",
            action.group.as_str(),
            action.command.as_str(),
        ),
        |ui| mod_action_row_impl(ui, scope, action),
    )
    .inner
}

fn mod_action_row_impl(ui: &mut Ui, scope: &mut OptionsScope, action: &ModActionDef) -> bool {
    let is_reset = !action.reset_cvars.is_empty();
    let modified = is_reset && mod_action_modified(scope, action);
    let desc = if !action.desc.trim().is_empty() {
        action.desc.trim().to_string()
    } else if is_reset {
        format!(
            "Resets {} option{} in this mod menu to their baselines.",
            action.reset_cvars.len(),
            if action.reset_cvars.len() == 1 {
                ""
            } else {
                "s"
            }
        )
    } else if action.safe {
        "Asks for confirmation in UZDoom before running this menu command.".to_string()
    } else {
        "Runs this console command from the mod's menu.".to_string()
    };
    let mut info = format!(
        "{}  ·  {}",
        action.command,
        if action.safe {
            "Safe command"
        } else {
            "Console command"
        }
    );
    if is_reset {
        info.push_str(&format!(
            "  ·  resets {} option{}",
            action.reset_cvars.len(),
            if action.reset_cvars.len() == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    let mut changed = false;
    let control_w = scope_control_width(scope);
    let avail = ui.available_width();
    let stacked = avail < 610.0;

    let text_block = |ui: &mut Ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add(
                Label::new(
                    RichText::new(truncate(&action.label, 58))
                        .font(theme::semibold(14.5))
                        .color(TEXT),
                )
                .wrap(),
            );
            if modified {
                pill(ui, "Options changed", ACCENT_HOVER, alpha(ACCENT, 36));
            }
        });
        ui.add_space(1.0);
        ui.add(
            Label::new(
                RichText::new(desc)
                    .font(theme::body(12.5))
                    .color(TEXT_MUTED),
            )
            .wrap(),
        );
        ui.add(
            Label::new(
                RichText::new(info)
                    .font(theme::mono(11.5))
                    .color(TEXT_FAINT),
            )
            .wrap(),
        );
    };

    if stacked {
        text_block(ui);
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if is_reset {
                if ui
                    .add_enabled(
                        modified,
                        Btn::new("Reset options")
                            .icon(Icon::Refresh)
                            .small()
                            .height(30.0),
                    )
                    .on_hover_text("Reset this menu's changed options to their baselines")
                    .clicked()
                {
                    changed |= apply_mod_reset_action(scope, action);
                }
            } else if ui
                .add(Btn::new("Copy command").small().height(30.0))
                .on_hover_text("Copy the console command to the clipboard")
                .clicked()
            {
                ui.ctx().copy_text(action.command.clone());
            }
        });
    } else {
        let text_w = (avail - control_w - 18.0).max(180.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(text_w);
                text_block(ui);
            });
            ui.allocate_ui_with_layout(vec2(control_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(control_w);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if is_reset {
                        if ui
                            .add_enabled(
                                modified,
                                Btn::new("Reset options")
                                    .icon(Icon::Refresh)
                                    .small()
                                    .height(30.0),
                            )
                            .on_hover_text("Reset this menu's changed options to their baselines")
                            .clicked()
                        {
                            changed |= apply_mod_reset_action(scope, action);
                        }
                    } else if ui
                        .add(Btn::new("Copy command").small().height(30.0))
                        .on_hover_text("Copy the console command to the clipboard")
                        .clicked()
                    {
                        ui.ctx().copy_text(action.command.clone());
                    }
                });
            });
        });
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
    let profile_modified = !scope.is_global && modified;
    let reset_tip = if modified {
        mod_reset_tip(scope, def)
    } else {
        String::new()
    };
    let mut changed = false;

    if stacked {
        mod_option_text_block(ui, def, modified, pill_label, &desc, &info_line);
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed |= mod_value_control_row(ui, scope, def, control_w, modified, &reset_tip);
        });
        if profile_modified {
            ui.add_space(4.0);
            changed |= mod_option_actions(ui, scope, def, &reset_tip);
        }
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
                    changed |=
                        mod_value_control_row(ui, scope, def, control_w, modified, &reset_tip);
                });
                if profile_modified {
                    ui.add_space(4.0);
                    changed |= mod_option_actions(ui, scope, def, &reset_tip);
                }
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

fn mod_reset_tip(scope: &OptionsScope, def: &ModOptionDef) -> String {
    if let Some(bit) = def.flag_bit {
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
    }
}

fn mod_value_control_row(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &ModOptionDef,
    width: f32,
    modified: bool,
    reset_tip: &str,
) -> bool {
    let mut changed = false;
    // Right-to-left column: Global defaults keeps the compact reset icon at
    // the far right; profile rows show their action buttons on a separate line.
    if modified && scope.is_global && reset_button(ui, scope, reset_tip) {
        changed |= reset_mod_option(scope, def);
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

fn mod_option_actions(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    def: &ModOptionDef,
    reset_tip: &str,
) -> bool {
    let mut changed = false;
    let promote_tip = promote_mod_tooltip(scope);
    ui.spacing_mut().item_spacing.x = 6.0;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if reset_button(ui, scope, reset_tip) {
            changed |= reset_mod_option(scope, def);
        }
        if promote_button(ui, scope, promote_tip) {
            if def.flag_bit.is_some() {
                changed |= promote_mod_flag_to_global(scope, def);
            } else {
                let value = mod_profile_value_info(scope, def)
                    .map(|info| info.value)
                    .unwrap_or_else(|| mod_option_baseline_raw(scope, def));
                changed |= promote_cvar_value_to_global(scope, &def.cvar, &value, &def.label);
            }
        }
    });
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
                widgets::Select::new(
                    egui::Id::unique("mod-enum")
                        .with(def.cvar.as_str())
                        .with(def.flag_bit),
                    selected_text,
                )
                .font(theme::medium(13.0))
                .text_color(if current.is_some() { TEXT } else { TEXT_MUTED })
                .width(combo_w)
                .menu_width(combo_w.max(270.0))
                .show(ui, |ui| {
                    let reset_label =
                        baseline_combo_text(baseline_word, &mod_choice_label(def, baseline));
                    if widgets::combo_option(ui, &reset_label, current.is_none()).clicked() {
                        changed |= reset_mod_option(scope, def);
                    }
                    widgets::menu_divider(ui);
                    for (choice_value, label) in &def.choices {
                        let selected =
                            current.is_some_and(|v| catalog::values_equivalent(v, choice_value));
                        let display_label = choice_option_label(choice_value, label);
                        if widgets::combo_option(ui, &truncate(&display_label, 46), selected)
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
                        .update_while_editing(false)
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
            let field_id =
                ui.make_persistent_id(("mod-option-color-hex", def.cvar.as_str(), def.flag_bit));
            changed |= color_option_control(ui, field_id, &value, &mut |hex_value| {
                set_mod_option_value(scope, def, hex_value)
            });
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

fn build_wad_rows(scope: &OptionsScope, modified_only: bool, wad_ptr: usize) -> WadRowsCache {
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
    let filtered = scope
        .wad_cvars
        .iter()
        .filter(|w| !modified_only || wad_option_modified(scope, w))
        .cloned()
        .map(wad_row)
        .collect();
    WadRowsCache {
        modified_only,
        wad_ptr,
        dynamic_changed,
        custom_changed,
        filtered,
    }
}

fn wad_content(ui: &mut Ui, scope: &mut OptionsScope, opt_ui: &mut OptionsUiState) -> bool {
    let mut changed = false;
    content_breadcrumb(ui, scope, opt_ui);
    let rows = scope.cached_wad_rows(opt_ui.modified_only);
    let dynamic_changed = rows.dynamic_changed;
    let custom_changed = rows.custom_changed;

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
                    "Each launch builds a fresh config for this profile from the built-in vanilla baseline, Global defaults and profile settings. UZDoom saves per-game, per-WAD and per-mod values in sections like [Doom.Player], [Doom.Player.Mod] and [Doom.ConsoleVariables]. In-game changes become In-game profile values that override Global; Reset removes the profile value and clears it from the runtime config so Global or vanilla applies again.",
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
                    "The runtime config is created on first launch from the built-in vanilla baseline. After that, mod cvars and saved values appear here and sync back into the profile when UZDoom saves.",
                )
                .font(theme::body(12.0))
                .color(TEXT_FAINT),
            )
            .wrap(),
        );
    });
    ui.add_space(14.0);

    if !rows.filtered.is_empty() {
        changed |=
            render_wad_option_list(ui, scope, &rows.filtered, &mut opt_ui.option_row_heights);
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
                        "Options UZDoom saves for a game or mod in the config above appear here grouped by section. You can still add any cvar manually below.",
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

fn render_wad_option_list(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    wad_rows: &[WadRow],
    heights: &mut std::collections::HashMap<RowHeightKey, f32>,
) -> bool {
    let mut changed = false;
    // Group consecutive entries by their ini section.
    let mut groups: Vec<(&str, &str, Vec<&WadRow>)> = Vec::new();
    for row in wad_rows {
        let cvar = &row.cvar;
        match groups.last_mut() {
            Some((section, _, members)) if *section == cvar.section => members.push(row),
            _ => groups.push((&cvar.section, cvar.section_label, vec![row])),
        }
    }
    let clip = ui.clip_rect();
    for (section, label, members) in groups {
        ui.label(
            RichText::new(format!("{}  ·  [{}]", label.to_uppercase(), section))
                .font(theme::semibold(11.5))
                .color(TEXT_FAINT),
        );
        ui.add_space(4.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            for (j, row) in members.iter().enumerate() {
                if j > 0 {
                    row_divider(ui);
                }
                let key = (row.key, width_bucket);
                changed |= virtual_row(ui, heights, key, clip, |ui| {
                    wad_option_row(ui, scope, &row.cvar)
                });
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
        let is_global = scope.is_global;
        let profile_modified = !is_global && modified;
        let has_def = def.is_some();
        let promote_label = def
            .map(|def| def.label.clone())
            .unwrap_or_else(|| cvar.cvar.clone());
        let reset_tip = format!("Reset to {}", baseline_note);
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
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if modified && is_global && reset_button(ui, scope, &reset_tip) {
                    changed |= reset_option(scope, &cvar.cvar);
                }
                changed |= wad_option_value_control(
                    ui,
                    scope,
                    cvar,
                    &current,
                    &baseline,
                    has_known_baseline,
                    control_w,
                );
            });
            if profile_modified {
                ui.add_space(4.0);
                changed |= wad_option_actions(
                    ui,
                    scope,
                    cvar,
                    &current,
                    has_def,
                    &promote_label,
                    &reset_tip,
                );
            }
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
                            if modified && is_global && reset_button(ui, scope, &reset_tip) {
                                changed |= reset_option(scope, &cvar.cvar);
                            }
                            changed |= wad_option_value_control(
                                ui,
                                scope,
                                cvar,
                                &current,
                                &baseline,
                                has_known_baseline,
                                control_w,
                            );
                        });
                        if profile_modified {
                            ui.add_space(4.0);
                            changed |= wad_option_actions(
                                ui,
                                scope,
                                cvar,
                                &current,
                                has_def,
                                &promote_label,
                                &reset_tip,
                            );
                        }
                    },
                );
            });
        }
        changed
    })
    .inner
}

fn wad_option_value_control(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    cvar: &WadCvar,
    current: &str,
    baseline: &str,
    has_known_baseline: bool,
    control_w: f32,
) -> bool {
    let mut changed = false;
    if wad_cvar_is_color(&cvar.cvar, current) {
        let field_id = ui.make_persistent_id(("wad-color-hex", cvar.cvar.as_str()));
        let mut committed = None;
        let _ = color_option_control(ui, field_id, current, &mut |hex_value| {
            committed = Some(hex_value.to_string());
            true
        });
        if let Some(new_value) = committed {
            changed |= set_wad_cvar_value(scope, cvar, baseline, has_known_baseline, &new_value);
        }
    } else {
        let mut text = current.to_string();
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
            changed |= set_wad_cvar_value(scope, cvar, baseline, has_known_baseline, text.trim());
        }
    }
    changed
}

fn wad_option_actions(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    cvar: &WadCvar,
    current: &str,
    has_def: bool,
    promote_label: &str,
    reset_tip: &str,
) -> bool {
    let mut changed = false;
    let promote_tip = promote_tooltip(scope);
    ui.spacing_mut().item_spacing.x = 6.0;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if reset_button(ui, scope, reset_tip) {
            changed |= reset_option(scope, &cvar.cvar);
        }
        if promote_button(ui, scope, promote_tip) {
            if has_def {
                changed |= promote_catalog_option(scope, &cvar.cvar, promote_label);
            } else {
                changed |= promote_cvar_value_to_global(scope, &cvar.cvar, current, promote_label);
            }
        }
    });
    changed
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
                    "Any other cvar can be passed to UZDoom at launch as +name value. Names may use letters, digits, underscores (_) and dots (.); values must be a single non-empty line not starting with '+'. Use this for mod cvars that UZDoom hasn't saved yet or options missing from UZDoom Options.",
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
                        "Enter a cvar name using letters, digits, underscores (_) and dots (.), such as pb_setting.".to_string(),
                    )
                } else if !validate_cvar_value(&value) {
                    Some(
                        "Enter a single non-empty value that doesn't start with '+'.".to_string(),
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
                    "Custom overrides are added to this profile's runtime config and launch arguments. In-game changes are captured as profile values after UZDoom saves.",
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
        let control_w = scope_control_width(scope);
        let is_global = scope.is_global;
        let reset_tip = if scope.inherit_global {
            "Reset to Global (remove this custom override)"
        } else {
            "Reset to Default (remove this custom override)"
        };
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
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_global
                    && ui
                        .add(
                            IconBtn::ghost(Icon::Trash)
                                .size(28.0)
                                .label("Remove custom override"),
                        )
                        .on_hover_text("Remove this custom override")
                        .clicked()
                {
                    changed |= reset_option(scope, key);
                }
                changed |= custom_override_value_control(ui, scope, key, value, control_w);
            });
            if !is_global {
                ui.add_space(4.0);
                changed |= custom_override_actions(ui, scope, key, value, reset_tip);
            }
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
                            if is_global
                                && ui
                                    .add(
                                        IconBtn::ghost(Icon::Trash)
                                            .size(28.0)
                                            .label("Remove custom override"),
                                    )
                                    .on_hover_text("Remove this custom override")
                                    .clicked()
                            {
                                changed |= reset_option(scope, key);
                            }
                            changed |=
                                custom_override_value_control(ui, scope, key, value, control_w);
                        });
                        if !is_global {
                            ui.add_space(4.0);
                            changed |= custom_override_actions(ui, scope, key, value, reset_tip);
                        }
                    },
                );
            });
        }
        changed
    })
    .inner
}

fn custom_override_value_control(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    key: &str,
    value: &str,
    control_w: f32,
) -> bool {
    let mut changed = false;
    if wad_cvar_is_color(key, value) {
        let field_id = ui.make_persistent_id(("custom-color-hex", key));
        let mut committed = None;
        let _ = color_option_control(ui, field_id, value, &mut |hex_value| {
            committed = Some(hex_value.to_string());
            true
        });
        if let Some(new_value) = committed
            && new_value != value
            && validate_cvar_value(&new_value)
        {
            scope.edit.overrides.insert(key.to_string(), new_value);
            changed = true;
        }
    } else {
        let mut text = value.to_string();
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
    }
    changed
}

fn custom_override_actions(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    key: &str,
    value: &str,
    reset_tip: &str,
) -> bool {
    let mut changed = false;
    let promote_tip = promote_tooltip(scope);
    ui.spacing_mut().item_spacing.x = 6.0;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if reset_button(ui, scope, reset_tip) {
            changed |= reset_option(scope, key);
        }
        if promote_button(ui, scope, promote_tip) {
            changed |= promote_cvar_value_to_global(scope, key, value, key);
        }
    });
    changed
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

/// Decide whether a saved WAD/game/mod cvar (or custom override) should use
/// the colour swatch + editable hex field. Catalog colour options are always
/// colour; otherwise require a colour-like name plus a parseable colour value,
/// or an unmistakably hex colour value (letters `a-f` or a leading `#`) so an
/// unknown mod cvar such as `mod_wallcolor=ff ff ff` gets the picker too.
fn wad_cvar_is_color(cvar: &str, value: &str) -> bool {
    if catalog::catalog()
        .option(cvar)
        .is_some_and(|def| def.kind == OptionKind::Color)
    {
        return true;
    }
    let value = value.trim();
    if value.is_empty() || (parse_color(value).is_none() && parse_hex_input(value).is_none()) {
        return false;
    }
    let name = cvar.to_ascii_lowercase();
    if ["color", "colour", "tint", "rgb", "palette"]
        .iter()
        .any(|hint| name.contains(hint))
    {
        return true;
    }
    value.starts_with('#')
        || value
            .chars()
            .any(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_digit())
}

fn set_wad_cvar_value(
    scope: &mut OptionsScope,
    cvar: &WadCvar,
    baseline: &str,
    has_known_baseline: bool,
    new_value: &str,
) -> bool {
    let new_value = new_value.trim();
    if !validate_cvar_value(new_value) {
        return false;
    }
    if has_known_baseline {
        return set_option_value(scope, &cvar.cvar, new_value);
    }
    if catalog::values_equivalent(baseline, new_value) {
        return scope.edit.overrides.remove(&cvar.cvar).is_some();
    }
    let previous = scope
        .edit
        .overrides
        .insert(cvar.cvar.clone(), new_value.to_string());
    previous.as_deref() != Some(new_value)
}

/// Editable `#rrggbb` field paired with the colour swatch. Both controls are
/// 34 px tall so they share one vertical centre in the right-aligned control
/// row. Valid hex input commits immediately (any of `#rrggbb`, `rrggbb`,
/// `#rgb` or `rr gg bb`); partial/invalid text stays in the focused draft and
/// is not committed.
fn color_option_control(
    ui: &mut Ui,
    field_id: egui::Id,
    value: &str,
    apply: &mut dyn FnMut(&str) -> bool,
) -> bool {
    const FIELD_HEIGHT: f32 = 34.0;
    const FIELD_WIDTH: f32 = 92.0;
    let mut changed = false;
    let current_rgb = parse_color(value).unwrap_or([0, 0, 0]);
    let focused = ui.memory(|memory| memory.has_focus(field_id));
    let mut text = if focused {
        ui.data(|data| data.get_temp::<String>(field_id))
            .unwrap_or_else(|| format_color_hex(current_rgb))
    } else {
        format_color_hex(current_rgb)
    };
    let mut committed_rgb: Option<[u8; 3]> = None;
    let valid = parse_hex_input(&text).is_some();
    ui.allocate_ui_with_layout(
        vec2(FIELD_WIDTH, FIELD_HEIGHT),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(FIELD_WIDTH);
            let frame = egui::Frame::new()
                .fill(if focused { alpha(ACCENT, 18) } else { INPUT })
                .stroke(Stroke::new(
                    if focused { 1.5 } else { 1.0 },
                    if focused {
                        ACCENT
                    } else if valid {
                        BORDER
                    } else {
                        alpha(DANGER, 190)
                    },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(8, 6));
            let response = frame
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::singleline(&mut text)
                            .id(field_id)
                            .frame(egui::Frame::NONE)
                            .align(Align2::LEFT_CENTER)
                            .font(theme::mono(12.0))
                            .desired_width(FIELD_WIDTH - 18.0)
                            .margin(Margin::symmetric(0, 0)),
                    )
                })
                .inner;
            let gained = response.gained_focus();
            let edited = response.changed();
            let lost = response.lost_focus();
            if gained || edited {
                ui.data_mut(|data| data.insert_temp(field_id, text.clone()));
            }
            if edited && let Some(rgb) = parse_hex_input(&text) {
                committed_rgb = Some(rgb);
            }
            if lost {
                ui.data_mut(|data| data.remove_temp::<String>(field_id));
            }
            let _ = response.on_hover_text("Enter a hex colour like #ff8800 or ff8800");
        },
    );
    if let Some(rgb) = committed_rgb {
        changed |= apply(&format_color_value(rgb));
    }
    let mut rgb = committed_rgb.unwrap_or(current_rgb);
    let swatch = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
    if swatch.changed() {
        changed |= apply(&format_color_value(rgb));
    }
    changed
}

fn format_color_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn format_color_value(rgb: [u8; 3]) -> String {
    format!("{:02x} {:02x} {:02x}", rgb[0], rgb[1], rgb[2])
}

/// Parse user input from the hex field: `#rrggbb`, `rrggbb`, `#rgb`, `rgb`,
/// or three whitespace-separated hex components such as `ff 88 00`.
fn parse_hex_input(input: &str) -> Option<[u8; 3]> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_hash = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
    if without_hash.is_empty() {
        return None;
    }
    let parts: Vec<&str> = without_hash.split_whitespace().collect();
    if parts.len() == 3 {
        let parse_part = |part: &str| -> Option<u8> {
            if part.is_empty() || part.len() > 2 || !part.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return None;
            }
            u8::from_str_radix(part, 16).ok()
        };
        return Some([
            parse_part(parts[0])?,
            parse_part(parts[1])?,
            parse_part(parts[2])?,
        ]);
    }
    let compact: String = without_hash
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if compact.is_empty() || !compact.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    match compact.len() {
        6 => {
            let byte = |idx: usize| -> Option<u8> {
                u8::from_str_radix(compact.get(idx..idx + 2)?, 16).ok()
            };
            Some([byte(0)?, byte(2)?, byte(4)?])
        }
        3 => {
            let expand = |idx: usize| -> Option<u8> {
                let nibble = u8::from_str_radix(compact.get(idx..idx + 1)?, 16).ok()?;
                Some(nibble * 17)
            };
            Some([expand(0)?, expand(1)?, expand(2)?])
        }
        _ => None,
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
        ManagedField::VideoAdapter => settings.video_adapter.map(|v| v.to_string()),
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
            OptionKind::Number
                if def.cvar.eq_ignore_ascii_case("gl_menu_blur")
                    && raw.trim().parse::<f64>().is_ok_and(|value| value < 0.0) =>
            {
                return "Map default".to_string();
            }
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

/// Apply one non-resolution managed field value directly to a settings layer.
/// Parsing/validation mirrors the option browser controls so Set as Global and
/// regular edits normalise the same way. Returns true when the settings layer
/// changed.
fn apply_single_managed_field_value(
    settings: &mut GameSettings,
    field: ManagedField,
    def: Option<&OptionDef>,
    value: &str,
) -> bool {
    let new_value = value.trim();
    let before = settings.clone();
    match field {
        ManagedField::ResolutionWidth | ManagedField::ResolutionHeight => return false,
        ManagedField::Fullscreen => {
            let Some(v) = parse_bool(new_value) else {
                return false;
            };
            settings.fullscreen = Some(v);
        }
        ManagedField::VideoAdapter => {
            let Ok(v) = new_value.parse::<u32>() else {
                return false;
            };
            let max = def
                .map(|d| d.max.max(0.0) as u32)
                .unwrap_or(32)
                .clamp(1, 64);
            settings.video_adapter = Some(v.min(max));
        }
        ManagedField::Vsync => {
            let Some(v) = parse_bool(new_value) else {
                return false;
            };
            settings.vsync = Some(v);
        }
        ManagedField::MaxFps => {
            let Ok(v) = new_value.parse::<u32>() else {
                return false;
            };
            settings.max_fps = Some(v.clamp(0, 1000));
        }
        ManagedField::TextureFilter => {
            let Ok(v) = new_value.parse::<u8>() else {
                return false;
            };
            if !(0..=6).contains(&v) {
                return false;
            }
            settings.texture_filter = Some(v);
        }
        ManagedField::MusicVolume => {
            let Ok(v) = new_value.parse::<f32>() else {
                return false;
            };
            settings.music_volume = Some(v.clamp(0.0, 1.0));
        }
        ManagedField::SfxVolume => {
            let Ok(v) = new_value.parse::<f32>() else {
                return false;
            };
            settings.sfx_volume = Some(v.clamp(0.0, 1.0));
        }
        ManagedField::AlwaysRun => {
            let Some(v) = parse_bool(new_value) else {
                return false;
            };
            settings.always_run = Some(v);
        }
        ManagedField::DynamicLights => {
            let Some(v) = parse_bool(new_value) else {
                return false;
            };
            settings.dynamic_lights = Some(v);
        }
        ManagedField::Crosshair => {
            let Ok(number) = new_value.parse::<i64>() else {
                return false;
            };
            let number = number.clamp(0, 100);
            settings.overrides.remove("crosshair");
            if number == 0 {
                settings.crosshair = Some(false);
            } else if number == 1 {
                settings.crosshair = Some(true);
            } else {
                settings.crosshair = None;
                settings
                    .overrides
                    .insert("crosshair".to_string(), number.to_string());
            }
            return *settings != before;
        }
    }
    if let Some(cvar) = catalog::managed_cvars(field).first() {
        settings.overrides.remove(*cvar);
    }
    *settings != before
}

/// True when a single managed field in `settings` explicitly matches the stock
/// UZDoom catalog default and can be dropped from that layer.
fn normalize_managed_against_engine_default(
    settings: &mut GameSettings,
    field: ManagedField,
) -> bool {
    let before = settings.clone();
    if matches!(
        field,
        ManagedField::ResolutionWidth | ManagedField::ResolutionHeight
    ) {
        let mut all_default = true;
        for cvar in catalog::managed_cvars(field) {
            let baseline = catalog::catalog().option(cvar).map(|d| d.default.clone());
            let current = wadlock_core::sync::explicit_cvar_value(settings, cvar);
            let eq = match (&current, &baseline) {
                (Some(current), Some(baseline)) => catalog::values_equivalent(current, baseline),
                _ => false,
            };
            if !eq {
                all_default = false;
                break;
            }
        }
        if all_default {
            for cvar in catalog::managed_cvars(field) {
                wadlock_core::sync::clear_cvar_from_settings(settings, cvar);
            }
        }
        return *settings != before;
    }
    let Some(cvar) = catalog::managed_cvars(field).first().copied() else {
        return false;
    };
    let baseline = catalog::catalog().option(cvar).map(|d| d.default.clone());
    let current = wadlock_core::sync::explicit_cvar_value(settings, cvar);
    if let (Some(current), Some(baseline)) = (current, baseline)
        && catalog::values_equivalent(&current, &baseline)
    {
        wadlock_core::sync::clear_cvar_from_settings(settings, cvar);
    }
    *settings != before
}

/// Clear one mouse-sensitivity axis from a settings layer while preserving the
/// other axis. The quick setting stores both axes in `mouse_sensitivity`, so
/// removing one axis converts a still-customised companion axis to an explicit
/// per-axis override first.
fn clear_sensitivity_axis(scope: &mut OptionsScope, axis: &str) -> bool {
    let other = if axis == "m_sensitivity_x" {
        "m_sensitivity_y"
    } else {
        "m_sensitivity_x"
    };
    let other_value = effective_in_settings(&scope.edit, other, None);
    let other_baseline = baseline_info(scope, other, catalog::catalog().option(other), None).0;
    let mut changed = false;
    changed |= scope.edit.overrides.remove(axis).is_some();
    changed |= scope.edit.mouse_sensitivity.take().is_some();
    if let Some(other_value) = other_value
        && !scope.edit.overrides.contains_key(other)
    {
        let differs = other_baseline
            .as_deref()
            .is_none_or(|baseline| !catalog::values_equivalent(&other_value, baseline));
        if differs {
            scope.edit.overrides.insert(other.to_string(), other_value);
            changed = true;
        }
    }
    if !scope.is_global {
        changed |= clear_saved_profile_cvar(scope, axis);
    }
    clear_ingame_marker(scope, axis);
    changed
}

/// Write one mouse-sensitivity axis into Global defaults while keeping the
/// other axis unchanged. Shared `mouse_sensitivity` is split into explicit
/// per-axis overrides when only one axis is promoted.
fn set_global_axis_value(global: &mut GameSettings, axis: &str, value: &str) -> bool {
    let other = if axis == "m_sensitivity_x" {
        "m_sensitivity_y"
    } else {
        "m_sensitivity_x"
    };
    let axis_default = catalog::catalog().option(axis).map(|d| d.default.clone());
    let other_default = catalog::catalog().option(other).map(|d| d.default.clone());
    let other_value = effective_in_settings(global, other, None).or_else(|| other_default.clone());
    let mut changed = global.mouse_sensitivity.take().is_some();
    if changed && let Some(other_value) = other_value {
        let is_default = other_default
            .as_deref()
            .is_some_and(|default| catalog::values_equivalent(default, &other_value));
        if is_default {
            changed |= global.overrides.remove(other).is_some();
        } else {
            let previous = global
                .overrides
                .insert(other.to_string(), other_value.clone());
            changed |= previous.as_deref() != Some(other_value.as_str());
        }
    }
    let value = value.trim();
    let is_default = axis_default
        .as_deref()
        .is_some_and(|default| catalog::values_equivalent(default, value));
    if is_default {
        changed |= global.overrides.remove(axis).is_some();
    } else {
        let previous = global.overrides.insert(axis.to_string(), value.to_string());
        changed |= previous.as_deref() != Some(value);
    }
    changed
}

/// Effective value of a catalog cvar in the profile layer, falling back to
/// its scope baseline (inherited Global, engine default, etc.).
fn profile_effective_catalog_value(scope: &OptionsScope, cvar: &str) -> Option<String> {
    let managed = catalog::managed_field(cvar);
    let def = catalog::catalog().option(cvar);
    effective_in_settings(&scope.edit, cvar, managed)
        .or_else(|| baseline_info(scope, cvar, def, None).0)
}

/// Copy a catalog option's current profile value into Global defaults and,
/// when the profile inherits Global, remove the now-redundant profile override
/// (including its runtime/snapshot entry and In-game marker). Standalone
/// profiles keep their own value and inheritance flag.
fn promote_catalog_option(scope: &mut OptionsScope, cvar: &str, label: &str) -> bool {
    if scope.is_global || scope.global.is_none() {
        return false;
    }
    let key = cvar.to_ascii_lowercase();
    let managed = catalog::managed_field(&key);
    let def = catalog::catalog().option(&key);
    let Some(current) = profile_value_info(scope, &key, def, managed).map(|v| v.value) else {
        return false;
    };
    if matches!(
        managed,
        Some(ManagedField::ResolutionWidth | ManagedField::ResolutionHeight)
    ) {
        let width = profile_effective_catalog_value(scope, "vid_defwidth")
            .and_then(|value| value.trim().parse::<u32>().ok());
        let height = profile_effective_catalog_value(scope, "vid_defheight")
            .and_then(|value| value.trim().parse::<u32>().ok());
        if let Some(global) = scope.global.as_mut() {
            global.overrides.remove("vid_defwidth");
            global.overrides.remove("vid_defheight");
            global.width = width;
            global.height = height;
            normalize_managed_against_engine_default(global, ManagedField::ResolutionWidth);
        }
    } else if matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y") {
        if let Some(global) = scope.global.as_mut() {
            set_global_axis_value(global, &key, &current);
        }
    } else if let Some(field) = managed {
        if let Some(global) = scope.global.as_mut() {
            apply_single_managed_field_value(global, field, def, &current);
            normalize_managed_against_engine_default(global, field);
        }
    } else if let Some(global) = scope.global.as_mut() {
        global.overrides.insert(key.clone(), current.clone());
        if let Some(def) = def
            && catalog::values_equivalent(&current, &def.default)
        {
            global.overrides.remove(&key);
        }
    }
    if scope.inherit_global {
        reset_option(scope, &key);
    }
    record_promote_notice(scope, label);
    true
}

/// Copy an arbitrary override cvar (mod, WAD-discovered or custom) into
/// Global defaults. Catalog cvars delegate to the managed-aware path.
fn promote_cvar_value_to_global(
    scope: &mut OptionsScope,
    cvar: &str,
    value: &str,
    label: &str,
) -> bool {
    if scope.is_global || scope.global.is_none() {
        return false;
    }
    let key = cvar.to_ascii_lowercase();
    if catalog::catalog().option(&key).is_some() {
        return promote_catalog_option(scope, &key, label);
    }
    let value = value.trim();
    if !validate_cvar_value(value) {
        return false;
    }
    if let Some(global) = scope.global.as_mut() {
        global.overrides.insert(key.clone(), value.to_string());
    }
    if scope.inherit_global {
        reset_option(scope, &key);
    }
    record_promote_notice(scope, label);
    true
}

/// Copy one bit of a shared mod flag cvar into Global defaults while keeping
/// all other Global bits intact. When the profile inherits Global and the
/// promoted bit was the last difference from the new Global value, its profile
/// override and runtime entry are removed.
fn promote_mod_flag_to_global(scope: &mut OptionsScope, def: &ModOptionDef) -> bool {
    if scope.is_global || scope.global.is_none() {
        return false;
    }
    let Some(bit) = def.flag_bit else {
        return false;
    };
    if bit >= 63 {
        return false;
    }
    let key = def.cvar.to_ascii_lowercase();
    let (current_on, _, modified) = mod_flag_state(scope, def);
    if !modified {
        return false;
    }
    let old_profile_raw = mod_profile_value_info(scope, def)
        .map(|value| value.value)
        .unwrap_or_else(|| mod_option_baseline_raw(scope, def));
    let mask = 1i64 << bit;
    if let Some(global) = scope.global.as_mut() {
        let global_raw = global
            .overrides
            .get(&key)
            .cloned()
            .unwrap_or_else(|| def.default.clone());
        let mut number = parse_mod_int(&global_raw);
        if current_on {
            number |= mask;
        } else {
            number &= !mask;
        }
        if number == parse_mod_int(&def.default) {
            global.overrides.remove(&key);
        } else {
            global.overrides.insert(key.clone(), number.to_string());
        }
    }
    if scope.inherit_global {
        let new_global_raw = scope
            .global
            .as_ref()
            .and_then(|global| global.overrides.get(&key).cloned())
            .unwrap_or_else(|| def.default.clone());
        if catalog::values_equivalent(&old_profile_raw, &new_global_raw) {
            scope.edit.overrides.remove(&key);
            if !scope.is_global {
                clear_saved_profile_cvar(scope, &key);
            }
            clear_ingame_marker(scope, &key);
        } else {
            scope.edit.overrides.insert(key.clone(), old_profile_raw);
        }
    }
    record_promote_notice(scope, &def.label);
    true
}

fn record_promote_notice(scope: &mut OptionsScope, label: &str) {
    let label = label.trim();
    let label = if label.is_empty() { "option" } else { label };
    let text = if scope.inherit_global {
        format!("Global default updated for {label}.")
    } else {
        format!(
            "Global default updated for {label}. This profile doesn't inherit Global defaults, so it keeps its own value."
        )
    };
    scope.pending_toast = Some(text);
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
        if matches!(
            field,
            ManagedField::ResolutionWidth | ManagedField::ResolutionHeight
        ) {
            let Ok(num) = new_value.parse::<u32>() else {
                return false;
            };
            let min = def.map(|d| d.min.max(0.0) as u32).unwrap_or(320);
            let max = def.map(|d| d.max.max(min as f64) as u32).unwrap_or(16_384);
            let num = num.clamp(min, max);
            let (w, h) = resolution_pair(scope, field, num);
            scope.edit.overrides.remove("vid_defwidth");
            scope.edit.overrides.remove("vid_defheight");
            scope.edit.width = Some(w);
            scope.edit.height = Some(h);
        } else if !apply_single_managed_field_value(&mut scope.edit, field, def, &new_value) {
            return false;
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
    if matches!(key.as_str(), "m_sensitivity_x" | "m_sensitivity_y") {
        return clear_sensitivity_axis(scope, &key);
    }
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
        Some(ManagedField::VideoAdapter) => changed |= scope.edit.video_adapter.take().is_some(),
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

/// Keep the resolution width/height pair valid without changing the other
/// dimension unexpectedly: setting one side keeps the value currently shown
/// for the companion (explicit profile value, inherited Global value or the
/// engine baseline — 640×480 by default). Do not substitute a detected display
/// size here; that made the height jump when only the width was edited.
fn resolution_pair(scope: &OptionsScope, field: ManagedField, num: u32) -> (u32, u32) {
    let effective_value = |cvar: &str, managed: ManagedField| -> Option<u32> {
        let def = catalog::catalog().option(cvar);
        effective_in_settings(&scope.edit, cvar, Some(managed))
            .or_else(|| baseline_info(scope, cvar, def, None).0)
            .and_then(|value| value.trim().parse::<u32>().ok())
    };
    let default_value = |cvar: &str, fallback: u32| -> u32 {
        catalog::catalog()
            .option(cvar)
            .and_then(|def| def.default.trim().parse::<u32>().ok())
            .unwrap_or(fallback)
    };
    let current_w = effective_value("vid_defwidth", ManagedField::ResolutionWidth)
        .unwrap_or_else(|| default_value("vid_defwidth", 640));
    let current_h = effective_value("vid_defheight", ManagedField::ResolutionHeight)
        .unwrap_or_else(|| default_value("vid_defheight", 480));
    match field {
        ManagedField::ResolutionWidth => (num, current_h),
        ManagedField::ResolutionHeight => (current_w, num),
        _ => (num, current_h),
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
                kind: if action.automap {
                    BindingKind::Automap
                } else {
                    BindingKind::Game
                },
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
                    "inherits Global".to_string()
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

fn keymap_action_label(scope: &OptionsScope, kind: BindingKind, command: &str) -> String {
    keymap_actions(scope)
        .into_iter()
        .find(|row| row.kind == kind && keymap::commands_equal(&row.command, command))
        .map(|row| row.label)
        .unwrap_or_else(|| command.to_string())
}

fn keymap_describe_action(label: &str, command: &str) -> String {
    if label.trim().is_empty() || label.eq_ignore_ascii_case(command) {
        command.to_string()
    } else {
        format!("{label} ({command})")
    }
}

/// Build a live conflict notice for a bind that replaces another action's key.
/// `previous_key` is Some when a key-chip capture moved the action from its old
/// key, so Undo can restore both keys.
fn keymap_bind_notice(
    scope: &OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    key: &str,
    command: &str,
    previous_key: Option<&str>,
) -> Option<KeymapBindNotice> {
    let effective = keymap_effective(scope, baseline);
    let existing = effective.get(kind, key)?;
    if existing.trim().is_empty() || keymap::commands_equal(existing, command) {
        return None;
    }
    let replaced_command = existing.to_string();
    Some(KeymapBindNotice {
        scope_profile: scope.profile_id.clone(),
        kind,
        key: key.to_string(),
        command: command.trim().to_string(),
        action_label: keymap_action_label(scope, kind, command),
        replaced_label: keymap_action_label(scope, kind, &replaced_command),
        replaced_command,
        previous_key: previous_key.map(str::to_string),
    })
}

/// Remove any effective binding for `key` without leaving a baseline binding
/// exposed (sets a tombstone when the baseline owns the key).
fn keymap_free_key(
    scope: &mut OptionsScope,
    baseline: &Keymap,
    kind: BindingKind,
    key: &str,
) -> bool {
    let changed = if baseline.get(kind, key).is_some() {
        if scope.edit.keymap.get(kind, key) == Some("") {
            false
        } else {
            scope.edit.keymap.set(kind, key, "");
            true
        }
    } else if scope.edit.keymap.get(kind, key).is_some() {
        scope.edit.keymap.remove(kind, key);
        true
    } else {
        false
    };
    if changed {
        clear_ingame_binding_marker(scope, kind, key);
    }
    changed
}

fn keymap_undo_bind_notice(
    scope: &mut OptionsScope,
    baseline: &Keymap,
    notice: &KeymapBindNotice,
) -> bool {
    let mut changed = false;
    changed |= keymap_bind_key(
        scope,
        baseline,
        notice.kind,
        &notice.key,
        &notice.replaced_command,
    );
    if let Some(previous) = notice.previous_key.as_deref()
        && previous != notice.key
    {
        changed |= keymap_bind_key(scope, baseline, notice.kind, previous, &notice.command);
    }
    changed
}

#[derive(Clone)]
struct KeymapModConflict {
    row: KeymapActionRow,
    key: String,
    bound_command: String,
    bound_label: String,
}

fn keymap_mod_conflicts(actions: &[KeymapActionRow], effective: &Keymap) -> Vec<KeymapModConflict> {
    actions
        .iter()
        .filter_map(|row| {
            let key = row.mod_default_key.as_ref()?;
            let bound_command = keymap_default_conflict(row, effective)?;
            let bound_label = actions
                .iter()
                .find(|candidate| {
                    candidate.kind == row.kind
                        && keymap::commands_equal(&candidate.command, &bound_command)
                })
                .map(|candidate| candidate.label.clone())
                .unwrap_or_else(|| bound_command.clone());
            Some(KeymapModConflict {
                row: row.clone(),
                key: key.clone(),
                bound_command,
                bound_label,
            })
        })
        .collect()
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
        let mod_conflicts = keymap_mod_conflicts(&actions, &effective);
        let conflict_count = mod_conflicts.len();
        let mut conflict_action: Option<(KeymapModConflict, bool)> = None;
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
                        "Click a key chip to rebind, × to unbind, or press + Key and then a key, mouse button or controller button. Layering goes from vanilla UZDoom bindings to Global defaults to profile and in-game changes. Mod key actions appear automatically; use Custom binding for any other console command.",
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
                        "{conflict_count} mod action{} suggest{} a key already bound to another command in this scope. Apply the mod default to take the key over, or free the key so the mod default can apply — mod defaults never silently overwrite your binding.",
                        if conflict_count == 1 { "" } else { "s" },
                        if conflict_count == 1 { "s" } else { "" },
                    ),
                );
                ui.add_space(8.0);
                for conflict in &mod_conflicts {
                    let key_label = keylayout::display_key_label(&conflict.key);
                    egui::Frame::new()
                        .fill(alpha(WARNING, 12))
                        .stroke(Stroke::new(1.0, alpha(WARNING, 40)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                pill(ui, &key_label, WARNING, alpha(WARNING, 26));
                                ui.label(
                                    RichText::new(&conflict.row.label)
                                        .font(theme::semibold(13.0))
                                        .color(TEXT),
                                );
                                ui.label(
                                    RichText::new(format!("· {}", conflict.row.command))
                                        .font(theme::mono(11.5))
                                        .color(TEXT_FAINT),
                                );
                            });
                            ui.add(
                                Label::new(
                                    RichText::new(format!(
                                        "This mod action suggests {key_label}, but it is currently bound to {}.",
                                        keymap_describe_action(
                                            &conflict.bound_label,
                                            &conflict.bound_command
                                        )
                                    ))
                                    .font(theme::body(12.0))
                                    .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if ui
                                    .add(
                                        Btn::new("Apply mod default")
                                            .icon(Icon::Check)
                                            .small()
                                            .height(28.0),
                                    )
                                    .on_hover_text(format!(
                                        "Bind {key_label} to {} ({})",
                                        conflict.row.label, conflict.row.command
                                    ))
                                    .clicked()
                                {
                                    conflict_action = Some((conflict.clone(), true));
                                }
                                if ui
                                    .add(Btn::ghost("Free key").icon(Icon::Close).small().height(28.0))
                                    .on_hover_text(format!(
                                        "Remove the current binding for {key_label} so the mod default can apply"
                                    ))
                                    .clicked()
                                {
                                    conflict_action = Some((conflict.clone(), false));
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            }
        });
        if let Some((conflict, apply_default)) = conflict_action {
            if apply_default {
                changed |= keymap_bind_key(
                    scope,
                    &baseline,
                    conflict.row.kind,
                    &conflict.key,
                    &conflict.row.command,
                );
            } else {
                changed |= keymap_free_key(scope, &baseline, conflict.row.kind, &conflict.key);
            }
            opt_ui.keymap_warning = None;
        }
        ui.add_space(14.0);
    }
    if opt_ui.keymap_capture.is_some() {
        keymap_capture_banner(ui, opt_ui);
        ui.add_space(10.0);
    }
    if let Some(notice) = opt_ui.keymap_warning.clone() {
        if notice.scope_profile != scope.profile_id {
            opt_ui.keymap_warning = None;
        } else {
            let effective_now = keymap_effective(scope, &baseline);
            let still_applied = effective_now
                .get(notice.kind, &notice.key)
                .is_some_and(|bound| keymap::commands_equal(bound, &notice.command));
            if !still_applied {
                opt_ui.keymap_warning = None;
            } else {
                let key_label = keylayout::display_key_label(&notice.key);
                let action = keymap_describe_action(&notice.action_label, &notice.command);
                let replaced =
                    keymap_describe_action(&notice.replaced_label, &notice.replaced_command);
                let body = if let Some(previous) = notice.previous_key.as_deref() {
                    format!(
                        "{key_label} was already bound to {replaced}. Binding it to {action} replaces that binding; {action} moved from {}.",
                        keylayout::display_key_label(previous)
                    )
                } else {
                    format!(
                        "{key_label} was already bound to {replaced}. Binding it to {action} replaces that binding."
                    )
                };
                let mut undo_clicked = false;
                let mut dismiss_clicked = false;
                egui::Frame::new()
                    .fill(alpha(WARNING, 20))
                    .stroke(Stroke::new(1.0, alpha(WARNING, 70)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                            paint_icon(ui.painter(), r, Icon::Warning, WARNING);
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("Key was already in use")
                                    .font(theme::semibold(14.5))
                                    .color(TEXT),
                            );
                        });
                        ui.add_space(2.0);
                        ui.add(
                            Label::new(
                                RichText::new(body)
                                    .font(theme::body(13.0))
                                    .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ui
                                .add(Btn::new("Undo").icon(Icon::ArrowLeft).small().height(28.0))
                                .on_hover_text("Restore the previous binding")
                                .clicked()
                            {
                                undo_clicked = true;
                            }
                            if ui.add(Btn::ghost("Dismiss").small().height(28.0)).clicked() {
                                dismiss_clicked = true;
                            }
                        });
                    });
                if undo_clicked {
                    changed |= keymap_undo_bind_notice(scope, &baseline, &notice);
                }
                if undo_clicked || dismiss_clicked {
                    opt_ui.keymap_warning = None;
                }
                ui.add_space(10.0);
            }
        }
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
    if changed {
        opt_ui.option_row_heights.clear();
    }
    changed
}

fn keymap_capture_banner(ui: &mut Ui, opt_ui: &OptionsUiState) {
    if let Some(capture) = &opt_ui.keymap_capture {
        let text = if let Some(old) = &capture.replace_key {
            format!(
                "Press a new key, mouse button or controller button for \u{201c}{}\u{201d} (replacing {}) — Esc cancels.",
                capture.action_label,
                keylayout::display_key_label(old)
            )
        } else {
            format!(
                "Press a key, mouse button or controller button for \u{201c}{}\u{201d} — Esc cancels.",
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
    let mut heights = std::mem::take(&mut opt_ui.option_row_heights);
    let clip = ui.clip_rect();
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
            let width_bucket = ui.available_width().max(1.0).round() as u32;
            for (offset, row) in rows[index..end].iter().enumerate() {
                if offset > 0 {
                    row_divider(ui);
                }
                let key = (
                    row_hash(&["keymap", row.kind.section_suffix(), &row.command]),
                    width_bucket,
                );
                changed |= virtual_row(ui, &mut heights, key, clip, |ui| {
                    keymap_row(ui, scope, row, opt_ui, baseline)
                });
            }
        });
        ui.add_space(12.0);
        index = end;
    }
    opt_ui.option_row_heights = heights;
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
    let profile_modified = !scope.is_global && modified;
    let reset_tip = keymap_reset_tip(scope);
    if stacked {
        keymap_row_text(ui, scope, row, modified, in_game, &effective);
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(vec2(avail, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(avail);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                changed |= keymap_row_controls(
                    ui,
                    scope,
                    row,
                    opt_ui,
                    baseline,
                    &effective_keys,
                    modified,
                );
            });
            if profile_modified {
                ui.add_space(4.0);
                changed |= keymap_row_actions(ui, scope, row, baseline, &reset_tip);
            }
        });
    } else {
        let text_w = (avail - control_w - 18.0).max(180.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(text_w);
                keymap_row_text(ui, scope, row, modified, in_game, &effective);
            });
            let controls_w = control_w.min(ui.available_width().max(200.0));
            if profile_modified {
                ui.allocate_ui_with_layout(
                    vec2(controls_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(controls_w);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            changed |= keymap_row_controls(
                                ui,
                                scope,
                                row,
                                opt_ui,
                                baseline,
                                &effective_keys,
                                modified,
                            );
                        });
                        ui.add_space(4.0);
                        changed |= keymap_row_actions(ui, scope, row, baseline, &reset_tip);
                    },
                );
            } else {
                let row_height = ui.ctx().fonts_mut(|fonts| {
                    fonts.row_height(&theme::semibold(14.5))
                        + 1.0
                        + fonts.row_height(&theme::mono(11.5))
                });
                ui.allocate_ui_with_layout(
                    vec2(controls_w, row_height),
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
                        );
                    },
                );
            }
        });
    }
    changed
}

fn keymap_reset_tip(scope: &OptionsScope) -> String {
    if scope.is_global {
        "Reset this action to vanilla UZDoom defaults".to_string()
    } else if scope.inherit_global {
        "Reset this action to the Global binding".to_string()
    } else {
        "Reset this action to the default binding".to_string()
    }
}

fn promote_keymap_tooltip(scope: &OptionsScope) -> &'static str {
    if scope.inherit_global {
        "Copy this action's profile keys to Global defaults. Profiles that inherit Global use them, and this profile will inherit them too."
    } else {
        "Copy this action's profile keys to Global defaults. Profiles that inherit Global use them; this profile keeps its own keys."
    }
}

fn keymap_row_actions(
    ui: &mut Ui,
    scope: &mut OptionsScope,
    row: &KeymapActionRow,
    baseline: &Keymap,
    reset_tip: &str,
) -> bool {
    let mut changed = false;
    let promote_tip = promote_keymap_tooltip(scope);
    ui.spacing_mut().item_spacing.x = 6.0;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if reset_button(ui, scope, reset_tip) {
            changed |= keymap_reset_action(scope, baseline, row.kind, &row.command);
        }
        if promote_button(ui, scope, promote_tip) {
            changed |= promote_keymap_action(scope, row.kind, &row.command, &row.label);
        }
    });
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
                    "Changed in UZDoom and saved in this profile's config; overrides Global until reset.",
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
) -> bool {
    let mut changed = false;
    // Global defaults keeps the compact reset icon inline; profile rows show
    // the coloured Reset/Set as Global buttons on a second line.
    if modified && scope.is_global {
        let tooltip = keymap_reset_tip(scope);
        if reset_button(ui, scope, &tooltip) {
            changed |= keymap_reset_action(scope, baseline, row.kind, &row.command);
        }
    }
    let capture_button = ui
        .add(Btn::new("Key").icon(Icon::Plus).small().height(28.0))
        .on_hover_text("Capture a key, mouse button or controller button for this action");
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
            .add(
                IconBtn::ghost(Icon::Close)
                    .size(22.0)
                    .icon_scale(0.34)
                    .label("Unbind key"),
            )
            .on_hover_text("Unbind this key")
            .clicked()
        {
            changed |= keymap_unbind_key(scope, baseline, row.kind, key, &row.command);
        }
        let key_button = ui
            .add(Btn::new(label).small().height(28.0))
            .on_hover_text("Click to capture a replacement key or controller button (Esc cancels)");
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

/// Copy one action's effective profile keys to Global defaults. Keys that were
/// previously bound to this action in Global but are no longer part of the
/// profile binding are removed (or tombstoned when the vanilla layout owns
/// them). For profiles inheriting Global, profile entries that merely
/// expressed the promoted binding are dropped so the action inherits Global.
fn promote_keymap_action(
    scope: &mut OptionsScope,
    kind: BindingKind,
    command: &str,
    label: &str,
) -> bool {
    if scope.is_global || scope.global.is_none() {
        return false;
    }
    let command = command.trim();
    let vanilla = sync::vanilla_keymap(&scope.keymap_prefix);
    let profile_baseline = keymap_baseline(scope);
    let profile_effective = profile_baseline.overlaid(&scope.edit.keymap);
    let profile_keys: BTreeSet<String> = profile_effective
        .keys_for_command(kind, command)
        .into_iter()
        .collect();
    let global_before = scope.global.clone().expect("profile scope has global edit");
    let global_effective_before = vanilla.overlaid(&global_before.keymap);
    let global_old_keys: Vec<String> = global_effective_before
        .keys_for_command(kind, command)
        .into_iter()
        .filter(|key| !profile_keys.contains(key))
        .collect();
    if let Some(global) = scope.global.as_mut() {
        for key in &profile_keys {
            let vanilla_same = vanilla
                .get(kind, key)
                .is_some_and(|value| keymap::commands_equal(value, command));
            if vanilla_same {
                global.keymap.remove(kind, key);
            } else {
                global.keymap.set(kind, key, command);
            }
        }
        for key in &global_old_keys {
            let vanilla_same = vanilla
                .get(kind, key)
                .is_some_and(|value| keymap::commands_equal(value, command));
            if global
                .keymap
                .get(kind, key)
                .is_some_and(|value| keymap::commands_equal(value, command))
            {
                global.keymap.remove(kind, key);
            }
            if vanilla_same {
                global.keymap.set(kind, key, "");
            }
        }
    }
    let global_effective_after = {
        let global = scope
            .global
            .as_ref()
            .expect("profile scope has global edit");
        vanilla.overlaid(&global.keymap)
    };
    if scope.inherit_global {
        let mut remove_keys: BTreeSet<String> = BTreeSet::new();
        if let Some(layer) = scope.edit.keymap.section(kind) {
            for (key, value) in layer {
                if keymap::commands_equal(value, command) {
                    remove_keys.insert(key.clone());
                } else if value.is_empty() {
                    let old_baseline_had_command = profile_baseline
                        .get(kind, key)
                        .is_some_and(|bound| keymap::commands_equal(bound, command));
                    if old_baseline_had_command
                        && global_effective_after
                            .get(kind, key)
                            .filter(|bound| !bound.trim().is_empty())
                            .is_none()
                    {
                        remove_keys.insert(key.clone());
                    }
                }
            }
        }
        for key in remove_keys {
            if scope.edit.keymap.get(kind, &key).is_some() {
                scope.edit.keymap.remove(kind, &key);
                clear_ingame_binding_marker(scope, kind, &key);
            }
        }
    }
    record_promote_notice(scope, label);
    true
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
        let mut bind_clicked = false;
        let mut key_resp: Option<egui::Response> = None;
        let mut command_resp: Option<egui::Response> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.spacing_mut().item_spacing.y = 6.0;
            widgets::Select::new(
                egui::Id::unique("keymap-custom-kind"),
                opt_ui.keymap_custom_kind.label(),
            )
            .font(theme::medium(13.0))
            .width(135.0)
            .menu_width(190.0)
            .show(ui, |ui| {
                for kind in BindingKind::ALL {
                    let selected = opt_ui.keymap_custom_kind == kind;
                    if widgets::combo_option(ui, kind.label(), selected).clicked() && !selected {
                        opt_ui.keymap_custom_kind = kind;
                    }
                }
            });
            key_resp = Some(ui.add(
                TextEdit::singleline(&mut opt_ui.keymap_custom_key)
                    .align(Align2::LEFT_CENTER)
                    .hint_text("Key (e.g. G, Mouse4, Pad_A)")
                    .font(theme::mono(12.5))
                    .desired_width(170.0)
                    .margin(Margin::symmetric(8, 7)),
            ));
            command_resp = Some(ui.add(
                TextEdit::singleline(&mut opt_ui.keymap_custom_command)
                    .align(Align2::LEFT_CENTER)
                    .hint_text("Command (e.g. +user1)")
                    .font(theme::mono(12.5))
                    .desired_width(260.0)
                    .margin(Margin::symmetric(8, 7)),
            ));
            if ui
                .add(
                    Btn::primary("Bind key")
                        .icon(Icon::Check)
                        .small()
                        .height(32.0),
                )
                .on_hover_text("Bind this key and command (Enter in a field)")
                .clicked()
            {
                bind_clicked = true;
            }
        });
        if ui.input(|i| i.key_pressed(egui::Key::Enter))
            && (key_resp.as_ref().is_some_and(|r| r.lost_focus())
                || command_resp.as_ref().is_some_and(|r| r.lost_focus()))
        {
            bind_clicked = true;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            opt_ui.keymap_custom_open = false;
            opt_ui.keymap_custom_error = None;
            opt_ui.keymap_custom_key.clear();
            opt_ui.keymap_custom_command.clear();
        }
        if bind_clicked {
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
                    let notice =
                        keymap_bind_notice(scope, baseline, kind, &key, &command, None);
                    let _ = keymap_bind_key(scope, baseline, kind, &key, &command);
                    opt_ui.keymap_warning = notice;
                    changed = true;
                    opt_ui.keymap_custom_key.clear();
                    opt_ui.keymap_custom_command.clear();
                    opt_ui.keymap_custom_error = None;
                }
            }
        }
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
    let gamepad_capture = opt_ui.keymap_capture_gamepad.take();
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
        opt_ui.keymap_capture_gamepad = None;
        return false;
    }
    let key = match captured.or_else(|| gamepad_capture.clone()) {
        Some(key) => key,
        None => {
            opt_ui.keymap_capture_gamepad = gamepad_capture;
            return false;
        }
    };
    let mut changed = false;
    let previous_key = capture.replace_key.as_deref().filter(|old| *old != key);
    let notice = keymap_bind_notice(
        scope,
        baseline,
        capture.kind,
        &key,
        &capture.command,
        previous_key,
    );
    if let Some(old) = capture.replace_key.as_deref()
        && old != key
    {
        changed |= keymap_unbind_key(scope, baseline, capture.kind, old, &capture.command);
    }
    changed |= keymap_bind_key(scope, baseline, capture.kind, &key, &capture.command);
    opt_ui.keymap_warning = notice;
    opt_ui.keymap_capture = None;
    changed
}

#[cfg(test)]
#[path = "options/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "options/mod_option_tests.rs"]
mod mod_option_tests;

#[cfg(test)]
#[path = "options/keymap_ui_tests.rs"]
mod keymap_ui_tests;
