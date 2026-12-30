//! End-to-end workflow smoke test across WADlock's core library and the
//! headless `--launch` binary path: create a profile, create its desktop
//! shortcut, launch it with a fake engine, back up and restore saves, export
//! and import a profile bundle, and duplicate the profile with fresh saves.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use wadlock_core::model::{AppState, EngineKind, IwadSource, ProfileSource};
use wadlock_core::paths::AppPaths;
use wadlock_core::{backup, desktop, library, saves, state};

fn write_minimal_wad(path: &Path, header: &[u8; 4]) {
    let mut data = Vec::new();
    data.extend_from_slice(header);
    data.extend_from_slice(&0i32.to_le_bytes());
    data.extend_from_slice(&12i32.to_le_bytes());
    fs::write(path, data).unwrap();
}

#[test]
fn end_to_end_profile_shortcut_launch_backup_bundle_and_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let paths = AppPaths::with_root(root);
    paths.ensure().unwrap();

    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_wadlock"));
    assert!(app_bin.is_file(), "wadlock test binary is missing");

    let engine_args_log = root.join("engine-args.log");
    #[cfg(unix)]
    let fake_engine = root.join("fake-uzdoom");
    #[cfg(windows)]
    let fake_engine = root.join("fake-uzdoom.cmd");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(
            &fake_engine,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                engine_args_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_engine, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Rust's Windows Command runs batch files through cmd.exe with escaped
    // arguments; the fake engine echoes each received argument on its own line.
    #[cfg(windows)]
    fs::write(
        &fake_engine,
        format!(
            "@echo off\r\n:loop\r\nif \"%~1\"==\"\" goto end\r\n>>\"{}\" echo %~1\r\nshift\r\ngoto loop\r\n:end\r\n",
            engine_args_log.display()
        ),
    )
    .unwrap();

    let iwad_path = root.join("doom2.wad");
    let mod_path = root.join("cool.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    write_minimal_wad(&mod_path, b"PWAD");

    let mut state = AppState::default();
    state.engine.kind = EngineKind::System;
    state.engine.system_path = Some(fake_engine.clone());
    state.wayland_window_fix = false;

    let iwad = library::add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("DOOM II"),
        None,
    )
    .unwrap();
    let profile = library::create_profile(
        &mut state,
        &paths,
        Some("Workflow Test"),
        Some("End-to-end integration run"),
        &iwad.id,
        std::slice::from_ref(&mod_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let profile_id = profile.id.clone();
    {
        let profile = state.profile_mut(&profile_id).unwrap();
        profile
            .settings
            .overrides
            .insert("cl_showchat".into(), "0".into());
        profile.launch.skill = Some(3);
        profile.launch.map = "MAP01".into();
        profile.tags = vec!["Doom 2".into(), "Workflow".into()];
        profile.desktop.enabled = true;
    }

    // 1. Shortcut creation and validation. Linux writes a validated
    // freedesktop entry; Windows writes a Start Menu `.lnk` through the Shell
    // API with a generated multi-size `.ico` icon.
    #[cfg(target_os = "linux")]
    {
        let desktop_file = {
            let profile = state.profile(&profile_id).unwrap();
            let icon = profile.icon.as_ref().expect("generated profile icon");
            desktop::install_desktop(profile, &app_bin, icon, &paths).unwrap()
        };
        assert!(desktop_file.is_file());
        let desktop_text = fs::read_to_string(&desktop_file).unwrap();
        assert!(desktop_text.contains("--launch"));
        assert!(desktop_text.contains(&profile_id));
        assert!(desktop_text.contains(&format!("X-WADlock-Profile={profile_id}")));
    }
    #[cfg(target_os = "windows")]
    {
        let desktop_file = {
            let profile = state.profile(&profile_id).unwrap();
            let icon = profile.icon.as_ref().expect("generated profile icon");
            desktop::install_desktop(profile, &app_bin, icon, &paths).unwrap()
        };
        assert!(desktop_file.is_file());
        assert_eq!(
            desktop_file.extension().and_then(|ext| ext.to_str()),
            Some("lnk")
        );
        assert!(fs::metadata(&desktop_file).unwrap().len() > 32);
        let ico = paths
            .artwork_dir
            .join(format!("profile-{profile_id}-shortcut.ico"));
        assert!(ico.is_file());
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let profile = state.profile(&profile_id).unwrap();
        let icon = profile.icon.as_ref().expect("generated profile icon");
        let err = desktop::install_desktop(profile, &app_bin, icon, &paths).unwrap_err();
        assert!(err.to_string().contains("shortcut"), "{err}");
    }
    state::save_state(&paths, &mut state).unwrap();

    // 2. Launch through the same headless path the shortcut invokes.
    let output = Command::new(&app_bin)
        .args(["--launch", &profile_id])
        .env("HOME", root)
        .env("WADLOCK_HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "headless launch failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(&engine_args_log).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    // WADlock stores canonicalized IWAD/mod paths (on Windows that can carry
    // the `\\?\` verbatim prefix), so compare against canonicalized paths.
    let iwad_text = fs::canonicalize(&iwad_path).unwrap();
    let iwad_text = iwad_text.to_string_lossy();
    let mod_text = fs::canonicalize(&mod_path).unwrap();
    let mod_text = mod_text.to_string_lossy();
    assert!(
        lines
            .windows(2)
            .any(|pair| pair == ["-iwad", iwad_text.as_ref()]),
        "missing -iwad in {lines:?}"
    );
    assert!(
        lines
            .windows(2)
            .any(|pair| pair == ["-file", mod_text.as_ref()]),
        "missing -file in {lines:?}"
    );
    assert!(lines.contains(&"-config"));
    assert!(lines.windows(2).any(|pair| pair == ["-skill", "3"]));
    assert!(lines.windows(2).any(|pair| pair == ["+map", "MAP01"]));
    assert!(
        lines.windows(2).any(|pair| pair == ["+cl_showchat", "0"]),
        "missing profile override in {lines:?}"
    );
    assert!(paths.log_file.is_file());
    let mut loaded = state::load_state(&paths).unwrap().state;
    assert!(loaded.profile(&profile_id).unwrap().last_played.is_some());

    // 3. Save-game backup and restore with the automatic safety snapshot.
    let saves_dir = paths.profile_saves(&profile_id);
    fs::create_dir_all(&saves_dir).unwrap();
    let save_file = saves_dir.join("SAVEGAME0.DSS");
    fs::write(&save_file, b"original-save-data").unwrap();
    let zip_path = root.join("workflow-saves.zip");
    assert_eq!(
        saves::backup_saves_to_zip(&paths, &profile_id, &zip_path).unwrap(),
        1
    );
    fs::write(&save_file, b"mutated-save-data").unwrap();
    assert_eq!(saves::inspect_saves_zip(&zip_path).unwrap().file_count, 1);
    assert_eq!(
        saves::restore_saves_from_zip(&paths, &profile_id, &zip_path).unwrap(),
        1
    );
    assert_eq!(fs::read(&save_file).unwrap(), b"original-save-data");
    assert!(!saves::list_snapshots(&paths, &profile_id).is_empty());

    // 4. Export, read and apply a profile bundle to another profile.
    let bundle =
        backup::create_profile_bundle(&loaded, loaded.profile(&profile_id).unwrap()).unwrap();
    assert!(bundle.loadout.is_some());
    let bundle_path = root.join("workflow-bundle.json");
    backup::write_profile_bundle(&bundle_path, &bundle).unwrap();
    let read_bundle = backup::read_profile_bundle(&bundle_path).unwrap();
    let target = library::create_profile(
        &mut loaded,
        &paths,
        Some("Bundle Target"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let outcome =
        backup::apply_profile_bundle(&mut loaded, &paths, &target.id, &read_bundle).unwrap();
    assert!(outcome.loadout_applied);
    let target = loaded.profile(&target.id).unwrap();
    assert_eq!(target.launch.skill, Some(3));
    assert_eq!(target.launch.map, "MAP01");
    assert_eq!(target.iwad_id.as_deref(), Some(iwad.id.as_str()));
    assert_eq!(target.mods.len(), 1);
    assert_eq!(target.mods[0].path, fs::canonicalize(&mod_path).unwrap());
    assert_eq!(
        target
            .settings
            .overrides
            .get("cl_showchat")
            .map(String::as_str),
        Some("0")
    );
    assert_eq!(
        target.tags,
        vec!["Doom 2".to_string(), "Workflow".to_string()]
    );
    assert!(target.desktop.enabled);

    // 5. Duplicate the profile with fresh saves and copied artwork.
    let duplicate = library::duplicate_profile(&mut loaded, &paths, &profile_id).unwrap();
    assert_ne!(duplicate.id, profile_id);
    assert!(duplicate.title.starts_with("Workflow Test"));
    assert!(duplicate.desktop.desktop_file.is_none());
    assert!(
        !paths
            .profile_saves(&duplicate.id)
            .join("SAVEGAME0.DSS")
            .exists()
    );
    assert!(duplicate.banner.as_ref().is_some_and(|path| path.is_file()));
    assert!(duplicate.icon.as_ref().is_some_and(|path| path.is_file()));

    state::save_state(&paths, &mut loaded).unwrap();
    let reloaded = state::load_state(&paths).unwrap().state;
    assert_eq!(reloaded.profiles.len(), 3);
}
