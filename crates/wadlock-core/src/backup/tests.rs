use super::*;
use crate::keymap::{BindingKind, Keymap};
use crate::model::{DesktopIntegration, LaunchOptions, ProfileSource};
use std::collections::BTreeMap;

fn test_profile(id: &str, title: &str) -> Profile {
    Profile {
        id: id.to_string(),
        title: title.to_string(),
        description: String::new(),
        iwad_id: None,
        mods: Vec::new(),
        banner: None,
        icon: None,
        artwork_auto: true,
        banner_choices: Vec::new(),
        selected_banner: None,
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
fn profile_bundle_roundtrips_and_applies_configuration_only() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let mut source = test_profile("src", "Bundle Source");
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
        profiles: vec![source.clone(), target],
        ..Default::default()
    };
    let bundle = create_profile_bundle(&source).unwrap();
    assert_eq!(bundle.format, PROFILE_BUNDLE_FORMAT);
    assert!(!profile_bundle_summary(&bundle).is_empty());
    let path = dir.path().join("strength.json");
    write_profile_bundle(&path, &bundle).unwrap();
    let read = read_profile_bundle(&path).unwrap();
    assert_eq!(read.settings, bundle.settings);
    assert_eq!(read.launch, bundle.launch);
    assert_eq!(read.tags, bundle.tags);
    assert!(read.desktop_enabled);
    // The bundle JSON never contains profile/mods/IWAD paths.
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("mods"));
    assert!(!raw.contains("iwad_id"));

    let title = apply_profile_bundle(&mut state, &paths, "dst", &read).unwrap();
    assert_eq!(title, "Bundle Target");
    let target = state.profile("dst").unwrap();
    assert_eq!(target.id, "dst");
    assert_eq!(target.title, "Bundle Target");
    assert!(target.mods.is_empty());
    assert_eq!(target.settings, source.settings);
    assert_eq!(target.launch, source.launch);
    assert_eq!(target.tags, source.tags);
    assert!(target.desktop.enabled);
    assert!(target.ingame_cvars.is_empty());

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
    let mut bad = bundle;
    bad.launch.map = "../bad map".into();
    assert!(validate_profile_bundle(&bad).is_err());
}
