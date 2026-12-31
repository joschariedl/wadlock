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
        validation_errors: Arc::new(Vec::new()),
        derived: OptionsDerivedCache::default(),
        pending_toast: None,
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

#[test]
fn mod_reset_action_clears_scope_overrides_and_markers() {
    let mut s = mod_scope(None);
    s.edit.overrides.insert("pb_one".into(), "2".into());
    s.edit.overrides.insert("pb_other".into(), "3".into());
    s.ingame_cvars.insert("pb_one".into());
    let action = ModActionDef {
        label: "Reset HUD options".into(),
        desc: "Reset every setting on this page?".into(),
        group: "HUD options".into(),
        command: "ResetPB_HUDOptions".into(),
        safe: true,
        reset_cvars: vec!["pb_one".into()],
    };
    assert!(mod_action_modified(&s, &action));
    assert!(mod_action_matches(&action, "Project Brutality", "hud"));
    assert!(mod_action_matches(&action, "Project Brutality", "resetpb"));
    assert!(apply_mod_reset_action(&mut s, &action));
    assert!(!s.edit.overrides.contains_key("pb_one"));
    assert!(s.edit.overrides.contains_key("pb_other"));
    assert!(!s.ingame_cvars.contains("pb_one"));
    assert!(!mod_action_modified(&s, &action));
    assert!(!apply_mod_reset_action(&mut s, &action));
}

#[test]
fn promoting_mod_option_copies_value_to_global_and_clears_profile() {
    let mut global = GameSettings::default();
    global
        .overrides
        .insert("pb_cool".to_string(), "5".to_string());
    let mut s = mod_scope(Some(global));
    let def = ModOptionDef {
        kind: OptionKind::Number,
        default: "1".to_string(),
        ..mod_def("pb_cool", None)
    };
    s.edit.overrides.insert("pb_cool".into(), "9".into());
    s.ingame_cvars.insert("pb_cool".into());
    assert!(promote_cvar_value_to_global(
        &mut s,
        "pb_cool",
        "9",
        "Cool option"
    ));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("pb_cool")
            .map(String::as_str),
        Some("9")
    );
    assert!(!s.edit.overrides.contains_key("pb_cool"));
    assert!(!s.ingame_cvars.contains("pb_cool"));
    assert!(mod_profile_value_info(&s, &def).is_none());
    assert!(s.pending_toast.as_deref().unwrap().contains("Cool option"));
}

#[test]
fn promoting_mod_flag_updates_one_global_bit_and_keeps_other_profile_bits() {
    let mut global = GameSettings::default();
    global
        .overrides
        .insert("pb_filter".to_string(), "0".to_string());
    let mut s = mod_scope(Some(global));
    let bit0 = mod_def("pb_filter", Some(0));
    let bit1 = mod_def("pb_filter", Some(1));
    s.edit.overrides.insert("pb_filter".into(), "3".into());
    s.ingame_cvars.insert("pb_filter".into());

    // Promoting bit 0 sets only that bit in Global; the profile still differs
    // on bit 1, so its shared override remains with the other bit intact.
    assert!(promote_mod_flag_to_global(&mut s, &bit0));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("pb_filter")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        s.edit.overrides.get("pb_filter").map(String::as_str),
        Some("3")
    );
    assert!(!mod_option_modified(&s, &bit0));
    assert!(mod_option_modified(&s, &bit1));

    // Promoting the remaining bit makes Global match the profile value, so
    // the profile override and its In-game marker are removed.
    assert!(promote_mod_flag_to_global(&mut s, &bit1));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("pb_filter")
            .map(String::as_str),
        Some("3")
    );
    assert!(!s.edit.overrides.contains_key("pb_filter"));
    assert!(!s.ingame_cvars.contains("pb_filter"));
    assert!(!mod_option_modified(&s, &bit0));
    assert!(!mod_option_modified(&s, &bit1));
}

#[test]
fn promoting_mod_flag_leaves_standalone_profile_alone() {
    let mut global = GameSettings::default();
    global
        .overrides
        .insert("pb_filter".to_string(), "0".to_string());
    let mut s = mod_scope(Some(global));
    s.inherit_global = false;
    let bit0 = mod_def("pb_filter", Some(0));
    s.edit.overrides.insert("pb_filter".into(), "1".into());
    assert!(promote_mod_flag_to_global(&mut s, &bit0));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .overrides
            .get("pb_filter")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        s.edit.overrides.get("pb_filter").map(String::as_str),
        Some("1")
    );
    assert!(!s.inherit_global);
}
