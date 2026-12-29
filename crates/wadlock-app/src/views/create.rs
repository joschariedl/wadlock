//! "New profile" screen and the shared profile-creation form used both here
//! and in the last onboarding step.

use eframe::egui::{
    self, Align, ComboBox, CornerRadius, Label, Layout, RichText, Stroke, TextEdit, Ui, Vec2, vec2,
};
use wadlock_core::library;
use wadlock_core::model::{Iwad, ModEntry, ModKind};
use wadlock_core::util;

use crate::app::{View, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{self, Btn, BtnKind, Icon, IconBtn, callout, card_frame, h1};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormOutcome {
    Idle,
    Back,
}

impl WadlockApp {
    pub(crate) fn create_view(&mut self, ui: &mut Ui) {
        self.handle_create_draft();
        page_scroll(ui, "create-scroll", |ui| {
            let col_w = ui.available_width().min(860.0);
            let pad = ((ui.available_width() - col_w) / 2.0).max(0.0);
            ui.horizontal_top(|ui| {
                ui.add_space(pad);
                ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(col_w);
                    ui.horizontal(|ui| {
                        if ui
                            .add(Btn::ghost("Library").icon(Icon::ArrowLeft).small().height(31.0))
                            .clicked()
                        {
                            self.go(View::Library);
                        }
                    });
                    ui.add_space(8.0);
                    h1(ui, "New profile");
                    ui.add_space(2.0);
                    ui.add(
                        Label::new(
                            RichText::new(
                                "Start with a game IWAD, add optional mods, then name the profile. It gets its own settings and saves.",
                            )
                            .font(theme::body(14.0))
                            .color(TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(14.0);
                    self.create_bundle_card(ui);
                    ui.add_space(14.0);
                    if self.state.iwads.is_empty() {
                        self.create_needs_iwad(ui);
                    } else {
                        match self.profile_form(ui, false) {
                            FormOutcome::Back => self.go(View::Library),
                            FormOutcome::Idle => {}
                        }
                    }
                });
            });
        });
    }

    fn create_bundle_card(&mut self, ui: &mut Ui) {
        let loaded = self.ui.create.bundle.as_ref().map(|bundle| {
            if bundle.source_title.trim().is_empty() {
                "profile bundle".to_string()
            } else {
                format!(
                    "\u{201c}{}\u{201d}",
                    util::truncate_chars(bundle.source_title.trim(), 48)
                )
            }
        });
        let mut load_clicked = false;
        let mut remove_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 200.0).max(220.0);
                ui.allocate_ui_with_layout(
                    vec2(width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        ui.label(
                            RichText::new(if loaded.is_some() {
                                "Profile bundle loaded"
                            } else {
                                "Have a profile bundle?"
                            })
                            .font(theme::semibold(15.5))
                            .color(TEXT),
                        );
                        ui.add(
                            Label::new(
                                RichText::new(if let Some(name) = &loaded {
                                    format!(
                                        "{name} is loaded. Its UZDoom options, overrides, keymaps, launch options, tags, shortcut preference and ordered loadout list will be applied when the profile is created. Matching game IWAD and mod files were prefilled below; bundle files themselves are not included, so missing files stay listed for relinking. Saves and artwork are not included."
                                    )
                                } else {
                                    "Bringing a profile from another library? Load an exported bundle to prefill UZDoom options, keymaps, launch options, tags, shortcut preference and the ordered loadout list (game IWAD + mods). WADlock matches local files by path or hash; actual game/mod files, saves and artwork are not included."
                                        .to_string()
                                })
                                .font(theme::body(12.2))
                                .color(TEXT_FAINT),
                            )
                            .wrap(),
                        );
                        for warning in &self.ui.create.bundle_warnings {
                            ui.add_space(4.0);
                            ui.add(
                                Label::new(
                                    RichText::new(warning)
                                        .font(theme::body(12.0))
                                        .color(WARNING),
                                )
                                .wrap(),
                            );
                        }
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::new(if loaded.is_some() {
                                "Replace bundle…"
                            } else {
                                "Load bundle…"
                            })
                            .icon(Icon::Restore)
                            .small()
                            .height(32.0),
                        )
                        .clicked()
                    {
                        load_clicked = true;
                    }
                    if loaded.is_some()
                        && ui
                            .add(Btn::ghost("Remove").small().height(32.0))
                            .on_hover_text("Do not apply this bundle to the new profile")
                            .clicked()
                    {
                        remove_clicked = true;
                    }
                });
            });
        });
        if load_clicked {
            self.start_new_profile_from_bundle_dialog();
        }
        if remove_clicked {
            self.ui.create.bundle = None;
        }
    }

    fn create_needs_iwad(&mut self, ui: &mut Ui) {
        let mut open_engine = false;
        let mut import = false;
        let mut back = false;
        card_frame().show(ui, |ui| {
            ui.set_max_width(620.0);
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), egui::Sense::hover());
                widgets::paint_icon(ui.painter(), rect, Icon::Download, ACCENT);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("A profile needs a game IWAD first")
                        .font(theme::display(25.0))
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "Install Freedoom (free and open source) or import a game IWAD you already own, such as doom.wad, doom2.wad, heretic.wad or hexen.wad. You'll find Freedoom in Engine & IWADs.",
                        )
                        .font(theme::body(13.5))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(Btn::primary("Open Engine & IWADs").icon(Icon::Download))
                        .clicked()
                    {
                        open_engine = true;
                    }
                    if ui
                        .add(Btn::new("Import an IWAD…").icon(Icon::Folder))
                        .clicked()
                    {
                        import = true;
                    }
                });
                ui.add_space(6.0);
                if ui.add(Btn::ghost("Back to Library").small()).clicked() {
                    back = true;
                }
                ui.add_space(20.0);
            });
        });
        if open_engine {
            self.go(View::Engine);
        }
        if import {
            self.import_iwads_dialog(false);
        }
        if back {
            self.go(View::Library);
        }
    }

    /// The profile form. Returns `Back` when the user pressed the back/cancel
    /// button (the caller decides where that goes).
    pub(crate) fn profile_form(&mut self, ui: &mut Ui, onboarding: bool) -> FormOutcome {
        let mut outcome = FormOutcome::Idle;
        let mut add_mods = false;
        let mut remove_mod_index: Option<usize> = None;
        let mut clear_mods = false;
        let mut back_clicked = false;
        let mut create_clicked = false;

        let iwads: Vec<Iwad> = self.state.iwads.clone();

        card_frame().show(ui, |ui| {
            let card_w = ui.available_width().min(820.0);
            ui.set_width(card_w);

            // ── Identity ────────────────────────────────────────────────
            ui.label(RichText::new("Identity").font(theme::display(21.0)).color(TEXT));
            ui.add_space(1.0);
            ui.label(
                RichText::new("Shown on library cards, the Spotlight and shortcut icons.")
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new("TITLE")
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            let title_resp = ui.add(
                TextEdit::singleline(&mut self.ui.create.title)
                .align(egui::Align2::LEFT_CENTER)
                    .char_limit(80)
                    .hint_text("e.g. Freedoom: Phase 2 with maps")
                    .font(theme::body(14.5))
                    .margin(egui::Margin::symmetric(10, 8))
                    .desired_width(ui.available_width()),
            );
            if title_resp.changed() {
                self.ui.create.error = None;
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("DESCRIPTION")
                    .font(theme::semibold(11.0))
                    .color(TEXT_FAINT),
            );
            ui.add_space(2.0);
            let desc_resp = ui.add(
                TextEdit::multiline(&mut self.ui.create.description)
                    .char_limit(600)
                    .desired_rows(3)
                    .hint_text("A short description for this profile and what makes it fun")
                    .font(theme::body(14.0))
                    .margin(egui::Margin::symmetric(10, 8))
                    .desired_width(ui.available_width()),
            );
            if desc_resp.changed() {
                self.ui.create.error = None;
            }

            ui.add_space(14.0);
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().rect_filled(line, 0, alpha(BORDER, 170));
            ui.add_space(12.0);

            // ── Game IWAD ────────────────────────────────────────────────
            ui.label(RichText::new("Game IWAD").font(theme::display(21.0)).color(TEXT));
            ui.add_space(1.0);
            ui.label(
                RichText::new("The core game IWAD this profile starts from.")
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(8.0);

            let current = self
                .ui
                .create
                .iwad_id
                .as_deref()
                .and_then(|id| iwads.iter().find(|w| w.id == id));
            let selected_text = match current {
                Some(w) => format!("{}  ·  {}", w.name, w.game.short()),
                None => "Select a game IWAD".to_owned(),
            };
            let previous_id = self.ui.create.iwad_id.clone();
            ComboBox::from_id_salt("create-iwad")
                .selected_text(
                    RichText::new(selected_text)
                        .font(theme::medium(14.0))
                        .color(if current.is_some() { TEXT } else { WARNING }),
                )
                .width(ui.available_width().min(430.0))
                .show_ui(ui, |ui| {
                    for w in &iwads {
                        let selected = self.ui.create.iwad_id.as_deref() == Some(w.id.as_str());
                        let label = format!("{}  ·  {}", w.name, w.game.short());
                        if ui
                            .selectable_label(selected, RichText::new(label).font(theme::body(14.0)))
                            .clicked()
                            && !selected
                        {
                            self.ui.create.iwad_id = Some(w.id.clone());
                            // Friendly automatic titles/descriptions while the user has not customised them.
                            let old_name = previous_id
                                .as_deref()
                                .and_then(|id| iwads.iter().find(|x| x.id == id))
                                .map(|x| x.name.clone());
                            if self.ui.create.title.trim().is_empty()
                                || old_name.as_deref() == Some(self.ui.create.title.trim())
                            {
                                self.ui.create.title = w.name.clone();
                            }
                            let old_desc = old_name
                                .as_deref()
                                .map(|n| format!("{n} running on UZDoom."));
                            if self.ui.create.description.trim().is_empty()
                                || old_desc.as_deref() == Some(self.ui.create.description.trim())
                            {
                                self.ui.create.description = format!("{} running on UZDoom.", w.name);
                            }
                            self.ui.create.error = None;
                        }
                    }
                });
            if let Some(w) = current {
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(util::truncate_chars(&widgets::pretty_path(&w.path), 84))
                            .font(theme::mono(11.5))
                            .color(TEXT_FAINT),
                    )
                    .truncate(),
                );
            }

            ui.add_space(14.0);
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().rect_filled(line, 0, alpha(BORDER, 170));
            ui.add_space(12.0);

            // ── Mods ────────────────────────────────────────────────────
            ui.horizontal(|ui| {
                ui.label(RichText::new("Mods").font(theme::display(21.0)).color(TEXT));
                ui.label(
                    RichText::new("optional")
                        .font(theme::medium(12.5))
                        .color(TEXT_FAINT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(Btn::new("Add mods…").icon(Icon::Plus).small().height(30.0))
                        .clicked()
                    {
                        add_mods = true;
                    }
                    if !self.ui.create.mods.is_empty()
                        && ui.add(Btn::ghost("Clear").small().height(30.0)).clicked()
                    {
                        clear_mods = true;
                    }
                });
            });
            ui.add_space(1.0);
            ui.label(
                RichText::new("They load in the order listed. Reorder, disable or add more later in the Loadout tab.")
                    .font(theme::body(12.5))
                    .color(TEXT_FAINT),
            );
            ui.add_space(8.0);
            if self.ui.create.mods.is_empty() {
                ui.label(
                    RichText::new("None yet — the game IWAD on its own is a complete profile.")
                        .font(theme::body(13.0))
                        .color(TEXT_FAINT),
                );
            } else {
                for (index, entry) in self.ui.create.mods.iter().enumerate() {
                    let missing = !entry.path.is_file();
                    let name = entry.display_name();
                    let state_label = if missing {
                        ("Missing", WARNING)
                    } else if entry.enabled {
                        (entry.kind.label(), TEXT_FAINT)
                    } else {
                        ("Disabled", TEXT_FAINT)
                    };
                    egui::Frame::new()
                        .fill(INPUT)
                        .stroke(Stroke::new(
                            1.0,
                            if missing {
                                alpha(WARNING, 120)
                            } else {
                                BORDER
                            },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (icon_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                                widgets::paint_icon(ui.painter(), icon_rect, Icon::Library, TEXT_MUTED);
                                let name_resp = ui.add(
                                    Label::new(
                                        RichText::new(name)
                                            .font(theme::medium(14.0))
                                            .color(if missing { WARNING } else { TEXT }),
                                    )
                                    .truncate(),
                                );
                                let _ = name_resp.on_hover_text(entry.path.display().to_string());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(IconBtn::ghost(Icon::Trash).size(28.0).label("Remove from this profile"))
                                        .on_hover_text("Remove from this profile")
                                        .clicked()
                                    {
                                        remove_mod_index = Some(index);
                                    }
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(state_label.0)
                                            .font(theme::semibold(11.0))
                                            .color(state_label.1),
                                    );
                                });
                            });
                        });
                    ui.add_space(5.0);
                }
            }
            ui.add_space(8.0);

            // Error + actions.
            if let Some(error) = self.ui.create.error.clone() {
                callout(
                    ui,
                    DANGER,
                    Icon::Warning,
                    "Couldn't create the profile",
                    &error,
                );
                ui.add_space(10.0);
            }

            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().rect_filled(line, 0, alpha(BORDER, 170));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let note = if onboarding {
                    "Banner and icon are generated automatically from the WAD art."
                } else {
                    "Banner and icon are generated automatically — change them in the Artwork tab."
                };
                ui.add(
                    Label::new(
                        RichText::new(note)
                            .font(theme::body(12.5))
                            .color(TEXT_FAINT),
                    )
                    .wrap(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::primary("Create profile")
                                .icon(Icon::Check)
                                .height(40.0)
                                .width(170.0),
                        )
                        .on_hover_text("Create the profile (Ctrl+Enter)")
                        .clicked()
                    {
                        create_clicked = true;
                    }
                    ui.add_space(4.0);
                    if ui
                        .add(
                            Btn::new(if onboarding { "Back" } else { "Cancel" })
                                .icon(Icon::ArrowLeft)
                                .height(40.0)
                                .width(104.0)
                                .kind(BtnKind::Secondary),
                        )
                        .clicked()
                    {
                        back_clicked = true;
                    }
                });
            });
            if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter)) {
                create_clicked = true;
            }
        });

        if clear_mods {
            self.ui.create.mods.clear();
            self.ui.create.error = None;
        }
        if let Some(index) = remove_mod_index
            && index < self.ui.create.mods.len()
        {
            self.ui.create.mods.remove(index);
            self.ui.create.error = None;
        }
        if add_mods {
            self.create_add_mods_dialog();
        }
        if create_clicked {
            self.submit_create();
        }
        if back_clicked {
            outcome = FormOutcome::Back;
        }
        ui.add_space(8.0);
        outcome
    }

    fn create_add_mods_dialog(&mut self) {
        self.start_dialog(|| {
            let files = rfd::FileDialog::new()
                .set_title("Choose mods for the new profile")
                .add_filter(
                    "Doom mods (WAD, PK3, PK7, DEH, BEX)",
                    &["wad", "pk3", "ipk3", "pke", "zip", "pk7", "deh", "bex"],
                )
                .pick_files();
            move |app: &mut WadlockApp| {
                let Some(files) = files else {
                    return;
                };
                let mut appended = false;
                for file in files {
                    let canonical = std::fs::canonicalize(&file).unwrap_or(file);
                    if app
                        .ui
                        .create
                        .mods
                        .iter()
                        .any(|entry| entry.path == canonical)
                    {
                        continue;
                    }
                    let entry = library::reusable_library_entry(&app.state, &canonical)
                        .unwrap_or_else(|| ModEntry {
                            path: canonical.clone(),
                            enabled: true,
                            kind: ModKind::from_path(&canonical),
                            ..Default::default()
                        });
                    app.ui.create.mods.push(entry);
                    appended = true;
                }
                if appended {
                    app.ui.create.error = None;
                }
            }
        });
    }
}
