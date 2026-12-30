use super::*;
use crate::keymap::{BindingKind, Keymap};
use crate::model::{
    DesktopIntegration, GameFamily, Iwad, IwadSource, LaunchOptions, ModEntry, ModKind,
    ProfileSource,
};
use std::collections::BTreeMap;

fn test_profile(id: &str, title: &str) -> Profile {
    Profile {
        id: id.to_string(),
        title: title.to_string(),
        description: String::new(),
        iwad_id: None,
        mods: Vec::new(),
        map_files: Vec::new(),
        banner: None,
        icon: None,
        background: None,
        artwork_auto: true,
        icon_auto: true,
        icon_bg_shortcut: true,
        icon_bg_header: false,
        icon_bg_quick_launch: true,
        icon_bg_profile_card: true,
        background_auto: true,
        banner_choices: Vec::new(),
        selected_banner: None,
        background_choices: Vec::new(),
        selected_background: None,
        banner_choices_scanned: false,
        artwork_version: 0,
        inherit_global_settings: true,
        settings: GameSettings::default(),
        launch: LaunchOptions::default(),
        desktop: DesktopIntegration::default(),
        favorite: false,
        tags: Vec::new(),
        source: ProfileSource::Custom,
        created_at: 1,
        updated_at: 1,
        last_played: None,
        playtime_secs: 0,
        active_play: None,
        ingame_cvars: BTreeSet::new(),
        ingame_bindings: BTreeSet::new(),
    }
}

fn sample_settings() -> GameSettings {
    let mut overrides = BTreeMap::new();
    overrides.insert("gl_tonemap".to_string(), "2".to_string());
    let mut keymap = Keymap::default();
    keymap.set(BindingKind::Game, "f", "+use");
    GameSettings {
        fullscreen: Some(false),
        max_fps: Some(120),
        overrides,
        keymap,
        ..Default::default()
    }
}

#[test]
fn global_backup_roundtrips_through_json() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let mut state = AppState {
        global_settings: sample_settings(),
        ..Default::default()
    };
    let backup = create_backup(&state).unwrap();
    let path = dir.path().join("global.json");
    write_backup(&path, &backup).unwrap();
    let read = read_backup(&path).unwrap();
    assert_eq!(read.format, BACKUP_FORMAT);
    assert_eq!(read.source, Some(BackupSource::Global));
    assert_eq!(read.settings, backup.settings);
    state.global_settings = backup.settings.clone();
    state
        .global_settings
        .overrides
        .insert("my_global_old".to_string(), "7".to_string());
    let mut overridden = test_profile("o", "Own Override");
    overridden
        .settings
        .overrides
        .insert("my_global_old".to_string(), "9".to_string());
    state.profiles = vec![test_profile("p", "Inheriting Profile"), overridden];
    let runtime = paths.profile_runtime_config("p");
    std::fs::create_dir_all(runtime.parent().unwrap()).unwrap();
    std::fs::write(&runtime, "[Doom.Player]\nmy_global_old=7\n").unwrap();
    let overridden_runtime = paths.profile_runtime_config("o");
    std::fs::create_dir_all(overridden_runtime.parent().unwrap()).unwrap();
    std::fs::write(&overridden_runtime, "[Doom.Player]\nmy_global_old=9\n").unwrap();
    let label = restore_backup(&mut state, &paths, &read).unwrap();
    assert_eq!(label, "Global defaults");
    assert_eq!(state.global_settings, backup.settings);
    assert!(
        !std::fs::read_to_string(&runtime)
            .unwrap()
            .contains("my_global_old")
    );
    // A profile's own explicit override stays authoritative and in place.
    assert!(
        std::fs::read_to_string(&overridden_runtime)
            .unwrap()
            .contains("my_global_old=9")
    );
    assert_eq!(
        settings_summary(&read.settings),
        "3 option overrides · 1 key binding"
    );
}

#[test]
fn legacy_profile_source_backup_restores_into_global_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let mut state = AppState {
        global_settings: GameSettings {
            fullscreen: Some(true),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut target = test_profile("dst", "Existing Profile");
    target
        .settings
        .overrides
        .insert("my_custom".to_string(), "1".to_string());
    state.profiles = vec![target];

    // A backup created by an older WADlock from a profile that does not
    // exist here is still readable and applies to Global defaults.
    let backup = SettingsBackup {
        format: BACKUP_FORMAT.to_string(),
        format_version: BACKUP_VERSION,
        app_version: String::new(),
        created_at: 1,
        source: Some(BackupSource::Profile {
            id: "missing-source".into(),
            title: "Source Profile".into(),
        }),
        settings: sample_settings(),
    };
    validate_backup(&backup).unwrap();
    assert_eq!(source_label(backup.source.as_ref()), "Source Profile");
    assert_eq!(
        suggested_file_name(),
        "wadlock-global-defaults-settings-backup.json"
    );

    let label = restore_backup(&mut state, &paths, &backup).unwrap();
    assert_eq!(label, "Global defaults");
    assert_eq!(state.global_settings, sample_settings());
    // Existing profiles keep their own settings and files untouched.
    assert_eq!(
        state
            .profile("dst")
            .unwrap()
            .settings
            .overrides
            .get("my_custom")
            .map(String::as_str),
        Some("1")
    );
}

#[test]
fn read_rejects_bad_files_and_normalizes_legacy_extra_cvars() {
    let dir = tempfile::tempdir().unwrap();
    let invalid = dir.path().join("not-a-backup.json");
    std::fs::write(&invalid, "{not json").unwrap();
    assert!(read_backup(&invalid).is_err());

    let huge = dir.path().join("huge.json");
    let file = std::fs::File::create(&huge).unwrap();
    file.set_len(MAX_BACKUP_BYTES + 1).unwrap();
    assert!(read_backup(&huge).is_err());

    let legacy = dir.path().join("legacy.json");
    let mut settings = GameSettings::default();
    settings.extra_cvars.push(crate::model::CvarSetting {
        name: " GL_Tonemap ".to_string(),
        value: " 2 ".to_string(),
    });
    let backup = create_backup(&AppState {
        global_settings: settings,
        ..Default::default()
    })
    .unwrap();
    let mut value = serde_json::to_value(&backup).unwrap();
    value["settings"]["extra_cvars"] = serde_json::json!([
        { "name": "legacy_only", "value": "yes" }
    ]);
    std::fs::write(&legacy, serde_json::to_vec(&value).unwrap()).unwrap();
    let read = read_backup(&legacy).unwrap();
    assert_eq!(
        read.settings
            .overrides
            .get("gl_tonemap")
            .map(String::as_str),
        Some("2")
    );
    assert_eq!(
        read.settings
            .overrides
            .get("legacy_only")
            .map(String::as_str),
        Some("yes")
    );
    assert!(read.settings.extra_cvars.is_empty());
}

#[test]
fn rejects_wrong_format_version_and_invalid_values() {
    let backup = SettingsBackup {
        format: "something-else".into(),
        format_version: 1,
        app_version: String::new(),
        created_at: 0,
        source: None,
        settings: GameSettings::default(),
    };
    assert!(validate_backup(&backup).is_err());
    let mut wrong_version = backup.clone();
    wrong_version.format = BACKUP_FORMAT.into();
    wrong_version.format_version = 99;
    assert!(validate_backup(&wrong_version).is_err());
    let mut bad = backup.clone();
    bad.format = BACKUP_FORMAT.into();
    bad.settings
        .overrides
        .insert("bad".into(), "+inject".into());
    assert!(validate_backup(&bad).is_err());
    let mut bad_meta = backup;
    bad_meta.format = BACKUP_FORMAT.into();
    bad_meta.source = Some(BackupSource::Profile {
        id: "x".into(),
        title: "x".repeat(600),
    });
    assert!(validate_backup(&bad_meta).is_err());
    assert!(with_json_extension(Path::new("/tmp/a")).ends_with("a.json"));
    assert!(with_json_extension(Path::new("/tmp/a.json")).ends_with("a.json"));
}

#[test]
fn profile_bundle_roundtrips_and_applies_configuration_and_loadout() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let iwad_path = dir.path().join("doom2.wad");
    let mod_a_path = dir.path().join("alpha.pk3");
    let mod_b_path = dir.path().join("beta.wad");
    let missing_path = dir.path().join("missing.pk3");
    std::fs::write(&iwad_path, b"IWAD").unwrap();
    std::fs::write(&mod_a_path, b"alpha").unwrap();
    std::fs::write(&mod_b_path, b"beta").unwrap();
    let iwad = Iwad {
        id: "iwad-1".into(),
        name: "DOOM II".into(),
        path: iwad_path.clone(),
        game: GameFamily::Doom2,
        standalone: false,
        source: IwadSource::Imported,
        version: None,
        size: 4,
        sha256: Some("b".repeat(64)),
        banner: None,
        icon: None,
        artwork_version: 0,
        added_at: 0,
    };
    let mod_a = ModEntry {
        path: mod_a_path.clone(),
        enabled: true,
        kind: ModKind::Archive,
        title: Some("Alpha Mod".into()),
        sha256: Some("a".repeat(64)),
        size: 5,
        note: "first note".into(),
        ..Default::default()
    };
    let mod_b = ModEntry {
        path: mod_b_path.clone(),
        enabled: false,
        kind: ModKind::Wad,
        title: Some("Beta Mod".into()),
        sha256: Some("c".repeat(64)),
        size: 4,
        note: "disabled note".into(),
        ..Default::default()
    };
    let missing = ModEntry {
        path: missing_path.clone(),
        enabled: false,
        kind: ModKind::Archive,
        title: Some("Missing Mod".into()),
        sha256: Some("d".repeat(64)),
        size: 7,
        ..Default::default()
    };
    let mut source = test_profile("src", "Bundle Source");
    source.iwad_id = Some(iwad.id.clone());
    source.mods = vec![mod_a.clone(), mod_b.clone(), missing.clone()];
    source.description = "A focused source profile".into();
    source.settings = sample_settings();
    source.launch = LaunchOptions {
        skill: Some(3),
        map: "map01".into(),
        extra_args: "-fast".into(),
        no_music: true,
        no_sfx: false,
        map_playlist_id: None,
    };
    source.tags = vec!["Doom 2".into(), "Custom".into()];
    source.desktop.enabled = true;
    let target = test_profile("dst", "Bundle Target");
    let mut state = AppState {
        iwads: vec![iwad.clone()],
        profiles: vec![source.clone(), target],
        mod_library: vec![mod_a.clone(), mod_b.clone()],
        ..Default::default()
    };
    let bundle = create_profile_bundle(&state, &source).unwrap();
    assert_eq!(bundle.format, PROFILE_BUNDLE_FORMAT);
    assert!(profile_bundle_summary(&bundle).contains("loadout"));
    let bundle_loadout = bundle.loadout.as_ref().unwrap();
    assert_eq!(bundle_loadout.iwad.as_ref().unwrap().path, iwad_path);
    assert_eq!(bundle_loadout.mods.len(), 3);
    let path = dir.path().join("strength.json");
    write_profile_bundle(&path, &bundle).unwrap();
    let read = read_profile_bundle(&path).unwrap();
    assert_eq!(read.settings, bundle.settings);
    assert_eq!(read.launch, bundle.launch);
    assert_eq!(read.tags, bundle.tags);
    assert_eq!(read.loadout, bundle.loadout);
    assert!(read.desktop_enabled);
    // The bundle JSON carries loadout references, never profile ids or files.
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"loadout\""));
    assert!(raw.contains("alpha.pk3"));
    assert!(!raw.contains("iwad_id"));
    assert!(!raw.contains("profile_id"));
    assert!(!raw.contains("artwork"));
    assert!(!raw.contains("saves/"));

    let outcome = apply_profile_bundle(&mut state, &paths, "dst", &read).unwrap();
    assert_eq!(outcome.title, "Bundle Target");
    assert!(outcome.loadout_applied);
    assert!(outcome.missing_iwad.is_none());
    assert_eq!(outcome.missing_mods, vec!["Missing Mod".to_string()]);
    let target = state.profile("dst").unwrap();
    assert_eq!(target.id, "dst");
    assert_eq!(target.title, "Bundle Target");
    assert_eq!(target.iwad_id.as_deref(), Some("iwad-1"));
    assert_eq!(target.mods.len(), 3);
    assert_eq!(target.mods[0].path, mod_a_path);
    assert!(target.mods[0].enabled);
    assert_eq!(target.mods[0].title.as_deref(), Some("Alpha Mod"));
    assert_eq!(target.mods[0].note, "first note");
    assert_eq!(target.mods[1].path, mod_b_path);
    assert!(!target.mods[1].enabled);
    assert_eq!(target.mods[2].path, missing_path);
    assert!(!target.mods[2].enabled);
    assert_eq!(target.mods[2].title.as_deref(), Some("Missing Mod"));
    assert_eq!(target.settings, source.settings);
    assert_eq!(target.launch, source.launch);
    assert_eq!(target.tags, source.tags);
    assert!(target.desktop.enabled);
    assert!(target.ingame_cvars.is_empty());

    // An older bundle without a loadout list leaves the existing loadout alone
    // and applies only configuration fields.
    let mut legacy_bundle = bundle.clone();
    legacy_bundle.loadout = None;
    legacy_bundle.tags = vec!["Legacy".into()];
    let outcome = apply_profile_bundle(&mut state, &paths, "dst", &legacy_bundle).unwrap();
    assert!(!outcome.loadout_applied);
    let target = state.profile("dst").unwrap();
    assert_eq!(target.mods.len(), 3);
    assert_eq!(target.iwad_id.as_deref(), Some("iwad-1"));
    assert_eq!(target.tags, vec!["Legacy".to_string()]);

    // A bundle from another library may reference a playlist that doesn't
    // exist here; applying clears that link but keeps the rest of launch options.
    let mut playlist_bundle = bundle.clone();
    playlist_bundle.launch.map_playlist_id = Some("missing-playlist".into());
    playlist_bundle.launch.map = "map02".into();
    apply_profile_bundle(&mut state, &paths, "dst", &playlist_bundle).unwrap();
    let target = state.profile("dst").unwrap();
    assert!(target.launch.map_playlist_id.is_none());
    assert_eq!(target.launch.map, "map02");

    let mut bad = bundle.clone();
    bad.format = "something-else".into();
    assert!(validate_profile_bundle(&bad).is_err());
    let mut bad = bundle.clone();
    bad.format_version = 99;
    assert!(validate_profile_bundle(&bad).is_err());
    let mut bad = bundle.clone();
    bad.launch.map = "../bad map".into();
    assert!(validate_profile_bundle(&bad).is_err());
    let mut bad = bundle.clone();
    bad.loadout.as_mut().unwrap().mods[0].path = PathBuf::from("bad\npath");
    assert!(validate_profile_bundle(&bad).is_err());
    let mut bad = bundle;
    bad.loadout.as_mut().unwrap().iwad.as_mut().unwrap().path = PathBuf::new();
    assert!(validate_profile_bundle(&bad).is_err());
}

#[test]
fn profile_bundle_resolves_mods_by_hash_and_warns_on_missing_iwad() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let old_mod_path = dir.path().join("old-location").join("mod.wad");
    let local_mod_path = dir.path().join("new-location.wad");
    std::fs::create_dir_all(old_mod_path.parent().unwrap()).unwrap();
    std::fs::write(&old_mod_path, b"mod!").unwrap();
    std::fs::write(&local_mod_path, b"mod!").unwrap();
    let sha = "e".repeat(64);
    let mut source = test_profile("src", "Traveling Profile");
    source.mods = vec![ModEntry {
        path: old_mod_path.clone(),
        enabled: true,
        kind: ModKind::Wad,
        title: Some("Traveling Mod".into()),
        sha256: Some(sha.clone()),
        size: 4,
        ..Default::default()
    }];
    let mut bundle = create_profile_bundle(
        &AppState {
            profiles: vec![source.clone()],
            ..Default::default()
        },
        &source,
    )
    .unwrap();
    bundle.loadout.as_mut().unwrap().iwad = Some(BundleIwad {
        name: "Missing Game".into(),
        path: dir.path().join("missing-iwad.wad"),
        game: GameFamily::Doom2,
        sha256: Some("f".repeat(64)),
        size: 123,
    });
    let target = test_profile("dst", "Target");
    let mut state = AppState {
        profiles: vec![target],
        mod_library: vec![ModEntry {
            path: local_mod_path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            title: Some("Library Title".into()),
            sha256: Some(sha),
            size: 4,
            ..Default::default()
        }],
        ..Default::default()
    };
    let outcome = apply_profile_bundle(&mut state, &paths, "dst", &bundle).unwrap();
    assert!(outcome.loadout_applied);
    assert_eq!(outcome.missing_iwad.as_deref(), Some("Missing Game"));
    assert!(outcome.missing_mods.is_empty());
    let target = state.profile("dst").unwrap();
    assert!(target.iwad_id.is_none());
    assert_eq!(target.mods.len(), 1);
    assert_eq!(target.mods[0].path, local_mod_path);
    assert!(target.mods[0].enabled);
    assert_eq!(target.mods[0].title.as_deref(), Some("Traveling Mod"));
}
