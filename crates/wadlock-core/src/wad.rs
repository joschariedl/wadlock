//! Conservative WAD/PK3 inspection.
//!
//! WADlock only reads headers and lump directories here. It never executes
//! anything from a mod, and every offset is bounds-checked against the file.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};
use image::RgbaImage;
use serde::{Deserialize, Serialize};

use crate::model::{GameFamily, ModKind};
use crate::util::human_size;

const MAX_WAD_LUMPS: usize = 1_000_000;
const MAX_WAD_SIZE: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const MAX_LUMP_SIZE: usize = 64 * 1024 * 1024;
pub(crate) const MAX_SCRIPT_READ: usize = 8 * 1024 * 1024;
pub(crate) const MAX_ZIP_ENTRIES: usize = 200_000;
const MAX_PK7_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_PK7_MEMORY_KB: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WadKind {
    Iwad,
    Pwad,
}

impl WadKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Iwad => "IWAD",
            Self::Pwad => "PWAD",
        }
    }
}

/// Unified, read-only view of a WAD or zip-based mod.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModInfo {
    pub kind: ModKind,
    pub size: u64,
    pub header: Option<WadKind>,
    /// Uppercase WAD lumps, or lowercased zip entry names.
    pub lumps: Vec<String>,
    pub maps: Vec<String>,
    pub game: GameFamily,
    pub has_titlepic: bool,
    pub has_m_doom: bool,
    pub gameinfo_iwad: Option<String>,
    pub gameinfo_name: Option<String>,
    pub actors: Vec<String>,
    /// Non-fatal inspection problem (e.g. corrupt WAD). Missing art is not an error.
    pub error: Option<String>,
}

impl ModInfo {
    pub fn is_archive(&self) -> bool {
        matches!(self.kind, ModKind::Archive | ModKind::Pk7)
    }

    pub fn map_family(&self) -> GameFamily {
        if self.game != GameFamily::Unknown {
            return self.game;
        }
        family_from_maps(&self.maps)
    }

    pub fn lump_set(&self) -> BTreeSet<&str> {
        self.lumps.iter().map(String::as_str).collect()
    }

    pub fn summary(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let mut bits = Vec::new();
        bits.push(self.kind.label().to_string());
        bits.push(human_size(self.size));
        if !self.maps.is_empty() {
            bits.push(format!(
                "{} map{}",
                self.maps.len(),
                if self.maps.len() == 1 { "" } else { "s" }
            ));
        }
        if !self.actors.is_empty() {
            bits.push(format!(
                "{} actor{}",
                self.actors.len(),
                if self.actors.len() == 1 { "" } else { "s" }
            ));
        }
        bits.join(" · ")
    }
}

pub fn inspect_mod(path: &Path) -> ModInfo {
    let kind = ModKind::from_path(path);
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut info = ModInfo {
        kind,
        size,
        ..Default::default()
    };

    match kind {
        ModKind::Wad => match read_wad_info(path) {
            Ok(wad) => {
                info.header = Some(wad.header);
                info.lumps = wad.lumps;
                info.maps = wad.maps;
                info.game = wad.game;
                info.has_titlepic = wad.has_titlepic;
                info.has_m_doom = wad.has_m_doom;
                info.gameinfo_iwad = wad.gameinfo_iwad;
                info.gameinfo_name = wad.gameinfo_name;
                info.actors = wad.actors;
            }
            Err(err) => info.error = Some(format!("Invalid WAD: {err}")),
        },
        ModKind::Archive => match read_zip_info(path) {
            Ok(zip) => {
                info.lumps = zip.lumps;
                info.maps = zip.maps;
                info.game = zip.game;
                info.has_titlepic = zip.has_titlepic;
                info.has_m_doom = zip.has_m_doom;
                info.gameinfo_iwad = zip.gameinfo_iwad;
                info.gameinfo_name = zip.gameinfo_name;
                info.actors = zip.actors;
            }
            Err(err) => info.error = Some(format!("Invalid archive: {err}")),
        },
        ModKind::Pk7 => match read_pk7_info(path) {
            Ok(pk7) => {
                info.lumps = pk7.lumps;
                info.maps = pk7.maps;
                info.game = pk7.game;
                info.has_titlepic = pk7.has_titlepic;
                info.has_m_doom = pk7.has_m_doom;
                info.gameinfo_iwad = pk7.gameinfo_iwad;
                info.gameinfo_name = pk7.gameinfo_name;
                info.actors = pk7.actors;
            }
            Err(err) => info.error = Some(format!("Could not read PK7 archive: {err:#}")),
        },
        ModKind::Dehacked => {
            info.error = None;
        }
        ModKind::Other => {
            info.error = Some("Unsupported file type.".to_string());
        }
    }

    info
}

/// Inspect an IWAD and require a valid IWAD header.
pub fn inspect_iwad(path: &Path) -> Result<ModInfo> {
    let wad = read_wad_info(path)?;
    if wad.header != WadKind::Iwad {
        bail!(
            "{} is a PWAD, not an IWAD. Choose a core game IWAD (doom.wad, doom2.wad, freedoom1.wad, ...).",
            path.display()
        );
    }
    let mut info = ModInfo {
        kind: ModKind::Wad,
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        header: Some(WadKind::Iwad),
        lumps: wad.lumps,
        maps: wad.maps,
        game: wad.game,
        has_titlepic: wad.has_titlepic,
        has_m_doom: wad.has_m_doom,
        gameinfo_iwad: wad.gameinfo_iwad,
        gameinfo_name: wad.gameinfo_name,
        actors: wad.actors,
        error: None,
    };
    if info.game == GameFamily::Unknown {
        info.game = GameFamily::from_filename(
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default(),
        );
    }
    Ok(info)
}

#[derive(Debug, Clone)]
pub struct WadInfo {
    pub header: WadKind,
    pub lumps: Vec<String>,
    pub maps: Vec<String>,
    pub game: GameFamily,
    pub has_titlepic: bool,
    pub has_m_doom: bool,
    pub gameinfo_iwad: Option<String>,
    pub gameinfo_name: Option<String>,
    pub actors: Vec<String>,
}

pub fn read_wad_info(path: &Path) -> Result<WadInfo> {
    let mut file =
        File::open(path).with_context(|| format!("Cannot open WAD {}", path.display()))?;
    let file_len = file.metadata()?.len();
    if file_len > MAX_WAD_SIZE {
        bail!("WAD is larger than 4 GiB");
    }
    if file_len < 12 {
        bail!("file is too short to be a WAD");
    }

    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    let header_kind = match &header[0..4] {
        b"IWAD" => WadKind::Iwad,
        b"PWAD" => WadKind::Pwad,
        _ => bail!("missing IWAD/PWAD signature"),
    };
    let num_lumps = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if num_lumps < 0 || num_lumps as usize > MAX_WAD_LUMPS {
        bail!("invalid lump count ({num_lumps})");
    }
    if dir_offset < 12 || dir_offset as u64 > file_len {
        bail!("invalid directory offset");
    }
    let num_lumps = num_lumps as usize;
    let dir_len = num_lumps
        .checked_mul(16)
        .context("WAD directory size overflow")? as u64;
    if dir_offset as u64 + dir_len > file_len {
        bail!("WAD directory runs past end of file");
    }

    file.seek(SeekFrom::Start(dir_offset as u64))?;
    let mut lumps = Vec::with_capacity(num_lumps);
    for _ in 0..num_lumps {
        let mut entry = [0u8; 16];
        file.read_exact(&mut entry)?;
        let name = String::from_utf8_lossy(&entry[8..16])
            .trim_end_matches('\0')
            .to_ascii_uppercase();
        if !name.is_empty() {
            lumps.push(name);
        }
    }

    let maps = find_maps(&lumps);
    let has_titlepic = lumps.iter().any(|l| l == "TITLEPIC" || l == "TITLE");
    let has_m_doom = lumps.iter().any(|l| l == "M_DOOM");
    let game = game_for(&lumps, &maps, path);

    let gameinfo = read_lump(path, "GAMEINFO").ok().flatten();
    let gameinfo_text = gameinfo
        .as_deref()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();
    let (gameinfo_iwad, gameinfo_name) = parse_gameinfo(&gameinfo_text);

    let mut script = String::new();
    for lump in ["DECORATE", "ZSCRIPT"] {
        if let Ok(Some(bytes)) = read_lump_limited(path, lump, MAX_SCRIPT_READ) {
            script.push_str(&String::from_utf8_lossy(&bytes));
            script.push('\n');
        }
    }
    let actors = scan_actor_names(&script);

    Ok(WadInfo {
        header: header_kind,
        lumps,
        maps,
        game,
        has_titlepic,
        has_m_doom,
        gameinfo_iwad,
        gameinfo_name,
        actors,
    })
}

#[derive(Debug, Clone)]
pub struct ZipInfo {
    pub lumps: Vec<String>,
    pub maps: Vec<String>,
    pub game: GameFamily,
    pub has_titlepic: bool,
    pub has_m_doom: bool,
    pub gameinfo_iwad: Option<String>,
    pub gameinfo_name: Option<String>,
    pub actors: Vec<String>,
}

/// Open a PK7 (7z) archive with WADlock's bounded read-only settings: single
/// decoder thread, bounded decoder memory, entry count and declared total size.
pub(crate) fn pk7_open(path: &Path) -> Result<sevenz_rust2::ArchiveReader<File>> {
    use sevenz_rust2::{ArchiveReader, Password};

    let file =
        File::open(path).with_context(|| format!("Cannot open PK7 archive {}", path.display()))?;
    let mut reader =
        ArchiveReader::new_with_memory_limit(file, Password::empty(), MAX_PK7_MEMORY_KB)
            .map_err(|err| anyhow::anyhow!("Not a readable 7z archive: {err}"))?;
    reader.set_thread_count(1);
    let archive = reader.archive();
    if archive.files.len() > MAX_ZIP_ENTRIES {
        bail!("PK7 archive contains too many entries");
    }
    let total_size = archive
        .files
        .iter()
        .try_fold(0u64, |total, entry| total.checked_add(entry.size()))
        .context("PK7 archive declared size overflow")?;
    if total_size > MAX_PK7_TOTAL_BYTES {
        bail!("PK7 archive is too large");
    }
    Ok(reader)
}

pub(crate) fn archive_has_titlepic(lumps: &[String]) -> bool {
    lumps.iter().any(|n| {
        n == "titlepic"
            || n.ends_with("/titlepic")
            || n.ends_with("/titlepic.png")
            || n.ends_with("/titlepic.jpg")
            || n.ends_with("/titlepic.jpeg")
            || n.ends_with("/titlepic.webp")
            || n == "titlepic.png"
            || n == "titlepic.jpg"
            || n == "titlepic.jpeg"
            || n == "titlepic.webp"
    })
}

pub(crate) fn archive_has_m_doom(lumps: &[String]) -> bool {
    lumps.iter().any(|n| {
        n == "m_doom"
            || n.ends_with("/m_doom")
            || n.ends_with("/m_doom.png")
            || n.ends_with("/m_doom.jpg")
            || n.ends_with("/m_doom.jpeg")
            || n.ends_with("/m_doom.webp")
            || n == "m_doom.png"
            || n == "m_doom.jpg"
            || n == "m_doom.jpeg"
            || n == "m_doom.webp"
    })
}

pub(crate) fn archive_script_entry(lower: &str) -> bool {
    lower.ends_with(".zc")
        || lower.ends_with(".zs")
        || lower.ends_with(".dec")
        || lower.ends_with(".decorate")
        || lower == "decorate"
        || lower == "zscript"
}

/// Inspect a PK7 (7z) archive using the same bounded, read-only rules as a
/// zip-based PK3: entry list for maps/lump names, bounded reads for GAMEINFO
/// and actor scripts, and bounded streaming for artwork/options elsewhere.
fn read_pk7_info(path: &Path) -> Result<ModInfo> {
    use std::io::Read as _;

    use sevenz_rust2::EntryDecision;

    let mut reader = pk7_open(path)?;
    let (lumps, solid, has_gameinfo_entry, script_entries) = {
        let archive = reader.archive();
        let mut lumps = Vec::with_capacity(archive.files.len());
        let mut has_gameinfo_entry = false;
        let mut script_entries = 0usize;
        for entry in &archive.files {
            if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
                continue;
            }
            let lower = entry.name().replace('\\', "/").to_ascii_lowercase();
            if lower == "gameinfo" || lower.ends_with("/gameinfo") {
                has_gameinfo_entry = true;
            }
            if entry.size <= MAX_SCRIPT_READ as u64 && archive_script_entry(&lower) {
                script_entries += 1;
            }
            lumps.push(lower);
        }
        (lumps, archive.is_solid, has_gameinfo_entry, script_entries)
    };
    let maps = find_maps(&lumps);
    let has_titlepic = archive_has_titlepic(&lumps);
    let has_m_doom = archive_has_m_doom(&lumps);
    let game = game_for(&lumps, &maps, path);

    let mut gameinfo_text = String::new();
    let mut gameinfo_seen = !has_gameinfo_entry;
    let mut script = String::new();
    let mut script_budget = MAX_SCRIPT_READ;
    let mut scripts_remaining = script_entries;

    if has_gameinfo_entry || scripts_remaining > 0 {
        let result = reader.for_each_entries_with_decision(|entry, data| {
            let skip = if solid {
                EntryDecision::Continue
            } else {
                EntryDecision::SkipBlock
            };
            if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
                return Ok(skip);
            }
            let lower = entry.name().replace('\\', "/").to_ascii_lowercase();
            let want_gameinfo =
                !gameinfo_seen && (lower == "gameinfo" || lower.ends_with("/gameinfo"));
            let want_script = scripts_remaining > 0
                && script_budget > 0
                && entry.size <= MAX_SCRIPT_READ as u64
                && archive_script_entry(&lower);
            if !want_gameinfo && !want_script {
                if !solid && gameinfo_seen && scripts_remaining == 0 {
                    return Ok(EntryDecision::Stop);
                }
                return Ok(skip);
            }
            if want_gameinfo {
                let mut text = String::new();
                let _ = data.take(256 * 1024).read_to_string(&mut text);
                gameinfo_text = text;
                gameinfo_seen = true;
            }
            if want_script {
                let take = script_budget.min(entry.size.min(MAX_SCRIPT_READ as u64) as usize);
                let mut bytes = Vec::with_capacity(take);
                data.take(take as u64)
                    .read_to_end(&mut bytes)
                    .map_err(sevenz_rust2::Error::from)?;
                script_budget = script_budget.saturating_sub(bytes.len());
                script.push_str(&String::from_utf8_lossy(&bytes));
                script.push('\n');
                scripts_remaining = scripts_remaining.saturating_sub(1);
            }
            if gameinfo_seen && (scripts_remaining == 0 || script_budget == 0) {
                Ok(EntryDecision::Stop)
            } else if solid {
                Ok(EntryDecision::Continue)
            } else {
                Ok(EntryDecision::SkipBlock)
            }
        });
        if let Err(err) = result {
            bail!("Could not read PK7 entries: {err}");
        }
    }
    let (gameinfo_iwad, gameinfo_name) = parse_gameinfo(&gameinfo_text);
    let actors = scan_actor_names(&script);
    Ok(ModInfo {
        kind: ModKind::Pk7,
        header: None,
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        lumps,
        maps,
        game,
        has_titlepic,
        has_m_doom,
        gameinfo_iwad,
        gameinfo_name,
        actors,
        error: None,
    })
}

pub fn read_zip_info(path: &Path) -> Result<ZipInfo> {
    let file =
        File::open(path).with_context(|| format!("Cannot open archive {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Not a readable zip archive: {}", path.display()))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("archive contains too many entries");
    }

    let mut lumps = Vec::with_capacity(archive.len());
    let mut gameinfo_idx = None;
    let mut palette_idx = None;
    let mut script_indices = Vec::new();

    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name()?.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        lumps.push(lower.clone());
        if lower == "gameinfo" {
            gameinfo_idx = Some(i);
        }
        if lower == "playpal" || lower == "playpal.lmp" {
            palette_idx = Some(i);
        }
        if archive_script_entry(&lower) && entry.size() <= MAX_SCRIPT_READ as u64 {
            script_indices.push(i);
        }
    }

    let maps = find_maps(&lumps);
    let has_titlepic = archive_has_titlepic(&lumps);
    let has_m_doom = archive_has_m_doom(&lumps);
    let game = game_for(&lumps, &maps, path);

    let mut gameinfo_iwad = None;
    let mut gameinfo_name = None;
    if let Some(i) = gameinfo_idx
        && let Ok(mut entry) = archive.by_index(i)
    {
        let mut text = String::new();
        let _ = entry.by_ref().take(256 * 1024).read_to_string(&mut text);
        (gameinfo_iwad, gameinfo_name) = parse_gameinfo(&text);
    }

    let mut script = String::new();
    let mut script_budget = MAX_SCRIPT_READ;
    for i in script_indices {
        if script_budget == 0 {
            break;
        }
        if let Ok(mut entry) = archive.by_index(i) {
            let mut text = String::new();
            let take = script_budget.min(entry.size().min(MAX_SCRIPT_READ as u64) as usize);
            if entry
                .by_ref()
                .take(take as u64)
                .read_to_string(&mut text)
                .is_ok()
            {
                script_budget = script_budget.saturating_sub(text.len());
                script.push_str(&text);
                script.push('\n');
            }
        }
    }
    let actors = scan_actor_names(&script);

    let _ = palette_idx;
    Ok(ZipInfo {
        lumps,
        maps,
        game,
        has_titlepic,
        has_m_doom,
        gameinfo_iwad,
        gameinfo_name,
        actors,
    })
}

/// Read a named WAD lump, case-insensitively. Bounds are validated.
pub fn read_lump(path: &Path, wanted: &str) -> Result<Option<Vec<u8>>> {
    read_lump_limited(path, wanted, MAX_LUMP_SIZE)
}

pub fn read_lump_limited(path: &Path, wanted: &str, limit: usize) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 12 {
        return Ok(None);
    }
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"IWAD" && &header[0..4] != b"PWAD" {
        return Ok(None);
    }
    let num_lumps = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if num_lumps < 0 || dir_offset < 12 {
        return Ok(None);
    }
    let num_lumps = num_lumps as usize;
    if num_lumps > MAX_WAD_LUMPS {
        return Ok(None);
    }
    if dir_offset as u64 + (num_lumps as u64) * 16 > file_len {
        return Ok(None);
    }

    file.seek(SeekFrom::Start(dir_offset as u64))?;
    let wanted_upper = wanted.to_ascii_uppercase();
    for _ in 0..num_lumps {
        let mut entry = [0u8; 16];
        file.read_exact(&mut entry)?;
        let name = String::from_utf8_lossy(&entry[8..16])
            .trim_end_matches('\0')
            .to_ascii_uppercase();
        if name == wanted_upper {
            let offset = i32::from_le_bytes(entry[0..4].try_into().unwrap());
            let size = i32::from_le_bytes(entry[4..8].try_into().unwrap());
            if offset < 0 || size < 0 {
                return Ok(None);
            }
            let (offset, size) = (offset as u64, size as usize);
            if offset + size as u64 > file_len || size > limit {
                return Ok(None);
            }
            let mut data = vec![0u8; size];
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data)?;
            return Ok(Some(data));
        }
    }
    Ok(None)
}

pub fn read_wad_palette(path: &Path) -> Result<Option<[[u8; 3]; 256]>> {
    // PLAYPAL stores 14 palettes (768 bytes each, 10.5 KiB total); every
    // palette uses the first 768 bytes. Do not cap the read at 768 bytes or
    // the lump will be rejected as oversized and the art falls back to a
    // placeholder.
    let Some(bytes) = read_lump_limited(path, "PLAYPAL", 64 * 1024)? else {
        return Ok(None);
    };
    if bytes.len() < 768 {
        return Ok(None);
    }
    let mut palette = [[0u8; 3]; 256];
    for (i, rgb) in palette.iter_mut().enumerate() {
        rgb.copy_from_slice(&bytes[i * 3..i * 3 + 3]);
    }
    Ok(Some(palette))
}

/// List the lump names of a WAD in directory order. Header and directory
/// bounds are validated like the other bounded readers.
pub fn list_wad_lump_names(path: &Path) -> Result<Vec<String>> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 12 {
        return Ok(Vec::new());
    }
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"IWAD" && &header[0..4] != b"PWAD" {
        return Ok(Vec::new());
    }
    let num_lumps = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if num_lumps < 0 || dir_offset < 12 {
        return Ok(Vec::new());
    }
    let num_lumps = num_lumps as usize;
    if num_lumps > MAX_WAD_LUMPS || dir_offset as u64 + (num_lumps as u64) * 16 > file_len {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(dir_offset as u64))?;
    let mut names = Vec::with_capacity(num_lumps);
    for _ in 0..num_lumps {
        let mut entry = [0u8; 16];
        file.read_exact(&mut entry)?;
        names.push(
            String::from_utf8_lossy(&entry[8..16])
                .trim_end_matches('\0')
                .to_ascii_uppercase(),
        );
    }
    Ok(names)
}

/// Read a zip entry case-insensitively. The entry is only read, never extracted.
pub fn read_zip_entry(path: &Path, wanted_names: &[&str]) -> Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Ok(None);
    }
    let wanted: Vec<String> = wanted_names
        .iter()
        .map(|s| s.to_ascii_lowercase().replace('\\', "/"))
        .collect();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name()?.replace('\\', "/").to_ascii_lowercase();
        if wanted.contains(&name) {
            if entry.size() > MAX_LUMP_SIZE as u64 {
                return Ok(None);
            }
            let mut data = Vec::with_capacity(entry.size() as usize);
            drop(entry);
            let mut entry = archive.by_index(i)?;
            entry
                .by_ref()
                .take(MAX_LUMP_SIZE as u64)
                .read_to_end(&mut data)?;
            return Ok(Some(data));
        }
    }
    Ok(None)
}

/// Read the best-scoring zip entry without using archive entry names as
/// filesystem paths. `score` returns lower values for preferred matches;
/// ties prefer shorter names then archive order. Bounded by entry count and
/// `limit` bytes.
pub fn read_zip_entry_matching(
    path: &Path,
    limit: usize,
    mut score: impl FnMut(&str) -> Option<u32>,
) -> Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Ok(None);
    }
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.is_dir() || entry.size() == 0 || entry.size() > limit as u64 {
            continue;
        }
        let raw = entry.name()?;
        let lower = raw.replace('\\', "/").to_ascii_lowercase();
        if let Some(score) = score(&lower) {
            let key = (score, lower.len(), i);
            if best.as_ref().is_none_or(|current| key < *current) {
                best = Some(key);
            }
        }
    }
    let Some((_, _, index)) = best else {
        return Ok(None);
    };
    let mut entry = archive.by_index(index)?;
    let mut data = Vec::with_capacity(entry.size().min(limit as u64) as usize);
    entry.by_ref().take(limit as u64).read_to_end(&mut data)?;
    Ok(Some(data))
}

/// Read multiple matching zip entries without using archive entry names as
/// filesystem paths. Candidates are scored by the caller (`None` = ignore),
/// ordered by `(score, lower_name_len, archive_index)`, and capped by
/// `max_entries`; every read is bounded by `limit` bytes. Returned names keep
/// their original archive path (with `/` separators) for display.
pub fn read_zip_entries_matching(
    path: &Path,
    limit: usize,
    max_entries: usize,
    mut score: impl FnMut(&str) -> Option<u32>,
) -> Result<Vec<(String, Vec<u8>)>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    if archive.len() > MAX_ZIP_ENTRIES || max_entries == 0 {
        return Ok(Vec::new());
    }
    let mut candidates: Vec<(u32, usize, usize, String, String)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.is_dir() || entry.size() == 0 || entry.size() > limit as u64 {
            continue;
        }
        let raw = entry.name()?.replace('\\', "/");
        let lower = raw.to_ascii_lowercase();
        let Some(entry_score) = score(&lower) else {
            continue;
        };
        candidates.push((entry_score, lower.len(), i, raw, lower));
    }
    candidates.sort_by_key(|a| (a.0, a.1, a.2));
    candidates.truncate(max_entries);
    let mut out = Vec::with_capacity(candidates.len());
    for (_, _, index, display_name, _) in candidates {
        let mut entry = archive.by_index(index)?;
        let mut data = Vec::with_capacity(entry.size().min(limit as u64) as usize);
        entry.by_ref().take(limit as u64).read_to_end(&mut data)?;
        out.push((display_name, data));
    }
    Ok(out)
}

pub fn read_zip_palette(path: &Path) -> Result<Option<[[u8; 3]; 256]>> {
    let Some(bytes) = read_zip_entry(path, &["playpal", "playpal.lmp"])? else {
        return Ok(None);
    };
    if bytes.len() < 768 {
        return Ok(None);
    }
    let mut palette = [[0u8; 3]; 256];
    for (i, rgb) in palette.iter_mut().enumerate() {
        rgb.copy_from_slice(&bytes[i * 3..i * 3 + 3]);
    }
    Ok(Some(palette))
}

/// Read one matching PK7 (7z) entry as bounded raw bytes without extracting
/// the archive to disk. Entries are ordered by `(score, lower_name_len,
/// archive_index)` like the zip equivalent.
pub fn read_pk7_entry_matching(
    path: &Path,
    limit: usize,
    score: impl FnMut(&str) -> Option<u32>,
) -> Result<Option<Vec<u8>>> {
    let mut entries = read_pk7_entries_matching(path, limit, 1, score)?;
    Ok(entries.pop().map(|(_, bytes)| bytes))
}

/// Read multiple matching PK7 (7z) entries with bounded memory. Candidates are
/// scored by the caller (`None` = ignore), ordered by `(score, lower_name_len,
/// archive_index)` and capped by `max_entries`; every read is limited to
/// `limit` bytes. Returned names use `/` separators for display.
pub fn read_pk7_entries_matching(
    path: &Path,
    limit: usize,
    max_entries: usize,
    mut score: impl FnMut(&str) -> Option<u32>,
) -> Result<Vec<(String, Vec<u8>)>> {
    use std::collections::{HashMap, VecDeque};
    use std::io::Read as _;

    use sevenz_rust2::EntryDecision;

    if max_entries == 0 {
        return Ok(Vec::new());
    }
    let mut reader = pk7_open(path)?;
    let (candidates, solid) = {
        let archive = reader.archive();
        let mut candidates: Vec<(u32, usize, usize, String, String)> = Vec::new();
        for (index, entry) in archive.files.iter().enumerate() {
            if entry.is_directory()
                || entry.is_anti_item()
                || !entry.has_stream()
                || entry.size == 0
                || entry.size > limit as u64
            {
                continue;
            }
            let raw = entry.name().replace('\\', "/");
            let lower = raw.to_ascii_lowercase();
            let Some(entry_score) = score(&lower) else {
                continue;
            };
            candidates.push((entry_score, lower.len(), index, raw, lower));
        }
        candidates.sort_by_key(|a| (a.0, a.1, a.2));
        candidates.truncate(max_entries);
        (candidates, archive.is_solid)
    };
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mut slots_by_name: HashMap<String, VecDeque<usize>> = HashMap::new();
    for (slot, (_, _, _, raw, _)) in candidates.iter().enumerate() {
        slots_by_name
            .entry(raw.clone())
            .or_default()
            .push_back(slot);
    }
    let mut out: Vec<Option<Vec<u8>>> = vec![None; candidates.len()];
    let mut remaining = candidates.len();
    let result = reader.for_each_entries_with_decision(|entry, data| {
        let skip = if solid {
            EntryDecision::Continue
        } else {
            EntryDecision::SkipBlock
        };
        if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
            return Ok(skip);
        }
        let raw = entry.name().replace('\\', "/");
        let Some(slot) = slots_by_name
            .get_mut(&raw)
            .and_then(|queue| queue.pop_front())
        else {
            return Ok(skip);
        };
        let take = entry.size.min(limit as u64) as usize;
        let mut bytes = Vec::with_capacity(take);
        data.take(take as u64)
            .read_to_end(&mut bytes)
            .map_err(sevenz_rust2::Error::from)?;
        out[slot] = Some(bytes);
        remaining = remaining.saturating_sub(1);
        if remaining == 0 {
            Ok(EntryDecision::Stop)
        } else if solid {
            Ok(EntryDecision::Continue)
        } else {
            Ok(EntryDecision::SkipBlock)
        }
    });
    result.map_err(|err| anyhow::anyhow!("Could not read PK7 entries: {err}"))?;
    Ok(candidates
        .into_iter()
        .zip(out)
        .filter_map(|((_, _, _, raw, _), data)| data.map(|bytes| (raw, bytes)))
        .collect())
}

pub fn read_pk7_palette(path: &Path) -> Result<Option<[[u8; 3]; 256]>> {
    let Some(bytes) = read_pk7_entry_matching(path, 64 * 1024, |lower| {
        (lower == "playpal" || lower == "playpal.lmp").then_some(0)
    })?
    else {
        return Ok(None);
    };
    if bytes.len() < 768 {
        return Ok(None);
    }
    let mut palette = [[0u8; 3]; 256];
    for (i, rgb) in palette.iter_mut().enumerate() {
        rgb.copy_from_slice(&bytes[i * 3..i * 3 + 3]);
    }
    Ok(Some(palette))
}

/// Decode a Doom picture (patch) into RGBA using the supplied PLAYPAL.
pub fn decode_picture(data: &[u8], palette: &[[u8; 3]; 256]) -> Result<RgbaImage> {
    if data.len() < 8 {
        bail!("picture is too short");
    }
    let width = u16::from_le_bytes(data[0..2].try_into().unwrap()) as u32;
    let height = u16::from_le_bytes(data[2..4].try_into().unwrap()) as u32;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        bail!("invalid picture dimensions");
    }
    let offsets_start = 8usize;
    let offsets_end = offsets_start
        .checked_add(width as usize * 4)
        .context("picture column table overflow")?;
    if offsets_end > data.len() {
        bail!("picture column table is truncated");
    }

    let mut image = RgbaImage::new(width, height);
    for x in 0..width as usize {
        let column_offset = u32::from_le_bytes(
            data[offsets_start + x * 4..offsets_start + x * 4 + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        if column_offset >= data.len() {
            continue;
        }
        let mut pos = column_offset;
        loop {
            if pos >= data.len() {
                break;
            }
            let top_delta = data[pos];
            if top_delta == 0xFF {
                break;
            }
            if pos + 3 > data.len() {
                break;
            }
            let length = data[pos + 1] as usize;
            if length == 0 {
                break;
            }
            let pixel_start = pos + 3;
            let pixel_end = pixel_start
                .checked_add(length)
                .context("picture post overflow")?;
            if pixel_end + 1 > data.len() {
                break;
            }
            for i in 0..length {
                let y = top_delta as usize + i;
                if y < height as usize && x < width as usize {
                    let index = data[pixel_start + i] as usize;
                    let [r, g, b] = palette[index];
                    image.put_pixel(x as u32, y as u32, image::Rgba([r, g, b, 255]));
                }
            }
            pos = pixel_end + 1;
        }
    }
    Ok(image)
}

pub fn find_maps(names: &[String]) -> Vec<String> {
    let mut maps = Vec::new();
    for name in names {
        let base = name
            .rsplit('/')
            .next()
            .unwrap_or(name)
            .trim_end_matches(".wad")
            .to_ascii_uppercase();
        if is_episode_map(&base) || is_numeric_map(&base) {
            if !maps.iter().any(|m| m == &base) {
                maps.push(base);
            }
        } else if let Some(stripped) = base.strip_suffix('/') {
            let _ = stripped;
        }
    }
    // PK3 map directories often appear as "maps/map01/things"; the entry
    // above gives us "things", so also inspect the parent path.
    for name in names {
        let parts: Vec<&str> = name.split('/').collect();
        for part in parts {
            let upper = part.trim_end_matches(".wad").to_ascii_uppercase();
            if (is_episode_map(&upper) || is_numeric_map(&upper))
                && !maps.iter().any(|m| m == &upper)
            {
                maps.push(upper);
            }
        }
    }
    maps.sort();
    maps.dedup();
    maps
}

pub fn is_episode_map(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 4
        && bytes[0] == b'E'
        && bytes[1].is_ascii_digit()
        && bytes[2] == b'M'
        && bytes[3].is_ascii_digit()
}

pub fn is_numeric_map(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 5
        && bytes[0] == b'M'
        && bytes[1] == b'A'
        && bytes[2] == b'P'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
}

pub fn family_from_maps(maps: &[String]) -> GameFamily {
    let episode = maps.iter().any(|m| is_episode_map(m));
    let numeric = maps.iter().any(|m| is_numeric_map(m));
    if episode && !numeric {
        GameFamily::Doom1
    } else if numeric && !episode {
        GameFamily::Doom2
    } else {
        GameFamily::Unknown
    }
}

pub(crate) fn game_for(lumps: &[String], maps: &[String], path: &Path) -> GameFamily {
    let from_name = GameFamily::from_filename(
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default(),
    );
    if from_name != GameFamily::Unknown {
        return from_name;
    }
    let _ = lumps;
    family_from_maps(maps)
}

pub fn parse_gameinfo(text: &str) -> (Option<String>, Option<String>) {
    let mut iwad = None;
    let mut name = None;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim()
            .to_string();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "iwad" => iwad = Some(value),
            "gamename" => name = Some(value),
            _ => {}
        }
    }
    (iwad, name)
}

pub fn scan_actor_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        let lower = line.to_ascii_lowercase();
        let rest = if let Some(rest) = lower.strip_prefix("actor ") {
            Some(rest)
        } else {
            lower.strip_prefix("class ")
        };
        let Some(rest) = rest else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if name.len() >= 2 && name.len() <= 64 && !names.iter().any(|n| n == &name) {
            names.push(name);
        }
        if names.len() >= 5000 {
            break;
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn synthetic_wad(dir: &Path, header: &[u8; 4], lumps: &[(&str, &[u8])]) -> std::path::PathBuf {
        let mut data = Vec::new();
        data.extend_from_slice(header);
        data.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
        let dir_offset_pos = data.len();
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
        data[dir_offset_pos..dir_offset_pos + 4].copy_from_slice(&dir_offset.to_le_bytes());
        data.extend_from_slice(&directory);
        let path = dir.join("test.wad");
        fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn reads_iwad_header_and_maps() {
        let dir = tempfile::tempdir().unwrap();
        let path = synthetic_wad(
            dir.path(),
            b"IWAD",
            &[("PLAYPAL", &[0u8; 768]), ("MAP01", &[0u8; 4])],
        );
        let info = inspect_iwad(&path).unwrap();
        assert_eq!(info.header, Some(WadKind::Iwad));
        assert_eq!(info.maps, vec!["MAP01"]);
        assert_eq!(info.game, GameFamily::Doom2);
    }

    #[test]
    fn rejects_pwad_as_iwad() {
        let dir = tempfile::tempdir().unwrap();
        let path = synthetic_wad(dir.path(), b"PWAD", &[("E1M1", &[0u8; 4])]);
        assert!(inspect_iwad(&path).is_err());
    }

    #[test]
    fn parses_gameinfo_and_actors() {
        let (iwad, name) =
            parse_gameinfo("IWAD = \"doom2.wad\"\nGAMENAME = \"My Conversion\" // comment\n");
        assert_eq!(iwad.as_deref(), Some("doom2.wad"));
        assert_eq!(name.as_deref(), Some("My Conversion"));
        let actors = scan_actor_names(
            "actor MyImp : DoomImp 1234\nclass FancyWeapon : Pistol\n// actor Ignored\n",
        );
        assert_eq!(actors, vec!["myimp", "fancyweapon"]);
    }

    #[test]
    fn reads_palette_from_full_playpal_lump() {
        // Regression test: real PLAYPAL lumps store 14 palettes (10.5 KiB); the
        // first 768 bytes are palette 0 and must not be rejected as oversized.
        let dir = tempfile::tempdir().unwrap();
        let mut pal = vec![0u8; 768 * 14];
        pal[0..3].copy_from_slice(&[10, 20, 30]);
        pal[765..768].copy_from_slice(&[200, 100, 50]);
        pal[768..771].copy_from_slice(&[1, 2, 3]);
        let path = synthetic_wad(
            dir.path(),
            b"PWAD",
            &[("PLAYPAL", &pal), ("TITLEPIC", &[0u8; 8])],
        );
        let palette = read_wad_palette(&path).unwrap().unwrap();
        assert_eq!(palette[0], [10, 20, 30]);
        assert_eq!(palette[255], [200, 100, 50]);
    }

    #[test]
    fn decodes_a_simple_picture() {
        let mut data = Vec::new();
        data.extend_from_slice(&1u16.to_le_bytes()); // width
        data.extend_from_slice(&1u16.to_le_bytes()); // height
        data.extend_from_slice(&0u16.to_le_bytes()); // left offset
        data.extend_from_slice(&0u16.to_le_bytes()); // top offset
        data.extend_from_slice(&12u32.to_le_bytes()); // first column offset
        // One post: topdelta 0, length 1, pad, pixel index 7, pad, terminator.
        data.extend_from_slice(&[0, 1, 0, 7, 0, 0xFF]);
        let mut palette = [[0u8; 3]; 256];
        palette[7] = [11, 22, 33];
        let image = decode_picture(&data, &palette).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [11, 22, 33, 255]);
    }

    #[test]
    fn map_detection_handles_pk3_paths() {
        let names = vec![
            "maps/map01/things".to_string(),
            "maps/e1m1.wad".to_string(),
            "graphics/titlepic.png".to_string(),
        ];
        let maps = find_maps(&names);
        assert!(maps.contains(&"MAP01".to_string()));
        assert!(maps.contains(&"E1M1".to_string()));
        assert_eq!(family_from_maps(&["MAP01".into()]), GameFamily::Doom2);
    }

    #[test]
    fn discovers_maps_in_pk7_archive() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pk7maps");
        fs::create_dir_all(src.join("maps/map01")).unwrap();
        fs::create_dir_all(src.join("maps/map02")).unwrap();
        fs::write(src.join("maps/map01/things"), b"").unwrap();
        fs::write(src.join("maps/map02/things"), b"").unwrap();
        let archive = dir.path().join("maps.pk7");
        sevenz_rust2::compress_to_path(&src, &archive).unwrap();

        let info = inspect_mod(&archive);
        assert_eq!(info.kind, ModKind::Pk7);
        assert_eq!(info.maps, vec!["MAP01".to_string(), "MAP02".to_string()]);
        assert_eq!(info.map_family(), GameFamily::Doom2);
        assert!(info.error.is_none());
    }

    #[test]
    fn inspects_pk7_actors_gameinfo_and_art_flags() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pk7full");
        fs::create_dir_all(src.join("zscript")).unwrap();
        fs::create_dir_all(src.join("graphics")).unwrap();
        fs::write(
            src.join("GAMEINFO"),
            "IWAD = \"doom2.wad\"\nGAMENAME = \"PK7 Full Mod\"\n",
        )
        .unwrap();
        fs::write(
            src.join("zscript/actors.zc"),
            "class PK7Thing : Actor {}\nversion \"4.0\"\n",
        )
        .unwrap();
        fs::write(src.join("decorate.txt"), "actor PK7Imp : DoomImp {}\n").unwrap();
        // DECORATE only matches the exact basename; put it where the archive
        // scan expects it (`decorate` / `decorate.dec`).
        fs::write(src.join("DECORATE.dec"), "actor PK7Zombie : Zombieman {}\n").unwrap();
        fs::write(src.join("graphics/TITLEPIC.png"), b"not-decoded-here").unwrap();
        fs::write(src.join("graphics/M_DOOM.png"), b"logo").unwrap();
        let archive = dir.path().join("full.pk7");
        sevenz_rust2::compress_to_path(&src, &archive).unwrap();

        let info = inspect_mod(&archive);
        assert_eq!(info.kind, ModKind::Pk7);
        assert!(info.error.is_none(), "error: {:?}", info.error);
        assert_eq!(info.gameinfo_iwad.as_deref(), Some("doom2.wad"));
        assert_eq!(info.gameinfo_name.as_deref(), Some("PK7 Full Mod"));
        assert!(info.has_titlepic);
        assert!(info.has_m_doom);
        assert!(info.actors.contains(&"pk7thing".to_string()));
        assert!(info.actors.contains(&"pk7zombie".to_string()));
        assert!(
            info.lumps
                .iter()
                .any(|lump| lump.ends_with("graphics/titlepic.png"))
        );
    }
}
