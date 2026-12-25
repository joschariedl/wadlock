//! Mods library: reusable shared metadata and SHA-256 hashes for known mod
//! files, with per-profile usage, changed-on-disk detection, background
//! rehashing and non-destructive "forget" removal from the cache.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Label, Layout, RichText, Sense, Stroke, Ui, Vec2,
    vec2,
};

use wadlock_core::library;
use wadlock_core::model::{ModEntry, ModKind};
use wadlock_core::util;

use crate::app::{ModalState, WadlockApp, page_scroll};
use crate::theme::{self, *};
use crate::widgets::{self, Btn, Icon, IconBtn, card_frame, h1, paint_icon, pill, pretty_path};

fn kind_color(kind: ModKind) -> Color32 {
    match kind {
        ModKind::Wad => HIGHLIGHT,
        ModKind::Archive => ACCENT_HOVER,
        ModKind::Pk7 => INFO,
        ModKind::Dehacked => WARNING,
        ModKind::Other => TEXT_FAINT,
    }
}

fn mod_matches_search(entry: &ModEntry, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    entry.display_name().to_lowercase().contains(query)
        || entry.path.to_string_lossy().to_lowercase().contains(query)
        || entry.kind.label().to_lowercase().contains(query)
        || entry.note.to_lowercase().contains(query)
        || entry
            .sha256
            .as_deref()
            .is_some_and(|hash| hash.to_lowercase().starts_with(query))
}

impl WadlockApp {
    pub(crate) fn mods_view(&mut self, ui: &mut Ui) {
        page_scroll(ui, "mods-scroll", |ui| {
            let mut entries = self.state.mod_library.clone();
            entries.sort_by(|a, b| {
                a.display_name()
                    .to_lowercase()
                    .cmp(&b.display_name().to_lowercase())
                    .then_with(|| a.path.cmp(&b.path))
            });
            let used_total = entries
                .iter()
                .filter(|entry| {
                    self.state
                        .profiles
                        .iter()
                        .any(|profile| profile.mods.iter().any(|m| m.path == entry.path))
                })
                .count();
            let changed_total = entries
                .iter()
                .filter(|entry| entry.path.is_file() && library::library_entry_needs_refresh(entry))
                .count();
            let total_bytes: u64 = entries.iter().map(|entry| entry.size).sum();

            let mut add_clicked = false;
            let mut refresh_clicked = false;
            let mut clear_search = false;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    h1(ui, "Mods library");
                    ui.add_space(-2.0);
                    let mut parts = vec![
                        format!(
                            "{} mod{}",
                            entries.len(),
                            if entries.len() == 1 { "" } else { "s" }
                        ),
                        format!("{used_total} in profiles"),
                        util::human_size(total_bytes),
                    ];
                    if changed_total > 0 {
                        parts.push(format!("{changed_total} changed on disk"));
                    }
                    ui.label(
                        RichText::new(parts.join("  ·  "))
                            .font(theme::body(13.0))
                            .color(TEXT_FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Btn::primary("Add mods…")
                                .icon(Icon::Plus)
                                .height(38.0)
                                .width(150.0),
                        )
                        .on_hover_text(
                            "Register mod files in the shared library without adding them to a profile",
                        )
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    ui.add_space(4.0);
                    if changed_total > 0
                        && ui
                            .add(
                                Btn::new(format!("Refresh changed ({changed_total})"))
                                    .icon(Icon::Refresh)
                                    .height(38.0),
                            )
                            .on_hover_text(
                                "Rehash changed or never-hashed mod files in the library and update profiles that use them",
                            )
                            .clicked()
                    {
                        refresh_clicked = true;
                    }
                    if changed_total > 0 {
                        ui.add_space(4.0);
                    }
                    let search_id = egui::Id::unique("wadlock-mods-search");
                    let focused = ui.memory(|memory| memory.has_focus(search_id));
                    let field_w = if self.ui.mods_search.is_empty() {
                        210.0
                    } else {
                        241.0
                    };
                    egui::Frame::new()
                        .fill(if focused { alpha(ACCENT, 18) } else { INPUT })
                        .stroke(Stroke::new(
                            if focused { 1.5 } else { 1.0 },
                            if focused { ACCENT } else { BORDER },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(field_w);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 7.0;
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                                paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                                let response = ui.add(
                                    egui::TextEdit::singleline(&mut self.ui.mods_search)
                                        .id(search_id)
                                        .frame(egui::Frame::NONE)
                                        .align(Align2::LEFT_CENTER)
                                        .hint_text(RichText::new("Search mods").color(TEXT_FAINT))
                                        .font(theme::body(14.0))
                                        .desired_width(field_w - 42.0)
                                        .margin(egui::Margin::symmetric(2, 0)),
                                );
                                if response.has_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                                {
                                    clear_search = true;
                                }
                                if !self.ui.mods_search.is_empty()
                                    && ui
                                        .add(
                                            IconBtn::ghost(Icon::Close)
                                                .size(24.0)
                                                .icon_scale(0.38),
                                        )
                                        .on_hover_text("Clear search (Esc)")
                                        .clicked()
                                {
                                    clear_search = true;
                                }
                            });
                        });
                });
            });
            if clear_search {
                self.ui.mods_search.clear();
            }
            if add_clicked {
                self.add_library_mods_dialog();
            }
            if refresh_clicked {
                self.start_library_refresh(None);
            }
            ui.add_space(14.0);

            if entries.is_empty() {
                self.mods_empty_card(ui);
                return;
            }

            let query = self.ui.mods_search.trim().to_lowercase();
            let filtering = !query.is_empty();
            let visible: Vec<ModEntry> = entries
                .into_iter()
                .filter(|entry| mod_matches_search(entry, &query))
                .collect();
            if filtering {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} match{} for \u{201c}{}\u{201d}",
                            visible.len(),
                            if visible.len() == 1 { "" } else { "es" },
                            self.ui.mods_search.trim()
                        ))
                        .font(theme::medium(12.5))
                        .color(TEXT_FAINT),
                    );
                    if ui.add(Btn::ghost("Clear search").small()).clicked() {
                        self.ui.mods_search.clear();
                    }
                });
                ui.add_space(8.0);
            }
            if visible.is_empty() {
                widgets::inset_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                        paint_icon(ui.painter(), rect, Icon::Search, TEXT_FAINT);
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "No mods in the library match this search. Try a filename, path, format or SHA-256 prefix.",
                                )
                                .font(theme::body(13.5))
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                    });
                });
                return;
            }

            for entry in visible {
                self.mods_row(ui, &entry);
                ui.add_space(8.0);
            }
        });
    }

    fn mods_row(&mut self, ui: &mut Ui, entry: &ModEntry) {
        let missing = !entry.path.is_file();
        let changed = !missing && library::library_entry_needs_refresh(entry);
        let usage: Vec<(String, bool)> = self
            .state
            .profiles
            .iter()
            .filter_map(|profile| {
                let used = profile.mods.iter().find(|m| m.path == entry.path)?;
                Some((profile.title.clone(), used.enabled))
            })
            .collect();
        let kind_color = kind_color(entry.kind);
        let mut refresh_clicked = false;
        let mut open_clicked = false;
        let mut forget_clicked = false;
        let hash = match entry.sha256.as_deref() {
            Some(hash) if !hash.is_empty() => {
                format!("SHA-256 {}…", util::truncate_chars(hash, 12))
            }
            _ => "No SHA-256 yet".to_string(),
        };
        let mut meta = format!(
            "{}  ·  {}  ·  {}",
            entry.kind.label(),
            util::human_size(entry.size),
            hash
        );
        if !entry.note.trim().is_empty() {
            meta.push_str(&format!("  ·  {}", entry.note.trim()));
        }
        let (usage_line, usage_color) = if usage.is_empty() {
            (
                "Not used in any profile yet — reuse it from a Loadout's mod library picker."
                    .to_string(),
                TEXT_MUTED,
            )
        } else {
            let any_enabled = usage.iter().any(|(_, enabled)| *enabled);
            let names = usage
                .iter()
                .map(|(title, enabled)| {
                    if *enabled {
                        title.clone()
                    } else {
                        format!("{title} (disabled)")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "Used by {} profile{}: {}",
                    usage.len(),
                    if usage.len() == 1 { "" } else { "s" },
                    util::truncate_chars(&names, 110)
                ),
                if any_enabled { TEXT_MUTED } else { TEXT_FAINT },
            )
        };
        let path_line = util::truncate_chars(&pretty_path(&entry.path), 140);

        egui::Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(
                1.0,
                if missing {
                    alpha(DANGER, 90)
                } else if changed {
                    alpha(WARNING, 95)
                } else {
                    BORDER
                },
            ))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title_font = theme::semibold(16.0);
                let meta_font = theme::body(12.5);
                let path_font = theme::mono(11.0);
                let (title_h, body_h, path_h) = ui.ctx().fonts_mut(|fonts| {
                    (
                        fonts.row_height(&title_font).max(21.0),
                        fonts.row_height(&meta_font),
                        fonts.row_height(&path_font),
                    )
                });
                let gap = 3.0;
                let text_h = title_h + body_h * 2.0 + path_h + gap * 3.0;
                let row_h = text_h.max(44.0).max(32.0);
                let row_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    vec2(row_w, row_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(row_w);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let (tile, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
                        ui.painter().rect_filled(
                            tile,
                            CornerRadius::same(11),
                            alpha(kind_color, 24),
                        );
                        paint_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(tile.center(), Vec2::splat(23.0)),
                            Icon::Mods,
                            kind_color,
                        );
                        ui.add_space(4.0);
                        let actions_w = 3.0 * 32.0 + 8.0 * 3.0 + 8.0;
                        let text_w = (ui.available_width() - actions_w).max(180.0);
                        ui.allocate_ui_with_layout(
                            vec2(text_w, text_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(text_w);
                                ui.spacing_mut().item_spacing.y = gap;
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, title_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                        ui.add(
                                            Label::new(
                                                RichText::new(util::truncate_chars(
                                                    &entry.display_name(),
                                                    72,
                                                ))
                                                .font(title_font.clone())
                                                .color(if missing { TEXT_MUTED } else { TEXT }),
                                            )
                                            .truncate(),
                                        );
                                        pill(
                                            ui,
                                            entry.kind.label(),
                                            kind_color,
                                            alpha(kind_color, 24),
                                        );
                                        if missing {
                                            pill(ui, "Missing", DANGER, alpha(DANGER, 28));
                                        } else if changed {
                                            pill(
                                                ui,
                                                "Changed on disk",
                                                WARNING,
                                                alpha(WARNING, 26),
                                            );
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, body_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(meta)
                                                    .font(meta_font.clone())
                                                    .color(TEXT_FAINT),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, body_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(usage_line)
                                                    .font(meta_font.clone())
                                                    .color(usage_color),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    vec2(text_w, path_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(text_w);
                                        ui.add(
                                            Label::new(
                                                RichText::new(path_line)
                                                    .font(path_font.clone())
                                                    .color(alpha(TEXT_FAINT, 205)),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                            },
                        );
                        let can_forget = usage.is_empty();
                        if ui
                            .add_enabled(can_forget, IconBtn::ghost(Icon::Trash).size(32.0))
                            .on_hover_text(if can_forget {
                                "Forget this entry from the Mods library (the file stays on disk)"
                            } else {
                                "Still used by a profile; remove it from that loadout first"
                            })
                            .on_disabled_hover_text(
                                "Still used by a profile; remove it from that loadout first",
                            )
                            .clicked()
                        {
                            forget_clicked = true;
                        }
                        let can_refresh = !missing && library::library_entry_needs_refresh(entry);
                        if ui
                            .add_enabled(can_refresh, IconBtn::ghost(Icon::Refresh).size(32.0))
                            .on_hover_text("Rehash this file now and refresh its metadata")
                            .on_disabled_hover_text(if missing {
                                "The mod file is missing from disk"
                            } else {
                                "Metadata is already up to date"
                            })
                            .clicked()
                        {
                            refresh_clicked = true;
                        }
                        let parent_ok = entry.path.parent().is_some_and(|parent| parent.is_dir());
                        if ui
                            .add_enabled(parent_ok, IconBtn::ghost(Icon::Folder).size(32.0))
                            .on_hover_text("Open containing folder")
                            .on_disabled_hover_text("The containing folder no longer exists")
                            .clicked()
                        {
                            open_clicked = true;
                        }
                    },
                );
            });

        if refresh_clicked {
            self.start_library_refresh(Some(entry.path.clone()));
        }
        if open_clicked && let Some(parent) = entry.path.parent() {
            let parent = parent.to_path_buf();
            self.open_path_or_toast(&parent);
        }
        if forget_clicked {
            self.ui.modal = Some(ModalState::ForgetLibraryMod {
                path: entry.path.clone(),
                name: entry.display_name(),
            });
        }
    }

    fn mods_empty_card(&mut self, ui: &mut Ui) {
        let mut add_clicked = false;
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(26.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                paint_icon(ui.painter(), rect, Icon::Mods, TEXT_FAINT);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No mods in the library yet")
                        .font(theme::semibold(17.0))
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(
                            "The Mods library keeps reusable size, timestamp and SHA-256 metadata for the WAD, PK3/IPK3/PKE/ZIP, PK7 and DeHackEd files you use. Add mods here, drop files or folders onto this page, or add mods from a profile loadout — unchanged files are then reused without hashing them again.",
                        )
                        .font(theme::body(13.5))
                        .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(16.0);
                if ui
                    .add(
                        Btn::primary("Add mods…")
                            .icon(Icon::Plus)
                            .height(38.0)
                            .width(150.0),
                    )
                    .clicked()
                {
                    add_clicked = true;
                }
                ui.add_space(26.0);
            });
        });
        if add_clicked {
            self.add_library_mods_dialog();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn mod_search_matches_name_kind_path_and_hash_prefix() {
        let entry = ModEntry {
            path: PathBuf::from("/tmp/MyCoolMod.pk3"),
            enabled: true,
            kind: ModKind::Archive,
            title: Some("Cool Pack".into()),
            sha256: Some("abcdef0123456789".into()),
            size: 1234,
            file_mtime: None,
            file_ctime: None,
            note: "favourite maps".into(),
        };
        assert!(mod_matches_search(&entry, ""));
        assert!(mod_matches_search(&entry, "cool pack"));
        assert!(mod_matches_search(&entry, "pk3"));
        assert!(mod_matches_search(&entry, "mycoolmod"));
        assert!(mod_matches_search(&entry, "abcdef"));
        assert!(mod_matches_search(&entry, "favourite"));
        assert!(!mod_matches_search(&entry, "herpq"));
    }
}
