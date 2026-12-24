//! Full UZDoom options browser.
//!
//! One explorer is shared by the top-level "UZDoom Options" view (global
//! defaults, or any profile chosen in the scope picker) and the "All options"
//! tab on a profile. It edits the bundled engine catalog, WAD/game/mod cvars
//! discovered in the UZDoom config, and arbitrary custom cvars. Curated quick
//! settings are edited through their dedicated [`GameSettings`] fields so both
//! screens always show the same value.

use std::collections::HashSet;

use eframe::egui::{
    self, Align, Align2, ComboBox, CornerRadius, DragValue, Frame, Label, Layout, Margin, RichText,
    ScrollArea, Sense, Slider, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use wadlock_core::catalog::{self, IniValues, ManagedField, OptionDef, OptionKind, WadCvar};
use wadlock_core::mod_options::{ModOptionDef, ModOptionSource};
use wadlock_core::model::{ConfigMode, GameFamily, GameSettings, Profile};
use wadlock_core::settings::{validate_cvar_name, validate_cvar_value};
use wadlock_core::sync::ProfileSync;
use wadlock_core::util;

use crate::app::{OptionsUiState, WadlockApp};
use crate::options::row_divider;
use crate::theme::{self, *};
use crate::widgets::{
    self, Btn, BtnKind, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path,
};

const MODS_CATEGORY: &str = "mods";
const WAD_CATEGORY: &str = "wad";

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
    /// Parsed UZDoom ini for this scope (read live each frame so in-game
    /// changes appear automatically).
    ini: IniValues,
    /// Game section prefix (`doom`, `heretic`, ...) for a profile scope;
    /// `None` for global defaults (GlobalSettings only).
    game_prefix: Option<String>,
    /// Parsed shared global UZDoom config, used for the `[GlobalSettings]`
    /// baseline inherited by profiles (even when the profile itself uses an
    /// isolated config).
    global_ini: IniValues,
    /// Whether resetting an option may write game-section removals to
    /// `config_path` (false for Global defaults, and for an isolated profile
    /// whose private config has not been created yet and falls back to the
    /// shared file for display).
    can_clear_saved_config: bool,
    /// Last-writer-wins metadata between WADlock profile settings and game
    /// config saved values (owner, config mtime, per-cvar timestamps/base).
    sync: ProfileSync,
    wad_cvars: Vec<WadCvar>,
    /// Custom options declared by the enabled mods (CVARINFO/MENUDEF/
    /// LANGUAGE), discovered by the profile's background scan.
    mod_options: Vec<ModOptionSource>,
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
                                "Every UZDoom engine, game, mod and custom option. Rows use Global (your default) or Default (stock engine/mod value) as the baseline; In-game values saved by UZDoom and profile edits override Global until reset.",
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
                                "Rows use your UZDoom Options Global defaults as the baseline (or Default for the stock engine value). In-game changes saved by UZDoom and profile edits override Global; Reset to Global removes both and clears the saved game-section value so Global applies again. Options marked Quick share their value with the Quick settings tab. Changes save automatically."
                            } else {
                                "Use global settings as base is off for this profile, so UZDoom's saved GlobalSettings (or the stock engine value) is the baseline. In-game menu changes saved by UZDoom and profile edits are stored as profile values; reset one to return to the baseline. Options marked Quick share their value with the Quick settings tab. Changes save automatically."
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

    // ── Scope construction & persistence ──────────────────────────────────

    fn build_options_scope(&self, profile_id: Option<String>) -> OptionsScope {
        let profile = profile_id
            .as_deref()
            .and_then(|id| self.state.profile(id))
            .cloned();
        if let Some(profile) = profile {
            let inherit = profile.inherit_global_settings;
            let (config_path, can_clear_saved_config) = match profile.config_mode {
                ConfigMode::Global => (self.paths.global_config.clone(), true),
                ConfigMode::Isolated => {
                    let isolated = self.paths.profile_config(&profile.id);
                    if isolated.exists() {
                        (isolated, true)
                    } else {
                        (self.paths.global_config.clone(), false)
                    }
                }
            };
            let family = profile
                .iwad_id
                .as_deref()
                .and_then(|id| self.state.iwad(id))
                .map(|iwad| iwad.game)
                .unwrap_or(GameFamily::Unknown);
            let prefix = catalog::config_section_prefix(family);
            let ini = read_ini(&config_path);
            let global_ini = if config_path == self.paths.global_config {
                ini.clone()
            } else {
                read_ini(&self.paths.global_config)
            };
            let wad_cvars = catalog::wad_section_cvars(&ini, prefix);
            let (mod_options, mod_options_loading) = self.mod_options_for(&profile);
            OptionsScope {
                profile_id: Some(profile.id.clone()),
                title: profile.title.clone(),
                is_global: false,
                inherit_global: inherit,
                edit: profile.settings.clone(),
                global: inherit.then(|| self.state.global_settings.clone()),
                config_name: match profile.config_mode {
                    ConfigMode::Global => "shared UZDoom config".to_string(),
                    ConfigMode::Isolated => "profile UZDoom config".to_string(),
                },
                config_path,
                ini,
                game_prefix: Some(prefix.to_string()),
                global_ini,
                can_clear_saved_config,
                sync: ProfileSync::for_profile(&self.state, &profile, &self.paths),
                wad_cvars,
                mod_options,
                mod_options_loading,
            }
        } else {
            let config_path = self.paths.global_config.clone();
            let ini = read_ini(&config_path);
            let wad_cvars = catalog::all_wad_section_cvars(&ini);
            OptionsScope {
                profile_id: None,
                title: "Global defaults".to_string(),
                is_global: true,
                inherit_global: false,
                edit: self.state.global_settings.clone(),
                global: None,
                config_name: "shared UZDoom config".to_string(),
                config_path,
                global_ini: ini.clone(),
                can_clear_saved_config: false,
                sync: ProfileSync::default(),
                ini,
                game_prefix: None,
                wad_cvars,
                mod_options: Vec::new(),
                mod_options_loading: false,
            }
        }
    }

    fn commit_options_scope(&mut self, scope: &OptionsScope) {
        if let Some(profile_id) = &scope.profile_id {
            if let Some(profile) = self.state.profile_mut(profile_id) {
                let settings_changed = profile.settings != scope.edit;
                let sync_changed = !scope.is_global
                    && (profile.setting_written_at != scope.sync.setting_written_at
                        || profile.game_values_at_setting != scope.sync.game_values_at_setting);
                if settings_changed || sync_changed {
                    profile.settings = scope.edit.clone();
                    profile.setting_written_at = scope.sync.setting_written_at.clone();
                    profile.game_values_at_setting = scope.sync.game_values_at_setting.clone();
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

/// Remove a saved value from the profile's UZDoom game sections so the option
/// falls back to the global/engine baseline again. Returns true if the ini (or
/// the cached in-memory scope) changed.
fn clear_saved_profile_cvar(scope: &mut OptionsScope, cvar: &str) -> bool {
    if scope.is_global || !scope.can_clear_saved_config {
        return false;
    }
    let Some(prefix) = scope.game_prefix.as_deref() else {
        return false;
    };
    let path = scope.config_path.clone();
    if path.as_os_str().is_empty() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let (updated, changed) = catalog::remove_game_cvar_from_ini(&text, prefix, cvar);
    if !changed {
        return false;
    }
    // Preserve the config's modification time: a WADlock-side reset write must
    // not look like a newer in-game save to last-writer-wins comparisons for
    // other options in the same shared config.
    let original_mtime = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok();
    if util::atomic_write(&path, updated.as_bytes()).is_err() {
        return false;
    }
    if let Some(modified) = original_mtime
        && let Ok(file) = std::fs::OpenOptions::new().write(true).open(&path)
    {
        let _ = file.set_modified(modified);
    }
    scope.sync.config_mtime = util::file_mtime_nanos(&path);
    scope.ini = IniValues::parse(&updated);
    scope
        .wad_cvars
        .retain(|w| !w.cvar.eq_ignore_ascii_case(cvar));
    true
}

fn raw_game_value(scope: &OptionsScope, cvar: &str) -> Option<String> {
    let prefix = scope.game_prefix.as_deref()?;
    catalog::ini_game_value(&scope.ini, Some(prefix), cvar)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn mark_scope_written(scope: &mut OptionsScope, cvar: &str) {
    if scope.is_global {
        return;
    }
    let base = raw_game_value(scope, cvar);
    let mtime = scope.sync.config_mtime;
    scope.sync.mark_written(cvar, base, mtime);
}

fn clear_scope_written(scope: &mut OptionsScope, cvar: &str) {
    if !scope.is_global {
        scope.sync.clear_written(cvar);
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
                "Show only options that are overridden or changed in-game in this scope (or set in Quick settings).",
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
                            RichText::new("Search options, cvars, descriptions").color(TEXT_FAINT),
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
        return options_search_results(ui, scope, opt_ui, &query);
    }

    let cat = catalog::catalog();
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
    let category_name = if opt_ui.category == MODS_CATEGORY {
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
    total_matches +=
        catalog_matches.len() + wad_matches.len() + custom_matches.len() + mod_matches.len();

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
                        "Try a shorter word or a cvar name like vid_vsync, snd_musicvolume or cl_run. If Changed only is on, turn it off to search all options.",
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

/// The Quick badge marks profile options that are also exposed by the
/// profile-scoped Quick settings tab. Global defaults have no Quick tab, so
/// their rows are never marked Quick.
fn shows_quick_badge(scope: &OptionsScope, cvar: &str) -> bool {
    !scope.is_global && (catalog::managed_field(cvar).is_some() || is_mouse_alias(cvar))
}

fn option_row_impl(ui: &mut Ui, scope: &mut OptionsScope, def: &OptionDef) -> bool {
    let managed = catalog::managed_field(&def.cvar);
    let quick = shows_quick_badge(scope, &def.cvar);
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
        option_text_block(ui, scope, def, quick, modified, in_game, &baseline_note);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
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
                option_text_block(ui, scope, def, quick, modified, in_game, &baseline_note);
            });
            ui.allocate_ui_with_layout(
                vec2(control_w.min(ui.available_width().max(200.0)), 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(control_w);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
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

fn scope_control_width(scope: &OptionsScope) -> f32 {
    if scope.is_global { 304.0 } else { 392.0 }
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
    quick: bool,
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
        if quick {
            pill(ui, "Quick", HIGHLIGHT, alpha(HIGHLIGHT, 26))
                .on_hover_text("Also editable in Quick settings; both screens share this value.");
        }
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
        let help = if quick {
            "Quick mouse sensitivity sets both axes together; override one axis here to tune it separately."
        } else {
            "Mouse sensitivity sets both axes together; set one axis here to tune it separately."
        };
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
                for choice in ordered_toggle_choices(false_choice, true_choice) {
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
                        .map(|b| {
                            format!(
                                "{}  ·  {}",
                                baseline_word,
                                truncate(&choice_label(def, b), 28)
                            )
                        })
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
                            Some(b) => format!(
                                "{}  ·  {}",
                                baseline_word,
                                truncate(&choice_label(def, b), 34)
                            ),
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
                            let selected = current.as_deref() == Some(choice_value.as_str());
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(truncate(label, 46)).font(theme::body(13.0)),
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
        }
        OptionKind::Text => {
            let mut text = current
                .clone()
                .or_else(|| baseline.clone())
                .unwrap_or_default();
            let desired = (width - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
                    .hint_text(RichText::new("value").color(TEXT_FAINT))
                    .font(theme::mono(12.5))
                    .desired_width(desired)
                    .margin(Margin::symmetric(8, 6)),
            );
            if resp.changed() && validate_cvar_value(text.trim()) {
                changed |= set_option_value(scope, &def.cvar, text.trim());
            }
        }
        OptionKind::Color => {
            let mut rgb = parse_color(&value).unwrap_or([0, 0, 0]);
            let resp = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
            if resp.changed() {
                let formatted = format!("{:02x} {:02x} {:02x}", rgb[0], rgb[1], rgb[2]);
                changed |= set_option_value(scope, &def.cvar, &formatted);
            }
            ui.label(
                RichText::new(format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]))
                    .font(theme::mono(11.5))
                    .color(TEXT_MUTED),
            );
        }
    }

    if modified {
        let tooltip = format!("Reset to {}", baseline_note);
        if reset_button(ui, scope, &tooltip) {
            changed |= reset_option(scope, &def.cvar);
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

fn choice_label(def: &OptionDef, raw: &str) -> String {
    def.choices
        .iter()
        .find(|(value, _)| value == raw)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| raw.to_string())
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

/// Value saved by UZDoom for this mod cvar when it differs from the mod's
/// CVARINFO default. Such a value is a profile-level in-game customisation.
fn mod_saved_profile_value(scope: &OptionsScope, def: &ModOptionDef) -> Option<String> {
    if scope.is_global {
        return None;
    }
    let prefix = scope.game_prefix.as_deref()?;
    let saved = catalog::ini_game_value(&scope.ini, Some(prefix), &def.cvar)?;
    let saved = saved.trim();
    if saved.is_empty() || catalog::values_equivalent(saved, &def.default) {
        return None;
    }
    let baseline = mod_baseline_info(scope, def).0;
    if catalog::values_equivalent(saved, &baseline) {
        return None;
    }
    Some(saved.to_string())
}

fn mod_profile_value_info(scope: &OptionsScope, def: &ModOptionDef) -> Option<ProfileValue> {
    let key = def.cvar.to_ascii_lowercase();
    if let Some(explicit) = scope.edit.overrides.get(&key) {
        let game = raw_game_value(scope, &def.cvar);
        if !scope.is_global
            && scope
                .sync
                .game_wins_over_explicit(&key, explicit, game.as_deref())
            && let Some(game) = game
        {
            return Some(ProfileValue {
                value: game,
                in_game: true,
            });
        }
        return Some(ProfileValue {
            value: explicit.clone(),
            in_game: false,
        });
    }
    mod_saved_profile_value(scope, def).map(|value| ProfileValue {
        value,
        in_game: true,
    })
}

/// Reset target without the profile's own value: inherited Global default,
/// else the mod's CVARINFO default. In-game saved values are profile custom
/// values and are never treated as the baseline.
fn mod_baseline_info(scope: &OptionsScope, def: &ModOptionDef) -> (String, BaselineSource) {
    let key = def.cvar.to_ascii_lowercase();
    if scope.inherit_global
        && let Some(global) = &scope.global
        && let Some(value) = global.overrides.get(&key)
    {
        return (value.clone(), BaselineSource::InheritedGlobal);
    }
    if scope.is_global {
        return (def.default.clone(), BaselineSource::ModDefault);
    }
    let global_saved = if scope.inherit_global {
        catalog::ini_global_value(&scope.global_ini, &key)
    } else {
        catalog::ini_global_value(&scope.ini, &key)
    };
    if let Some(saved) = global_saved
        && !catalog::values_equivalent(&saved, &def.default)
    {
        let source = if scope.inherit_global {
            BaselineSource::InheritedGlobal
        } else {
            BaselineSource::UzdoomGlobal
        };
        return (saved, source);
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
    def.choices
        .iter()
        .find(|(value, _)| value == raw)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| raw.to_string())
}

fn mod_display_value(def: &ModOptionDef, raw: &str) -> String {
    match def.kind {
        OptionKind::Enum => mod_choice_label(def, raw),
        _ => {
            if raw.is_empty() {
                "(empty)".to_string()
            } else {
                raw.to_string()
            }
        }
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
    if let Some(saved) = mod_saved_profile_value(scope, def)
        && catalog::values_equivalent(&saved, new_value)
    {
        scope.edit.overrides.remove(&key);
        clear_scope_written(scope, &key);
    } else if catalog::values_equivalent(new_value, &baseline) {
        scope.edit.overrides.remove(&key);
        if !scope.is_global {
            clear_saved_profile_cvar(scope, &key);
        }
        clear_scope_written(scope, &key);
    } else {
        scope
            .edit
            .overrides
            .insert(key.clone(), new_value.to_string());
        mark_scope_written(scope, &key);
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
        clear_scope_written(scope, &key);
    } else {
        scope.edit.overrides.insert(key.clone(), number.to_string());
        mark_scope_written(scope, &key);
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
    clear_scope_written(scope, &key);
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
    for source in &sources {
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
        ui.horizontal(|ui| {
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
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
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
    if def.flag_bit.is_some() {
        let (current_on, _, _) = mod_flag_state(scope, def);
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
                for choice in ordered_toggle_choices(false_choice, true_choice) {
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
                    None => format!(
                        "{}  ·  {}",
                        baseline_word,
                        truncate(&mod_choice_label(def, baseline), 28)
                    ),
                };
                ComboBox::from_id_salt(("mod-enum", def.cvar.as_str(), def.flag_bit))
                    .selected_text(
                        RichText::new(selected_text)
                            .font(theme::medium(13.0))
                            .color(if current.is_some() { TEXT } else { TEXT_MUTED }),
                    )
                    .width(combo_w)
                    .show_ui(ui, |ui| {
                        let reset_label = format!(
                            "{}  ·  {}",
                            baseline_word,
                            truncate(&mod_choice_label(def, baseline), 34)
                        );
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
                            let selected = current == Some(choice_value.as_str());
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(truncate(label, 46)).font(theme::body(13.0)),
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
        }
        OptionKind::Text => {
            let mut text = value.clone();
            let desired = (width - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
                    .hint_text(RichText::new("value").color(TEXT_FAINT))
                    .font(theme::mono(12.5))
                    .desired_width(desired)
                    .margin(Margin::symmetric(8, 6)),
            );
            if resp.changed() && validate_cvar_value(text.trim()) {
                changed |= set_mod_option_value(scope, def, text.trim());
            }
        }
        OptionKind::Color => {
            let mut rgb = parse_color(&value).unwrap_or([0, 0, 0]);
            let resp = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
            if resp.changed() {
                let formatted = format!("{:02x} {:02x} {:02x}", rgb[0], rgb[1], rgb[2]);
                changed |= set_mod_option_value(scope, def, &formatted);
            }
            ui.label(
                RichText::new(format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]))
                    .font(theme::mono(11.5))
                    .color(TEXT_MUTED),
            );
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
                    "UZDoom saves per-game, per-WAD and per-mod cvars in game sections of its config (for example [Doom.Player], [Doom.Player.Mod] and [Doom.ConsoleVariables]). Every option UZDoom has saved in those sections for this scope is listed below. Matching engine options keep Global/Default as their baseline; a non-default value saved by UZDoom is shown as an In-game profile value that overrides Global. Editing one adds a launch override (+cvar value). Resetting removes the override and clears that cvar from this game's saved config sections so the Global/Default baseline applies again. In-game menu changes appear here after UZDoom saves its config.",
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
                    "Play once with a WAD or mod loaded and UZDoom will add its own cvars and sections to this file; they then appear here automatically. For a profile with an isolated config, the copy is created on first launch.",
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
            let mut text = current.clone();
            let desired = (control_w - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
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
        };
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.horizontal(|ui| control_block(ui));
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
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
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
                    .hint_text("cvar_name")
                    .font(theme::mono(12.5))
                    .desired_width(170.0)
                    .margin(Margin::symmetric(8, 6)),
            );
            ui.add(
                TextEdit::singleline(&mut opt_ui.custom_value)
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
                    "Custom cvars are passed after the curated settings, so they win if the same name appears twice. UZDoom's own menu can still change them in-game; the launch override applies each time this profile starts.",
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
            let desired = (control_w - 42.0).clamp(150.0, 246.0);
            let resp = ui.add(
                TextEdit::singleline(&mut text)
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
            if ui
                .add(IconBtn::ghost(Icon::Trash).size(28.0))
                .on_hover_text("Remove this custom override")
                .clicked()
            {
                scope.edit.overrides.remove(key);
                changed = true;
            }
        };
        if stacked {
            text_block(ui);
            ui.add_space(4.0);
            ui.horizontal(|ui| control_block(ui));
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
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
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

fn is_mouse_alias(cvar: &str) -> bool {
    matches!(
        cvar.to_ascii_lowercase().as_str(),
        "m_sensitivity_x" | "m_sensitivity_y"
    )
}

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

/// Value stored in the dedicated quick-settings field for a managed option.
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
/// generic overrides win over curated quick-settings fields.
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

/// Value shown in the control: override if present, otherwise the quick-settings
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
    /// Explicit WADlock global default (or UZDoom global config value that
    /// differs from the engine default) inherited by a profile.
    InheritedGlobal,
    /// Value saved by UZDoom in `[GlobalSettings]` on the Global defaults
    /// screen (or a non-inheriting profile's own config).
    UzdoomGlobal,
    /// Bundled UZDoom engine default or WADlock scope default.
    EngineDefault,
    /// Mod-declared CVARINFO default.
    ModDefault,
    /// Fallback saved config value for unknown custom/mod cvars.
    SavedConfig,
}

/// Human-readable prefix for a baseline note.
fn baseline_label(_scope: &OptionsScope, source: BaselineSource) -> &'static str {
    match source {
        BaselineSource::InheritedGlobal => "Global",
        BaselineSource::SavedConfig => "Config",
        BaselineSource::UzdoomGlobal => "UZDoom",
        BaselineSource::EngineDefault | BaselineSource::ModDefault => "Default",
    }
}

/// A profile-specific value that overrides the Global/engine baseline. It was
/// either edited in WADlock (`in_game == false`) or saved by UZDoom from its
/// in-game menu (`in_game == true`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileValue {
    value: String,
    in_game: bool,
}

fn engine_default(def: Option<&OptionDef>) -> Option<String> {
    def.and_then(|d| {
        if d.default.is_empty() {
            None
        } else {
            Some(d.default.clone())
        }
    })
}

fn matches_engine_default(saved: &str, def: Option<&OptionDef>) -> bool {
    def.is_some_and(|d| !d.default.is_empty() && catalog::values_equivalent(saved, &d.default))
}

/// Value UZDoom saved in this profile's game/mod sections when it differs from
/// the stock engine/mod default. Archive entries equal to the engine default
/// are ignored so untouched ini defaults never mask a global default.
fn saved_profile_value(
    scope: &OptionsScope,
    cvar: &str,
    def: Option<&OptionDef>,
) -> Option<String> {
    if scope.is_global {
        return None;
    }
    let prefix = scope.game_prefix.as_deref()?;
    let saved = catalog::ini_game_value(&scope.ini, Some(prefix), cvar)?;
    let saved = saved.trim();
    if saved.is_empty() || matches_engine_default(saved, def) {
        return None;
    }
    // A saved copy that equals the inherited Global baseline is not a custom
    // profile value (UZDoom archives the value passed at launch there).
    if let Some(baseline) = baseline_info(scope, cvar, def, None).0
        && catalog::values_equivalent(saved, &baseline)
    {
        return None;
    }
    Some(saved.to_string())
}

/// The profile's own value (explicit WADlock override/quick field, else a
/// non-default value saved by UZDoom in-game). `None` means inherit the
/// scope baseline. On the Global defaults screen only explicit edits count.
fn profile_value_info(
    scope: &OptionsScope,
    cvar: &str,
    def: Option<&OptionDef>,
    managed: Option<ManagedField>,
) -> Option<ProfileValue> {
    if let Some(explicit) = effective_in_settings(&scope.edit, cvar, managed) {
        if !scope.is_global {
            let game = raw_game_value(scope, cvar);
            if scope
                .sync
                .game_wins_over_explicit(cvar, &explicit, game.as_deref())
                && let Some(game) = game
            {
                return Some(ProfileValue {
                    value: game,
                    in_game: true,
                });
            }
        }
        return Some(ProfileValue {
            value: explicit,
            in_game: false,
        });
    }
    saved_profile_value(scope, cvar, def).map(|value| ProfileValue {
        value,
        in_game: true,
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
    if scope.is_global {
        if let Some(saved) = catalog::ini_global_value(&scope.ini, cvar) {
            let source = if matches_engine_default(&saved, def) {
                BaselineSource::EngineDefault
            } else {
                BaselineSource::UzdoomGlobal
            };
            return (Some(saved), source);
        }
        if def.is_none()
            && let Some(wad) = wad
        {
            return (Some(wad.value.clone()), BaselineSource::SavedConfig);
        }
        return (engine_default(def), BaselineSource::EngineDefault);
    }

    if scope.inherit_global
        && let Some(global) = &scope.global
    {
        if let Some(value) = effective_in_settings(global, cvar, managed) {
            return (Some(value), BaselineSource::InheritedGlobal);
        }
        if let Some(saved) = catalog::ini_global_value(&scope.global_ini, cvar) {
            let source = if matches_engine_default(&saved, def) {
                BaselineSource::EngineDefault
            } else {
                BaselineSource::InheritedGlobal
            };
            return (Some(saved), source);
        }
        if def.is_none()
            && let Some(wad) = wad
        {
            return (Some(wad.value.clone()), BaselineSource::SavedConfig);
        }
        return (engine_default(def), BaselineSource::EngineDefault);
    }

    // Profile that does not inherit WADlock global settings: UZDoom's own
    // saved global config or the stock engine default is the baseline.
    if let Some(saved) = catalog::ini_global_value(&scope.ini, cvar) {
        let source = if matches_engine_default(&saved, def) {
            BaselineSource::EngineDefault
        } else {
            BaselineSource::UzdoomGlobal
        };
        return (Some(saved), source);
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
    if let Some(def) = def
        && def.kind == OptionKind::Enum
    {
        if let Some(flag) = parse_bool(raw) {
            let normalized = if flag { "true" } else { "false" };
            if def.choices.iter().any(|(value, _)| value == normalized) {
                return choice_label(def, normalized);
            }
        }
        return choice_label(def, raw);
    }
    if raw.is_empty() {
        "(empty)".to_string()
    } else {
        raw.to_string()
    }
}

fn format_reset_note(label: &str, def: Option<&OptionDef>, baseline: &Option<String>) -> String {
    match baseline {
        Some(raw) => {
            let displayed = display_value(raw, def);
            format!("{label}: {}", truncate(&displayed, 34))
        }
        None => format!("{label}: engine value"),
    }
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
                let changed = scope.edit.width != Some(w)
                    || scope.edit.height != Some(h)
                    || scope.edit.overrides.remove("vid_defwidth").is_some()
                    || scope.edit.overrides.remove("vid_defheight").is_some();
                scope.edit.width = Some(w);
                scope.edit.height = Some(h);
                if !scope.is_global {
                    mark_scope_written(scope, "vid_defwidth");
                    mark_scope_written(scope, "vid_defheight");
                }
                let after = profile_value_info(scope, &key, def, managed);
                return changed || before != after;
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
        if !scope.is_global {
            for cvar in catalog::managed_cvars(field) {
                mark_scope_written(scope, cvar);
            }
        }
        let after = profile_value_info(scope, &key, def, managed);
        return before != after;
    }

    // If the typed value equals a non-default in-game value, just drop the
    // explicit profile override and let the In-game value take over again.
    if let Some(saved) = saved_profile_value(scope, &key, def)
        && catalog::values_equivalent(&saved, &new_value)
    {
        let removed = scope.edit.overrides.remove(&key).is_some();
        clear_scope_written(scope, &key);
        return removed;
    }
    // Generic override. If the new value matches the Global/engine baseline,
    // drop the profile override and any saved in-game value so the baseline
    // applies again (this also makes typing the baseline behave like reset).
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
        clear_scope_written(scope, &key);
        return cleared;
    }
    scope.edit.overrides.insert(key.clone(), new_value);
    mark_scope_written(scope, &key);
    let after = profile_value_info(scope, cvar, def, managed);
    before != after
}

/// Reset a profile option to its Global/engine baseline: remove the WADlock
/// override and clear any saved in-game value from the profile's UZDoom game
/// sections.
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
            if !scope.is_global {
                changed |= clear_saved_profile_cvar(scope, "vid_defwidth");
                changed |= clear_saved_profile_cvar(scope, "vid_defheight");
            }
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
    if !scope.is_global {
        changed |= clear_saved_profile_cvar(scope, &key);
    }
    if let Some(field) = managed {
        for cvar in catalog::managed_cvars(field) {
            clear_scope_written(scope, cvar);
        }
    } else {
        clear_scope_written(scope, &key);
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
    catalog_changed + other_overrides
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
            ini: IniValues::default(),
            game_prefix: None,
            global_ini: IniValues::default(),
            can_clear_saved_config: false,
            sync: ProfileSync::default(),
            wad_cvars: Vec::new(),
            mod_options: Vec::new(),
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
            ini: IniValues::default(),
            game_prefix: None,
            global_ini: IniValues::default(),
            can_clear_saved_config: false,
            sync: ProfileSync::default(),
            wad_cvars: Vec::new(),
            mod_options: Vec::new(),
            mod_options_loading: false,
        }
    }

    #[test]
    fn global_defaults_can_match_a_game_saved_cvar() {
        let mut g = global_scope();
        g.ini = IniValues::parse("[Doom.Player]\nfov=105\n");
        g.wad_cvars.push(WadCvar {
            cvar: "fov".into(),
            value: "105".into(),
            section: "doom.player".into(),
            section_label: "Player",
        });
        let def = catalog::catalog().option("fov").unwrap();
        // Global defaults use GlobalSettings/engine default, not a game's saved FOV.
        assert_eq!(
            baseline_value(&g, "fov", Some(def), None).as_deref(),
            Some("90")
        );
        assert!(set_option_value(&mut g, "fov", "105"));
        assert_eq!(g.edit.overrides.get("fov").map(String::as_str), Some("105"));
        assert_eq!(current_value(&g.edit, "fov", None).as_deref(), Some("105"));
        assert!(reset_option(&mut g, "fov"));
        assert!(!g.edit.overrides.contains_key("fov"));
    }

    #[test]
    fn baseline_labels_keep_global_as_baseline_and_in_game_as_profile_value() {
        let cat = catalog::catalog();
        let fov = cat.option("fov").unwrap();
        let ini = IniValues::parse("[Doom.Player]\nfov=105\n");
        let mut profile = scope(None);
        profile.game_prefix = Some("doom".into());
        profile.ini = ini.clone();
        // No global override -> engine default is the baseline; the in-game
        // value is a profile-level value that overrides it.
        let (value, source) = baseline_info(&profile, "fov", Some(fov), None);
        assert_eq!(value.as_deref(), Some("90"));
        assert_eq!(baseline_label(&profile, source), "Default");
        let info = profile_value_info(&profile, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Inherited global defaults stay the baseline; the in-game value still
        // overrides Global until reset.
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "120".into());
        let mut inherited = scope(Some(global));
        inherited.game_prefix = Some("doom".into());
        inherited.ini = ini.clone();
        let (value, source) = baseline_info(&inherited, "fov", Some(fov), None);
        assert_eq!(value.as_deref(), Some("120"));
        assert_eq!(baseline_label(&inherited, source), "Global");
        let info = profile_value_info(&inherited, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Global scope reads only [GlobalSettings]; saved game sections are
        // never a baseline there.
        let mut g = global_scope();
        g.ini = IniValues::parse("[GlobalSettings]\ngl_texture_filter=0\n[Doom.Player]\nfov=105\n");
        let fov_full = cat.option("fov").unwrap();
        let filter = cat.option("gl_texture_filter").unwrap();
        let (value, source) = baseline_info(&g, "fov", Some(fov_full), None);
        assert_eq!(value.as_deref(), Some("90"));
        assert_eq!(baseline_label(&g, source), "Default");
        let (value, source) = baseline_info(&g, "gl_texture_filter", Some(filter), None);
        assert_eq!(value.as_deref(), Some("0"));
        assert_eq!(baseline_label(&g, source), "UZDoom");
    }

    #[test]
    fn saved_in_game_values_sync_as_profile_overrides_not_baselines() {
        let mut s = scope(None);
        s.game_prefix = Some("doom".to_string());
        s.ini = IniValues::parse(
            "[GlobalSettings]\ngl_texture_filter=0\nvid_vsync=true\n[Doom.Player]\nfov=105\nhud_showtimestat=0\n[Doom.ConsoleVariables]\nhud_scalefactor=0.6\nscreenblocks=11\n[Heretic.Player]\nfov=85\n",
        );
        let cat = catalog::catalog();
        let baseline = |key: &str| baseline_value(&s, key, cat.option(key), None);
        // Baselines are engine/GlobalSettings values, never the game's saved
        // in-game changes.
        assert_eq!(baseline("fov").as_deref(), Some("90"));
        assert_eq!(baseline("hud_scalefactor").as_deref(), Some("1"));
        assert_eq!(baseline("screenblocks").as_deref(), Some("10"));
        assert_eq!(baseline("gl_texture_filter").as_deref(), Some("0"));
        assert_eq!(baseline("vid_vsync").as_deref(), Some("true"));
        assert_eq!(baseline("autoaim").as_deref(), Some("35"));
        // In-game changes appear as profile values and mark the option changed.
        let fov = cat.option("fov").unwrap();
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        assert!(option_modified(&s, "fov", Some(fov)));
        let hud = cat.option("hud_scalefactor").unwrap();
        let info = profile_value_info(&s, "hud_scalefactor", Some(hud), None).unwrap();
        assert_eq!(info.value, "0.6");
        assert!(info.in_game);
        let screen = cat.option("screenblocks").unwrap();
        let info = profile_value_info(&s, "screenblocks", Some(screen), None).unwrap();
        assert_eq!(info.value, "11");
        assert!(info.in_game);
        // Saved numeric booleans render with the option's own labels.
        let hud_show = cat.option("hud_showtimestat").unwrap();
        assert_eq!(display_value("0", Some(hud_show)), "Off");
        // WADlock profile override wins; typing the in-game value back drops
        // the explicit override and shows the In-game value again.
        assert!(set_option_value(&mut s, "fov", "110"));
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "110");
        assert!(!info.in_game);
        assert!(set_option_value(&mut s, "fov", "105"));
        assert!(!s.edit.overrides.contains_key("fov"));
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Inherited global WADlock overrides are the baseline, but the in-game
        // profile value still overrules Global.
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "120".into());
        let mut inherited = scope(Some(global));
        inherited.game_prefix = Some("doom".to_string());
        inherited.ini = s.ini.clone();
        assert_eq!(
            baseline_value(&inherited, "fov", Some(fov), None).as_deref(),
            Some("120")
        );
        let info = profile_value_info(&inherited, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Global defaults scope reads only [GlobalSettings].
        let mut g = global_scope();
        g.ini = s.ini.clone();
        assert_eq!(
            baseline_value(
                &g,
                "gl_texture_filter",
                cat.option("gl_texture_filter"),
                None
            )
            .as_deref(),
            Some("0")
        );
        assert_eq!(
            baseline_value(&g, "fov", cat.option("fov"), None).as_deref(),
            Some("90")
        );
    }

    #[test]
    fn resetting_profile_option_clears_in_game_value_and_global_changes_do_not_touch_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.ini");
        let ini_text = "[GlobalSettings]\ngl_texture_filter=0\n[Doom.Player]\nfov=105\nautoaim=0\n[Doom.ConsoleVariables]\nhud_scalefactor=0.6\n[Heretic.Player]\nfov=85\n";
        std::fs::write(&path, ini_text).unwrap();
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "100".into());
        let mut s = scope(Some(global));
        s.game_prefix = Some("doom".into());
        s.config_path = path.clone();
        s.can_clear_saved_config = true;
        s.ini = IniValues::parse(ini_text);
        s.wad_cvars = catalog::wad_section_cvars(&s.ini, "doom");
        let fov = catalog::catalog().option("fov").unwrap();
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Changing the Global baseline leaves the in-game profile value alone.
        s.global
            .as_mut()
            .unwrap()
            .overrides
            .insert("fov".into(), "110".into());
        let (baseline, _) = baseline_info(&s, "fov", Some(fov), None);
        assert_eq!(baseline.as_deref(), Some("110"));
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "105");
        assert!(info.in_game);
        // Reset to Global removes the saved in-game value from the game
        // sections only; GlobalSettings and other games stay untouched.
        assert!(reset_option(&mut s, "fov"));
        assert_eq!(
            baseline_info(&s, "fov", Some(fov), None).0.as_deref(),
            Some("110")
        );
        assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.contains("fov=105"));
        assert!(after.contains("[GlobalSettings]\ngl_texture_filter=0\n"));
        assert!(after.contains("[Heretic.Player]\nfov=85\n"));
        assert!(after.contains("hud_scalefactor=0.6\n"));
        // Explicit profile override survives Global changes; reset returns to
        // the current Global baseline.
        assert!(set_option_value(&mut s, "fov", "107"));
        s.global
            .as_mut()
            .unwrap()
            .overrides
            .insert("fov".into(), "120".into());
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "107");
        assert!(!info.in_game);
        assert!(reset_option(&mut s, "fov"));
        assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
        assert_eq!(
            baseline_info(&s, "fov", Some(fov), None).0.as_deref(),
            Some("120")
        );
    }

    #[test]
    fn last_writer_wins_between_profile_setting_and_in_game_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.ini");
        std::fs::write(&path, "[Doom.Player]\nfov=105\n").unwrap();
        let mut global = GameSettings::default();
        global.overrides.insert("fov".into(), "100".into());
        let mut s = scope(Some(global));
        s.game_prefix = Some("doom".into());
        s.config_path = path.clone();
        s.can_clear_saved_config = true;
        s.ini = IniValues::parse("[Doom.Player]\nfov=105\n");
        s.wad_cvars = catalog::wad_section_cvars(&s.ini, "doom");
        s.sync.owner = true;
        s.sync.config_mtime = util::file_mtime_nanos(&path);
        let fov = catalog::catalog().option("fov").unwrap();

        // WADlock edit -> explicit profile value wins and tracking is stored.
        assert!(set_option_value(&mut s, "fov", "110"));
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "110");
        assert!(!info.in_game);
        let written = *s.sync.setting_written_at.get("fov").unwrap();
        assert_eq!(
            s.sync.game_values_at_setting.get("fov"),
            Some(&Some("105".to_string()))
        );

        // UZDoom saves a newer value in-game -> it wins over the old explicit
        // WADlock setting.
        s.ini = IniValues::parse("[Doom.Player]\nfov=120\n");
        s.sync.config_mtime = Some(written + 100_000_000);
        s.sync.last_launch_at = written + 50_000_000;
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "120");
        assert!(info.in_game);
        assert!(option_modified(&s, "fov", Some(fov)));

        // Editing in WADlock again becomes the newest write and wins.
        assert!(set_option_value(&mut s, "fov", "130"));
        let info = profile_value_info(&s, "fov", Some(fov), None).unwrap();
        assert_eq!(info.value, "130");
        assert!(!info.in_game);
        assert!(s.sync.setting_written_at["fov"] > s.sync.config_mtime.unwrap());
        assert_eq!(
            s.sync.game_values_at_setting.get("fov"),
            Some(&Some("120".to_string()))
        );

        // Reset clears the explicit override, saved game section and tracking.
        assert!(reset_option(&mut s, "fov"));
        assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
        assert!(!s.sync.setting_written_at.contains_key("fov"));
        assert!(!s.sync.game_values_at_setting.contains_key("fov"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("fov="));
    }

    #[test]
    fn quick_badge_is_profile_only() {
        let global = global_scope();
        let profile = scope(None);
        for cvar in [
            "vid_fullscreen",
            "m_sensitivity_x",
            "m_sensitivity_y",
            "fov",
        ] {
            assert!(!shows_quick_badge(&global, cvar), "global row {cvar}");
        }
        assert!(shows_quick_badge(&profile, "vid_fullscreen"));
        assert!(shows_quick_badge(&profile, "m_sensitivity_x"));
        assert!(shows_quick_badge(&profile, "m_sensitivity_y"));
        assert!(!shows_quick_badge(&profile, "fov"));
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
    fn quick_fields_are_shared_with_the_browser() {
        let mut s = global_scope();
        assert!(!row_modified(
            &s.edit,
            "vid_fullscreen",
            Some(ManagedField::Fullscreen)
        ));
        assert!(set_option_value(&mut s, "vid_fullscreen", "true"));
        assert_eq!(s.edit.fullscreen, Some(true));
        assert_eq!(
            current_value(&s.edit, "vid_fullscreen", Some(ManagedField::Fullscreen)).as_deref(),
            Some("true")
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
        assert!(set_option_value(&mut g, "crosshair", "1"));
        assert_eq!(g.edit.crosshair, Some(true));
        assert!(reset_option(&mut g, "crosshair"));
        assert_eq!(g.edit.crosshair, None);
    }

    #[test]
    fn wad_config_value_is_used_as_reset_baseline() {
        let mut s = global_scope();
        s.wad_cvars.push(WadCvar {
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
            ini: IniValues::default(),
            game_prefix: None,
            global_ini: IniValues::default(),
            can_clear_saved_config: false,
            sync: ProfileSync::default(),
            wad_cvars: Vec::new(),
            mod_options: Vec::new(),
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
    fn mod_in_game_saved_value_is_profile_value_over_mod_default() {
        let mut s = mod_scope(None);
        s.game_prefix = Some("doom".into());
        s.ini = IniValues::parse("[Doom.Player.Mod]\npb_cool=5\n");
        let def = ModOptionDef {
            kind: OptionKind::Number,
            default: "1".to_string(),
            ..mod_def("pb_cool", None)
        };
        assert_eq!(mod_option_baseline_raw(&s, &def), "1");
        assert_eq!(baseline_label(&s, mod_baseline_info(&s, &def).1), "Default");
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "5");
        assert!(info.in_game);
        assert!(mod_option_modified(&s, &def));
        assert!(set_mod_option_value(&mut s, &def, "7"));
        assert_eq!(
            s.edit.overrides.get("pb_cool").map(String::as_str),
            Some("7")
        );
        assert!(set_mod_option_value(&mut s, &def, "5"));
        assert!(!s.edit.overrides.contains_key("pb_cool"));
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "5");
        assert!(info.in_game);
    }

    #[test]
    fn resetting_mod_option_clears_saved_in_game_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.ini");
        std::fs::write(&path, "[Doom.Player.Mod]\npb_cool=5\nother=1\n").unwrap();
        let mut s = mod_scope(None);
        s.game_prefix = Some("doom".into());
        s.config_path = path.clone();
        s.can_clear_saved_config = true;
        s.ini = IniValues::parse("[Doom.Player.Mod]\npb_cool=5\nother=1\n");
        s.wad_cvars = catalog::wad_section_cvars(&s.ini, "doom");
        let def = ModOptionDef {
            kind: OptionKind::Number,
            default: "1".to_string(),
            ..mod_def("pb_cool", None)
        };
        assert!(set_mod_option_value(&mut s, &def, "7"));
        assert!(reset_mod_option(&mut s, &def));
        assert!(mod_profile_value_info(&s, &def).is_none());
        assert_eq!(mod_option_baseline_raw(&s, &def), "1");
        let text = std::fs::read_to_string(&path).unwrap();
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
    fn mod_baseline_labels_keep_global_and_default_not_saved_game_values() {
        let mut s = mod_scope(None);
        s.game_prefix = Some("doom".into());
        let mut def = mod_def("pb_cool", None);
        def.default = "7".to_string();
        let (raw, source) = mod_baseline_info(&s, &def);
        assert_eq!(raw, "7");
        assert_eq!(baseline_label(&s, source), "Default");
        s.ini = IniValues::parse("[Doom.Player.Mod]\npb_cool=9\n");
        // The saved value is a profile in-game value, not a baseline.
        let (raw, source) = mod_baseline_info(&s, &def);
        assert_eq!(raw, "7");
        assert_eq!(baseline_label(&s, source), "Default");
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "9");
        assert!(info.in_game);
        let mut global = GameSettings::default();
        global.overrides.insert("pb_cool".into(), "5".into());
        s.inherit_global = true;
        s.global = Some(global);
        let (raw, source) = mod_baseline_info(&s, &def);
        assert_eq!(raw, "5");
        assert_eq!(baseline_label(&s, source), "Global");
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "9");
        assert!(info.in_game);
    }

    #[test]
    fn mod_last_writer_wins_between_profile_setting_and_in_game_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.ini");
        std::fs::write(&path, "[Doom.Player.Mod]\npb_cool=5\n").unwrap();
        let mut s = mod_scope(None);
        s.game_prefix = Some("doom".into());
        s.config_path = path.clone();
        s.can_clear_saved_config = true;
        s.ini = IniValues::parse("[Doom.Player.Mod]\npb_cool=5\n");
        s.wad_cvars = catalog::wad_section_cvars(&s.ini, "doom");
        s.sync.owner = true;
        s.sync.config_mtime = util::file_mtime_nanos(&path);
        let def = ModOptionDef {
            kind: OptionKind::Number,
            default: "1".to_string(),
            ..mod_def("pb_cool", None)
        };
        assert!(set_mod_option_value(&mut s, &def, "7"));
        let written = *s.sync.setting_written_at.get("pb_cool").unwrap();
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "7");
        assert!(!info.in_game);
        // Game saved a newer in-game value -> wins over the explicit setting.
        s.ini = IniValues::parse("[Doom.Player.Mod]\npb_cool=9\n");
        s.sync.config_mtime = Some(written + 100_000_000);
        s.sync.last_launch_at = written + 50_000_000;
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "9");
        assert!(info.in_game);
        // WADlock edit again overrules the game value and updates tracking.
        assert!(set_mod_option_value(&mut s, &def, "11"));
        let info = mod_profile_value_info(&s, &def).unwrap();
        assert_eq!(info.value, "11");
        assert!(!info.in_game);
        assert!(s.sync.setting_written_at["pb_cool"] > s.sync.config_mtime.unwrap());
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
