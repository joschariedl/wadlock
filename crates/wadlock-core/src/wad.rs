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
/// IWADINFO lumps are tiny text declarations; keep the parser bounded.
pub(crate) const MAX_IWADINFO_BYTES: usize = 64 * 1024;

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

/// Parsed custom-IWAD metadata from an `IWADINFO` lump. Standalone `.ipk3`
/// and `.iwad` archives declare these fields so UZDoom can recognize them as
/// games instead of mods.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IWadInfo {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub auto_name: Option<String>,
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub startup_type: Option<String>,
    #[serde(default)]
    pub loads: Vec<String>,
}

impl IWadInfo {
    pub fn display_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// Resolve the base game family from the custom map set and `Game=`.
    pub fn game_family(&self, maps: &[String]) -> Option<GameFamily> {
        let base = self
            .game
            .as_deref()
            .map(|game| game.trim().to_ascii_lowercase())
            .unwrap_or_default();
        match base.as_str() {
            "heretic" => return Some(GameFamily::Heretic),
            "hexen" => return Some(GameFamily::Hexen),
            "strife" => return Some(GameFamily::Strife),
            "chex" => return Some(GameFamily::Chex),
            "doom" => {
                let from_maps = family_from_maps(maps);
                return Some(if from_maps == GameFamily::Doom1 {
                    GameFamily::Doom1
                } else {
                    GameFamily::Doom2
                });
            }
            _ => {}
        }
        let from_maps = family_from_maps(maps);
        (from_maps != GameFamily::Unknown).then_some(from_maps)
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
    /// Present when the file contains a parsed `IWADINFO` declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iwad_info: Option<IWadInfo>,
    /// Non-fatal inspection problem (e.g. corrupt WAD). Missing art is not an error.
    pub error: Option<String>,
}

impl ModInfo {
    pub fn is_archive(&self) -> bool {
        matches!(self.kind, ModKind::Archive | ModKind::Pk7)
    }

    /// Whether this inspection describes a loadable game IWAD: either a
    /// classic WAD with the IWAD header or a standalone archive declaring
    /// `IWADINFO`.
    pub fn is_iwad(&self) -> bool {
        self.header == Some(WadKind::Iwad) || self.iwad_info.is_some()
    }

    pub fn map_family(&self) -> GameFamily {
        if self.game != GameFamily::Unknown {
            return self.game;
        }
        family_from_maps(&self.maps)
    }

    /// True when the file contains maps but no gameplay/mod behaviour content
    /// (scripts, actors, DEHACKED, menu/option declarations, KEYCONF, etc.).
    /// Embedded map resources such as skies, textures, flats and patches are
    /// still treated as map content so map packs stay out of the Mod Library.
    pub fn is_map_only(&self) -> bool {
        if self.maps.is_empty() || !self.actors.is_empty() {
            return false;
        }
        match self.kind {
            ModKind::Wad => self.lumps.iter().all(|lump| !wad_mod_behaviour_lump(lump)),
            ModKind::Archive | ModKind::Pk7 => self
                .lumps
                .iter()
                .all(|entry| !archive_mod_behaviour_entry(entry)),
            ModKind::Dehacked | ModKind::Other => false,
        }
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
    let kind = source_kind(path);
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
                if path_extension(path) == "iwad" {
                    info.iwad_info = read_wad_iwad_info(path);
                }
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
                info.iwad_info = zip.iwad_info;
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
            Err(err) => info.error = Some(format!("Couldn't read PK7 archive: {err:#}")),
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

/// Parse a custom IWAD's `IWADINFO` block. Returns `None` when no complete
/// `IWad { ... }` declaration is present. Values may be quoted strings; the
/// parser is deliberately small and bounded since it never executes content.
fn parse_iwadinfo(input: &str) -> Option<IWadInfo> {
    let cleaned = strip_iwadinfo_comments(input);
    let bytes = cleaned.as_bytes();
    let mut i = 0usize;
    let mut block_start = None;
    while i < bytes.len() {
        if bytes[i] == b'i' || bytes[i] == b'I' {
            let start = i;
            let matched = bytes
                .get(i..i + 4)
                .is_some_and(|part| part.eq_ignore_ascii_case(b"iwad"));
            let before_ok =
                start == 0 || !bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_';
            if matched && before_ok {
                let mut j = i + 4;
                if j >= bytes.len() || (!bytes[j].is_ascii_alphanumeric() && bytes[j] != b'_') {
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'{') {
                        block_start = Some(j + 1);
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    let mut pos = block_start?;
    let mut info = IWadInfo::default();
    let mut fields = 0usize;
    loop {
        while pos < bytes.len()
            && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b',' || bytes[pos] == b';')
        {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] == b'}' {
            break;
        }
        let key_start = pos;
        while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
            pos += 1;
        }
        let key = &cleaned[key_start..pos];
        if key.is_empty() {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            continue;
        }
        pos += 1;
        let mut values: Vec<String> = Vec::new();
        loop {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() || bytes[pos] == b'}' {
                break;
            }
            let value = if bytes[pos] == b'"' {
                pos += 1;
                let mut value = String::new();
                let mut escape = false;
                while pos < bytes.len() {
                    let ch = bytes[pos];
                    pos += 1;
                    if escape {
                        value.push(match ch {
                            b'n' => '\n',
                            b't' => '\t',
                            b'"' => '"',
                            b'\\' => '\\',
                            other => other as char,
                        });
                        escape = false;
                    } else if ch == b'\\' {
                        escape = true;
                    } else if ch == b'"' {
                        break;
                    } else {
                        value.push(ch as char);
                    }
                }
                value
            } else {
                let start = pos;
                while pos < bytes.len()
                    && !bytes[pos].is_ascii_whitespace()
                    && !matches!(bytes[pos], b',' | b'}' | b';')
                {
                    pos += 1;
                }
                cleaned[start..pos].to_string()
            };
            if !value.is_empty() {
                values.push(value);
            }
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if bytes.get(pos) == Some(&b',') {
                pos += 1;
                continue;
            }
            break;
        }
        if values.is_empty() {
            continue;
        }
        fields += 1;
        match key.to_ascii_lowercase().as_str() {
            "name" => info.name = values.into_iter().next(),
            "autoname" => info.auto_name = values.into_iter().next(),
            "game" => info.game = values.into_iter().next(),
            "config" => info.config = values.into_iter().next(),
            "startuptype" => info.startup_type = values.into_iter().next(),
            "load" => info.loads.extend(values),
            _ => {}
        }
    }
    (fields > 0).then_some(info)
}

fn strip_iwadinfo_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escape = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for c in chars.by_ref() {
                if c == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
                if c == '\n' {
                    out.push('\n');
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn path_extension_value(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn path_extension(path: &Path) -> String {
    path_extension_value(path)
}

fn file_magic(path: &Path) -> Option<[u8; 4]> {
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    Some(magic)
}

fn file_is_wad(path: &Path) -> bool {
    matches!(file_magic(path), Some(magic) if &magic == b"IWAD" || &magic == b"PWAD")
}

fn file_is_zip(path: &Path) -> bool {
    matches!(
        file_magic(path),
        Some(
            [b'P', b'K', b'\x03', b'\x04']
                | [b'P', b'K', b'\x05', b'\x06']
                | [b'P', b'K', b'\x07', b'\x08']
        )
    )
}

/// File kind used when reading a source path, resolving `.iwad` by its magic
/// (custom IWAD files can be WADs or zip archives).
pub(crate) fn source_kind(path: &Path) -> ModKind {
    if path_extension(path) == "iwad" {
        if file_is_wad(path) {
            ModKind::Wad
        } else if file_is_zip(path) {
            ModKind::Archive
        } else {
            ModKind::Other
        }
    } else {
        ModKind::from_path(path)
    }
}

fn read_wad_iwad_info(path: &Path) -> Option<IWadInfo> {
    let bytes = read_lump_limited(path, "IWADINFO", MAX_IWADINFO_BYTES)
        .ok()
        .flatten()?;
    let text = String::from_utf8_lossy(&bytes);
    parse_iwadinfo(&text)
}

fn read_zip_iwad_info(archive: &mut zip::ZipArchive<File>, index: usize) -> Option<IWadInfo> {
    let mut entry = archive.by_index(index).ok()?;
    if entry.size() > MAX_IWADINFO_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .by_ref()
        .take(MAX_IWADINFO_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    parse_iwadinfo(&text)
}

fn is_iwadinfo_entry(lower: &str) -> bool {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    base == "iwadinfo" || base.starts_with("iwadinfo.")
}

/// Return the `IWADINFO` declaration of a zip archive, if present. Used to
/// recognize standalone games and to reject them in mod slots.
pub(crate) fn archive_iwad_info(path: &Path) -> Result<Option<IWadInfo>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("archive contains too many entries");
    }
    let mut root_index = None;
    let mut any_index = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name()?.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if is_iwadinfo_entry(&lower) {
            if lower.starts_with("iwadinfo") {
                root_index = Some(i);
            }
            any_index = Some(i);
        }
    }
    Ok(root_index
        .or(any_index)
        .and_then(|index| read_zip_iwad_info(&mut archive, index)))
}

fn inspect_wad_iwad(path: &Path, ext: &str) -> Result<ModInfo> {
    let wad = read_wad_info(path)?;
    let iwad_info = read_wad_iwad_info(path);
    if wad.header != WadKind::Iwad && !(ext == "iwad" && iwad_info.is_some()) {
        bail!(
            "{} is a PWAD, not a game IWAD. Choose a core game IWAD (doom.wad, doom2.wad, freedoom1.wad, ...) or a standalone .ipk3/.iwad game.",
            path.display()
        );
    }
    let mut info = ModInfo {
        kind: ModKind::Wad,
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        header: Some(wad.header),
        lumps: wad.lumps,
        maps: wad.maps,
        game: wad.game,
        has_titlepic: wad.has_titlepic,
        has_m_doom: wad.has_m_doom,
        gameinfo_iwad: wad.gameinfo_iwad,
        gameinfo_name: wad.gameinfo_name,
        actors: wad.actors,
        iwad_info,
        error: None,
    };
    if let Some(iwad_info) = &info.iwad_info
        && let Some(family) = iwad_info.game_family(&info.maps)
    {
        info.game = family;
    }
    if info.game == GameFamily::Unknown {
        info.game = GameFamily::from_filename(
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default(),
        );
    }
    Ok(info)
}

fn validate_wad_iwad_header(path: &Path) -> Result<()> {
    let mut file =
        File::open(path).with_context(|| format!("Couldn't open WAD {}", path.display()))?;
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
    if header_kind != WadKind::Iwad {
        bail!(
            "{} is a PWAD, not a game IWAD. Choose a core game IWAD (doom.wad, doom2.wad, freedoom1.wad, ...) or a standalone .ipk3/.iwad game.",
            path.display()
        );
    }
    let num_lumps = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if num_lumps < 0 || num_lumps as usize > MAX_WAD_LUMPS {
        bail!("invalid lump count ({num_lumps})");
    }
    if dir_offset < 12 || dir_offset as u64 > file_len {
        bail!("invalid directory offset");
    }
    let dir_len = (num_lumps as u64)
        .checked_mul(16)
        .context("WAD directory size overflow")?;
    if dir_offset as u64 + dir_len > file_len {
        bail!("WAD directory runs past end of file");
    }
    Ok(())
}

/// Fast launch-time IWAD validation. Classic WADs only need their header and
/// directory bounds checked; standalone archives only need a readable zip
/// directory containing IWADINFO, without scanning every archive entry/script
/// (important for large multi-hundred-MB `.ipk3` games).
pub fn validate_iwad(path: &Path) -> Result<()> {
    let ext = path_extension(path);
    if file_is_wad(path) {
        if ext == "iwad" {
            // Custom .iwad WADs may be PWADs with an IWADINFO lump; use the
            // full validator for that rare compatibility case.
            inspect_iwad(path)?;
            return Ok(());
        }
        return validate_wad_iwad_header(path);
    }
    if ext == "ipk3" || ext == "iwad" {
        if !file_is_zip(path) {
            bail!(
                "{} isn't a readable WAD or standalone .ipk3/.iwad archive.",
                path.display()
            );
        }
        if archive_iwad_info(path)?.is_some() {
            return Ok(());
        }
        bail!(
            "{} isn't a standalone game IWAD: it has no IWADINFO lump. Standalone .ipk3/.iwad games must include an IWADINFO declaration; regular PK3 mods belong in a profile loadout.",
            path.display()
        );
    }
    bail!(
        "{} isn't a supported game IWAD. Use a .wad IWAD, or a standalone .ipk3/.iwad game archive containing IWADINFO.",
        path.display()
    )
}

/// Inspect a game IWAD. Accepts classic WAD IWADs and standalone `.ipk3` /
/// `.iwad` archives containing an `IWADINFO` lump.
pub fn inspect_iwad(path: &Path) -> Result<ModInfo> {
    let ext = path_extension(path);
    if file_is_wad(path) {
        return inspect_wad_iwad(path, &ext);
    }
    if ext == "ipk3" || ext == "iwad" {
        if !file_is_zip(path) {
            bail!(
                "{} isn't a readable WAD or standalone .ipk3/.iwad archive.",
                path.display()
            );
        }
        let zip = read_zip_info(path).with_context(|| {
            format!("Not a readable standalone game archive: {}", path.display())
        })?;
        let Some(iwad_info) = zip.iwad_info.clone() else {
            bail!(
                "{} isn't a standalone game IWAD: it has no IWADINFO lump. Standalone .ipk3/.iwad games must include an IWADINFO declaration; regular PK3 mods belong in a profile loadout.",
                path.display()
            );
        };
        let game = iwad_info.game_family(&zip.maps).unwrap_or(zip.game);
        return Ok(ModInfo {
            kind: ModKind::Archive,
            size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            header: None,
            lumps: zip.lumps,
            maps: zip.maps,
            game,
            has_titlepic: zip.has_titlepic,
            has_m_doom: zip.has_m_doom,
            gameinfo_iwad: zip.gameinfo_iwad,
            gameinfo_name: zip.gameinfo_name,
            actors: zip.actors,
            iwad_info: Some(iwad_info),
            error: None,
        });
    }
    bail!(
        "{} isn't a supported game IWAD. Use a .wad IWAD, or a standalone .ipk3/.iwad game archive containing IWADINFO.",
        path.display()
    )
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
        File::open(path).with_context(|| format!("Couldn't open WAD {}", path.display()))?;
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
    pub iwad_info: Option<IWadInfo>,
}

/// Open a PK7 (7z) archive with WADlock's bounded read-only settings: single
/// decoder thread, bounded decoder memory, entry count and declared total size.
pub(crate) fn pk7_open(path: &Path) -> Result<sevenz_rust2::ArchiveReader<File>> {
    use sevenz_rust2::{ArchiveReader, Password};

    let file = File::open(path)
        .with_context(|| format!("Couldn't open PK7 archive {}", path.display()))?;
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
            bail!("Couldn't read PK7 entries: {err}");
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
        iwad_info: None,
        error: None,
    })
}

pub fn read_zip_info(path: &Path) -> Result<ZipInfo> {
    let file =
        File::open(path).with_context(|| format!("Couldn't open archive {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Not a readable zip archive: {}", path.display()))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("archive contains too many entries");
    }

    let mut lumps = Vec::with_capacity(archive.len());
    let mut gameinfo_idx = None;
    let mut palette_idx = None;
    let mut iwadinfo_root_idx = None;
    let mut iwadinfo_any_idx = None;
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
        if is_iwadinfo_entry(&lower) {
            if lower.starts_with("iwadinfo") {
                iwadinfo_root_idx = Some(i);
            }
            iwadinfo_any_idx = Some(i);
        }
        if archive_script_entry(&lower) && entry.size() <= MAX_SCRIPT_READ as u64 {
            script_indices.push(i);
        }
    }

    let maps = find_maps(&lumps);
    let has_titlepic = archive_has_titlepic(&lumps);
    let has_m_doom = archive_has_m_doom(&lumps);
    let mut game = game_for(&lumps, &maps, path);
    let iwad_info = iwadinfo_root_idx
        .or(iwadinfo_any_idx)
        .and_then(|index| read_zip_iwad_info(&mut archive, index));
    if let Some(info) = &iwad_info
        && let Some(family) = info.game_family(&maps)
    {
        game = family;
    }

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
        iwad_info,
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
    result.map_err(|err| anyhow::anyhow!("Couldn't read PK7 entries: {err}"))?;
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

fn wad_mod_behaviour_lump(name: &str) -> bool {
    matches!(
        name.trim_end_matches(".wad").to_ascii_uppercase().as_str(),
        "DECORATE"
            | "ZSCRIPT"
            | "SCRIPTS"
            | "LOADACS"
            | "GAMEINFO"
            | "IWADINFO"
            | "DEHACKED"
            | "KEYCONF"
            | "MENUDEF"
            | "CVARINFO"
            | "LANGUAGE"
            | "SNDINFO"
            | "SNDSEQ"
            | "ANIMDEFS"
            | "MODELDEF"
            | "GLDEFS"
            | "SBARINFO"
    )
}

fn archive_mod_behaviour_entry(name: &str) -> bool {
    let lower = name.replace('\\', "/").to_ascii_lowercase();
    let trimmed = lower.trim_matches('/');
    if trimmed.is_empty() || lower.ends_with('/') {
        return false;
    }
    if trimmed
        .split('/')
        .any(|segment| matches!(segment, "zscript" | "decorate" | "scripts"))
    {
        return true;
    }
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if base.ends_with(".zs") || base.ends_with(".zc") || base.ends_with(".decorate") {
        return true;
    }
    let stem = base.split('.').next().unwrap_or(base);
    matches!(
        stem,
        "decorate"
            | "zscript"
            | "scripts"
            | "loadacs"
            | "gameinfo"
            | "iwadinfo"
            | "dehacked"
            | "keyconf"
            | "menudef"
            | "cvarinfo"
            | "language"
            | "sndinfo"
            | "sndseq"
            | "animdefs"
            | "modeldef"
            | "gldefs"
            | "sbarinfo"
    )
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
        let path = dir.join("test.wad");
        synthetic_wad_at(&path, header, lumps);
        path
    }

    fn synthetic_wad_at(path: &Path, header: &[u8; 4], lumps: &[(&str, &[u8])]) {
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
        fs::write(path, data).unwrap();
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

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn parses_iwadinfo_name_game_and_loads() {
        let text = r#"
            // standalone game metadata
            IWad
            {
                Name = "My Game: Standalone" // comment
                AutoName = "MyGame.Standalone"
                Game = "Doom"
                Config = "MyGame"
                Load = "extras.pk3", "voices.wad"
            }
        "#;
        let info = parse_iwadinfo(text).expect("parse IWADINFO");
        assert_eq!(info.display_name(), Some("My Game: Standalone"));
        assert_eq!(info.auto_name.as_deref(), Some("MyGame.Standalone"));
        assert_eq!(info.game.as_deref(), Some("Doom"));
        assert_eq!(info.config.as_deref(), Some("MyGame"));
        assert_eq!(info.loads, vec!["extras.pk3", "voices.wad"]);
        assert_eq!(info.game_family(&["C1M1".into()]), Some(GameFamily::Doom2));
        assert_eq!(info.game_family(&["E1M1".into()]), Some(GameFamily::Doom1));
        assert!(parse_iwadinfo("Not a declaration").is_none());
    }

    #[test]
    fn standalone_ipk3_iwad_requires_iwadinfo_and_uses_it() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("game.ipk3");
        let iwadinfo = br#"IWad {
            Name = "Standalone Test"
            AutoName = "Standalone.Test"
            Game = "Doom"
            Config = "Standalone"
        }"#;
        write_zip(
            &valid,
            &[
                ("iwadinfo.txt", iwadinfo),
                ("gameinfo.txt", b"STARTUPTYPE = \"Doom\"\n"),
            ],
        );
        let info = inspect_iwad(&valid).unwrap();
        assert_eq!(info.kind, ModKind::Archive);
        assert_eq!(info.header, None);
        assert!(info.is_iwad());
        assert_eq!(
            info.iwad_info.as_ref().and_then(IWadInfo::display_name),
            Some("Standalone Test")
        );
        assert_eq!(info.game, GameFamily::Doom2);

        let missing = dir.path().join("mod.ipk3");
        write_zip(&missing, &[("gameinfo.txt", b"STARTUPTYPE = \"Doom\"\n")]);
        let err = inspect_iwad(&missing).unwrap_err().to_string();
        assert!(err.contains("IWADINFO"), "unexpected error: {err}");

        let zip_iwad = dir.path().join("game.iwad");
        write_zip(&zip_iwad, &[("iwadinfo.txt", iwadinfo)]);
        let zip_info = inspect_iwad(&zip_iwad).unwrap();
        assert_eq!(zip_info.kind, ModKind::Archive);
        assert!(zip_info.is_iwad());
        assert_eq!(
            zip_info.iwad_info.as_ref().and_then(IWadInfo::display_name),
            Some("Standalone Test")
        );

        let pk3 = dir.path().join("game.pk3");
        write_zip(&pk3, &[("iwadinfo.txt", iwadinfo)]);
        assert!(inspect_iwad(&pk3).is_err());

        let detected = inspect_mod(&valid);
        assert!(detected.is_iwad());
        assert_eq!(
            detected.gameinfo_name.as_deref(),
            None,
            "IWADINFO does not replace GAMEINFO display metadata"
        );
    }

    #[test]
    fn custom_iwad_dot_iwad_wad_with_iwadinfo_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom.iwad");
        let lump = br#"IWad { Name = "Custom WAD Game" Game = "Heretic" }"#;
        synthetic_wad_at(&path, b"PWAD", &[("IWADINFO", lump)]);
        let info = inspect_iwad(&path).unwrap();
        assert_eq!(info.kind, ModKind::Wad);
        assert!(info.is_iwad());
        assert_eq!(info.game, GameFamily::Heretic);
        assert_eq!(
            info.iwad_info.and_then(|i| i.name),
            Some("Custom WAD Game".to_string())
        );
    }
    #[test]
    fn validate_iwad_accepts_classic_and_standalone_fast_paths() {
        let dir = tempfile::tempdir().unwrap();
        let wad_path = dir.path().join("classic.wad");
        synthetic_wad_at(&wad_path, b"IWAD", &[("MAP01", b"")]);
        validate_iwad(&wad_path).unwrap();

        let pwad_path = dir.path().join("patch.wad");
        synthetic_wad_at(&pwad_path, b"PWAD", &[("MAP01", b"")]);
        assert!(validate_iwad(&pwad_path).is_err());

        let ipk3 = dir.path().join("standalone.ipk3");
        write_zip(
            &ipk3,
            &[(
                "iwadinfo.txt",
                br#"IWad { Name = "Standalone" Game = "Doom" }"#,
            )],
        );
        validate_iwad(&ipk3).unwrap();

        let no_info = dir.path().join("no-info.ipk3");
        write_zip(&no_info, &[("readme.txt", b"not a standalone game")]);
        assert!(validate_iwad(&no_info).is_err());
    }
}

#[cfg(test)]
mod map_only_tests {
    use super::*;

    fn info(kind: ModKind, lumps: &[&str], maps: &[&str]) -> ModInfo {
        ModInfo {
            kind,
            lumps: lumps.iter().map(|s| s.to_string()).collect(),
            maps: maps.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn map_only_classifies_pure_maps_but_keeps_gameplay_mods() {
        assert!(
            info(
                ModKind::Wad,
                &[
                    "MAP01", "THINGS", "LINEDEFS", "SIDEDEFS", "VERTEXES", "SEGS", "SSECTORS",
                    "NODES", "SECTORS", "REJECT", "BLOCKMAP", "MAPINFO",
                ],
                &["MAP01"],
            )
            .is_map_only()
        );
        assert!(
            info(
                ModKind::Wad,
                &["MAP01", "THINGS", "TEXTMAP", "ZNODES", "ENDMAP", "UMAPINFO"],
                &["MAP01"],
            )
            .is_map_only()
        );
        // Map-local sky/texture/patched textures stay map content.
        assert!(
            info(
                ModKind::Wad,
                &[
                    "MAP01", "THINGS", "TEXTURE1", "PNAMES", "RSKY1", "PP_START", "PP_END",
                ],
                &["MAP01"],
            )
            .is_map_only()
        );
        assert!(!info(ModKind::Wad, &["MAP01", "THINGS", "DECORATE"], &["MAP01"],).is_map_only());
        assert!(!info(ModKind::Wad, &["TEXTURE1"], &[]).is_map_only());
        assert!(
            info(
                ModKind::Archive,
                &[
                    "maps/map01/things",
                    "maps/map01/linedefs",
                    "maps/map01.wad",
                    "mapinfo.txt",
                ],
                &["MAP01"],
            )
            .is_map_only()
        );
        assert!(
            !info(
                ModKind::Archive,
                &["maps/map01/things", "zscript/monsters.zs"],
                &["MAP01"],
            )
            .is_map_only()
        );
        assert!(
            !info(
                ModKind::Archive,
                &["maps/map01/things", "gameinfo.txt"],
                &["MAP01"],
            )
            .is_map_only()
        );
        assert!(!info(ModKind::Dehacked, &[], &["MAP01"]).is_map_only());
    }
}
