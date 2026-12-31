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
        validation_errors: Arc::new(Vec::new()),
        derived: OptionsDerivedCache::default(),
        pending_toast: None,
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
        actions: vec![
            wadlock_core::keymap::ModKeybindAction {
                label: "Kick".into(),
                command: "+kick".into(),
                group: "Cool Controls".into(),
                default_key: Some("q".into()),
                automap: false,
            },
            wadlock_core::keymap::ModKeybindAction {
                label: "Map zoom".into(),
                command: "+mapzoom".into(),
                group: "Cool Controls".into(),
                default_key: None,
                automap: true,
            },
        ],
    });
    let actions = keymap_actions(&s);
    let kick = actions
        .iter()
        .find(|row| row.command == "+kick")
        .expect("kick action");
    assert_eq!(kick.label, "Kick");
    assert_eq!(kick.kind, BindingKind::Game);
    assert_eq!(kick.group, "Cool Mod · Cool Controls");
    assert_eq!(kick.mod_default_key.as_deref(), Some("q"));
    let zoom = actions
        .iter()
        .find(|row| row.command == "+mapzoom")
        .expect("automap control action");
    assert_eq!(zoom.kind, BindingKind::Automap);
    assert_eq!(zoom.label, "Map zoom");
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
    let notice = keymap_bind_notice(&s, &baseline, BindingKind::Game, &key, "+use", None)
        .expect("overwriting a bound key returns a notice");
    assert_eq!(notice.key, key);
    assert_eq!(notice.command, "+use");
    assert_eq!(notice.replaced_command, existing);
    assert!(!notice.replaced_label.is_empty());
    assert!(keymap_bind_notice(&s, &baseline, BindingKind::Game, &key, &existing, None).is_none());
    let free_key = ["kpenter", "f12", "f11", "pause", "scroll"]
        .into_iter()
        .find(|key| effective.get(BindingKind::Game, key).is_none())
        .expect("an unbound vanilla key");
    assert!(keymap_bind_notice(&s, &baseline, BindingKind::Game, free_key, "+use", None).is_none());

    Arc::make_mut(&mut s.mod_keybinds).push(ModKeybindSource {
        mod_name: "Cool Mod".into(),
        mod_path: std::path::PathBuf::from("/tmp/cool.pk3"),
        actions: vec![wadlock_core::keymap::ModKeybindAction {
            label: "Kick".into(),
            command: "+kick".into(),
            group: String::new(),
            default_key: Some(key.clone()),

            automap: false,
        }],
    });
    let effective = keymap_effective(&s, &baseline);
    let kick = keymap_actions(&s)
        .into_iter()
        .find(|row| row.command == "+kick")
        .expect("mod action");
    assert_eq!(keymap_default_conflict(&kick, &effective), Some(existing));
}

#[test]
fn keymap_conflict_resolution_frees_keys_undoes_and_tracks_live_state() {
    let mut s = keymap_scope(None);
    let baseline = keymap_baseline(&s);
    let effective = keymap_effective(&s, &baseline);
    let section = effective
        .section(BindingKind::Game)
        .expect("vanilla bindings");
    let entries: Vec<(String, String)> = section
        .iter()
        .filter(|(_, command)| !command.trim().is_empty())
        .map(|(key, command)| (key.clone(), command.clone()))
        .collect();
    let (key_b, cmd_b) = entries[0].clone();
    let (key_a, cmd_a) = entries
        .iter()
        .find(|(key, command)| *key != key_b && *command != cmd_b)
        .cloned()
        .expect("two distinct vanilla bindings");

    // Binding an occupied key produces a notice naming the previous owner.
    let notice = keymap_bind_notice(&s, &baseline, BindingKind::Game, &key_b, &cmd_a, None)
        .expect("occupied key notice");
    assert_eq!(notice.replaced_command, cmd_b);
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        &key_b,
        &cmd_a
    ));
    // The notice is only valid while the new binding is still in effect.
    assert!(keymap_bind_notice(&s, &baseline, BindingKind::Game, &key_b, &cmd_a, None).is_none());
    assert!(keymap_undo_bind_notice(&mut s, &baseline, &notice));
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(
        effective.get(BindingKind::Game, &key_b),
        Some(cmd_b.as_str())
    );

    // Moving an action from key_a to key_b records the freed old key so Undo
    // restores both sides.
    let move_notice = keymap_bind_notice(
        &s,
        &baseline,
        BindingKind::Game,
        &key_b,
        &cmd_a,
        Some(&key_a),
    )
    .expect("moving to an occupied key notices");
    assert!(keymap_unbind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        &key_a,
        &cmd_a
    ));
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        &key_b,
        &cmd_a
    ));
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(effective.get(BindingKind::Game, &key_a), None);
    assert_eq!(
        effective.get(BindingKind::Game, &key_b),
        Some(cmd_a.as_str())
    );
    assert!(keymap_undo_bind_notice(&mut s, &baseline, &move_notice));
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(
        effective.get(BindingKind::Game, &key_a),
        Some(cmd_a.as_str())
    );
    assert_eq!(
        effective.get(BindingKind::Game, &key_b),
        Some(cmd_b.as_str())
    );

    // Freeing a key removes baseline bindings too, which immediately resolves
    // a mod-default conflict; applying the mod default then binds that key.
    assert!(keymap_free_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        &key_b
    ));
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(effective.get(BindingKind::Game, &key_b), None);
    Arc::make_mut(&mut s.mod_keybinds).push(ModKeybindSource {
        mod_name: "Cool Mod".into(),
        mod_path: std::path::PathBuf::from("/tmp/cool.pk3"),
        actions: vec![wadlock_core::keymap::ModKeybindAction {
            label: "Kick".into(),
            command: "+kick".into(),
            group: String::new(),
            default_key: Some(key_b.clone()),

            automap: false,
        }],
    });
    let actions = keymap_actions(&s);
    let kick = actions
        .iter()
        .find(|row| row.command == "+kick")
        .expect("mod action");
    assert_eq!(keymap_default_conflict(kick, &effective), None);
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        &key_b,
        "+kick"
    ));
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(effective.get(BindingKind::Game, &key_b), Some("+kick"));
    let conflicts = keymap_mod_conflicts(&actions, &effective);
    assert!(
        conflicts
            .iter()
            .all(|conflict| conflict.row.command != "+kick")
    );
}

#[test]
fn promote_keymap_action_copies_added_binding_to_global_and_clears_profile() {
    let mut s = keymap_scope(Some(GameSettings::default()));
    let baseline = keymap_baseline(&s);
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        "q",
        "+use"
    ));
    s.ingame_bindings
        .insert(keymap::binding_marker(BindingKind::Game, "q"));
    assert!(keymap_row_modified(
        &keymap_actions(&s)
            .into_iter()
            .find(|row| row.kind == BindingKind::Game && row.command == "+use")
            .unwrap(),
        &baseline,
        &keymap_effective(&s, &baseline)
    ));
    assert!(promote_keymap_action(
        &mut s,
        BindingKind::Game,
        "+use",
        "Use"
    ));
    let global = s.global.as_ref().unwrap();
    assert_eq!(global.keymap.get(BindingKind::Game, "q"), Some("+use"));
    assert_eq!(s.edit.keymap.get(BindingKind::Game, "q"), None);
    assert!(
        !s.ingame_bindings
            .contains(&keymap::binding_marker(BindingKind::Game, "q"))
    );
    let baseline = keymap_baseline(&s);
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(
        baseline.keys_for_command(BindingKind::Game, "+use"),
        effective.keys_for_command(BindingKind::Game, "+use")
    );
    assert!(s.pending_toast.as_deref().unwrap().contains("Use"));
}

#[test]
fn promote_keymap_action_tombstones_removed_vanilla_binding_in_global() {
    let mut s = keymap_scope(Some(GameSettings::default()));
    let baseline = keymap_baseline(&s);
    assert!(keymap_unbind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        "e",
        "+use"
    ));
    assert_eq!(s.edit.keymap.get(BindingKind::Game, "e"), Some(""));
    assert!(promote_keymap_action(
        &mut s,
        BindingKind::Game,
        "+use",
        "Use"
    ));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .keymap
            .get(BindingKind::Game, "e"),
        Some("")
    );
    // The profile tombstone is redundant once Global owns the unbind.
    assert_eq!(s.edit.keymap.get(BindingKind::Game, "e"), None);
    let baseline = keymap_baseline(&s);
    let effective = keymap_effective(&s, &baseline);
    assert!(
        !baseline
            .keys_for_command(BindingKind::Game, "+use")
            .contains(&"e".to_string())
    );
    assert_eq!(
        baseline.keys_for_command(BindingKind::Game, "+use"),
        effective.keys_for_command(BindingKind::Game, "+use")
    );
}

#[test]
fn promote_keymap_action_does_not_remove_another_actions_profile_binding() {
    let mut s = keymap_scope(Some(GameSettings::default()));
    let baseline = keymap_baseline(&s);
    // Profile moves e from +use to +forward.
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        "e",
        "+forward"
    ));
    assert!(promote_keymap_action(
        &mut s,
        BindingKind::Game,
        "+use",
        "Use"
    ));
    // Global now defaults +use to unbound on e; the profile still owns e for
    // +forward so that override must remain.
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .keymap
            .get(BindingKind::Game, "e"),
        Some("")
    );
    assert_eq!(s.edit.keymap.get(BindingKind::Game, "e"), Some("+forward"));
    let baseline = keymap_baseline(&s);
    let effective = keymap_effective(&s, &baseline);
    assert_eq!(
        baseline.keys_for_command(BindingKind::Game, "+use"),
        effective.keys_for_command(BindingKind::Game, "+use")
    );
    assert_ne!(
        baseline.keys_for_command(BindingKind::Game, "+forward"),
        effective.keys_for_command(BindingKind::Game, "+forward")
    );
}

#[test]
fn promote_keymap_action_keeps_standalone_profile_bindings() {
    let mut s = keymap_scope(Some(GameSettings::default()));
    s.inherit_global = false;
    let baseline = keymap_baseline(&s);
    assert!(keymap_bind_key(
        &mut s,
        &baseline,
        BindingKind::Game,
        "q",
        "+use"
    ));
    assert!(promote_keymap_action(
        &mut s,
        BindingKind::Game,
        "+use",
        "Use"
    ));
    assert_eq!(
        s.global
            .as_ref()
            .unwrap()
            .keymap
            .get(BindingKind::Game, "q"),
        Some("+use")
    );
    assert_eq!(s.edit.keymap.get(BindingKind::Game, "q"), Some("+use"));
    assert!(!s.inherit_global);
}
