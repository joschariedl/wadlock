use super::*;
use crate::model::{Iwad, IwadSource};

fn write_minimal_wad(path: &Path, header: &[u8; 4]) {
    let mut data = Vec::new();
    data.extend_from_slice(header);
    data.extend_from_slice(&0i32.to_le_bytes());
    data.extend_from_slice(&12i32.to_le_bytes());
    fs::write(path, data).unwrap();
}

fn write_map_wad(path: &Path, maps: &[&str]) {
    let mut data = Vec::new();
    data.extend_from_slice(b"PWAD");
    data.extend_from_slice(&(maps.len() as i32).to_le_bytes());
    data.extend_from_slice(&12i32.to_le_bytes());
    for map in maps {
        data.extend_from_slice(&12i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        let mut name = [0u8; 8];
        let bytes = map.as_bytes();
        let len = bytes.len().min(8);
        name[..len].copy_from_slice(&bytes[..len]);
        data.extend_from_slice(&name);
    }
    fs::write(path, data).unwrap();
}

#[test]
fn add_iwad_create_profile_and_add_mod() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("freedoom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let mod_path = dir.path().join("cool_maps.wad");
    write_minimal_wad(&mod_path, b"PWAD");

    let iwad: Iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    assert_eq!(iwad.name, "Freedoom: Phase 2");
    assert_eq!(iwad.game, GameFamily::Doom2);
    assert_eq!(iwad.artwork_version, ARTWORK_VERSION);

    let profile = create_profile(
        &mut state,
        &paths,
        None,
        None,
        &iwad.id,
        std::slice::from_ref(&mod_path),
        ProfileSource::Custom,
    )
    .unwrap();
    assert_eq!(profile.mods.len(), 1);
    assert!(profile.banner.as_ref().unwrap().exists());
    assert!(profile.icon.as_ref().unwrap().exists());
    assert!(paths.profile_dir(&profile.id).is_dir());
    assert!(!paths.profile_saves(&profile.id).exists());

    let id = profile.id.clone();
    add_mod(&mut state, &paths, &id, &mod_path).unwrap_err();
    let other = dir.path().join("other.pk3");
    fs::write(&other, b"not a zip yet").unwrap();
    add_mod(&mut state, &paths, &id, &other).unwrap();
    assert_eq!(state.profile(&id).unwrap().mods.len(), 2);
    move_mod(&mut state, &paths, &id, 1, -1).unwrap();
    set_mod_enabled(&mut state, &paths, &id, 0, false).unwrap();
    assert!(!state.profile(&id).unwrap().mods[0].enabled);
}

#[test]
fn stale_iwad_artwork_regenerates_at_current_size() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom II"),
        None,
    )
    .unwrap();
    let banner = iwad.banner.clone().unwrap();
    // Simulate artwork from the earlier 16:9 blurred-border renderer.
    let stale = image::RgbaImage::from_pixel(1280, 720, image::Rgba([10, 20, 30, 255]));
    stale.save(&banner).unwrap();
    state.iwad_mut(&iwad.id).unwrap().artwork_version = 0;

    regenerate_iwad_art(&mut state, &paths, &iwad.id).unwrap();
    let updated = state.iwad(&iwad.id).unwrap();
    assert_eq!(updated.artwork_version, ARTWORK_VERSION);
    let regenerated = image::open(updated.banner.as_ref().unwrap()).unwrap();
    assert_eq!(
        (regenerated.width(), regenerated.height()),
        (crate::artwork::BANNER_W, crate::artwork::BANNER_H)
    );
}

#[test]
fn selecting_extracted_banner_updates_profile_and_auto_mode() {
    use std::io::{Cursor, Write};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom II"),
        None,
    )
    .unwrap();
    let zip_path = dir.path().join("art.pk3");
    let file = std::fs::File::create(&zip_path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, color) in [
        ("Graphics/TITLEPIC.png", [200, 30, 30, 255]),
        ("Graphics/INTERPIC.png", [30, 60, 200, 255]),
    ] {
        let img = image::RgbaImage::from_pixel(80, 50, image::Rgba(color));
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        writer.start_file(name, options).unwrap();
        writer.write_all(png.get_ref()).unwrap();
    }
    writer.finish().unwrap();

    let profile = create_profile(
        &mut state,
        &paths,
        Some("Art Test"),
        None,
        &iwad.id,
        std::slice::from_ref(&zip_path),
        ProfileSource::Custom,
    )
    .unwrap();
    assert!(profile.banner_choices_scanned);
    assert_eq!(profile.artwork_version, ARTWORK_VERSION);
    assert_eq!(profile.banner_choices.len(), 2);
    assert_eq!(profile.banner_choices[0].asset, "TITLEPIC");
    assert_eq!(profile.banner, Some(profile.banner_choices[0].path.clone()));
    let chosen = profile
        .banner_choices
        .iter()
        .find(|choice| choice.asset == "INTERPIC")
        .unwrap()
        .clone();

    select_profile_banner(&mut state, &paths, &profile.id, &chosen.id).unwrap();
    let updated = state.profile(&profile.id).unwrap();
    assert_eq!(updated.selected_banner.as_deref(), Some(chosen.id.as_str()));
    assert_eq!(updated.banner.as_ref(), Some(&chosen.path));
    assert!(updated.artwork_auto);
    assert!(updated.icon_auto);
    assert!(select_profile_banner(&mut state, &paths, &profile.id, "missing").is_err());

    // A custom icon survives picking an extracted banner from the gallery and
    // later automatic banner refreshes.
    let icon_source = dir.path().join("custom-icon.png");
    image::RgbaImage::from_fn(64, 48, |x, y| {
        if x > 8 && x < 56 && y > 6 && y < 42 {
            image::Rgba([240, 20, 200, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    })
    .save(&icon_source)
    .unwrap();
    apply_custom_art(&mut state, &paths, &profile.id, None, Some(&icon_source)).unwrap();
    let with_icon = state.profile(&profile.id).unwrap().clone();
    let custom_icon = with_icon.icon.clone().unwrap();
    assert!(
        custom_icon
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-icon-custom.png"))
    );
    assert!(custom_icon.is_file());
    let saved_icon = image::open(&custom_icon).unwrap().to_rgba8();
    assert_eq!(saved_icon.dimensions(), (512, 512));
    assert_eq!(
        saved_icon.get_pixel(0, 0).0[3],
        255,
        "quick-launch/desktop custom icon keeps its generated background"
    );
    let custom_logo = paths
        .artwork_dir
        .join(format!("profile-{}-logo-custom.png", profile.id));
    let saved_logo = image::open(&custom_logo).unwrap().to_rgba8();
    assert_eq!(saved_logo.dimensions(), (512, 512));
    assert_eq!(
        saved_logo.get_pixel(0, 0).0[3],
        0,
        "transparent header logo must not gain a generated background"
    );
    assert_eq!(saved_logo.get_pixel(256, 256).0, [240, 20, 200, 255]);
    assert!(!with_icon.icon_auto);
    assert!(with_icon.artwork_auto);
    assert!(with_icon.icon_bg_shortcut);
    assert!(!with_icon.icon_bg_header);
    assert!(with_icon.icon_bg_quick_launch);
    assert!(with_icon.icon_bg_profile_card);
    let clear_icon = paths
        .artwork_dir
        .join(format!("profile-{}-icon-clear.png", profile.id));
    let saved_clear = image::open(&clear_icon).unwrap().to_rgba8();
    assert_eq!(saved_clear.dimensions(), (512, 512));
    assert_eq!(
        saved_clear.get_pixel(0, 0).0[3],
        0,
        "transparent square icon must keep a padded transparent background"
    );
    assert_eq!(saved_clear.get_pixel(256, 256).0, [240, 20, 200, 255]);
    assert_eq!(
        profile_icon_path(&paths, &with_icon, true).as_ref(),
        Some(&custom_icon)
    );
    assert_eq!(
        profile_icon_path(&paths, &with_icon, false),
        Some(clear_icon.clone())
    );
    assert_eq!(
        ensure_profile_icon(&mut state, &paths, &profile.id).unwrap(),
        custom_icon
    );
    state.profile_mut(&profile.id).unwrap().icon_bg_shortcut = false;
    assert_eq!(
        ensure_profile_icon(&mut state, &paths, &profile.id).unwrap(),
        clear_icon
    );
    state.profile_mut(&profile.id).unwrap().icon_bg_shortcut = true;

    let hero_path = crate::artwork::profile_hero_path(&paths, &profile.id);
    let hero_transparent = fs::read(&hero_path).unwrap();
    state.profile_mut(&profile.id).unwrap().icon_bg_header = true;
    refresh_profile_hero_for_profile(&state, &paths, &profile.id).unwrap();
    let hero_with_bg = fs::read(&hero_path).unwrap();
    assert_ne!(hero_with_bg, hero_transparent);
    state.profile_mut(&profile.id).unwrap().icon_bg_header = false;
    refresh_profile_hero_for_profile(&state, &paths, &profile.id).unwrap();
    assert_eq!(fs::read(&hero_path).unwrap(), hero_transparent);

    // Map files (including playlist-managed mapsets) must not supply profile
    // artwork: adding a map pack with a large M_DOOM must not replace the
    // profile's logo or add it to the banner choices.
    assert!(!crate::artwork::profile_logo_path(&paths, &profile.id).exists());
    let map_zip_path = dir.path().join("map-art.pk3");
    let map_file = std::fs::File::create(&map_zip_path).unwrap();
    let mut map_writer = zip::ZipWriter::new(map_file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let map_logo = image::RgbaImage::from_pixel(160, 100, image::Rgba([250, 230, 20, 255]));
    let mut map_logo_png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(map_logo)
        .write_to(&mut map_logo_png, image::ImageFormat::Png)
        .unwrap();
    map_writer
        .start_file("Graphics/M_DOOM.png", options)
        .unwrap();
    map_writer.write_all(map_logo_png.get_ref()).unwrap();
    map_writer.finish().unwrap();
    let mut map_entry = prepare_mod_entry(&map_zip_path).unwrap();
    map_entry.enabled = true;
    state
        .profile_mut(&profile.id)
        .unwrap()
        .map_files
        .push(map_entry);
    let map_iwad = state.iwad(&iwad.id).unwrap().clone();
    refresh_auto_art(state.profile_mut(&profile.id).unwrap(), &map_iwad, &paths);
    assert!(
        !crate::artwork::profile_logo_path(&paths, &profile.id).exists(),
        "map playlist files must not become the profile logo"
    );
    assert!(
        state
            .profile(&profile.id)
            .unwrap()
            .banner_choices
            .iter()
            .all(|choice| choice.asset != "M_DOOM"),
        "map playlist files must not inject banner choices"
    );

    let title_choice = state.profile(&profile.id).unwrap().banner_choices[0].clone();
    select_profile_banner(&mut state, &paths, &profile.id, &title_choice.id).unwrap();
    let switched = state.profile(&profile.id).unwrap();
    assert_eq!(
        switched.selected_banner.as_deref(),
        Some(title_choice.id.as_str())
    );
    assert_eq!(switched.banner.as_ref(), Some(&title_choice.path));
    assert_eq!(switched.icon.as_ref(), Some(&custom_icon));
    assert!(custom_icon.is_file());
    assert!(!switched.icon_auto);
    assert!(switched.artwork_auto);

    let refresh_iwad = state.iwad(&iwad.id).unwrap().clone();
    refresh_auto_art(
        state.profile_mut(&profile.id).unwrap(),
        &refresh_iwad,
        &paths,
    );
    let refreshed_icon = state.profile(&profile.id).unwrap();
    assert_eq!(refreshed_icon.icon.as_ref(), Some(&custom_icon));
    assert!(custom_icon.is_file());
    assert!(!refreshed_icon.icon_auto);
    assert_eq!(
        fs::read(&hero_path).unwrap(),
        hero_transparent,
        "automatic refresh and explicit hero refresh must trim custom logo padding identically"
    );

    // Picking an extracted banner while only the banner is custom returns the
    // banner to automatic mode and restores the automatic icon.
    let auto_icon = paths
        .artwork_dir
        .join(format!("profile-{}-icon-auto.png", profile.id));
    {
        let current = state.profile_mut(&profile.id).unwrap();
        current.artwork_auto = false;
        current.icon_auto = true;
        current.icon = Some(auto_icon.clone());
        current.banner = Some(dir.path().join("custom-banner.png"));
    }
    select_profile_banner(&mut state, &paths, &profile.id, &chosen.id).unwrap();
    let restored = state.profile(&profile.id).unwrap();
    assert!(restored.artwork_auto);
    assert_eq!(
        restored.selected_banner.as_deref(),
        Some(chosen.id.as_str())
    );
    assert_eq!(restored.banner.as_ref(), Some(&chosen.path));
    assert_eq!(restored.icon, Some(auto_icon));
    assert!(restored.icon_auto);

    // Explicit regeneration returns to the automatic default banner.
    regenerate_art(&mut state, &paths, &profile.id).unwrap();
    let regenerated = state.profile(&profile.id).unwrap();
    assert_eq!(regenerated.selected_banner, None);
    assert!(regenerated.icon_auto);
    assert_eq!(
        regenerated.banner.as_ref(),
        Some(&regenerated.banner_choices[0].path)
    );

    // Disabling the only source removes the chosen option and clears the
    // stale preference, falling back to generated artwork.
    set_mod_enabled(&mut state, &paths, &profile.id, 0, false).unwrap();
    let refreshed = state.profile(&profile.id).unwrap();
    assert!(refreshed.banner_choices.is_empty());
    assert_eq!(refreshed.selected_banner, None);
    assert_eq!(
        refreshed.banner,
        Some(
            paths
                .artwork_dir
                .join(format!("profile-{}-banner-auto.png", profile.id))
        )
    );

    // Adding another mod scans its graphics into the option galleries but
    // keeps the currently set banner, background, icon and hero untouched.
    let extra_art_path = dir.path().join("extra-art.pk3");
    let extra_file = std::fs::File::create(&extra_art_path).unwrap();
    let mut extra_writer = zip::ZipWriter::new(extra_file);
    let extra_options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let extra_img = image::RgbaImage::from_pixel(160, 100, image::Rgba([30, 190, 220, 255]));
    let mut extra_png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(extra_img)
        .write_to(&mut extra_png, image::ImageFormat::Png)
        .unwrap();
    extra_writer
        .start_file("Graphics/TITLEPIC.png", extra_options)
        .unwrap();
    extra_writer.write_all(extra_png.get_ref()).unwrap();
    extra_writer.finish().unwrap();
    let mut extra_entry = prepare_mod_entry(&extra_art_path).unwrap();
    extra_entry.enabled = true;
    add_prepared_mod_without_art(&mut state, &profile.id, extra_entry).unwrap();
    let before = state.profile(&profile.id).unwrap().clone();
    let hero_path = crate::artwork::profile_hero_path(&paths, &profile.id);
    let hero_before = fs::read(&hero_path).unwrap();
    let choices = prepare_profile_art_choices(
        state.profile(&profile.id).unwrap(),
        state.iwad(&iwad.id),
        &paths,
    )
    .unwrap();
    assert_eq!(choices.banner_choices.len(), 1);
    assert_eq!(choices.banner_choices[0].asset, "TITLEPIC");
    assert_eq!(choices.background_choices.len(), 1);
    apply_profile_art_choices(state.profile_mut(&profile.id).unwrap(), Ok(choices)).unwrap();
    let after = state.profile(&profile.id).unwrap();
    assert_eq!(after.banner, before.banner);
    assert_eq!(after.background, before.background);
    assert_eq!(after.icon, before.icon);
    assert_eq!(fs::read(&hero_path).unwrap(), hero_before);
    assert_eq!(after.banner_choices.len(), 1);
    assert_eq!(after.banner_choices[0].asset, "TITLEPIC");
    assert_eq!(after.background_choices.len(), 1);
}

#[test]
fn background_artwork_is_decoupled_from_banner_and_custom_actions() {
    use std::io::{Cursor, Write};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom II"),
        None,
    )
    .unwrap();
    let zip_path = dir.path().join("bg.pk3");
    let file = std::fs::File::create(&zip_path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, color) in [
        ("Graphics/TITLEPIC.png", [200, 30, 30, 255]),
        ("Graphics/INTERPIC.png", [30, 60, 200, 255]),
    ] {
        let img = image::RgbaImage::from_pixel(160, 100, image::Rgba(color));
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        writer.start_file(name, options).unwrap();
        writer.write_all(png.get_ref()).unwrap();
    }
    // Include a WAD-style logo so the hero's transparent extracted loop is
    // kept across background changes.
    let logo = image::RgbaImage::from_pixel(64, 48, image::Rgba([250, 80, 210, 255]));
    let mut logo_png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(logo)
        .write_to(&mut logo_png, image::ImageFormat::Png)
        .unwrap();
    writer.start_file("Graphics/M_DOOM.png", options).unwrap();
    writer.write_all(logo_png.get_ref()).unwrap();
    writer.finish().unwrap();

    let profile = create_profile(
        &mut state,
        &paths,
        Some("Background Test"),
        None,
        &iwad.id,
        std::slice::from_ref(&zip_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let id = profile.id.clone();
    let hero_path = crate::artwork::profile_hero_path(&paths, &id);
    let initial = state.profile(&id).unwrap();
    assert!(initial.banner.is_some());
    assert!(initial.background.is_some());
    assert!(initial.background_auto);
    assert!(initial.artwork_auto);
    assert!(crate::artwork::profile_logo_path(&paths, &id).is_file());
    assert_eq!(initial.background_choices.len(), 2);
    assert!(
        initial
            .background_choices
            .iter()
            .all(|choice| choice.label != "Logo")
    );
    let initial_background = initial.background.clone().unwrap();
    let hero_before = fs::read(&hero_path).unwrap();

    let inter_banner = initial
        .banner_choices
        .iter()
        .find(|choice| choice.asset == "INTERPIC")
        .unwrap()
        .clone();
    let inter_background = initial
        .background_choices
        .iter()
        .find(|choice| choice.asset == "INTERPIC")
        .unwrap()
        .clone();

    // Switching the banner leaves background artwork and hero untouched.
    select_profile_banner(&mut state, &paths, &id, &inter_banner.id).unwrap();
    let after_banner = state.profile(&id).unwrap();
    assert_eq!(after_banner.banner, Some(inter_banner.path.clone()));
    assert_eq!(after_banner.background, Some(initial_background.clone()));
    assert_eq!(after_banner.selected_background, None);
    assert_eq!(fs::read(&hero_path).unwrap(), hero_before);

    // Switching the background updates background + hero and leaves the
    // selected banner untouched.
    select_profile_background(&mut state, &paths, &id, &inter_background.id).unwrap();
    let after_background = state.profile(&id).unwrap();
    assert_eq!(
        after_background.background,
        Some(inter_background.path.clone())
    );
    assert_eq!(
        after_background.selected_background.as_deref(),
        Some(inter_background.id.as_str())
    );
    assert!(after_background.background_auto);
    assert_eq!(after_background.banner, Some(inter_banner.path.clone()));
    assert_eq!(
        after_background.selected_banner.as_deref(),
        Some(inter_banner.id.as_str())
    );
    assert_ne!(fs::read(&hero_path).unwrap(), hero_before);
    // Re-rendering the hero from the background keeps the extracted WAD logo
    // artifact and draws it directly in the header panel (not the square icon
    // fallback, which would be vignetted/darkened and contain far fewer exact
    // logo pixels).
    assert!(crate::artwork::profile_logo_path(&paths, &id).is_file());
    let hero_img = image::open(&hero_path).unwrap().to_rgba8();
    let logo_pixels = hero_img
        .pixels()
        .filter(|pixel| pixel.0 == [250, 80, 210, 255])
        .count();
    assert!(
        logo_pixels > 1000,
        "header hero should keep the extracted WAD logo, found {logo_pixels} logo pixels"
    );

    // Custom background is cropped to 16:9 and leaves banner/icon auto mode
    // untouched.
    let custom_source = dir.path().join("custom-background.png");
    image::RgbaImage::from_pixel(320, 180, image::Rgba([220, 130, 30, 255]))
        .save(&custom_source)
        .unwrap();
    let custom_background = prepare_custom_background(&paths, &id, &custom_source).unwrap();
    let custom_img = image::open(&custom_background).unwrap();
    assert_eq!(
        (custom_img.width(), custom_img.height()),
        (crate::artwork::BACKGROUND_W, crate::artwork::BACKGROUND_H)
    );
    apply_prepared_custom_background(&mut state, &paths, &id, custom_background.clone()).unwrap();
    let custom_bg_profile = state.profile(&id).unwrap();
    assert!(!custom_bg_profile.background_auto);
    assert_eq!(
        custom_bg_profile.background,
        Some(custom_background.clone())
    );
    assert_eq!(custom_bg_profile.selected_background, None);
    assert!(custom_bg_profile.artwork_auto);
    assert_eq!(custom_bg_profile.banner, Some(inter_banner.path.clone()));
    let hero_custom_bg = fs::read(&hero_path).unwrap();

    // Applying a custom banner does not change custom background or header.
    let custom_banner_source = dir.path().join("custom-banner.png");
    image::RgbaImage::from_pixel(320, 200, image::Rgba([90, 40, 160, 255]))
        .save(&custom_banner_source)
        .unwrap();
    apply_custom_art(&mut state, &paths, &id, Some(&custom_banner_source), None).unwrap();
    let custom_banner_profile = state.profile(&id).unwrap();
    assert!(!custom_banner_profile.artwork_auto);
    assert!(!custom_banner_profile.background_auto);
    assert_eq!(custom_banner_profile.background, Some(custom_background));
    assert_eq!(fs::read(&hero_path).unwrap(), hero_custom_bg);
    let custom_banner_path = custom_banner_profile.banner.clone();

    // Resetting only the background re-enables automatic background artwork
    // while preserving the custom banner/icon selection.
    reset_profile_background(&mut state, &id).unwrap();
    let reset = state.profile(&id).unwrap();
    assert!(reset.background_auto);
    assert_eq!(reset.selected_background, None);
    assert!(!reset.artwork_auto);
    let prepared =
        prepare_profile_art(state.profile(&id).unwrap(), state.iwad(&iwad.id), &paths).unwrap();
    let auto_background = prepared.background.clone();
    apply_profile_art(state.profile_mut(&id).unwrap(), Ok(prepared)).unwrap();
    let updated = state.profile(&id).unwrap();
    assert_eq!(updated.background, Some(auto_background));
    assert!(updated.background_auto);
    assert_eq!(updated.banner, custom_banner_path);
    assert!(!updated.artwork_auto);
    let updated_background = updated.background.clone();

    let copy = duplicate_profile(&mut state, &paths, &id).unwrap();
    assert!(copy.background.as_ref().is_some_and(|path| path.is_file()));
    assert_ne!(copy.background, updated_background);
    assert!(copy.background_choices.is_empty());
}

#[test]
fn map_playlist_add_all_maps_skips_existing_and_preserves_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::default();
    let map_path = dir.path().join("campaign.wad");
    write_map_wad(&map_path, &["E1M1", "E1M2", "E1M3"]);
    let entry = prepare_mod_entry(&map_path).unwrap();
    assert_eq!(entry.maps.len(), 3);
    add_prepared_library_mod(&mut state, entry).unwrap();
    let canonical = state.mod_library[0].path.clone();
    let playlist_id = create_map_playlist(&mut state, "Campaign", "").unwrap();

    assert_eq!(
        map_playlist_add_all_maps(&mut state, &playlist_id, &canonical).unwrap(),
        3
    );
    let playlist = &state.map_playlists[0];
    assert_eq!(
        playlist
            .entries
            .iter()
            .map(|entry| entry.map.as_str())
            .collect::<Vec<_>>(),
        vec!["E1M1", "E1M2", "E1M3"]
    );
    assert_eq!(
        map_playlist_add_all_maps(&mut state, &playlist_id, &canonical).unwrap(),
        0
    );
    assert_eq!(state.map_playlists[0].entries.len(), 3);

    map_playlist_remove_entry(&mut state, &playlist_id, 1).unwrap();
    assert_eq!(
        map_playlist_add_all_maps(&mut state, &playlist_id, &canonical).unwrap(),
        1
    );
    let playlist = &state.map_playlists[0];
    assert_eq!(
        playlist
            .entries
            .iter()
            .map(|entry| entry.map.as_str())
            .collect::<Vec<_>>(),
        vec!["E1M1", "E1M3", "E1M2"]
    );

    let unknown = dir.path().join("unknown.wad");
    write_map_wad(&unknown, &["MAP01"]);
    assert!(map_playlist_add_all_maps(&mut state, &playlist_id, &unknown).is_err());
    assert!(map_playlist_add_all_maps(&mut state, "missing-playlist", &canonical).is_err());
}

#[test]
fn profile_map_files_are_scanned_but_stay_out_of_visible_loadout() {
    use crate::compat;

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom II"),
        None,
    )
    .unwrap();
    let normal_path = dir.path().join("normal_mod.wad");
    write_minimal_wad(&normal_path, b"PWAD");
    let map_path = dir.path().join("hybrid_maps.pk3");
    write_map_wad(&map_path, &["MAP01"]);
    let mut map_entry = prepare_mod_entry(&map_path).unwrap();
    map_entry.map_only = false;
    add_prepared_library_mod(&mut state, map_entry).unwrap();
    let canonical_map = state
        .mod_library
        .iter()
        .find(|entry| entry.path.ends_with("hybrid_maps.pk3"))
        .unwrap()
        .path
        .clone();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Maps only"),
        None,
        &iwad.id,
        std::slice::from_ref(&normal_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let profile_id = profile.id.clone();

    add_profile_map_file(&mut state, &profile_id, &canonical_map).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert!(
        !library_candidates_for_profile(&state, profile)
            .iter()
            .any(|entry| entry.path == canonical_map)
    );
    assert_eq!(profile.mods.len(), 1);
    assert_eq!(profile.map_files.len(), 1);
    assert_eq!(profile.map_files[0].path, canonical_map);
    assert!(!profile.map_files[0].playlist_managed);
    assert_eq!(
        profile
            .all_mods()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>(),
        vec![
            fs::canonicalize(&normal_path).unwrap(),
            canonical_map.clone()
        ]
    );
    let checked = compat::inspect_profile_reusing(profile, None, &HashSet::new());
    assert_eq!(checked.len(), 2);
    assert_eq!(checked[1].path, canonical_map);

    set_profile_map_file_enabled(&mut state, &profile_id, 0, false).unwrap();
    assert!(!state.profile(&profile_id).unwrap().map_files[0].enabled);
    // Re-adding enables it again without touching the visible loadout.
    add_profile_map_file(&mut state, &profile_id, &canonical_map).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert!(profile.map_files[0].enabled);
    assert_eq!(profile.mods.len(), 1);
    assert_eq!(library_mod_usage(&state, &canonical_map), 1);
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&canonical_map)).unwrap();
    assert_eq!(outcome.forgotten, vec![canonical_map.clone()]);
    assert!(state.profile(&profile_id).unwrap().map_files.is_empty());
    assert!(
        state
            .mod_library
            .iter()
            .all(|entry| entry.path != canonical_map)
    );
    assert!(map_path.is_file());
}

#[test]
fn playlist_map_files_replace_playlist_entries_and_keep_manual_map_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom"),
        None,
    )
    .unwrap();
    let manual_path = dir.path().join("manual_map.wad");
    write_map_wad(&manual_path, &["E1M1"]);
    let first_path = dir.path().join("first.wad");
    write_map_wad(&first_path, &["E1M2"]);
    let second_path = dir.path().join("second.wad");
    write_map_wad(&second_path, &["E1M3"]);
    for path in [&manual_path, &first_path, &second_path] {
        add_prepared_library_mod(&mut state, prepare_mod_entry(path).unwrap()).unwrap();
    }
    let lib_path = |state: &AppState, name: &str| {
        state
            .mod_library
            .iter()
            .find(|entry| entry.path.ends_with(name))
            .unwrap()
            .path
            .clone()
    };
    let manual = lib_path(&state, "manual_map.wad");
    let first = lib_path(&state, "first.wad");
    let second = lib_path(&state, "second.wad");
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Playlist separation"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let profile_id = profile.id.clone();
    add_profile_map_file(&mut state, &profile_id, &manual).unwrap();
    let playlist_id = create_map_playlist(&mut state, "Run", "").unwrap();
    map_playlist_add_entry(&mut state, &playlist_id, &first, "E1M2").unwrap();
    map_playlist_add_entry(&mut state, &playlist_id, &second, "E1M3").unwrap();

    apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert!(profile.mods.is_empty());
    assert_eq!(
        profile
            .map_files
            .iter()
            .map(|entry| (entry.path.clone(), entry.playlist_managed))
            .collect::<Vec<_>>(),
        vec![
            (manual.clone(), false),
            (first.clone(), true),
            (second.clone(), true)
        ]
    );
    assert!(profile.map_files.iter().all(|entry| entry.enabled));

    // Re-applying after reordering replaces only playlist-managed files.
    map_playlist_move_entry(&mut state, &playlist_id, 1, -1).unwrap();
    apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert_eq!(
        profile
            .map_files
            .iter()
            .map(|entry| (entry.path.clone(), entry.playlist_managed))
            .collect::<Vec<_>>(),
        vec![
            (manual.clone(), false),
            (second.clone(), true),
            (first.clone(), true)
        ]
    );
    assert_eq!(profile.launch.map, "E1M3");

    apply_map_playlist_to_profile(&mut state, &profile_id, None).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert_eq!(profile.map_files.len(), 1);
    assert_eq!(profile.map_files[0].path, manual);
    assert!(!profile.map_files[0].playlist_managed);
}

#[test]
fn map_pack_names_trim_persist_and_prune_with_last_map_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::default();
    let pack_dir = dir.path().join("My Maps");
    fs::create_dir_all(&pack_dir).unwrap();
    let first = pack_dir.join("a.wad");
    let second = pack_dir.join("b.wad");
    write_map_wad(&first, &["MAP01"]);
    write_map_wad(&second, &["MAP02"]);
    for path in [&first, &second] {
        let prepared = prepare_mod_entry(path).unwrap();
        assert!(prepared.map_only);
        add_prepared_library_mod(&mut state, prepared).unwrap();
    }
    let canonical_dir = fs::canonicalize(&pack_dir).unwrap();
    assert_eq!(map_pack_name(&state, &canonical_dir), "My Maps");

    assert!(set_map_pack_name(&mut state, &canonical_dir, "  ").is_ok());
    assert!(state.map_pack_names.is_empty());
    assert_eq!(map_pack_name(&state, &canonical_dir), "My Maps");

    assert!(
        set_map_pack_name(
            &mut state,
            &canonical_dir,
            "  Chapter One\nsecond line ignored  "
        )
        .is_ok()
    );
    assert_eq!(map_pack_name(&state, &canonical_dir), "Chapter One");
    assert_eq!(state.map_pack_names.len(), 1);

    let long = "x".repeat(100);
    set_map_pack_name(&mut state, &canonical_dir, &long).unwrap();
    let stored = map_pack_name(&state, &canonical_dir);
    assert_eq!(stored.chars().count(), 80);
    assert!(stored.starts_with(&"x".repeat(70)));
    let missing = dir.path().join("missing");
    assert!(set_map_pack_name(&mut state, &missing, "Nope").is_err());

    let canonical_first = fs::canonicalize(&first).unwrap();
    let canonical_second = fs::canonicalize(&second).unwrap();
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&canonical_first)).unwrap();
    assert_eq!(outcome.removed_map_pack_names, 0);
    assert_eq!(map_pack_name(&state, &canonical_dir), stored);
    let outcome =
        forget_library_files(&mut state, std::slice::from_ref(&canonical_second)).unwrap();
    assert_eq!(outcome.removed_map_pack_names, 1);
    assert!(state.map_pack_names.is_empty());
    assert_eq!(map_pack_name(&state, &canonical_dir), "My Maps");
    assert!(set_map_pack_name(&mut state, &canonical_dir, "Gone").is_err());
}

#[test]
fn iwad_cannot_be_added_as_mod() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::default();
    let a = dir.path().join("a.wad");
    let b = dir.path().join("b.wad");
    write_minimal_wad(&a, b"IWAD");
    write_minimal_wad(&b, b"PWAD");
    let paths = AppPaths::with_root(dir.path());
    let iwad = add_iwad(
        &mut state,
        &paths,
        &a,
        IwadSource::Imported,
        Some("A"),
        None,
    )
    .unwrap();
    let err = create_profile(
        &mut state,
        &paths,
        None,
        None,
        &iwad.id,
        std::slice::from_ref(&a),
        ProfileSource::Custom,
    );
    assert!(err.is_err());
}

#[test]
fn playtime_tags_and_deferred_art_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    let heretic_path = dir.path().join("heretic.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    write_minimal_wad(&heretic_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let heretic = add_iwad(
        &mut state,
        &paths,
        &heretic_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Playtest"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let id = profile.id.clone();
    assert_eq!(state.profile(&id).unwrap().tags, vec!["Doom 2"]);

    {
        let profile = state.profile_mut(&id).unwrap();
        record_play_start(profile, 100);
        record_play_start(profile, 50);
        assert_eq!(profile.last_played, Some(100));
        assert_eq!(
            profile.active_play.as_ref().map(|play| play.started_at),
            Some(50)
        );
        assert!(record_playtime(profile, 0));
        assert!(profile.active_play.is_none());
        assert!(!record_playtime(profile, 0));
        assert!(record_playtime(profile, 3661));
        assert!(record_playtime(profile, 5));
        assert_eq!(profile.playtime_secs, 3666);
        // Simulate stale artwork so we can verify deferred mutations do
        // not refresh synchronously.
        profile.banner_choices_scanned = false;
        profile.artwork_version = 0;
    }
    let extra_path = dir.path().join("extra.wad");
    write_minimal_wad(&extra_path, b"PWAD");
    add_mod_without_art(&mut state, &paths, &id, &extra_path).unwrap();
    assert!(!state.profile(&id).unwrap().banner_choices_scanned);
    assert_eq!(state.profile(&id).unwrap().artwork_version, 0);

    let prepared =
        prepare_profile_art(state.profile(&id).unwrap(), state.iwad(&iwad.id), &paths).unwrap();
    apply_profile_art(state.profile_mut(&id).unwrap(), Ok(prepared)).unwrap();
    assert!(state.profile(&id).unwrap().banner_choices_scanned);
    assert_eq!(state.profile(&id).unwrap().artwork_version, ARTWORK_VERSION);

    set_profile_iwad_without_art(&mut state, &paths, &id, &heretic.id).unwrap();
    assert_eq!(state.profile(&id).unwrap().tags, vec!["Heretic"]);

    // Editable custom tags deduplicate case-insensitively and survive IWAD
    // changes instead of being overwritten by the auto family tag.
    update_profile_details(
        state.profile_mut(&id).unwrap(),
        "Playtest",
        "Description",
        "Doom 2, My Tag, my tag, , ",
    )
    .unwrap();
    assert_eq!(
        state.profile(&id).unwrap().tags,
        vec!["Doom 2".to_string(), "My Tag".to_string()]
    );
    set_profile_iwad_without_art(&mut state, &paths, &id, &iwad.id).unwrap();
    assert_eq!(
        state.profile(&id).unwrap().tags,
        vec!["Doom 2".to_string(), "My Tag".to_string()]
    );
}

#[test]
fn external_mod_edit_rehashes_and_backfills_legacy_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let mod_path = dir.path().join("edit_me.wad");
    write_minimal_wad(&mod_path, b"PWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Rehash"),
        None,
        &iwad.id,
        std::slice::from_ref(&mod_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let id = profile.id.clone();
    let original = state.profile(&id).unwrap().mods[0].clone();
    assert!(original.sha256.is_some());
    assert_eq!(original.size, 12);
    assert!(original.file_mtime.is_some());

    // Unchanged file: no work, no update.
    let mut profile = state.profile(&id).unwrap().clone();
    assert!(refresh_changed_mod_metadata(&mut profile).is_empty());

    // External edit: rewrite with a larger PWAD; hashes and size update.
    write_minimal_wad(&mod_path, b"PWAD");
    let mut bytes = std::fs::read(&mod_path).unwrap();
    bytes.extend_from_slice(&[0u8; 8]);
    std::fs::write(&mod_path, bytes).unwrap();
    let mut profile = state.profile(&id).unwrap().clone();
    let updates = refresh_changed_mod_metadata(&mut profile);
    assert_eq!(updates.len(), 1);
    assert!(updates[0].content_changed);
    assert_eq!(updates[0].size, 20);
    assert_ne!(updates[0].sha256, original.sha256);
    assert_eq!(profile.mods[0].sha256, updates[0].sha256);
    assert_eq!(profile.mods[0].size, 20);
    assert!(refresh_changed_mod_metadata(&mut profile).is_empty());

    // Old state files lack timestamps: adopt them without a forced rehash
    // when the recorded size still matches.
    profile.mods[0].file_mtime = None;
    profile.mods[0].file_ctime = None;
    let legacy_sha = profile.mods[0].sha256.clone();
    let updates = refresh_changed_mod_metadata(&mut profile);
    assert_eq!(updates.len(), 1);
    assert!(!updates[0].content_changed);
    assert_eq!(updates[0].sha256, legacy_sha);
    assert!(profile.mods[0].file_mtime.is_some());
}

#[test]
fn duplicate_profile_copies_config_with_fresh_saves_and_art() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    let mod_path = dir.path().join("maps.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    write_minimal_wad(&mod_path, b"PWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Play"),
        Some("Description"),
        &iwad.id,
        std::slice::from_ref(&mod_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let id = profile.id.clone();
    {
        let original = state.profile_mut(&id).unwrap();
        original.settings.fullscreen = Some(false);
        original.launch.skill = Some(4);
        original.launch.map = "MAP01".into();
        original.tags = vec!["Doom 2".into(), "Favourite mod".into()];
        original.desktop.enabled = true;
        original.favorite = true;
        record_play_start(original, 1234);
        record_playtime(original, 99);
        original.ingame_cvars.insert("fov".into());
    }
    let original_banner = profile.banner.clone();
    let copy = duplicate_profile(&mut state, &paths, &id).unwrap();
    assert_ne!(copy.id, id);
    assert_eq!(copy.title, "Play (copy)");
    assert_eq!(copy.description, "Description");
    assert_eq!(copy.iwad_id, profile.iwad_id);
    assert_eq!(copy.mods.len(), 1);
    assert_eq!(copy.mods[0].path, profile.mods[0].path);
    assert_eq!(copy.mods[0].sha256, profile.mods[0].sha256);
    assert_eq!(copy.settings.fullscreen, Some(false));
    assert_eq!(copy.launch.skill, Some(4));
    assert_eq!(copy.launch.map, "MAP01");
    assert_eq!(copy.tags, vec!["Doom 2", "Favourite mod"]);
    assert!(copy.desktop.enabled);
    assert!(copy.desktop.desktop_file.is_none());
    assert_eq!(copy.last_played, None);
    assert_eq!(copy.playtime_secs, 0);
    assert!(copy.ingame_cvars.is_empty());
    assert!(copy.banner.as_ref().is_some_and(|path| path.is_file()));
    assert!(copy.icon.as_ref().is_some_and(|path| path.is_file()));
    assert_ne!(copy.banner, original_banner);
    assert!(paths.profile_dir(&copy.id).is_dir());
    assert!(!paths.profile_saves(&copy.id).exists());
    // Original untouched.
    let original = state.profile(&id).unwrap();
    assert_eq!(original.last_played, Some(1234));
    assert_eq!(original.playtime_secs, 99);
    // A second duplicate gets a distinct title.
    let copy2 = duplicate_profile(&mut state, &paths, &id).unwrap();
    assert_eq!(copy2.title, "Play (copy 2)");
}

#[test]
fn mod_library_reuses_hashes_and_syncs_external_edits_across_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    let mod_path = dir.path().join("shared.pk3");
    write_minimal_wad(&iwad_path, b"IWAD");
    fs::write(&mod_path, b"not a zip but allowed archive extension").unwrap();
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let p1 = create_profile(
        &mut state,
        &paths,
        Some("P1"),
        None,
        &iwad.id,
        std::slice::from_ref(&mod_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let p2 = create_profile(
        &mut state,
        &paths,
        Some("P2"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    assert_eq!(state.mod_library.len(), 1);
    let canonical_mod = state.mod_library[0].path.clone();
    assert!(reusable_library_entry(&state, &mod_path).is_some());
    let candidates = library_candidates_for_profile(&state, state.profile(&p2.id).unwrap());
    assert_eq!(candidates.len(), 1);
    add_library_mod_without_art(&mut state, &p2.id, &canonical_mod).unwrap();
    assert_eq!(state.profile(&p2.id).unwrap().mods.len(), 1);
    let old_hash = state.mod_library[0].sha256.clone();

    // External edit changes the hash; both profiles and the library update.
    fs::write(&mod_path, b"changed archive contents with different bytes").unwrap();
    assert!(reusable_library_entry(&state, &mod_path).is_none());
    let mut scanned = state.profile(&p1.id).unwrap().clone();
    let updates = refresh_changed_mod_metadata(&mut scanned);
    assert_eq!(updates.len(), 1);
    let changed_profiles = apply_mod_metadata_updates(&mut state, &updates);
    assert_eq!(changed_profiles.len(), 2);
    let new_hash = state.mod_library[0].sha256.clone();
    assert_ne!(new_hash, old_hash);
    for profile in &state.profiles {
        assert_eq!(profile.mods[0].sha256, new_hash);
        assert!(!mod_changed_on_disk(&profile.mods[0]));
    }
    assert!(reusable_library_entry(&state, &mod_path).is_some());
}

#[test]
fn drag_drop_collection_and_absolute_reorder() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let folder = dir.path().join("dropped");
    fs::create_dir_all(folder.join("nested")).unwrap();
    fs::write(folder.join("nested/good.pk3"), b"zip").unwrap();
    fs::write(folder.join("notes.txt"), b"ignore me").unwrap();
    fs::write(folder.join(".hidden.wad"), b"ignore").unwrap();
    let standalone = dir.path().join("standalone.wad");
    write_minimal_wad(&standalone, b"PWAD");
    let collected = collect_mod_drop_paths(&[folder, standalone.clone()]);
    assert_eq!(collected.len(), 2);
    assert!(collected.iter().any(|p| p.ends_with("good.pk3")));
    assert!(
        collected
            .iter()
            .any(|p| p == &fs::canonicalize(&standalone).unwrap())
    );
    assert!(
        !collected
            .iter()
            .any(|p| p.ends_with("notes.txt") || p.ends_with(".hidden.wad"))
    );

    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Order"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let other = dir.path().join("second.wad");
    write_minimal_wad(&other, b"PWAD");
    add_mod_without_art(&mut state, &paths, &profile.id, &standalone).unwrap();
    add_mod_without_art(&mut state, &paths, &profile.id, &other).unwrap();
    let before: Vec<PathBuf> = state
        .profile(&profile.id)
        .unwrap()
        .mods
        .iter()
        .map(|m| m.path.clone())
        .collect();
    assert_eq!(before.len(), 2);
    move_mod_to_without_art(&mut state, &paths, &profile.id, 0, 1).unwrap();
    let after: Vec<PathBuf> = state
        .profile(&profile.id)
        .unwrap()
        .mods
        .iter()
        .map(|m| m.path.clone())
        .collect();
    assert_eq!(after, vec![before[1].clone(), before[0].clone()]);
}

#[test]
fn mod_library_standalone_entries_refresh_and_forget_safely() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    let mod_path = dir.path().join("standalone.pk3");
    write_minimal_wad(&iwad_path, b"IWAD");
    fs::write(&mod_path, b"standalone archive bytes").unwrap();
    let entry = prepare_mod_entry(&mod_path).unwrap();
    assert!(!library_entry_needs_refresh(&entry));
    add_prepared_library_mod(&mut state, entry.clone()).unwrap();
    add_prepared_library_mod(&mut state, entry.clone()).unwrap();
    assert_eq!(state.mod_library.len(), 1);
    // Standalone entries survive state normalization / re-population.
    populate_mod_library(&mut state);
    assert_eq!(state.mod_library.len(), 1);
    assert_eq!(library_mod_usage(&state, &entry.path), 0);

    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Reuse"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let canonical = state.mod_library[0].path.clone();
    add_library_mod_without_art(&mut state, &profile.id, &canonical).unwrap();
    assert_eq!(library_mod_usage(&state, &canonical), 1);
    let touched = update_mod_text(
        &mut state,
        &canonical,
        "  Renamed Mod  ",
        "  Favourite maps  ",
    )
    .unwrap();
    assert_eq!(touched, 1);
    assert_eq!(state.mod_library[0].display_name(), "Renamed Mod");
    assert_eq!(state.mod_library[0].note, "Favourite maps");
    assert_eq!(
        state.profile(&profile.id).unwrap().mods[0].title.as_deref(),
        Some("Renamed Mod")
    );
    assert_eq!(
        state.profile(&profile.id).unwrap().mods[0].note,
        "Favourite maps"
    );
    let preview = preview_forget_library_files(&state, std::slice::from_ref(&canonical)).unwrap();
    assert_eq!(preview.removed_loadout_entries, 1);
    assert_eq!(
        state.mod_library.len(),
        1,
        "preview must not mutate the library"
    );

    // External edit: metadata refresh updates the library and every profile
    // sharing the path, and clears the changed-on-disk flag.
    fs::write(&mod_path, b"edited standalone archive with more bytes").unwrap();
    let stale = state.mod_library[0].clone();
    assert!(library_entry_needs_refresh(&stale));
    let update = refresh_library_mod_metadata(&stale).unwrap();
    assert!(update.content_changed);
    let touched = apply_mod_metadata_updates(&mut state, &[update]);
    assert_eq!(touched, vec![profile.id.clone()]);
    assert!(!library_entry_needs_refresh(&state.mod_library[0]));
    let hash = state.mod_library[0].sha256.clone();
    assert_eq!(state.profile(&profile.id).unwrap().mods[0].sha256, hash);

    // Removing from the profile keeps the reusable library entry; it can
    // then be forgotten explicitly without deleting the file on disk.
    remove_mod_without_art(&mut state, &paths, &profile.id, 0).unwrap();
    assert_eq!(state.mod_library.len(), 1);
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&canonical)).unwrap();
    assert_eq!(outcome.forgotten, vec![canonical.clone()]);
    assert!(state.mod_library.is_empty());
    assert!(mod_path.is_file());
    assert!(forget_library_files(&mut state, std::slice::from_ref(&canonical)).is_err());
}

#[test]
fn mod_pack_names_trim_persist_and_prune_with_last_mod_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::default();
    let pack_dir = dir.path().join("My Mods");
    fs::create_dir_all(&pack_dir).unwrap();
    let first = pack_dir.join("a.wad");
    let second = pack_dir.join("b.wad");
    write_minimal_wad(&first, b"PWAD");
    write_minimal_wad(&second, b"PWAD");
    for path in [&first, &second] {
        let prepared = prepare_mod_entry(path).unwrap();
        assert!(!prepared.map_only);
        add_prepared_library_mod(&mut state, prepared).unwrap();
    }
    let canonical_dir = fs::canonicalize(&pack_dir).unwrap();
    assert_eq!(mod_pack_name(&state, &canonical_dir), "My Mods");

    assert!(set_mod_pack_name(&mut state, &canonical_dir, "  ").is_ok());
    assert!(state.mod_pack_names.is_empty());
    assert_eq!(mod_pack_name(&state, &canonical_dir), "My Mods");

    assert!(
        set_mod_pack_name(
            &mut state,
            &canonical_dir,
            "  Collection One\nsecond line ignored  "
        )
        .is_ok()
    );
    assert_eq!(mod_pack_name(&state, &canonical_dir), "Collection One");
    assert_eq!(state.mod_pack_names.len(), 1);

    let long = "x".repeat(100);
    set_mod_pack_name(&mut state, &canonical_dir, &long).unwrap();
    let stored = mod_pack_name(&state, &canonical_dir);
    assert_eq!(stored.chars().count(), 80);
    assert!(stored.starts_with(&"x".repeat(70)));
    let missing = dir.path().join("missing");
    assert!(set_mod_pack_name(&mut state, &missing, "Nope").is_err());

    let canonical_first = fs::canonicalize(&first).unwrap();
    let canonical_second = fs::canonicalize(&second).unwrap();
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&canonical_first)).unwrap();
    assert_eq!(outcome.removed_mod_pack_names, 0);
    assert_eq!(mod_pack_name(&state, &canonical_dir), stored);
    let outcome =
        forget_library_files(&mut state, std::slice::from_ref(&canonical_second)).unwrap();
    assert_eq!(outcome.removed_mod_pack_names, 1);
    assert!(state.mod_pack_names.is_empty());
    assert_eq!(mod_pack_name(&state, &canonical_dir), "My Mods");
    assert!(set_mod_pack_name(&mut state, &canonical_dir, "Gone").is_err());
}

#[test]
fn map_library_and_playlists_apply_maps_to_profile() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom II"),
        None,
    )
    .unwrap();
    let map_path = dir.path().join("my_maps.wad");
    write_map_wad(&map_path, &["MAP01", "MAP02"]);

    let entry = prepare_mod_entry(&map_path).unwrap();
    assert_eq!(entry.maps, vec!["MAP01".to_string(), "MAP02".to_string()]);
    assert!(entry.map_only);
    assert_eq!(entry.map_scan_version, MAP_SCAN_VERSION);
    assert!(!map_entry_needs_scan(&entry));
    add_prepared_library_mod(&mut state, entry.clone()).unwrap();
    let canonical = state.mod_library[0].path.clone();
    assert_eq!(map_library_entries(&state).len(), 1);

    let playlist_id = create_map_playlist(&mut state, "Weekend run", "Two maps").unwrap();
    map_playlist_add_entry(&mut state, &playlist_id, &canonical, "map02").unwrap();
    map_playlist_add_entry(&mut state, &playlist_id, &canonical, "MAP01").unwrap();
    assert_eq!(state.map_playlists[0].entries.len(), 2);
    assert!(map_playlist_add_entry(&mut state, &playlist_id, &canonical, "MAP03").is_err());
    map_playlist_move_entry(&mut state, &playlist_id, 1, -1).unwrap();
    assert_eq!(state.map_playlists[0].entries[0].map, "MAP01");
    map_playlist_move_to_entry(&mut state, &playlist_id, 0, 1).unwrap();
    assert_eq!(state.map_playlists[0].entries[1].map, "MAP01");
    map_playlist_move_to_entry(&mut state, &playlist_id, 1, 0).unwrap();
    assert_eq!(state.map_playlists[0].entries[0].map, "MAP01");
    assert!(map_playlist_move_to_entry(&mut state, &playlist_id, 0, 9).is_err());

    let profile = create_profile(
        &mut state,
        &paths,
        Some("Maps"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    let profile_id = profile.id.clone();
    apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).unwrap();
    {
        let profile = state.profile(&profile_id).unwrap();
        assert_eq!(profile.launch.map, "MAP01");
        assert_eq!(
            profile.launch.map_playlist_id.as_deref(),
            Some(playlist_id.as_str())
        );
        assert!(profile.mods.is_empty());
        assert_eq!(profile.map_files.len(), 1);
        assert_eq!(profile.map_files[0].path, canonical);
        assert!(profile.map_files[0].enabled);
        assert!(profile.map_files[0].playlist_managed);
    }
    assert_eq!(map_playlist_usage(&state, &canonical), 1);

    // Previewing forget reports the affected profile map file and playlist
    // entries without mutating while the playlist is still selected.
    let preview = preview_forget_library_files(&state, std::slice::from_ref(&canonical)).unwrap();
    assert_eq!(preview.forgotten, vec![canonical.clone()]);
    assert_eq!(preview.removed_profile_map_entries, 1);
    assert_eq!(preview.removed_playlist_entries, 2);
    assert_eq!(state.mod_library.len(), 1);
    apply_map_playlist_to_profile(&mut state, &profile_id, None).unwrap();
    let profile = state.profile(&profile_id).unwrap();
    assert!(profile.launch.map_playlist_id.is_none());
    assert!(profile.map_files.is_empty(), "playlist maps are removed");
    remove_map_playlist(&mut state, &playlist_id).unwrap();
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&canonical)).unwrap();
    assert_eq!(outcome.forgotten, vec![canonical.clone()]);
    assert!(map_library_entries(&state).is_empty());
    assert!(map_path.is_file());
}

#[test]
fn map_playlist_edit_apply_and_delete_clears_profile_link() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("Doom"),
        None,
    )
    .unwrap();

    let existing_path = dir.path().join("episode_pack.wad");
    write_map_wad(&existing_path, &["E1M8"]);
    let first_path = dir.path().join("alpha.wad");
    write_map_wad(&first_path, &["E1M1", "E1M2"]);
    let second_path = dir.path().join("beta.wad");
    write_map_wad(&second_path, &["E1M3"]);

    // The profile starts with an ordinary map file at the front of its load order.
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Playlist profile"),
        None,
        &iwad.id,
        std::slice::from_ref(&existing_path),
        ProfileSource::Custom,
    )
    .unwrap();
    let profile_id = profile.id.clone();
    for path in [&first_path, &second_path] {
        add_prepared_library_mod(&mut state, prepare_mod_entry(path).unwrap()).unwrap();
    }
    let canonical_path = |state: &AppState, path: &Path| {
        state
            .mod_library
            .iter()
            .find(|entry| entry.path == fs::canonicalize(path).unwrap())
            .unwrap()
            .path
            .clone()
    };
    let first = canonical_path(&state, &first_path);
    let second = canonical_path(&state, &second_path);

    let playlist_id = create_map_playlist(&mut state, "Episode run", "").unwrap();
    assert!(apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).is_err());
    assert!(create_map_playlist(&mut state, "   ", "").is_err());
    assert!(update_map_playlist(&mut state, &playlist_id, "", "").is_err());

    map_playlist_add_entry(&mut state, &playlist_id, &second, "E1M3").unwrap();
    map_playlist_add_entry(&mut state, &playlist_id, &first, "e1m2").unwrap();
    assert!(map_playlist_add_entry(&mut state, &playlist_id, &first, "E1M2").is_err());
    assert!(map_playlist_add_entry(&mut state, &playlist_id, &first, "E9M9").is_err());
    assert!(map_playlist_add_entry(&mut state, &playlist_id, &second, "bad map").is_err());
    update_map_playlist(
        &mut state,
        &playlist_id,
        "Episode favourites",
        "A short tour",
    )
    .unwrap();
    let playlist = state
        .map_playlists
        .iter()
        .find(|playlist| playlist.id == playlist_id)
        .unwrap();
    assert_eq!(playlist.name, "Episode favourites");
    assert_eq!(playlist.description, "A short tour");
    assert_eq!(playlist.entries.len(), 2);
    let staged = playlist.entries.clone();
    apply_map_playlist_edit(
        &mut state,
        &playlist_id,
        "Inline edited",
        "Staged note",
        &staged,
    )
    .unwrap();
    let playlist = &state.map_playlists[0];
    assert_eq!(playlist.name, "Inline edited");
    assert_eq!(playlist.description, "Staged note");
    assert_eq!(playlist.entries, staged);
    let duplicate = vec![staged[0].clone(), staged[0].clone()];
    assert!(apply_map_playlist_edit(&mut state, &playlist_id, "", "", &staged).is_err());
    assert!(apply_map_playlist_edit(&mut state, &playlist_id, "Dup", "", &duplicate).is_err());
    assert_eq!(state.map_playlists[0].entries, staged);

    apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).unwrap();
    {
        let profile = state.profile(&profile_id).unwrap();
        assert_eq!(profile.launch.map, "E1M3");
        assert_eq!(
            profile.launch.map_playlist_id.as_deref(),
            Some(playlist_id.as_str())
        );
        let mod_order: Vec<PathBuf> = profile
            .mods
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(mod_order, vec![fs::canonicalize(&existing_path).unwrap()]);
        let map_order: Vec<PathBuf> = profile
            .map_files
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(map_order, vec![second.clone(), first.clone()]);
        assert!(profile.map_files.iter().all(|entry| entry.enabled));
        assert!(profile.map_files.iter().all(|entry| entry.playlist_managed));
    }

    // Reordering and removing entries affects the next application and start map.
    map_playlist_move_entry(&mut state, &playlist_id, 0, 1).unwrap();
    map_playlist_remove_entry(&mut state, &playlist_id, 0).unwrap();
    apply_map_playlist_to_profile(&mut state, &profile_id, Some(&playlist_id)).unwrap();
    {
        let profile = state.profile(&profile_id).unwrap();
        assert_eq!(profile.launch.map, "E1M3");
        let map_order: Vec<PathBuf> = profile
            .map_files
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(map_order, vec![second.clone()]);
        assert_eq!(profile.mods.len(), 1);
    }

    remove_map_playlist(&mut state, &playlist_id).unwrap();
    assert!(state.map_playlists.is_empty());
    assert!(
        state
            .profile(&profile_id)
            .unwrap()
            .launch
            .map_playlist_id
            .is_none()
    );
    // Playlist-owned map files are removed, ordinary loadout mods stay, and the
    // start map returns to Default (menu).
    let profile = state.profile(&profile_id).unwrap();
    assert!(profile.launch.map.is_empty());
    assert!(profile.map_files.is_empty());
    assert!(
        profile
            .mods
            .iter()
            .any(|entry| entry.path == fs::canonicalize(&existing_path).unwrap())
    );
    assert!(remove_map_playlist(&mut state, &playlist_id).is_err());
    assert!(apply_map_playlist_to_profile(&mut state, &profile_id, Some("missing")).is_err());
}

#[test]
fn relink_missing_mod_updates_profiles_library_and_playlists() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("freedoom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Freedoom,
        None,
        None,
    )
    .unwrap();
    let old_path_raw = dir.path().join("maps_old.wad");
    write_map_wad(&old_path_raw, &["MAP01"]);
    // Match the canonical paths stored by prepare_mod_entry/add_mod on Windows
    // (which carry the \\?\ prefix).
    let old_path = fs::canonicalize(&old_path_raw).unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Maps"),
        None,
        &iwad.id,
        std::slice::from_ref(&old_path),
        ProfileSource::Custom,
    )
    .unwrap();
    {
        let entry = &mut state.profile_mut(&profile.id).unwrap().mods[0];
        entry.enabled = false;
        entry.title = Some("Custom Map Pack".into());
        entry.note = "Keep this note".into();
        let mut library_entry = entry.clone();
        library_entry.enabled = true;
        state.mod_library = vec![library_entry];
    }
    state.map_playlists.push(MapPlaylist {
        id: "playlist-1".into(),
        name: "Tour".into(),
        description: String::new(),
        entries: vec![MapPlaylistEntry {
            path: old_path.clone(),
            map: "MAP01".into(),
        }],
    });
    fs::remove_file(&old_path).unwrap();

    let new_path = dir.path().join("maps_moved.wad");
    write_map_wad(&new_path, &["MAP01", "MAP02"]);
    let prepared = prepare_mod_entry(&new_path).unwrap();
    let outcome = apply_relink_mod(&mut state, &old_path, prepared, true).unwrap();
    let canonical_new = fs::canonicalize(&new_path).unwrap();

    assert_eq!(outcome.profiles, vec![profile.id.clone()]);
    assert_eq!(outcome.playlist_entries, 1);
    assert!(outcome.library_updated);
    assert_eq!(outcome.new_path, canonical_new);

    let entry = &state.profile(&profile.id).unwrap().mods[0];
    assert_eq!(entry.path, canonical_new);
    assert!(!entry.enabled);
    assert_eq!(entry.title.as_deref(), Some("Custom Map Pack"));
    assert_eq!(entry.note, "Keep this note");
    assert_eq!(entry.maps, vec!["MAP01", "MAP02"]);

    assert_eq!(state.mod_library.len(), 1);
    assert_eq!(state.mod_library[0].path, canonical_new);
    assert_eq!(
        state.mod_library[0].title.as_deref(),
        Some("Custom Map Pack")
    );
    assert_eq!(state.mod_library[0].note, "Keep this note");

    assert_eq!(state.map_playlists[0].entries[0].path, canonical_new);
    assert!(!old_path.exists());
}

#[test]
fn forget_library_pack_removes_profile_refs_playlist_entries_and_resets_affected_maps() {
    use crate::model::{MapPackName, ModPackName};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("freedoom2.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Freedoom,
        None,
        None,
    )
    .unwrap();

    let map_dir = dir.path().join("MapPack");
    fs::create_dir_all(&map_dir).unwrap();
    let map_a = map_dir.join("a.wad");
    let map_b = map_dir.join("b.wad");
    let keep_map = dir.path().join("keep.wad");
    write_map_wad(&map_a, &["MAP01", "MAP02"]);
    write_map_wad(&map_b, &["MAP03"]);
    write_map_wad(&keep_map, &["MAP04"]);

    let entry_a = prepare_mod_entry(&map_a).unwrap();
    let entry_b = prepare_mod_entry(&map_b).unwrap();
    let keep_entry = prepare_mod_entry(&keep_map).unwrap();
    add_prepared_library_mod(&mut state, entry_a.clone()).unwrap();
    add_prepared_library_mod(&mut state, entry_b.clone()).unwrap();
    add_prepared_library_mod(&mut state, keep_entry.clone()).unwrap();
    let path_a = entry_a.path.clone();
    let path_b = entry_b.path.clone();
    let keep_path = keep_entry.path.clone();

    let map_playlist_id = create_map_playlist(&mut state, "Tour", "").unwrap();
    map_playlist_add_entry(&mut state, &map_playlist_id, &path_a, "MAP01").unwrap();
    map_playlist_add_entry(&mut state, &map_playlist_id, &path_b, "MAP03").unwrap();
    map_playlist_add_entry(&mut state, &map_playlist_id, &keep_path, "MAP04").unwrap();
    state.map_pack_names.push(MapPackName {
        path: fs::canonicalize(&map_dir).unwrap(),
        name: "Renamed Map Pack".into(),
    });
    state.mod_pack_names.push(ModPackName {
        path: fs::canonicalize(&map_dir).unwrap(),
        name: "Renamed Mod Pack".into(),
    });

    let affected = create_profile(
        &mut state,
        &paths,
        Some("Affected"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    {
        let profile = state.profile_mut(&affected.id).unwrap();
        profile.map_files.push(entry_a.clone());
        profile.launch.map = "MAP01".into();
    }
    let playlist_profile = create_profile(
        &mut state,
        &paths,
        Some("Playlist"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    apply_map_playlist_to_profile(&mut state, &playlist_profile.id, Some(&map_playlist_id))
        .unwrap();
    let untouched = create_profile(
        &mut state,
        &paths,
        Some("Untouched"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    {
        let profile = state.profile_mut(&untouched.id).unwrap();
        profile.map_files.push(keep_entry.clone());
        profile.launch.map = "MAP09".into();
    }

    // Preview is exact and mutates nothing.
    let before_library = state.mod_library.len();
    let preview = preview_forget_library_files(&state, std::slice::from_ref(&path_a)).unwrap();
    assert_eq!(preview.forgotten, vec![path_a.clone()]);
    assert_eq!(state.mod_library.len(), before_library);
    assert_eq!(
        state.profile(&affected.id).unwrap().map_files.len(),
        1,
        "preview must not mutate profiles"
    );

    let outcome = forget_library_files(&mut state, std::slice::from_ref(&path_a)).unwrap();
    assert_eq!(outcome, preview);
    assert_eq!(outcome.hybrid_files, 0);
    assert_eq!(outcome.removed_playlist_entries, 1);
    assert_eq!(outcome.changed_playlists, vec![map_playlist_id.clone()]);
    assert_eq!(
        outcome.removed_map_pack_names, 0,
        "map_b still in the folder"
    );
    assert_eq!(outcome.removed_mod_pack_names, 0);
    let mut reset = outcome.reset_profile_maps.clone();
    reset.sort();
    let mut expected_reset = vec![affected.id.clone(), playlist_profile.id.clone()];
    expected_reset.sort();
    assert_eq!(reset, expected_reset);
    assert_eq!(outcome.removed_profile_map_entries, 4);

    // The affected manual-map profile loses the file and returns to menu start.
    {
        let profile = state.profile(&affected.id).unwrap();
        assert!(profile.map_files.is_empty());
        assert!(profile.launch.map.is_empty());
        assert!(profile.launch.map_playlist_id.is_none());
    }
    // The playlist profile loses all playlist-managed files and selection.
    {
        let profile = state.profile(&playlist_profile.id).unwrap();
        assert!(profile.map_files.is_empty());
        assert!(profile.launch.map.is_empty());
        assert!(profile.launch.map_playlist_id.is_none());
    }
    // The unaffected profile keeps its map file and custom start map.
    {
        let profile = state.profile(&untouched.id).unwrap();
        assert_eq!(profile.map_files.len(), 1);
        assert_eq!(profile.launch.map, "MAP09");
    }
    // The playlist stays and keeps its other entries.
    let playlist = state
        .map_playlists
        .iter()
        .find(|playlist| playlist.id == map_playlist_id)
        .unwrap();
    assert_eq!(
        playlist
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>(),
        vec![path_b.clone(), keep_path.clone()]
    );

    // Forgetting the remaining pack file clears the custom Map Pack name.
    let outcome = forget_library_files(&mut state, std::slice::from_ref(&path_b)).unwrap();
    assert_eq!(outcome.removed_map_pack_names, 1);
    assert!(state.map_pack_names.is_empty());
    // The unrelated Mod Pack name was not touched by forgetting a map-only file.
    assert_eq!(state.mod_pack_names.len(), 1);
    assert!(state.profile(&untouched.id).unwrap().launch.map == "MAP09");
}

#[test]
fn forget_library_files_counts_hybrid_files_and_resets_map_selection() {
    use crate::model::{MapPackName, ModPackName};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let iwad_path = dir.path().join("doom.wad");
    write_minimal_wad(&iwad_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &iwad_path,
        IwadSource::Imported,
        Some("DOOM"),
        None,
    )
    .unwrap();
    let pack_dir = dir.path().join("HybridPack");
    fs::create_dir_all(&pack_dir).unwrap();
    let hybrid_path = pack_dir.join("hybrid.pk3");
    let mod_path = pack_dir.join("plain.pk3");
    fs::write(&hybrid_path, b"hybrid").unwrap();
    fs::write(&mod_path, b"mod").unwrap();
    let canonical_hybrid = fs::canonicalize(&hybrid_path).unwrap();
    let canonical_mod = fs::canonicalize(&mod_path).unwrap();
    let canonical_dir = fs::canonicalize(&pack_dir).unwrap();
    let hybrid = ModEntry {
        path: canonical_hybrid.clone(),
        enabled: true,
        kind: ModKind::Archive,
        maps: vec!["E1M1".into()],
        map_only: false,
        map_scan_version: MAP_SCAN_VERSION,
        ..Default::default()
    };
    let plain = ModEntry {
        path: canonical_mod.clone(),
        enabled: true,
        kind: ModKind::Archive,
        map_only: false,
        map_scan_version: MAP_SCAN_VERSION,
        ..Default::default()
    };
    state.mod_library = vec![hybrid.clone(), plain.clone()];
    state.map_pack_names.push(MapPackName {
        path: canonical_dir.clone(),
        name: "Hybrid Maps".into(),
    });
    state.mod_pack_names.push(ModPackName {
        path: canonical_dir,
        name: "Hybrid Mods".into(),
    });
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Hybrid"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    {
        let profile = state.profile_mut(&profile.id).unwrap();
        profile.mods.push(hybrid.clone());
        profile.launch.map = "E1M1".into();
    }

    let outcome = forget_library_files(&mut state, &[canonical_hybrid, canonical_mod]).unwrap();
    assert_eq!(outcome.forgotten.len(), 2);
    assert_eq!(outcome.hybrid_files, 1);
    assert_eq!(outcome.removed_loadout_entries, 1);
    assert_eq!(outcome.removed_map_pack_names, 1);
    assert_eq!(outcome.removed_mod_pack_names, 1);
    assert_eq!(outcome.reset_profile_maps, vec![profile.id.clone()]);
    assert!(state.mod_library.is_empty());
    assert!(state.map_pack_names.is_empty());
    assert!(state.mod_pack_names.is_empty());
    let profile = state.profile(&profile.id).unwrap();
    assert!(profile.mods.is_empty());
    assert!(profile.launch.map.is_empty());
    assert!(profile.launch.map_playlist_id.is_none());
}

#[test]
fn relink_rejects_replacement_missing_a_playlist_map_slot() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let old_raw = dir.path().join("old.wad");
    write_map_wad(&old_raw, &["MAP01", "MAP02"]);
    let old = prepare_mod_entry(&old_raw).unwrap();
    add_prepared_library_mod(&mut state, old.clone()).unwrap();
    let old_path = old.path.clone();
    state.map_playlists.push(MapPlaylist {
        id: "pl".into(),
        name: "Campaign".into(),
        description: String::new(),
        entries: vec![
            MapPlaylistEntry {
                path: old_path.clone(),
                map: "MAP01".into(),
            },
            MapPlaylistEntry {
                path: old_path.clone(),
                map: "MAP02".into(),
            },
        ],
    });
    fs::remove_file(&old_raw).unwrap();
    let new_raw = dir.path().join("new.wad");
    write_map_wad(&new_raw, &["MAP01"]);
    let prepared = prepare_mod_entry(&new_raw).unwrap();
    let err = apply_relink_mod(&mut state, &old_path, prepared, true).unwrap_err();
    assert!(err.to_string().contains("MAP02"), "unexpected error: {err}");
    assert_eq!(state.mod_library.len(), 1);
    assert_eq!(state.mod_library[0].path, old_path);
    assert!(
        state.map_playlists[0]
            .entries
            .iter()
            .all(|e| e.path == old_path)
    );
    let _ = paths;
}

#[test]
fn relink_folder_matches_recursively_and_reports_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("moved");
    fs::create_dir_all(folder.join("nested/deeper")).unwrap();
    fs::write(folder.join("a.wad"), b"a").unwrap();
    fs::write(folder.join("nested/b.pk3"), b"b").unwrap();
    fs::write(folder.join("nested/deeper/dup.wad"), b"dup1").unwrap();
    fs::write(folder.join("dup.wad"), b"dup2").unwrap();
    fs::write(folder.join("wrong.deh"), b"wrong").unwrap();
    fs::write(folder.join(".hidden.wad"), b"hidden").unwrap();
    let old_paths = vec![
        PathBuf::from("/missing/a.wad"),
        PathBuf::from("/missing/b.PK3"),
        PathBuf::from("/missing/dup.wad"),
        PathBuf::from("/missing/wrong.wad"),
        PathBuf::from("/missing/none.wad"),
        PathBuf::from("/missing/.hidden.wad"),
    ];
    let matches = find_relink_folder_matches(&old_paths, RelinkFileKind::Map, &folder).unwrap();
    assert_eq!(matches.len(), old_paths.len());
    assert_eq!(
        matches[0].candidates,
        vec![fs::canonicalize(folder.join("a.wad")).unwrap()]
    );
    assert_eq!(
        matches[1].candidates,
        vec![fs::canonicalize(folder.join("nested/b.pk3")).unwrap()]
    );
    assert_eq!(matches[2].candidates.len(), 2);
    assert!(matches[3].candidates.is_empty());
    assert!(matches[4].candidates.is_empty());
    assert!(matches[5].candidates.is_empty());
}

#[test]
fn relink_missing_iwad_keeps_identity_and_profile_links() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let old_path = dir.path().join("old_doom2.wad");
    write_minimal_wad(&old_path, b"IWAD");
    let iwad = add_iwad(
        &mut state,
        &paths,
        &old_path,
        IwadSource::Imported,
        Some("My DOOM II"),
        Some("1.0"),
    )
    .unwrap();
    let profile = create_profile(
        &mut state,
        &paths,
        Some("Doom"),
        None,
        &iwad.id,
        &[],
        ProfileSource::Custom,
    )
    .unwrap();
    fs::remove_file(&old_path).unwrap();

    let new_path = dir.path().join("new_doom2.wad");
    write_minimal_wad(&new_path, b"IWAD");
    let prepared = prepare_iwad(
        &paths,
        &new_path,
        IwadSource::Imported,
        Some(&iwad.name),
        None,
    )
    .unwrap();
    let touched = apply_relink_iwad(&mut state, &iwad.id, prepared).unwrap();
    let updated = state.iwad(&iwad.id).unwrap();
    assert_eq!(updated.path, fs::canonicalize(&new_path).unwrap());
    assert_eq!(updated.name, "My DOOM II");
    assert_eq!(updated.version.as_deref(), Some("1.0"));
    assert_eq!(updated.id, iwad.id);
    assert_eq!(touched, vec![profile.id]);
}

#[test]
fn reconcile_unfinished_play_sessions_recovers_crashed_sessions() {
    let mut state = AppState::default();
    let profile = |id: &str, playtime: u64, active: Option<(u64, u32)>| {
        let active = active.map(|(started_at, owner_pid)| ActivePlay {
            started_at,
            owner_pid,
        });
        let mut p: Profile = serde_json::from_value(serde_json::json!({
            "id": id,
            "title": id,
            "created_at": 1,
            "updated_at": 1,
            "playtime_secs": playtime,
        }))
        .unwrap();
        p.active_play = active;
        p
    };
    state
        .profiles
        .push(profile("crashed", 10, Some((100, 111))));
    state.profiles.push(profile("live", 20, Some((120, 222))));
    state.profiles.push(profile("idle", 30, None));

    let changed = reconcile_unfinished_play_sessions(&mut state, 160, |pid| pid == 222);
    assert!(changed);
    let crashed = state.profile("crashed").unwrap();
    assert_eq!(crashed.playtime_secs, 70);
    assert_eq!(crashed.last_played, Some(100));
    assert!(crashed.active_play.is_none());
    let live = state.profile("live").unwrap();
    assert_eq!(live.playtime_secs, 20);
    assert_eq!(live.active_play.as_ref().unwrap().started_at, 120);
    let idle = state.profile("idle").unwrap();
    assert_eq!(idle.playtime_secs, 30);

    // A second reconcile does nothing once the dead session was finalized.
    assert!(!reconcile_unfinished_play_sessions(
        &mut state,
        200,
        |pid| pid == 222
    ));
}

#[test]
fn finds_matching_relink_candidates_in_library_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let nested = root.join("mods").join("packs");
    fs::create_dir_all(&nested).unwrap();
    let matching = nested.join("MyCoolMod.pk3");
    fs::write(&matching, b"pk3").unwrap();
    // Same filename but the wrong extension for an IWAD relink.
    let wrong_ext = nested.join("cool_iwad.pk3");
    fs::write(&wrong_ext, b"pk3").unwrap();
    let old_path = dir.path().join("moved").join("MyCoolMod.pk3");
    fs::create_dir_all(old_path.parent().unwrap()).unwrap();

    let mut state = AppState::default();
    state.library_roots.push(root);
    let found = find_relink_candidates(&state, &old_path, RelinkFileKind::Mod);
    assert_eq!(found, vec![fs::canonicalize(&matching).unwrap()]);
    assert!(find_relink_candidates(&state, &old_path, RelinkFileKind::Iwad).is_empty());

    // Once the file is back at the old path it is not suggested to itself.
    fs::write(&old_path, b"pk3").unwrap();
    let found = find_relink_candidates(&state, &old_path, RelinkFileKind::Mod);
    assert_eq!(found, vec![fs::canonicalize(&matching).unwrap()]);
    let iwad_old = dir.path().join("cool_iwad.pk3");
    assert!(
        find_relink_candidates(&state, &iwad_old, RelinkFileKind::Mod)
            .contains(&fs::canonicalize(&wrong_ext).unwrap())
    );
}

#[test]
fn standalone_ipk3_iwad_uses_iwadinfo_name_and_artwork() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    let mut state = AppState::default();
    let archive_path = dir.path().join("standalone.ipk3");
    let file = std::fs::File::create(&archive_path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("iwadinfo.txt", options).unwrap();
    writer
        .write_all(
            b"IWad {\n Name = \"My Standalone Game\"\n AutoName = \"MyStandalone\"\n Game = \"Doom\"\n Config = \"MyStandalone\"\n}\n",
        )
        .unwrap();
    writer.finish().unwrap();

    let iwad = add_iwad(
        &mut state,
        &paths,
        &archive_path,
        IwadSource::Imported,
        None,
        None,
    )
    .unwrap();
    assert!(iwad.standalone);
    assert_eq!(iwad.name, "My Standalone Game");
    assert_eq!(iwad.game, GameFamily::Doom2);
    assert!(iwad.banner.as_ref().unwrap().exists());
    assert!(iwad.icon.as_ref().unwrap().exists());

    // Loading it as a mod is rejected with a pointer to the IWAD slot.
    let err = prepare_mod_entry(&archive_path).unwrap_err().to_string();
    assert!(
        err.contains("standalone game IWAD"),
        "unexpected error: {err}"
    );
}

#[test]
fn delete_profile_files_removes_only_its_folder_and_artwork() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let id = "abc12345";
    let other = "other9876";

    fs::create_dir_all(paths.profile_saves(id)).unwrap();
    fs::write(paths.profile_saves(id).join("save0.zds"), b"save").unwrap();
    fs::write(paths.profile_runtime_config(id), b"runtime").unwrap();
    fs::create_dir_all(paths.profile_dir(id).join("sandbox-home")).unwrap();
    fs::write(
        paths.profile_dir(id).join("sandbox-home").join("cookie"),
        b"cookie",
    )
    .unwrap();

    fs::create_dir_all(paths.profile_saves(other)).unwrap();
    fs::write(paths.profile_saves(other).join("save0.zds"), b"keep").unwrap();
    fs::write(
        paths
            .artwork_dir
            .join(format!("profile-{other}-banner-auto.png")),
        b"keep",
    )
    .unwrap();

    for file in [
        format!("profile-{id}-banner-auto.png"),
        format!("profile-{id}-hero.png"),
        format!("profile-{id}-hero.json"),
        format!("profile-{id}-shortcut.ico"),
    ] {
        fs::write(paths.artwork_dir.join(file), b"art").unwrap();
    }
    for folder in ["banners", "backgrounds"] {
        let sub = paths.artwork_dir.join(format!("profile-{id}-{folder}"));
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("choice.png"), b"art").unwrap();
    }

    delete_profile_files(&paths, id).unwrap();

    assert!(!paths.profile_dir(id).exists());
    assert!(
        fs::read_dir(&paths.artwork_dir)
            .unwrap()
            .flatten()
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("profile-{id}-")))
    );
    assert!(paths.profile_saves(other).join("save0.zds").is_file());
    assert!(
        paths
            .artwork_dir
            .join(format!("profile-{other}-banner-auto.png"))
            .is_file()
    );

    // Idempotent when the folder is already gone.
    delete_profile_files(&paths, id).unwrap();

    // Path-escaping ids are rejected before touching the filesystem.
    assert!(delete_profile_files(&paths, "../outside").is_err());
}
