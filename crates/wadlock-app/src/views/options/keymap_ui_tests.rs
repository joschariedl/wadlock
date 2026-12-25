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
fn keymap_capture_accepts_controller_button() {
    let mut scope = keymap_scope(None);
    let baseline = keymap_baseline(&scope);
    let mut opt_ui = OptionsUiState {
        keymap_capture: Some(KeymapCapture {
            kind: BindingKind::Game,
            command: "+jump".into(),
            action_label: "Jump".into(),
            replace_key: None,
            started_frame: 0,
        }),
        keymap_capture_gamepad: Some("pad_a".into()),
        ..Default::default()
    };
    let ctx = egui::Context::default();
    let mut changed = false;
    for _ in 0..2 {
        let raw = egui::RawInput::default();
        let mut output = ctx.run_ui(raw, |ui| {
            changed = process_keymap_capture(ui, &mut scope, &mut opt_ui, &baseline);
        });
        output.textures_delta.clear();
    }
    assert!(changed);
    assert!(opt_ui.keymap_capture.is_none());
    assert!(opt_ui.keymap_capture_gamepad.is_none());
    assert_eq!(
        scope.edit.keymap.get(BindingKind::Game, "pad_a"),
        Some("+jump")
    );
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
        keymap_bind_conflict_warning(&s, &baseline, BindingKind::Game, &key, &existing).is_none()
    );
    let free_key = ["kpenter", "f12", "f11", "pause", "scroll"]
        .into_iter()
        .find(|key| effective.get(BindingKind::Game, key).is_none())
        .expect("an unbound vanilla key");
    assert!(
        keymap_bind_conflict_warning(&s, &baseline, BindingKind::Game, free_key, "+use").is_none()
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
