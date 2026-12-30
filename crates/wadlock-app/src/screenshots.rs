//! Deterministic starting routes used by the documentation screenshot
//! automation. `wadlock --screenshot <name>` opens one of these scenes so a
//! headless compositor can capture the website screenshots after a release.

use std::cell::Cell;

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
    /// Independent options-content scroll offset in logical pixels.
    pub options_scroll_y: Option<f32>,
    /// Expand every Map Pack in the Map Library so file cards are visible.
    pub expand_map_packs: bool,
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
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "02-profile-overview",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("loadout"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "03-profile-load-order",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("loadout"),
        category: None,
        scope: None,
        scroll_y: Some(800.0),
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "04-profile-artwork",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("artwork"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "05-profile-keymap",
        view: "profile",
        profile: Some("Ashes 2063"),
        tab: Some("keymap"),
        category: None,
        scope: None,
        scroll_y: Some(0.0),
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "06-mod-library",
        view: "mods",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "07-map-library",
        view: "maps",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "08-map-library-files",
        view: "maps",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        options_scroll_y: None,
        expand_map_packs: true,
    },
    ScreenshotScene {
        name: "09-options-video",
        view: "options",
        profile: None,
        tab: None,
        category: Some("video"),
        scope: Some("global"),
        scroll_y: None,
        options_scroll_y: Some(0.0),
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "10-mod-options",
        view: "options",
        profile: None,
        tab: None,
        category: Some("mods"),
        scope: Some("Project Brutality"),
        scroll_y: None,
        options_scroll_y: Some(0.0),
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "11-settings",
        view: "settings",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        options_scroll_y: None,
        expand_map_packs: false,
    },
    ScreenshotScene {
        name: "12-engine-iwads",
        view: "engine",
        profile: None,
        tab: None,
        category: None,
        scope: None,
        scroll_y: None,
        options_scroll_y: None,
        expand_map_packs: false,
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
}
