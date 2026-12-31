//! Deterministic fuzz/property regression tests for the read-only parsers.
//!
//! These do not replace structured unit tests; they hammer WAD/ZIP/PK7
//! directory arithmetic and Doom-picture column offsets with truncated and
//! bit-flipped inputs to catch panics, overflow panics or hangs.

use std::fs;
use std::io::Write;
use std::path::Path;

use wadlock_core::backup;
use wadlock_core::library_backup;
use wadlock_core::model::{AppState, ModKind};
use wadlock_core::paths::AppPaths;
use wadlock_core::saves;
use wadlock_core::state;
use wadlock_core::wad;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

fn mutate(bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = bytes.to_vec();
    match rng.below(4) {
        0 => {
            if !out.is_empty() {
                let idx = rng.below(out.len());
                out[idx] ^= (rng.next() as u8).wrapping_add(1);
            }
        }
        1 => {
            if !out.is_empty() {
                for _ in 0..1 + rng.below(4) {
                    let idx = rng.below(out.len());
                    out[idx] = rng.next() as u8;
                }
            }
        }
        2 => {
            let len = rng.below(out.len() + 1);
            out.truncate(len);
        }
        _ => {
            let extra = rng.below(16);
            for _ in 0..extra {
                out.push(rng.next() as u8);
            }
        }
    }
    out
}

fn synthetic_wad(lumps: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"PWAD");
    data.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
    let dir_pos = data.len();
    data.extend_from_slice(&0i32.to_le_bytes());
    let mut directory = Vec::new();
    for (name, body) in lumps {
        let offset = data.len() as i32;
        data.extend_from_slice(body);
        directory.extend_from_slice(&offset.to_le_bytes());
        directory.extend_from_slice(&(body.len() as i32).to_le_bytes());
        let mut padded = [0u8; 8];
        let bytes = name.as_bytes();
        padded[..bytes.len().min(8)].copy_from_slice(&bytes[..bytes.len().min(8)]);
        directory.extend_from_slice(&padded);
    }
    let dir_offset = data.len() as i32;
    data[dir_pos..dir_pos + 4].copy_from_slice(&dir_offset.to_le_bytes());
    data.extend_from_slice(&directory);
    data
}

fn simple_picture() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&20u32.to_le_bytes());
    data.extend_from_slice(&30u32.to_le_bytes());
    // Column 0: one post at y=0 with two palette pixels then terminator.
    data.extend_from_slice(&[0, 2, 0, 1, 2, 0, 0xFF]);
    // Column 1: one post at y=0 with one pixel then terminator.
    data.extend_from_slice(&[0, 1, 0, 3, 0, 0xFF]);
    data
}

fn build_zip() -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in [
        ("GAMEINFO", b"IWAD = \"doom2.wad\"\n".as_slice()),
        ("PLAYPAL", &[7u8; 768][..]),
        ("DECORATE", b"actor FuzzThing : DoomImp {}\n".as_slice()),
        ("maps/map01/things", b"x".as_slice()),
        ("TITLEPIC", &simple_picture()[..]),
    ] {
        writer.start_file(name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    let _ = fs::write(path, bytes);
}

#[test]
fn wad_directory_parser_handles_truncation_and_random_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fuzz.wad");
    let valid = synthetic_wad(&[
        ("PLAYPAL", &[0u8; 768]),
        ("TITLEPIC", &simple_picture()),
        ("MAP01", &[0u8; 4]),
    ]);
    for len in 0..valid.len().min(220) {
        write_bytes(&path, &valid[..len]);
        let _ = wad::inspect_mod(&path);
        let _ = wad::read_wad_info(&path);
        let _ = wad::read_lump_limited(&path, "PLAYPAL", 64 * 1024);
        let _ = wad::read_wad_palette(&path);
        let _ = wad::list_wad_lump_names(&path);
    }
    let mut rng = Rng::new(0x57_4144_4c4f_434b);
    for _ in 0..300 {
        let mut bytes = mutate(&valid, &mut rng);
        if bytes.len() >= 4 && rng.below(2) == 0 {
            bytes[0..4].copy_from_slice(if rng.below(2) == 0 { b"IWAD" } else { b"PWAD" });
        }
        write_bytes(&path, &bytes);
        let info = wad::inspect_mod(&path);
        assert_eq!(info.kind, ModKind::Wad);
        let _ = wad::read_wad_info(&path);
        let _ = wad::read_lump_limited(&path, "DECORATE", 4096);
        let _ = wad::read_wad_palette(&path);
        let _ = wad::list_wad_lump_names(&path);
    }
    for _ in 0..100 {
        let len = rng.below(256);
        let mut bytes = vec![0u8; len];
        for byte in &mut bytes {
            *byte = rng.next() as u8;
        }
        write_bytes(&path, &bytes);
        let _ = wad::inspect_mod(&path);
    }
}

#[test]
fn zip_and_save_archive_parsers_handle_mutated_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("fuzz.pk3");
    let save_path = dir.path().join("fuzz-save.zip");
    let valid = build_zip();
    for len in 0..valid.len().min(200) {
        write_bytes(&zip_path, &valid[..len]);
        write_bytes(&save_path, &valid[..len]);
        let _ = wad::inspect_mod(&zip_path);
        let _ = wad::read_zip_info(&zip_path);
        let _ = wad::read_zip_entry_matching(&zip_path, 4096, |_| Some(0));
        let _ = saves::inspect_saves_zip(&save_path);
    }
    let mut rng = Rng::new(0x504b_3321_504b_3321);
    for _ in 0..250 {
        let bytes = mutate(&valid, &mut rng);
        write_bytes(&zip_path, &bytes);
        write_bytes(&save_path, &bytes);
        let info = wad::inspect_mod(&zip_path);
        assert_eq!(info.kind, ModKind::Archive);
        for _ in 0..2 {
            let _ = wad::read_zip_info(&zip_path);
            let _ = wad::read_zip_entry(&zip_path, &["gameinfo", "playpal"]);
            let _ = wad::read_zip_entry_matching(&zip_path, 1024, |_| Some(0));
            let _ = wad::read_zip_entries_matching(&zip_path, 1024, 4, |_| Some(0));
            let _ = wad::read_zip_palette(&zip_path);
            let _ = saves::inspect_saves_zip(&save_path);
            let _ = library_backup::inspect_library_archive(&save_path);
        }
    }
    // Random bytes are not ZIP archives and must just return errors.
    for _ in 0..50 {
        let len = rng.below(512);
        let mut bytes = vec![0u8; len];
        for byte in &mut bytes {
            *byte = rng.next() as u8;
        }
        write_bytes(&zip_path, &bytes);
        write_bytes(&save_path, &bytes);
        let _ = wad::inspect_mod(&zip_path);
        let _ = saves::inspect_saves_zip(&save_path);
        let _ = library_backup::inspect_library_archive(&save_path);
    }
}

#[test]
fn pk7_parser_handles_mutated_and_truncated_archives() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("maps/map01")).unwrap();
    fs::write(src.join("GAMEINFO"), b"IWAD = \"doom2.wad\"\n").unwrap();
    fs::write(src.join("PLAYPAL"), [3u8; 768]).unwrap();
    fs::write(src.join("DECORATE"), b"actor Pk7Fuzz : DoomImp {}\n").unwrap();
    fs::write(src.join("maps/map01/things"), b"x").unwrap();
    let valid_path = dir.path().join("valid.pk7");
    sevenz_rust2::compress_to_path(&src, &valid_path).unwrap();
    let valid = fs::read(&valid_path).unwrap();
    let mutated = dir.path().join("fuzz.pk7");
    let mut rng = Rng::new(0x504b_37ff_0050_4b37);
    for _ in 0..80 {
        let bytes = mutate(&valid, &mut rng);
        write_bytes(&mutated, &bytes);
        let info = wad::inspect_mod(&mutated);
        assert_eq!(info.kind, ModKind::Pk7);
        let _ = wad::read_pk7_entry_matching(&mutated, 4096, |_| Some(0));
        let _ = wad::read_pk7_entries_matching(&mutated, 4096, 4, |_| Some(0));
        let _ = wad::read_pk7_palette(&mutated);
    }
    for len in 0..valid.len().min(64) {
        write_bytes(&mutated, &valid[..len]);
        let _ = wad::inspect_mod(&mutated);
    }
}

#[test]
fn doom_picture_decoder_handles_mutated_inputs_without_panicking() {
    let palette = [[1u8, 2, 3]; 256];
    let valid = simple_picture();
    let decoded = wad::decode_picture(&valid, &palette).unwrap();
    assert_eq!(decoded.dimensions(), (2, 2));
    for len in 0..valid.len() {
        let result = wad::decode_picture(&valid[..len], &palette);
        if let Ok(image) = result {
            assert!(image.width() <= 8192 && image.height() <= 8192);
        }
    }
    let mut rng = Rng::new(0x444f_4f4d_5049_4354);
    for _ in 0..1000 {
        let bytes = mutate(&valid, &mut rng);
        if let Ok(image) = wad::decode_picture(&bytes, &palette) {
            assert!(image.width() <= 8192 && image.height() <= 8192);
            let expected_len = (image.width() as usize)
                .checked_mul(image.height() as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .unwrap();
            assert_eq!(image.as_raw().len(), expected_len);
        }
    }
    // Random bytes: dimensions are bounded by the table-size check before any
    // large image allocation can happen.
    for _ in 0..500 {
        let len = rng.below(128);
        let mut bytes = vec![0u8; len];
        for byte in &mut bytes {
            *byte = rng.next() as u8;
        }
        let _ = wad::decode_picture(&bytes, &palette);
    }
}

#[test]
fn profile_bundle_and_settings_backup_reject_garbage_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(dir.path());
    paths.ensure().unwrap();
    let profile = wadlock_core::model::Profile {
        id: "p1".into(),
        title: "Fuzz".into(),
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
        settings: Default::default(),
        launch: Default::default(),
        desktop: Default::default(),
        favorite: false,
        tags: Vec::new(),
        source: Default::default(),
        created_at: 1,
        updated_at: 1,
        last_played: None,
        playtime_secs: 0,
        active_play: None,
        ingame_cvars: Default::default(),
        ingame_bindings: Default::default(),
    };
    let bundle = backup::create_profile_bundle(&AppState::default(), &profile).unwrap();
    let json = serde_json::to_vec(&bundle).unwrap();
    let path = dir.path().join("fuzz.json");
    let mut rng = Rng::new(0x4255_4e44_4c45);
    for _ in 0..200 {
        let bytes = mutate(&json, &mut rng);
        write_bytes(&path, &bytes);
        let _ = backup::read_profile_bundle(&path);
        let _ = backup::read_backup(&path);
    }
    // A valid state/backup roundtrip still works after fuzzing temp files.
    let backup_json =
        serde_json::to_vec(&backup::create_backup(&AppState::default()).unwrap()).unwrap();
    fs::write(&path, backup_json).unwrap();
    assert!(backup::read_backup(&path).is_ok());
    let _ = state::load_state(&paths);
}
