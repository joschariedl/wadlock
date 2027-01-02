//! Deterministic starting routes used by the documentation screenshot
//! automation. `wadlock --screenshot <name>` opens one of these scenes so a
//! headless compositor can capture the website screenshots after a release.

use std::cell::Cell;

/// A UI element a screenshot scene should scroll into view, so captures stay
/// correct when the surrounding layout or content height changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollAnchor {
    LoadOrderCard,
}

/// One documented screenshot scene.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenshotScene {
    /// File stem used by `tools/capture_screenshots.sh` (for example `01-library`).
    pub name: &'static str,
    /// `library`, `engine`, `mods`, `maps`, `options`, `settings` or `profile`.
    pub view: &'static str,
    /// Profile title (or id) for `profile` views and scoped options.
    pub profile: Option<&'static str>,
    /// Detail tab name for profile views.
    pub tab: Option<&'static str>,
    /// Options category id.
    pub category: Option<&'static str>,
    /// Options scope: `global` or a profile title/id.
    pub scope: Option<&'static str>,
    /// Page scroll offset in logical pixels.
    pub scroll_y: Option<f32>,
    /// Named card/section to scroll into view instead of a fixed pixel offset.
    pub scroll_anchor: Option<ScrollAnchor>,
    /// Independent options-content scroll offset in logical pixels.
    pub options_scroll_y: Option<f32>,
    /// Expand every Map Pack in the Map Library so file cards are visible.
    pub expand_map_packs: bool,
    /// Display name of one Map Pack to expand in the Map Library.
    pub expand_map_pack: Option<&'static str>,
    /// Display name or id of one Map playlist to expand as a read-only map list.
    pub expand_map_playlist: Option<&'static str>,
    /// Display name of one Mod Pack to expand in the Mod Library.
    pub expand_mod_pack: Option<&'static str>,
}

/// The twelve website screenshot scenes, in filename order.
pub(crate) const SCENES: &[ScreenshotScene] = &[
    ScreenshotScene {
        name: "01-library",
        view: "library",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "02-profile-overview",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("loadout"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "03-profile-load-order",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("loadout"),
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: Some(ScrollAnchor::LoadOrderCard),
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "04-profile-artwork",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("artwork"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "05-profile-keymap",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("keymap"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "06-mod-library",
        view: "mods",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: Some("Ashes Collection"),
    },
    ScreenshotScene {
        name: "07-map-library",
        view: "maps",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: Some("Classic Maps"),
        expand_map_playlist: Some("Afterglow Sampler"),
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "08-map-library-files",
        view: "maps",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: Some("Ashes Campaign"),
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "09-options-video",
        view: "options",
        profile: None,
        tab: None,
        category: Some("video"),
        scope: Some("global"),
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: Some(0.0),
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "10-mod-options",
        view: "options",
        profile: None,
        tab: None,
        category: Some("mods"),
        scope: Some("Project Brutality"),
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: Some(0.0),
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "11-settings",
        view: "settings",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
    ScreenshotScene {
        name: "12-engine-iwads",
        view: "engine",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        scroll_anchor: None,
        options_scroll_y: None,
        expand_map_packs: false,
        expand_map_pack: None,
        expand_map_playlist: None,
        expand_mod_pack: None,
    },
];

thread_local! {
    static ACTIVE_SCENE: Cell<Option<&'static ScreenshotScene>> = const { Cell::new(None) };
}

pub(crate) fn find(name: &str) -> Option<&'static ScreenshotScene> {
    SCENES.iter().find(|scene| scene.name == name)
}

pub(crate) fn activate(scene: Option<&'static ScreenshotScene>) {
    ACTIVE_SCENE.with(|slot| slot.set(scene));
}

pub(crate) fn page_scroll_y() -> Option<f32> {
    ACTIVE_SCENE.with(|slot| slot.get().and_then(|scene| scene.scroll_y))
}

pub(crate) fn scroll_anchor() -> Option<ScrollAnchor> {
    ACTIVE_SCENE.with(|slot| slot.get().and_then(|scene| scene.scroll_anchor))
}

pub(crate) fn options_scroll_y() -> Option<f32> {
    ACTIVE_SCENE.with(|slot| slot.get().and_then(|scene| scene.options_scroll_y))
}

pub(crate) fn scene_names() -> String {
    SCENES
        .iter()
        .map(|scene| scene.name)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn screenshot_scenes_cover_the_documented_set() {
        assert_eq!(SCENES.len(), 12);
        let names: HashSet<_> = SCENES.iter().map(|scene| scene.name).collect();
        assert_eq!(names.len(), SCENES.len());
        assert!(find("01-library").is_some());
        assert!(find("10-mod-options").is_some());
        assert!(find("missing").is_none());
        assert!(scene_names().contains("12-engine-iwads"));
    }

    #[test]
    fn profile_load_order_scene_uses_a_scroll_anchor_not_a_stale_offset() {
        let scene = find("03-profile-load-order").unwrap();
        assert_eq!(scene.scroll_anchor, Some(ScrollAnchor::LoadOrderCard));
        assert_eq!(scene.scroll_y, None);
    }

    #[test]
    fn mod_library_scene_expands_a_sample_mod_pack() {
        let scene = find("06-mod-library").unwrap();
        assert_eq!(scene.expand_mod_pack, Some("Ashes Collection"));
    }

    #[test]
    fn map_library_scene_expands_a_sample_playlist_and_pack() {
        let scene = find("07-map-library").unwrap();
        assert_eq!(scene.expand_map_playlist, Some("Afterglow Sampler"));
        assert_eq!(scene.expand_map_pack, Some("Classic Maps"));
        assert!(!scene.expand_map_packs);
    }
}
