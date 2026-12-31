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
        validation_errors: Arc::new(Vec::new()),
        derived: OptionsDerivedCache::default(),
        pending_toast: None,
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
        validation_errors: Arc::new(Vec::new()),
        derived: OptionsDerivedCache::default(),
        pending_toast: None,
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

    assert!(set_option_value(&mut s, "vid_adapter", "2"));
    assert_eq!(s.edit.video_adapter, Some(2));
    assert!(
        profile_value_info(
            &s,
            "vid_adapter",
            catalog::catalog().option("vid_adapter"),
            Some(ManagedField::VideoAdapter),
        )
        .is_some()
    );
    assert!(!set_option_value(&mut s, "vid_adapter", "not-a-number"));
    assert_eq!(s.edit.video_adapter, Some(2));
    assert!(reset_option(&mut s, "vid_adapter"));
    assert_eq!(s.edit.video_adapter, None);
}

#[test]
fn resolution_is_edited_as_a_valid_pair() {
    let global = GameSettings {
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

    // With no explicit values yet, editing one dimension must keep the other
    // at its displayed engine baseline (640x480), not jump to a detected
    // display size or arbitrary fallback.
    let mut fresh = scope(None);
    assert!(set_option_value(&mut fresh, "vid_defwidth", "2560"));
    assert_eq!(
        (fresh.edit.width, fresh.edit.height),
        (Some(2560), Some(480))
    );
    assert!(set_option_value(&mut fresh, "vid_defheight", "1440"));
    assert_eq!(
        (fresh.edit.width, fresh.edit.height),
        (Some(2560), Some(1440))
    );

    // Editing height first keeps the engine default width.
    let mut height_first = scope(None);
    assert!(set_option_value(&mut height_first, "vid_defheight", "1080"));
    assert_eq!(
        (height_first.edit.width, height_first.edit.height),
        (Some(640), Some(1080))
    );
    // Each dimension clamps to its own catalog range (width 320.., height 240..).
    assert!(set_option_value(&mut height_first, "vid_defheight", "100"));
    assert_eq!(
        (height_first.edit.width, height_first.edit.height),
        (Some(640), Some(240))
    );
    assert!(set_option_value(&mut height_first, "vid_defwidth", "100"));
    assert_eq!(
        (height_first.edit.width, height_first.edit.height),
        (Some(320), Some(240))
    );

    // Global scope keeps the engine default height too when only width is set.
    let mut fresh_global = global_scope();
    assert!(set_option_value(&mut fresh_global, "vid_defwidth", "1920"));
    assert_eq!(
        (fresh_global.edit.width, fresh_global.edit.height),
        (Some(1920), Some(480))
    );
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
    assert_eq!(parse_hex_input("#ff8800"), Some([255, 136, 0]));
    assert_eq!(parse_hex_input("FF8800"), Some([255, 136, 0]));
    assert_eq!(parse_hex_input("f80"), Some([255, 136, 0]));
    assert_eq!(parse_hex_input("ff 88 00"), Some([255, 136, 0]));
    assert_eq!(parse_hex_input("#f80"), Some([255, 136, 0]));
    assert_eq!(parse_hex_input("#ff88"), None);
    assert_eq!(parse_hex_input("#gggggg"), None);
    assert_eq!(parse_hex_input(""), None);
    assert_eq!(parse_hex_input("#"), None);
    assert_eq!(format_color_hex([255, 136, 0]), "#ff8800");
    assert_eq!(format_color_value([255, 136, 0]), "ff 88 00");
    let cat = catalog::catalog();
    let def = cat.option("cl_run").unwrap();
    assert!(option_matches(def, "always run"));
    assert!(option_matches(def, "cl_run"));
    let snd = cat.option("snd_musicvolume").unwrap();
    assert!(option_matches(snd, "controls music volume"));
    assert!(!option_matches(def, "no-such-thing-xyz"));
}

#[test]
fn menu_blur_default_is_shown_as_map_default() {
    let cat = catalog::catalog();
    let def = cat.option("gl_menu_blur").expect("menu blur option");
    assert_eq!(def.min, -1.0);
    assert_eq!(def.max, 5.0);
    assert_eq!(display_value(&def.default, Some(def)), "Map default");
    assert_eq!(display_value("0.0", Some(def)), "0.0");
    assert_eq!(display_value("2.5", Some(def)), "2.5");
}

#[test]
fn color_hex_field_commits_typed_custom_hex() {
    let ctx = egui::Context::default();
    let field_id = egui::Id::unique("color-hex-test-field");
    ctx.data_mut(|data| data.insert_temp(field_id, "#ff880".to_string()));
    ctx.memory_mut(|memory| memory.request_focus(field_id));
    let mut applied: Option<String> = None;
    let mut changed = false;
    let run = |ctx: &egui::Context,
               events: Vec<egui::Event>,
               applied: &mut Option<String>,
               changed: &mut bool| {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                *changed |= color_option_control(ui, field_id, "00 00 1a", &mut |hex_value| {
                    *applied = Some(hex_value.to_string());
                    true
                });
            });
        });
        output.textures_delta.clear();
    };
    run(&ctx, Vec::new(), &mut applied, &mut changed);
    assert!(ctx.memory(|memory| memory.has_focus(field_id)));
    run(
        &ctx,
        vec![egui::Event::Text("0".to_string())],
        &mut applied,
        &mut changed,
    );
    assert_eq!(applied.as_deref(), Some("ff 88 00"));
    assert!(changed);
}

#[test]
fn wad_color_detection_handles_catalog_mod_and_custom_values() {
    assert!(wad_cvar_is_color("am_specialwallcolor", "ff ff ff"));
    assert!(wad_cvar_is_color("am_wallcolor", "2c 18 08"));
    assert!(wad_cvar_is_color("my_mod_wallcolor", "00 00 00"));
    assert!(wad_cvar_is_color("my_mod_tint", "#ff8800"));
    assert!(wad_cvar_is_color("future_triplet", "ff 00 aa"));
    assert!(wad_cvar_is_color("future_hex", "#123456"));
    assert!(!wad_cvar_is_color("sv_skill", "3"));
    assert!(!wad_cvar_is_color("my_mod_wallcolor", "not a color"));
    assert!(!wad_cvar_is_color("future_numbers", "10 20 30"));
    assert!(!wad_cvar_is_color("my_mod_wallcolor", "ff ff"));

    let mut s = scope(None);
    let cvar = WadCvar {
        cvar: "my_mod_wallcolor".to_string(),
        value: "ff ff ff".to_string(),
        section: "doom.player.mod".to_string(),
        section_label: "Player · mod",
    };
    assert!(set_wad_cvar_value(
        &mut s, &cvar, "ff ff ff", false, "12 34 56"
    ));
    assert_eq!(
        s.edit.overrides.get("my_mod_wallcolor").map(String::as_str),
        Some("12 34 56")
    );
    assert!(set_wad_cvar_value(
        &mut s, &cvar, "ff ff ff", false, "ff ff ff"
    ));
    assert!(!s.edit.overrides.contains_key("my_mod_wallcolor"));
    assert!(!set_wad_cvar_value(&mut s, &cvar, "ff ff ff", false, ""));
}

#[test]
fn derived_option_row_caches_reuse_and_follow_filters() {
    let mut s = scope(None);
    let cat = catalog::catalog();
    let category = &cat.categories[0].id;
    let all = s.cached_catalog_rows(category, false).unwrap();
    let all_again = s.cached_catalog_rows(category, false).unwrap();
    assert!(Arc::ptr_eq(&all, &all_again));
    assert_eq!(all.changed_count, 0);
    assert_eq!(all.total, cat.options_in_category(category).len());
    let filtered = s.cached_catalog_rows(category, true).unwrap();
    assert!(!Arc::ptr_eq(&all, &filtered));
    assert!(filtered.groups.is_empty());
    assert!(Arc::ptr_eq(
        &filtered,
        &s.cached_catalog_rows(category, true).unwrap()
    ));

    let fov = cat.option("fov").unwrap();
    let fov_cat = fov.cat.clone();
    s.edit.overrides.insert("fov".into(), "105".into());
    let all = build_catalog_rows(&s, &fov_cat, false).unwrap();
    let only = build_catalog_rows(&s, &fov_cat, true).unwrap();
    assert!(all.changed_count >= 1);
    assert!(
        only.groups
            .iter()
            .flat_map(|(_, rows)| rows)
            .any(|row| cat.options[row.option_index].cvar == "fov")
    );
    assert!(
        only.groups
            .iter()
            .flat_map(|(_, rows)| rows)
            .all(|row| option_modified(
                &s,
                &cat.options[row.option_index].cvar,
                Some(&cat.options[row.option_index])
            ))
    );

    let categories = s.cached_category_entries();
    assert!(Arc::ptr_eq(&categories, &s.cached_category_entries()));
    assert_eq!(s.cached_total_changed_count(), 1);
    assert_eq!(s.cached_total_changed_count(), 1);
    let mods = s.cached_mod_rows(false);
    assert!(Arc::ptr_eq(&mods, &s.cached_mod_rows(false)));
    let wad = s.cached_wad_rows(false);
    assert!(Arc::ptr_eq(&wad, &s.cached_wad_rows(false)));
    assert!(!Arc::ptr_eq(&wad, &s.cached_wad_rows(true)));

    let search = s.cached_search_results("fov", false);
    assert!(Arc::ptr_eq(&search, &s.cached_search_results("fov", false)));
    assert!(search.total_matches >= 1);
    let filtered_search = s.cached_search_results("fov", true);
    assert!(!Arc::ptr_eq(&search, &filtered_search));
    assert!(Arc::ptr_eq(
        &filtered_search,
        &s.cached_search_results("fov", true)
    ));
    let other_search = s.cached_search_results("vsync", false);
    assert!(!Arc::ptr_eq(&search, &other_search));
}

#[test]
fn promote_catalog_option_updates_global_and_clears_profile_override() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("uzdoom.runtime.ini");
    let snapshot = dir.path().join("uzdoom.runtime.snapshot.json");
    std::fs::write(&runtime, "[Doom.Player]\nfov=120\nautoaim=0\n").unwrap();
    let mut global = GameSettings::default();
    global.overrides.insert("fov".into(), "100".into());
    let mut s = scope(Some(global));
    s.game_prefix = Some("doom".into());
    s.config_path = runtime.clone();
    s.snapshot_path = snapshot;
    s.ini = Arc::new(IniValues::parse("[Doom.Player]\nfov=120\nautoaim=0\n"));
    s.wad_cvars = Arc::new(catalog::wad_section_cvars(&s.ini, "doom"));
    s.edit.overrides.insert("fov".into(), "120".into());
    s.ingame_cvars.insert("fov".into());
    let fov = catalog::catalog().option("fov").unwrap();
    assert!(profile_value_info(&s, "fov", Some(fov), None).is_some());

    assert!(promote_catalog_option(&mut s, "fov", "FOV"));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("fov")
            .map(String::as_str),
        Some("120")
    );
    assert!(!s.edit.overrides.contains_key("fov"));
    assert!(!s.ingame_cvars.contains("fov"));
    assert!(profile_value_info(&s, "fov", Some(fov), None).is_none());
    assert!(s.pending_toast.as_deref().unwrap().contains("FOV"));
    let text = std::fs::read_to_string(&runtime).unwrap();
    assert!(!text.contains("fov="));
    assert!(text.contains("autoaim=0"));
}

#[test]
fn promote_respects_engine_default_and_inheritance_flag() {
    let cat = catalog::catalog();
    // A profile value that equals the stock engine default removes the now
    // redundant Global override; the profile inherits the same effective value.
    let mut global = GameSettings::default();
    global.overrides.insert("fov".into(), "100".into());
    let mut s = scope(Some(global));
    s.edit.overrides.insert("fov".into(), "90".into());
    assert!(promote_catalog_option(&mut s, "fov", "FOV"));
    assert!(!s.global.as_ref().unwrap().overrides.contains_key("fov"));
    assert!(!s.edit.overrides.contains_key("fov"));
    assert_eq!(
        baseline_value(&s, "fov", cat.option("fov"), None).as_deref(),
        Some("90")
    );

    // Standalone profiles update Global but keep their own explicit value and
    // do not silently start inheriting Global.
    let mut global = GameSettings::default();
    global.overrides.insert("fov".into(), "100".into());
    let mut standalone = scope(Some(global));
    standalone.inherit_global = false;
    standalone.edit.overrides.insert("fov".into(), "125".into());
    assert!(promote_catalog_option(&mut standalone, "fov", "FOV"));
    assert_eq!(
        standalone
            .global
            .as_ref()
            .unwrap()
            .overrides
            .get("fov")
            .map(String::as_str),
        Some("125")
    );
    assert_eq!(
        standalone.edit.overrides.get("fov").map(String::as_str),
        Some("125")
    );
    assert!(!standalone.inherit_global);
    assert!(
        standalone
            .pending_toast
            .as_deref()
            .unwrap()
            .contains("keeps its own value")
    );
}

#[test]
fn promote_managed_fields_resolution_pair_and_sensitivity_axis() {
    let cat = catalog::catalog();
    // Managed toggle.
    let global = GameSettings {
        fullscreen: Some(true),
        ..Default::default()
    };
    let mut s = scope(Some(global));
    s.edit.fullscreen = Some(false);
    assert!(promote_catalog_option(
        &mut s,
        "vid_fullscreen",
        "Fullscreen"
    ));
    assert_eq!(s.global.as_ref().unwrap().fullscreen, Some(false));
    assert_eq!(s.edit.fullscreen, None);

    // Promoting either dimension copies the profile's whole valid pair.
    let global = GameSettings {
        width: Some(1920),
        height: Some(1080),
        ..Default::default()
    };
    let mut s = scope(Some(global));
    s.edit.width = Some(2560);
    s.edit.height = Some(1440);
    assert!(promote_catalog_option(
        &mut s,
        "vid_defheight",
        "Resolution height"
    ));
    let global = s.global.as_ref().unwrap();
    assert_eq!((global.width, global.height), (Some(2560), Some(1440)));
    assert_eq!((s.edit.width, s.edit.height), (None, None));
    // The inherited baseline now matches the profile, so both rows clear.
    assert!(
        profile_value_info(
            &s,
            "vid_defwidth",
            cat.option("vid_defwidth"),
            Some(ManagedField::ResolutionWidth)
        )
        .is_none()
    );
    assert!(
        profile_value_info(
            &s,
            "vid_defheight",
            cat.option("vid_defheight"),
            Some(ManagedField::ResolutionHeight)
        )
        .is_none()
    );

    // Promoting one sensitivity axis updates that axis in Global and leaves
    // the profile's other axis override in place.
    let global = GameSettings {
        mouse_sensitivity: Some(1.0),
        ..Default::default()
    };
    let mut s = scope(Some(global));
    s.edit.mouse_sensitivity = Some(0.5);
    assert!(promote_catalog_option(
        &mut s,
        "m_sensitivity_x",
        "Horizontal sensitivity"
    ));
    let global = s.global.as_ref().unwrap();
    assert!(global.mouse_sensitivity.is_none());
    assert_eq!(
        global.overrides.get("m_sensitivity_x").map(String::as_str),
        Some("0.5")
    );
    assert_eq!(
        global.overrides.get("m_sensitivity_y").map(String::as_str),
        Some("1")
    );
    assert!(s.edit.mouse_sensitivity.is_none());
    assert_eq!(
        s.edit.overrides.get("m_sensitivity_y").map(String::as_str),
        Some("0.5")
    );
    assert!(!s.edit.overrides.contains_key("m_sensitivity_x"));
}

#[test]
fn promote_generic_custom_cvar_clears_runtime_entry() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("uzdoom.runtime.ini");
    std::fs::write(&runtime, "[Doom.Player.Mod]\npb_setting=7\nother=1\n").unwrap();
    let mut s = scope(Some(GameSettings::default()));
    s.game_prefix = Some("doom".into());
    s.config_path = runtime.clone();
    s.snapshot_path = dir.path().join("snapshot.json");
    s.edit.overrides.insert("pb_setting".into(), "7".into());
    s.ingame_cvars.insert("pb_setting".into());
    assert!(promote_cvar_value_to_global(
        &mut s,
        "pb_setting",
        "7",
        "pb_setting"
    ));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("pb_setting")
            .map(String::as_str),
        Some("7")
    );
    assert!(!s.edit.overrides.contains_key("pb_setting"));
    assert!(!s.ingame_cvars.contains("pb_setting"));
    let text = std::fs::read_to_string(&runtime).unwrap();
    assert!(!text.contains("pb_setting"));
    assert!(text.contains("other=1"));
}

#[test]
fn profile_action_buttons_fit_fixed_control_column() {
    let cat = catalog::catalog();
    let fov = cat.option("fov").unwrap();
    let mut global = GameSettings::default();
    global.overrides.insert("fov".into(), "100".into());
    let mut s = scope(Some(global));
    s.edit.overrides.insert("fov".into(), "120".into());

    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    // Measure the natural widths of both labelled buttons with the real fonts.
    let font = theme::semibold(13.0);
    let button_width = |label: &str| {
        ctx.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
                .size()
                .x
        }) + 14.0
            + 8.0
            + 20.0
    };
    let total = button_width("Set as Global") + button_width("Reset to Global") + 6.0;
    assert!(
        total <= OPTION_CONTROL_WIDTH,
        "both action buttons need {total} px but the control column is {OPTION_CONTROL_WIDTH} px"
    );

    let mut inner_width = 0.0;
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(OPTION_CONTROL_WIDTH + 80.0, 200.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        ui.allocate_ui_with_layout(
            vec2(OPTION_CONTROL_WIDTH, 0.0),
            Layout::top_down(Align::Min),
            |ui| {
                ui.set_width(OPTION_CONTROL_WIDTH);
                let _ = catalog_option_actions(ui, &mut s, fov, "UZDoom default: 90");
                inner_width = ui.min_rect().width();
            },
        );
    });
    output.textures_delta.clear();
    assert!(
        inner_width <= OPTION_CONTROL_WIDTH + 0.5,
        "action row grew to {inner_width} px inside a {OPTION_CONTROL_WIDTH} px column"
    );
}

#[test]
fn category_rail_reserves_solid_scrollbar_gutter() {
    // Original 232 px content width + 6 px inner margin + 6 px bar + 1 px outer.
    assert_eq!(OPTIONS_CATEGORY_RAIL_WIDTH, 245.0);
}
