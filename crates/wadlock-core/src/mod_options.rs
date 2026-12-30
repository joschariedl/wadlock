//! Discover custom options declared by loaded WADs and mods.
//!
//! Mods can define their own console variables (`CVARINFO`) and present them in
//! menus (`MENUDEF`) with labels/choices/ranges from `LANGUAGE` files. WADlock
//! reads those lumps from the profile's enabled mods (read-only, bounded) so
//! WAD/mod options are available in the profile's options browser immediately,
//! without waiting for UZDoom to save them into its ini first.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sevenz_rust2::{ArchiveReader, EntryDecision, Password};
use zip::ZipArchive;

use crate::catalog::OptionKind;
use crate::keymap::{self, ModKeybindAction, ModKeybindSource};
use crate::model::{GameFamily, ModEntry, ModKind};
use crate::settings::validate_cvar_name;
use crate::util::{FileStamp, atomic_write_json, ensure_dir, sha256_bytes};
use crate::wad::{
    MAX_LUMP_SIZE, MAX_SCRIPT_READ, MAX_ZIP_ENTRIES, ModInfo, WadKind, archive_has_m_doom,
    archive_has_titlepic, archive_script_entry, game_for, parse_gameinfo, pk7_open,
    read_lump_limited, scan_actor_names,
};

const MAX_CVARINFO_BYTES: usize = 512 * 1024;
const MAX_MENUDEF_BYTES: usize = 2 * 1024 * 1024;
const MAX_LANGUAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_KEYCONF_BYTES: usize = 512 * 1024;
const MAX_LANGUAGE_FILES: usize = 24;
const MAX_KEYCONF_FILES: usize = 16;
const MAX_ZSCRIPT_BYTES: usize = 512 * 1024;
const MAX_ZSCRIPT_FILES: usize = 64;
const MAX_ZSCRIPT_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_PK7_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_PK7_MEMORY_KB: usize = 256 * 1024;

/// One mod-defined option, in a form the options browser can render.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModOptionDef {
    pub cvar: String,
    pub label: String,
    pub desc: String,
    /// Menu page/section, e.g. `Spawn Settings › Weapon Spawns` or
    /// `Other mod settings` for CVARINFO variables absent from MENUDEF.
    pub group: String,
    pub kind: OptionKind,
    pub choices: Vec<(String, String)>,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub decimals: u8,
    /// CVARINFO default for the underlying cvar (raw string).
    pub default: String,
    /// Set for `FlagOption` rows: toggles this bit in the integer `cvar`
    /// instead of replacing the whole value.
    pub flag_bit: Option<u8>,
}

/// One MENUDEF `Command`/`SafeCommand` action row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModActionDef {
    pub label: String,
    pub desc: String,
    pub group: String,
    pub command: String,
    pub safe: bool,
    /// CVARINFO cvars reset to their baselines when this action is a mod
    /// reset command (`reset2defaults`, `ResetPB_HUDOptions`, …).
    #[serde(default)]
    pub reset_cvars: Vec<String>,
}

/// Options and menu actions contributed by one enabled mod.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModOptionSource {
    pub mod_name: String,
    pub mod_path: PathBuf,
    pub options: Vec<ModOptionDef>,
    #[serde(default)]
    pub actions: Vec<ModActionDef>,
}

/// Menu evaluation context used for compile-time `IfGame`/`IfOption` branches.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModMenuContext {
    pub game: GameFamily,
}

impl ModMenuContext {
    pub fn for_game(game: GameFamily) -> Self {
        Self { game }
    }
}

/// Scan enabled WAD/PK3/ZIP/PK7 mods and return their declared custom options.
/// Missing, unreadable or encrypted files are skipped.
pub fn discover_mod_options(mods: &[ModEntry]) -> Vec<ModOptionSource> {
    discover_mod_configuration(mods).0
}

/// Scan enabled WAD/PK3/ZIP/PK7 mods once for both CVARINFO/MENUDEF options
/// and KEYCONF key-binding actions.
pub fn discover_mod_configuration(
    mods: &[ModEntry],
) -> (Vec<ModOptionSource>, Vec<ModKeybindSource>) {
    discover_mod_configuration_in(mods, &ModMenuContext::default())
}

/// Like [`discover_mod_configuration`], evaluating `IfGame` branches for the
/// profile's selected game family.
pub fn discover_mod_configuration_for_game(
    mods: &[ModEntry],
    game: GameFamily,
) -> (Vec<ModOptionSource>, Vec<ModKeybindSource>) {
    discover_mod_configuration_in(mods, &ModMenuContext::for_game(game))
}

pub fn discover_mod_configuration_in(
    mods: &[ModEntry],
    context: &ModMenuContext,
) -> (Vec<ModOptionSource>, Vec<ModKeybindSource>) {
    let timing_start = std::time::Instant::now();
    let result = discover_mod_configuration_inner(mods, context);
    crate::util::log_timing(
        &format!("mod options ({} entries)", mods.len()),
        timing_start,
    );
    result
}

fn discover_mod_configuration_inner(
    mods: &[ModEntry],
    context: &ModMenuContext,
) -> (Vec<ModOptionSource>, Vec<ModKeybindSource>) {
    let enabled: Vec<&ModEntry> = mods
        .iter()
        .filter(|entry| entry.enabled && !entry.map_only)
        .collect();
    let scanned = crate::util::parallel_map(&enabled, |entry| {
        let config = scan_mod_configuration(entry, context, false, true);
        if config.options.is_empty() && config.actions.is_empty() && config.keybinds.is_empty() {
            return None;
        }
        Some(config)
    });
    aggregate_mod_configurations(scanned)
}

struct ModTexts {
    cvarinfo: Vec<String>,
    menudef: Vec<String>,
    languages: Vec<String>,
    keyconf: Vec<String>,
    zscript: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextEntryKind {
    Cvarinfo,
    Menudef,
    Language,
    Keyconf,
    /// Pseudo-kind used by the combined PK7 scanner for ZScript text entries.
    Zscript,
}

impl TextEntryKind {
    fn limit(self) -> usize {
        match self {
            Self::Cvarinfo => MAX_CVARINFO_BYTES,
            Self::Menudef => MAX_MENUDEF_BYTES,
            Self::Language => MAX_LANGUAGE_BYTES,
            Self::Keyconf => MAX_KEYCONF_BYTES,
            Self::Zscript => MAX_ZSCRIPT_BYTES,
        }
    }
}

fn text_entry_kind(base: &str) -> Option<TextEntryKind> {
    if base == "cvarinfo" || base.starts_with("cvarinfo.") {
        Some(TextEntryKind::Cvarinfo)
    } else if base == "menudef" || base.starts_with("menudef.") {
        Some(TextEntryKind::Menudef)
    } else if base == "language" || base.starts_with("language.") {
        Some(TextEntryKind::Language)
    } else if base == "keyconf" || base.starts_with("keyconf.") {
        Some(TextEntryKind::Keyconf)
    } else {
        None
    }
}

fn empty_texts() -> ModTexts {
    ModTexts {
        cvarinfo: Vec::new(),
        menudef: Vec::new(),
        languages: Vec::new(),
        keyconf: Vec::new(),
        zscript: Vec::new(),
    }
}

fn is_zscript_path(name_lower: &str) -> bool {
    let base = name_lower.rsplit('/').next().unwrap_or(name_lower);
    base == "zscript" || base.ends_with(".zs") || base.ends_with(".zc")
}

fn decode_utf8_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_string()
}

fn read_wad_texts(path: &Path) -> Option<ModTexts> {
    let cvarinfo = read_lump_limited(path, "CVARINFO", MAX_CVARINFO_BYTES)
        .ok()
        .flatten()
        .map(|bytes| decode_utf8_text(&bytes));
    let menudef = read_lump_limited(path, "MENUDEF", MAX_MENUDEF_BYTES)
        .ok()
        .flatten()
        .map(|bytes| decode_utf8_text(&bytes));
    let language = read_lump_limited(path, "LANGUAGE", MAX_LANGUAGE_BYTES)
        .ok()
        .flatten()
        .map(|bytes| decode_utf8_text(&bytes));
    let keyconf = read_lump_limited(path, "KEYCONF", MAX_KEYCONF_BYTES)
        .ok()
        .flatten()
        .map(|bytes| decode_utf8_text(&bytes));
    let zscript = read_lump_limited(path, "ZSCRIPT", MAX_ZSCRIPT_BYTES)
        .ok()
        .flatten()
        .map(|bytes| decode_utf8_text(&bytes));
    if cvarinfo.is_none()
        && menudef.is_none()
        && language.is_none()
        && keyconf.is_none()
        && zscript.is_none()
    {
        return None;
    }
    Some(ModTexts {
        cvarinfo: cvarinfo.into_iter().collect(),
        menudef: menudef.into_iter().collect(),
        languages: language.into_iter().collect(),
        keyconf: keyconf.into_iter().collect(),
        zscript: zscript.into_iter().collect(),
    })
}

fn read_zip_texts(path: &Path) -> Option<ModTexts> {
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return None;
    }

    let mut cvar_indices = Vec::new();
    let mut menu_indices = Vec::new();
    let mut language_indices = Vec::new();
    let mut keyconf_indices = Vec::new();
    let mut zscript_indices = Vec::new();
    let mut zscript_total = 0usize;
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let name = raw_name.replace('\\', "/").to_ascii_lowercase();
        let base = name.rsplit('/').next().unwrap_or(&name);
        if let Some(kind) = text_entry_kind(base) {
            if entry.size() > kind.limit() as u64 {
                continue;
            }
            match kind {
                TextEntryKind::Cvarinfo => cvar_indices.push(i),
                TextEntryKind::Menudef => menu_indices.push(i),
                TextEntryKind::Language if language_indices.len() < MAX_LANGUAGE_FILES => {
                    language_indices.push(i)
                }
                TextEntryKind::Keyconf if keyconf_indices.len() < MAX_KEYCONF_FILES => {
                    keyconf_indices.push(i)
                }
                _ => {}
            }
        } else if is_zscript_path(&name)
            && zscript_indices.len() < MAX_ZSCRIPT_FILES
            && entry.size() <= MAX_ZSCRIPT_BYTES as u64
            && zscript_total.saturating_add(entry.size() as usize) <= MAX_ZSCRIPT_TOTAL_BYTES
        {
            zscript_total += entry.size() as usize;
            zscript_indices.push(i);
        }
    }
    if cvar_indices.is_empty()
        && menu_indices.is_empty()
        && language_indices.is_empty()
        && keyconf_indices.is_empty()
        && zscript_indices.is_empty()
    {
        return None;
    }

    let mut texts = ModTexts {
        cvarinfo: Vec::new(),
        menudef: Vec::new(),
        languages: Vec::new(),
        keyconf: Vec::new(),
        zscript: Vec::new(),
    };
    for (indices, limit, dest) in [
        (cvar_indices, MAX_CVARINFO_BYTES, &mut texts.cvarinfo),
        (menu_indices, MAX_MENUDEF_BYTES, &mut texts.menudef),
        (language_indices, MAX_LANGUAGE_BYTES, &mut texts.languages),
        (keyconf_indices, MAX_KEYCONF_BYTES, &mut texts.keyconf),
        (zscript_indices, MAX_ZSCRIPT_BYTES, &mut texts.zscript),
    ] {
        for i in indices {
            if let Some(text) = read_zip_entry_text(&mut archive, i, limit) {
                dest.push(text);
            }
        }
    }
    Some(texts)
}

fn read_zip_entry_text(
    archive: &mut ZipArchive<File>,
    index: usize,
    limit: usize,
) -> Option<String> {
    let mut entry = archive.by_index(index).ok()?;
    if entry.size() > limit as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size().min(limit as u64) as usize);
    entry
        .by_ref()
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(decode_utf8_text(&bytes))
}

fn read_pk7_texts(path: &Path) -> Option<ModTexts> {
    let file = File::open(path).ok()?;
    let mut reader =
        ArchiveReader::new_with_memory_limit(file, Password::empty(), MAX_PK7_MEMORY_KB).ok()?;
    reader.set_thread_count(1);
    let (entry_count, total_size, solid) = {
        let archive = reader.archive();
        let total = archive
            .files
            .iter()
            .try_fold(0u64, |total, entry| total.checked_add(entry.size()));
        (archive.files.len(), total, archive.is_solid)
    };
    let total_size = total_size?;
    if entry_count > MAX_ZIP_ENTRIES || total_size > MAX_PK7_TOTAL_BYTES {
        return None;
    }

    let mut texts = empty_texts();
    let mut zscript_total = 0usize;
    let result = reader.for_each_entries_with_decision(|entry, data| {
        let skip = if solid {
            EntryDecision::Continue
        } else {
            EntryDecision::SkipBlock
        };
        if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
            return Ok(skip);
        }
        let name = entry.name().replace('\\', "/").to_ascii_lowercase();
        let base = name.rsplit('/').next().unwrap_or(&name);
        let Some(kind) = text_entry_kind(base) else {
            if is_zscript_path(&name)
                && texts.zscript.len() < MAX_ZSCRIPT_FILES
                && entry.size() <= MAX_ZSCRIPT_BYTES as u64
                && zscript_total.saturating_add(entry.size() as usize) <= MAX_ZSCRIPT_TOTAL_BYTES
            {
                let mut bytes =
                    Vec::with_capacity(entry.size().min(MAX_ZSCRIPT_BYTES as u64) as usize);
                data.take(MAX_ZSCRIPT_BYTES as u64)
                    .read_to_end(&mut bytes)
                    .map_err(sevenz_rust2::Error::from)?;
                zscript_total += entry.size() as usize;
                texts.zscript.push(decode_utf8_text(&bytes));
                return Ok(EntryDecision::Continue);
            }
            return Ok(skip);
        };
        if entry.size() > kind.limit() as u64 {
            return Ok(skip);
        }
        match kind {
            TextEntryKind::Language if texts.languages.len() >= MAX_LANGUAGE_FILES => {
                return Ok(skip);
            }
            TextEntryKind::Keyconf if texts.keyconf.len() >= MAX_KEYCONF_FILES => {
                return Ok(skip);
            }
            _ => {}
        }
        let mut bytes = Vec::with_capacity(entry.size().min(kind.limit() as u64) as usize);
        data.take(kind.limit() as u64)
            .read_to_end(&mut bytes)
            .map_err(sevenz_rust2::Error::from)?;
        let text = decode_utf8_text(&bytes);
        match kind {
            TextEntryKind::Cvarinfo => texts.cvarinfo.push(text),
            TextEntryKind::Menudef => texts.menudef.push(text),
            TextEntryKind::Language => texts.languages.push(text),
            TextEntryKind::Keyconf => texts.keyconf.push(text),
            TextEntryKind::Zscript => {}
        }
        Ok(EntryDecision::Continue)
    });
    if result.is_err() {
        return None;
    }
    if texts.cvarinfo.is_empty()
        && texts.menudef.is_empty()
        && texts.languages.is_empty()
        && texts.keyconf.is_empty()
        && texts.zscript.is_empty()
    {
        None
    } else {
        Some(texts)
    }
}

/// Version of the on-disk per-mod option/keybind cache. Bump whenever parsed
/// mod configuration output changes so stale entries are ignored.
const MOD_CONFIG_CACHE_VERSION: u32 = 1;
const MAX_CACHED_MOD_CONFIG_JSON: u64 = 16 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct CachedModConfiguration {
    version: u32,
    path: PathBuf,
    len: u64,
    modified: Option<u64>,
    changed: Option<u64>,
    game: GameFamily,
    options: Vec<ModOptionDef>,
    actions: Vec<ModActionDef>,
    keybinds: Vec<ModKeybindAction>,
}

pub(crate) type ModConfigurationParts =
    (Vec<ModOptionDef>, Vec<ModActionDef>, Vec<ModKeybindAction>);

fn mod_config_cache_path(cache_dir: &Path, path: &Path, game: GameFamily) -> PathBuf {
    let key = format!("{}\n{game:?}\nv{MOD_CONFIG_CACHE_VERSION}", path.display());
    let hash = sha256_bytes(key.as_bytes());
    cache_dir.join("mod-config").join(format!("{hash}.json"))
}

/// Load parsed options/actions/keybinds for one mod keyed by its filesystem
/// stamp and menu game context. Unchanged archives can be reused across
/// loadout reorders, toggles and app restarts without opening them again.
pub(crate) fn load_cached_mod_config(
    cache_dir: &Path,
    path: &Path,
    stamp: FileStamp,
    game: GameFamily,
) -> Option<ModConfigurationParts> {
    let cache_path = mod_config_cache_path(cache_dir, path, game);
    let meta = std::fs::metadata(&cache_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CACHED_MOD_CONFIG_JSON {
        return None;
    }
    let bytes = std::fs::read(&cache_path).ok()?;
    let cached: CachedModConfiguration = serde_json::from_slice(&bytes).ok()?;
    if cached.version != MOD_CONFIG_CACHE_VERSION
        || cached.path != path
        || cached.len != stamp.len
        || cached.modified != stamp.modified
        || cached.changed != stamp.changed
        || cached.game != game
    {
        return None;
    }
    Some((cached.options, cached.actions, cached.keybinds))
}

/// Store a mod's parsed configuration for reuse while its stamp is unchanged.
pub(crate) fn store_cached_mod_config(
    cache_dir: &Path,
    path: &Path,
    stamp: FileStamp,
    game: GameFamily,
    options: &[ModOptionDef],
    actions: &[ModActionDef],
    keybinds: &[ModKeybindAction],
) {
    let cache_path = mod_config_cache_path(cache_dir, path, game);
    if let Some(parent) = cache_path.parent()
        && ensure_dir(parent).is_err()
    {
        return;
    }
    let cached = CachedModConfiguration {
        version: MOD_CONFIG_CACHE_VERSION,
        path: path.to_path_buf(),
        len: stamp.len,
        modified: stamp.modified,
        changed: stamp.changed,
        game,
        options: options.to_vec(),
        actions: actions.to_vec(),
        keybinds: keybinds.to_vec(),
    };
    let _ = atomic_write_json(&cache_path, &cached);
}

// ── Combined archive inspection + option text extraction ──────────────────

pub(crate) struct ScannedModConfig {
    pub mod_name: String,
    pub mod_path: PathBuf,
    pub info: Option<ModInfo>,
    pub options: Vec<ModOptionDef>,
    pub actions: Vec<ModActionDef>,
    pub keybinds: Vec<ModKeybindAction>,
}

/// Inspect a mod file and parse its mod-menu configuration in one pass where
/// possible. `need_info` skips actor/GAMEINFO inspection when a previous
/// compatibility report already has it; `need_texts` skips menu text reads for
/// disabled mods. On malformed archives this falls back to the separate
/// bounded readers so error messages stay compatible.
pub(crate) fn scan_mod_configuration(
    entry: &ModEntry,
    context: &ModMenuContext,
    need_info: bool,
    need_texts: bool,
) -> ScannedModConfig {
    let mod_name = entry.display_name();
    let (info, texts) = if !need_info && !need_texts {
        (None, None)
    } else {
        match entry.kind {
            ModKind::Wad => scan_wad_combined(&entry.path, need_info, need_texts),
            ModKind::Archive => scan_zip_combined(&entry.path, need_info, need_texts),
            ModKind::Pk7 => scan_pk7_combined(&entry.path, need_info, need_texts),
            _ => (
                need_info.then(|| crate::wad::inspect_mod(&entry.path)),
                None,
            ),
        }
    };
    let (options, actions, keybinds) = if let Some(texts) = &texts {
        let (options, actions, mut keybinds) = parse_mod_texts_full(
            &mod_name,
            &texts.cvarinfo,
            &texts.menudef,
            &texts.languages,
            &texts.zscript,
            context,
        );
        for action in parse_keyconf_actions(&mod_name, &texts.keyconf, &texts.languages) {
            push_keybind_action(
                &mut keybinds,
                action.label,
                action.command,
                action.group,
                action.default_key,
                action.automap,
            );
        }
        (options, actions, keybinds)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    ScannedModConfig {
        mod_name,
        mod_path: entry.path.clone(),
        info,
        options,
        actions,
        keybinds,
    }
}

/// Merge per-mod scan results in loadout order, dropping duplicate cvar
/// presentations so the first mod wins (matching the previous discovery
/// behavior).
pub(crate) fn aggregate_mod_configurations(
    scanned: Vec<Option<ScannedModConfig>>,
) -> (Vec<ModOptionSource>, Vec<ModKeybindSource>) {
    let mut out = Vec::new();
    let mut out_keybinds = Vec::new();
    let mut claimed_cvars: HashSet<String> = HashSet::new();
    for scanned in scanned.into_iter().flatten() {
        let mut options = scanned.options;
        options.retain(|option| !claimed_cvars.contains(&option.cvar.to_ascii_lowercase()));
        if !options.is_empty() || !scanned.actions.is_empty() {
            for option in &options {
                claimed_cvars.insert(option.cvar.to_ascii_lowercase());
            }
            out.push(ModOptionSource {
                mod_name: scanned.mod_name.clone(),
                mod_path: scanned.mod_path.clone(),
                options,
                actions: scanned.actions,
            });
        }
        if !scanned.keybinds.is_empty() {
            out_keybinds.push(ModKeybindSource {
                mod_name: scanned.mod_name,
                mod_path: scanned.mod_path,
                actions: scanned.keybinds,
            });
        }
    }
    (out, out_keybinds)
}

struct WadDirectoryEntry {
    name: String,
    offset: u32,
    size: u32,
}

fn read_wad_directory(file: &mut File, file_len: u64) -> Result<(WadKind, Vec<WadDirectoryEntry>)> {
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    let header_kind = match &header[0..4] {
        b"IWAD" => WadKind::Iwad,
        b"PWAD" => WadKind::Pwad,
        _ => anyhow::bail!("missing IWAD/PWAD signature"),
    };
    let num_lumps = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if num_lumps < 0 || num_lumps as usize > 1_000_000 {
        anyhow::bail!("invalid lump count ({num_lumps})");
    }
    if dir_offset < 12 || dir_offset as u64 > file_len {
        anyhow::bail!("invalid directory offset");
    }
    let num_lumps = num_lumps as usize;
    if dir_offset as u64 + (num_lumps as u64) * 16 > file_len {
        anyhow::bail!("WAD directory runs past end of file");
    }
    file.seek(SeekFrom::Start(dir_offset as u64))?;
    let mut entries = Vec::with_capacity(num_lumps);
    for _ in 0..num_lumps {
        let mut raw = [0u8; 16];
        file.read_exact(&mut raw)?;
        let name = String::from_utf8_lossy(&raw[8..16])
            .trim_end_matches('\0')
            .to_ascii_uppercase();
        let offset = i32::from_le_bytes(raw[0..4].try_into().unwrap());
        let size = i32::from_le_bytes(raw[4..8].try_into().unwrap());
        if offset < 0 || size < 0 {
            continue;
        }
        entries.push(WadDirectoryEntry {
            name,
            offset: offset as u32,
            size: size as u32,
        });
    }
    Ok((header_kind, entries))
}

fn read_wad_lump_from_dir(
    file: &mut File,
    file_len: u64,
    entries: &[WadDirectoryEntry],
    wanted: &str,
    limit: usize,
) -> Option<Vec<u8>> {
    let entry = entries.iter().find(|entry| entry.name == wanted)?;
    let size = entry.size as usize;
    if size > limit || entry.offset as u64 + size as u64 > file_len {
        return None;
    }
    let mut data = vec![0u8; size];
    file.seek(SeekFrom::Start(entry.offset as u64)).ok()?;
    file.read_exact(&mut data).ok()?;
    Some(data)
}

fn scan_wad_combined(
    path: &Path,
    need_info: bool,
    need_texts: bool,
) -> (Option<ModInfo>, Option<ModTexts>) {
    let run = || -> Result<(Option<ModInfo>, Option<ModTexts>)> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if !(12..=4 * 1024 * 1024 * 1024).contains(&file_len) {
            anyhow::bail!("invalid WAD size");
        }
        let (header, entries) = read_wad_directory(&mut file, file_len)?;
        let info = if need_info {
            let lumps: Vec<String> = entries
                .iter()
                .filter(|entry| !entry.name.is_empty())
                .map(|entry| entry.name.clone())
                .collect();
            let maps = crate::wad::find_maps(&lumps);
            let has_titlepic = lumps.iter().any(|l| l == "TITLEPIC" || l == "TITLE");
            let has_m_doom = lumps.iter().any(|l| l == "M_DOOM");
            let game = game_for(&lumps, &maps, path);
            let gameinfo_text =
                read_wad_lump_from_dir(&mut file, file_len, &entries, "GAMEINFO", MAX_LUMP_SIZE)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
            let (gameinfo_iwad, gameinfo_name) = parse_gameinfo(&gameinfo_text);
            let mut script = String::new();
            for lump in ["DECORATE", "ZSCRIPT"] {
                if let Some(bytes) =
                    read_wad_lump_from_dir(&mut file, file_len, &entries, lump, MAX_SCRIPT_READ)
                {
                    script.push_str(&String::from_utf8_lossy(&bytes));
                    script.push('\n');
                }
            }
            let actors = scan_actor_names(&script);
            Some(ModInfo {
                kind: ModKind::Wad,
                size: file_len,
                header: Some(header),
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
        } else {
            None
        };
        let texts = if need_texts {
            let mut read = |wanted: &str, limit: usize| {
                read_wad_lump_from_dir(&mut file, file_len, &entries, wanted, limit)
                    .map(|bytes| decode_utf8_text(&bytes))
            };
            let cvarinfo = read("CVARINFO", MAX_CVARINFO_BYTES);
            let menudef = read("MENUDEF", MAX_MENUDEF_BYTES);
            let language = read("LANGUAGE", MAX_LANGUAGE_BYTES);
            let keyconf = read("KEYCONF", MAX_KEYCONF_BYTES);
            let zscript = read("ZSCRIPT", MAX_ZSCRIPT_BYTES);
            if cvarinfo.is_none()
                && menudef.is_none()
                && language.is_none()
                && keyconf.is_none()
                && zscript.is_none()
            {
                None
            } else {
                Some(ModTexts {
                    cvarinfo: cvarinfo.into_iter().collect(),
                    menudef: menudef.into_iter().collect(),
                    languages: language.into_iter().collect(),
                    keyconf: keyconf.into_iter().collect(),
                    zscript: zscript.into_iter().collect(),
                })
            }
        } else {
            None
        };
        Ok((info, texts))
    };
    match run() {
        Ok(result) => result,
        Err(_) => (
            need_info.then(|| crate::wad::inspect_mod(path)),
            need_texts.then(|| read_wad_texts(path)).flatten(),
        ),
    }
}

fn read_zip_entry_bytes(
    archive: &mut ZipArchive<File>,
    index: usize,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut entry = archive.by_index(index)?;
    if entry.size() > limit as u64 {
        anyhow::bail!("entry too large");
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.by_ref().take(limit as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn scan_zip_combined(
    path: &Path,
    need_info: bool,
    need_texts: bool,
) -> (Option<ModInfo>, Option<ModTexts>) {
    let run = || -> Result<(Option<ModInfo>, Option<ModTexts>)> {
        let file = File::open(path)?;
        let mut archive = ZipArchive::new(file)?;
        if archive.len() > MAX_ZIP_ENTRIES {
            anyhow::bail!("archive contains too many entries");
        }
        let mut lumps = if need_info {
            Vec::with_capacity(archive.len())
        } else {
            Vec::new()
        };
        let mut gameinfo_idx = None;
        let mut script_indices = Vec::new();
        let mut cvar_indices = Vec::new();
        let mut menu_indices = Vec::new();
        let mut language_indices = Vec::new();
        let mut keyconf_indices = Vec::new();
        let mut zscript_indices = Vec::new();
        let mut zscript_total = 0usize;
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let name = entry.name()?.replace('\\', "/");
            let lower = name.to_ascii_lowercase();
            if need_info {
                lumps.push(lower.clone());
                if lower == "gameinfo" {
                    gameinfo_idx = Some(i);
                }
                if archive_script_entry(&lower) && entry.size() <= MAX_SCRIPT_READ as u64 {
                    script_indices.push(i);
                }
            }
            if need_texts {
                let base = lower.rsplit('/').next().unwrap_or(&lower);
                if let Some(kind) = text_entry_kind(base) {
                    if entry.size() <= kind.limit() as u64 {
                        match kind {
                            TextEntryKind::Cvarinfo => cvar_indices.push(i),
                            TextEntryKind::Menudef => menu_indices.push(i),
                            TextEntryKind::Language
                                if language_indices.len() < MAX_LANGUAGE_FILES =>
                            {
                                language_indices.push(i)
                            }
                            TextEntryKind::Keyconf if keyconf_indices.len() < MAX_KEYCONF_FILES => {
                                keyconf_indices.push(i)
                            }
                            _ => {}
                        }
                    }
                } else if is_zscript_path(&lower)
                    && zscript_indices.len() < MAX_ZSCRIPT_FILES
                    && entry.size() <= MAX_ZSCRIPT_BYTES as u64
                    && zscript_total.saturating_add(entry.size() as usize)
                        <= MAX_ZSCRIPT_TOTAL_BYTES
                {
                    zscript_total += entry.size() as usize;
                    zscript_indices.push(i);
                }
            }
        }
        let mut map_info = None;
        if need_info {
            let maps = crate::wad::find_maps(&lumps);
            let has_titlepic = archive_has_titlepic(&lumps);
            let has_m_doom = archive_has_m_doom(&lumps);
            let game = game_for(&lumps, &maps, path);
            map_info = Some((maps, has_titlepic, has_m_doom, game));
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
        let mut script_budget = if need_info { MAX_SCRIPT_READ } else { 0 };
        let mut texts = need_texts.then(empty_texts);
        let mut needed: Vec<usize> = Vec::new();
        if need_info {
            needed.extend(script_indices.iter().copied());
        }
        if need_texts {
            needed.extend(cvar_indices.iter().copied());
            needed.extend(menu_indices.iter().copied());
            needed.extend(language_indices.iter().copied());
            needed.extend(keyconf_indices.iter().copied());
            needed.extend(zscript_indices.iter().copied());
        }
        needed.sort_unstable();
        needed.dedup();
        for index in needed {
            let in_script = script_indices.binary_search(&index).is_ok();
            let in_cvar = cvar_indices.binary_search(&index).is_ok();
            let in_menu = menu_indices.binary_search(&index).is_ok();
            let in_language = language_indices.binary_search(&index).is_ok();
            let in_keyconf = keyconf_indices.binary_search(&index).is_ok();
            let in_zscript = zscript_indices.binary_search(&index).is_ok();
            let mut limit = 0usize;
            if in_script {
                limit = limit.max(MAX_SCRIPT_READ);
            }
            if in_zscript {
                limit = limit.max(MAX_ZSCRIPT_BYTES);
            }
            if in_cvar {
                limit = limit.max(MAX_CVARINFO_BYTES);
            }
            if in_menu {
                limit = limit.max(MAX_MENUDEF_BYTES);
            }
            if in_language {
                limit = limit.max(MAX_LANGUAGE_BYTES);
            }
            if in_keyconf {
                limit = limit.max(MAX_KEYCONF_BYTES);
            }
            let Ok(bytes) = read_zip_entry_bytes(&mut archive, index, limit) else {
                continue;
            };
            if in_script && script_budget > 0 {
                let take = script_budget.min(bytes.len());
                if let Ok(text) = std::str::from_utf8(&bytes[..take]) {
                    script_budget = script_budget.saturating_sub(text.len());
                    script.push_str(text);
                    script.push('\n');
                }
            }
            if let Some(texts) = texts.as_mut() {
                if in_zscript {
                    texts.zscript.push(decode_utf8_text(&bytes));
                } else if in_cvar {
                    texts.cvarinfo.push(decode_utf8_text(&bytes));
                } else if in_menu {
                    texts.menudef.push(decode_utf8_text(&bytes));
                } else if in_language {
                    texts.languages.push(decode_utf8_text(&bytes));
                } else if in_keyconf {
                    texts.keyconf.push(decode_utf8_text(&bytes));
                }
            }
        }
        let info = map_info.map(|(maps, has_titlepic, has_m_doom, game)| {
            let actors = scan_actor_names(&script);
            ModInfo {
                kind: ModKind::Archive,
                size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                header: None,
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
            }
        });
        let texts = texts.filter(|texts| {
            !(texts.cvarinfo.is_empty()
                && texts.menudef.is_empty()
                && texts.languages.is_empty()
                && texts.keyconf.is_empty()
                && texts.zscript.is_empty())
        });
        Ok((info, texts))
    };
    match run() {
        Ok(result) => result,
        Err(_) => (
            need_info.then(|| crate::wad::inspect_mod(path)),
            need_texts.then(|| read_zip_texts(path)).flatten(),
        ),
    }
}

fn scan_pk7_combined(
    path: &Path,
    need_info: bool,
    need_texts: bool,
) -> (Option<ModInfo>, Option<ModTexts>) {
    let run = || -> Result<(Option<ModInfo>, Option<ModTexts>)> {
        let mut reader = pk7_open(path)?;
        let (
            lumps,
            solid,
            has_gameinfo_entry,
            script_entries,
            cvar_count,
            menu_count,
            lang_count,
            key_count,
            zscript_count,
        ) = {
            let archive = reader.archive();
            let mut lumps = if need_info {
                Vec::with_capacity(archive.files.len())
            } else {
                Vec::new()
            };
            let mut has_gameinfo_entry = false;
            let mut script_entries = 0usize;
            let mut cvar_count = 0usize;
            let mut menu_count = 0usize;
            let mut lang_count = 0usize;
            let mut key_count = 0usize;
            let mut zscript_count = 0usize;
            let mut zscript_total = 0usize;
            for entry in &archive.files {
                if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
                    continue;
                }
                let lower = entry.name().replace('\\', "/").to_ascii_lowercase();
                if need_info {
                    if lower == "gameinfo" || lower.ends_with("/gameinfo") {
                        has_gameinfo_entry = true;
                    }
                    if entry.size <= MAX_SCRIPT_READ as u64 && archive_script_entry(&lower) {
                        script_entries += 1;
                    }
                    lumps.push(lower.clone());
                }
                if need_texts {
                    let base = lower.rsplit('/').next().unwrap_or(&lower);
                    if let Some(kind) = text_entry_kind(base) {
                        if entry.size <= kind.limit() as u64 {
                            match kind {
                                TextEntryKind::Cvarinfo => cvar_count += 1,
                                TextEntryKind::Menudef => menu_count += 1,
                                TextEntryKind::Language if lang_count < MAX_LANGUAGE_FILES => {
                                    lang_count += 1
                                }
                                TextEntryKind::Keyconf if key_count < MAX_KEYCONF_FILES => {
                                    key_count += 1
                                }
                                _ => {}
                            }
                        }
                    } else if is_zscript_path(&lower)
                        && zscript_count < MAX_ZSCRIPT_FILES
                        && entry.size <= MAX_ZSCRIPT_BYTES as u64
                        && zscript_total.saturating_add(entry.size as usize)
                            <= MAX_ZSCRIPT_TOTAL_BYTES
                    {
                        zscript_total += entry.size as usize;
                        zscript_count += 1;
                    }
                }
            }
            (
                lumps,
                archive.is_solid,
                has_gameinfo_entry,
                script_entries,
                cvar_count,
                menu_count,
                lang_count,
                key_count,
                zscript_count,
            )
        };
        let mut gameinfo_text = String::new();
        let mut gameinfo_seen = !need_info || !has_gameinfo_entry;
        let mut script = String::new();
        let mut script_budget = if need_info { MAX_SCRIPT_READ } else { 0 };
        let mut scripts_remaining = if need_info { script_entries } else { 0 };
        let mut cvar_rem = if need_texts { cvar_count } else { 0 };
        let mut menu_rem = if need_texts { menu_count } else { 0 };
        let mut lang_rem = if need_texts { lang_count } else { 0 };
        let mut key_rem = if need_texts { key_count } else { 0 };
        let mut zscript_rem = if need_texts { zscript_count } else { 0 };
        let mut zscript_total_seen = 0usize;
        let mut texts = need_texts.then(empty_texts);
        let has_work = (need_info && (has_gameinfo_entry || script_entries > 0))
            || (need_texts
                && (cvar_rem > 0
                    || menu_rem > 0
                    || lang_rem > 0
                    || key_rem > 0
                    || zscript_rem > 0));
        if has_work {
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
                let base = lower.rsplit('/').next().unwrap_or(&lower);
                let want_gameinfo = need_info
                    && !gameinfo_seen
                    && (lower == "gameinfo" || lower.ends_with("/gameinfo"));
                let want_script = need_info
                    && scripts_remaining > 0
                    && script_budget > 0
                    && entry.size <= MAX_SCRIPT_READ as u64
                    && archive_script_entry(&lower);
                let mut want_text_kind = None;
                if need_texts {
                    if let Some(kind) = text_entry_kind(base) {
                        if entry.size <= kind.limit() as u64 {
                            match kind {
                                TextEntryKind::Cvarinfo if cvar_rem > 0 => {
                                    want_text_kind = Some(TextEntryKind::Cvarinfo)
                                }
                                TextEntryKind::Menudef if menu_rem > 0 => {
                                    want_text_kind = Some(TextEntryKind::Menudef)
                                }
                                TextEntryKind::Language if lang_rem > 0 => {
                                    want_text_kind = Some(TextEntryKind::Language)
                                }
                                TextEntryKind::Keyconf if key_rem > 0 => {
                                    want_text_kind = Some(TextEntryKind::Keyconf)
                                }
                                _ => {}
                            }
                        }
                    } else if is_zscript_path(&lower)
                        && zscript_rem > 0
                        && entry.size <= MAX_ZSCRIPT_BYTES as u64
                        && zscript_total_seen.saturating_add(entry.size as usize)
                            <= MAX_ZSCRIPT_TOTAL_BYTES
                    {
                        want_text_kind = Some(TextEntryKind::Zscript);
                    }
                }
                let wants_any = want_gameinfo || want_script || want_text_kind.is_some();
                if !wants_any {
                    let info_done = !need_info
                        || (gameinfo_seen && (scripts_remaining == 0 || script_budget == 0));
                    let texts_done = !need_texts
                        || (cvar_rem == 0
                            && menu_rem == 0
                            && lang_rem == 0
                            && key_rem == 0
                            && zscript_rem == 0);
                    if info_done && texts_done {
                        return Ok(EntryDecision::Stop);
                    }
                    return Ok(skip);
                }
                let script_take = if want_script {
                    script_budget.min(entry.size.min(MAX_SCRIPT_READ as u64) as usize)
                } else {
                    0
                };
                let gameinfo_take = if want_gameinfo {
                    entry.size.min(256 * 1024) as usize
                } else {
                    0
                };
                let text_limit = match want_text_kind {
                    Some(kind) => kind.limit().min(entry.size as usize),
                    None => 0,
                };
                let max_take = script_take.max(gameinfo_take).max(text_limit);
                let mut bytes = Vec::with_capacity(max_take);
                data.take(max_take as u64)
                    .read_to_end(&mut bytes)
                    .map_err(sevenz_rust2::Error::from)?;
                if want_gameinfo {
                    let len = gameinfo_take.min(bytes.len());
                    gameinfo_text = String::from_utf8_lossy(&bytes[..len]).into_owned();
                    gameinfo_seen = true;
                }
                if want_script {
                    let len = script_take.min(bytes.len());
                    script_budget = script_budget.saturating_sub(len);
                    script.push_str(&String::from_utf8_lossy(&bytes[..len]));
                    script.push('\n');
                    scripts_remaining = scripts_remaining.saturating_sub(1);
                }
                if let (Some(texts), Some(kind)) = (texts.as_mut(), want_text_kind) {
                    let len = text_limit.min(bytes.len());
                    let text = decode_utf8_text(&bytes[..len]);
                    match kind {
                        TextEntryKind::Cvarinfo => {
                            texts.cvarinfo.push(text);
                            cvar_rem = cvar_rem.saturating_sub(1);
                        }
                        TextEntryKind::Menudef => {
                            texts.menudef.push(text);
                            menu_rem = menu_rem.saturating_sub(1);
                        }
                        TextEntryKind::Language => {
                            texts.languages.push(text);
                            lang_rem = lang_rem.saturating_sub(1);
                        }
                        TextEntryKind::Keyconf => {
                            texts.keyconf.push(text);
                            key_rem = key_rem.saturating_sub(1);
                        }
                        TextEntryKind::Zscript => {
                            texts.zscript.push(text);
                            zscript_total_seen =
                                zscript_total_seen.saturating_add(entry.size as usize);
                            zscript_rem = zscript_rem.saturating_sub(1);
                        }
                    }
                }
                let info_done =
                    !need_info || (gameinfo_seen && (scripts_remaining == 0 || script_budget == 0));
                let texts_done = !need_texts
                    || (cvar_rem == 0
                        && menu_rem == 0
                        && lang_rem == 0
                        && key_rem == 0
                        && zscript_rem == 0);
                if info_done && texts_done {
                    Ok(EntryDecision::Stop)
                } else {
                    Ok(skip)
                }
            });
            if let Err(err) = result {
                anyhow::bail!("{err}");
            }
        }
        let info = if need_info {
            let maps = crate::wad::find_maps(&lumps);
            let has_titlepic = archive_has_titlepic(&lumps);
            let has_m_doom = archive_has_m_doom(&lumps);
            let game = game_for(&lumps, &maps, path);
            let (gameinfo_iwad, gameinfo_name) = parse_gameinfo(&gameinfo_text);
            let actors = scan_actor_names(&script);
            Some(ModInfo {
                kind: ModKind::Pk7,
                size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                header: None,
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
        } else {
            None
        };
        let texts = texts.filter(|texts| {
            !(texts.cvarinfo.is_empty()
                && texts.menudef.is_empty()
                && texts.languages.is_empty()
                && texts.keyconf.is_empty()
                && texts.zscript.is_empty())
        });
        Ok((info, texts))
    };
    match run() {
        Ok(result) => result,
        Err(_) => (
            need_info.then(|| crate::wad::inspect_mod(path)),
            need_texts.then(|| read_pk7_texts(path)).flatten(),
        ),
    }
}

// ── Parsers ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct CvarDecl {
    name: String,
    ty: String,
    default: String,
    nosave: bool,
}

#[derive(Debug, Clone)]
struct RawChoice {
    value: String,
    label: String,
}

#[derive(Debug, Clone)]
enum RawItem {
    Option {
        label: String,
        cvar: String,
        choice: Option<String>,
    },
    Slider {
        label: String,
        cvar: String,
        min: f64,
        max: f64,
        step: f64,
        decimals: Option<u8>,
    },
    TextField {
        label: String,
        cvar: String,
    },
    ColorPicker {
        label: String,
        cvar: String,
    },
    FlagOption {
        label: String,
        cvar: String,
        bit: u8,
    },
    Command {
        label: String,
        command: String,
        safe: bool,
        prompt: Option<String>,
    },
    Control {
        label: String,
        command: String,
        automap: bool,
    },
}

#[derive(Debug, Clone)]
struct MenuBlock {
    name: String,
    title: String,
    submenus: Vec<(String, String)>,
    items: Vec<RawItem>,
}

#[derive(Default)]
struct ParsedMenuDef {
    choices: HashMap<String, Vec<RawChoice>>,
    menus: Vec<MenuBlock>,
}

fn keyconf_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escape = false;
    for ch in input.chars() {
        if in_string {
            if escape {
                match ch {
                    'n' => current.push('\n'),
                    't' => current.push('\t'),
                    '"' => current.push('"'),
                    '\\' => current.push('\\'),
                    other => {
                        current.push('\\');
                        current.push(other);
                    }
                }
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_keyconf_actions(
    mod_name: &str,
    keyconf_texts: &[String],
    language_texts: &[String],
) -> Vec<ModKeybindAction> {
    if keyconf_texts.is_empty() {
        return Vec::new();
    }
    let mut language: HashMap<String, String> = HashMap::new();
    for text in language_texts {
        parse_language(text, &mut language);
    }
    let mut out: Vec<ModKeybindAction> = Vec::new();
    let mut current_group: Option<String> = None;
    for text in keyconf_texts {
        let cleaned = strip_comments(text);
        for line in cleaned.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let tokens = keyconf_tokens(line);
            if tokens.is_empty() {
                continue;
            }
            match tokens[0].to_ascii_lowercase().as_str() {
                "addkeysection" if tokens.len() >= 2 => {
                    let title = resolve_text(&tokens[1], &language);
                    current_group = Some(if title.is_empty() {
                        mod_name.to_string()
                    } else {
                        title
                    });
                }
                "addmenukey" => {
                    if tokens.len() < 3 {
                        continue;
                    }
                    let label = resolve_text(&tokens[1], &language);
                    let command = tokens[2..].join(" ");
                    let command = command.trim();
                    if command.is_empty() {
                        continue;
                    }
                    let group = current_group
                        .clone()
                        .unwrap_or_else(|| mod_name.to_string());
                    if let Some(existing) = out
                        .iter_mut()
                        .find(|action| keymap::commands_equal(&action.command, command))
                    {
                        if !label.is_empty() {
                            existing.label = label;
                        }
                        continue;
                    }
                    out.push(ModKeybindAction {
                        label: if label.is_empty() {
                            command.to_string()
                        } else {
                            label
                        },
                        command: command.to_string(),
                        group,
                        default_key: None,
                        automap: false,
                    });
                }
                "defaultbind" => {
                    if tokens.len() < 3 {
                        continue;
                    }
                    let Some(key) = keymap::key_id_from_config(&tokens[1]) else {
                        continue;
                    };
                    let command = tokens[2..].join(" ");
                    let command = command.trim();
                    if command.is_empty() {
                        continue;
                    }
                    if let Some(existing) = out
                        .iter_mut()
                        .find(|action| keymap::commands_equal(&action.command, command))
                    {
                        if existing.default_key.is_none() {
                            existing.default_key = Some(key);
                        }
                    } else {
                        let group = current_group
                            .clone()
                            .unwrap_or_else(|| mod_name.to_string());
                        out.push(ModKeybindAction {
                            label: command.to_string(),
                            command: command.to_string(),
                            group,
                            default_key: Some(key),
                            automap: false,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
fn parse_mod_texts(
    mod_name: &str,
    cvarinfo_texts: &[String],
    menudef_texts: &[String],
    language_texts: &[String],
    context: &ModMenuContext,
) -> (Vec<ModOptionDef>, Vec<ModActionDef>) {
    let (options, actions, _) = parse_mod_texts_full(
        mod_name,
        cvarinfo_texts,
        menudef_texts,
        language_texts,
        &[],
        context,
    );
    (options, actions)
}

fn push_keybind_action(
    out: &mut Vec<ModKeybindAction>,
    label: String,
    command: String,
    group: String,
    default_key: Option<String>,
    automap: bool,
) {
    let command = command.trim();
    if command.is_empty() {
        return;
    }
    if let Some(existing) = out.iter_mut().find(|action| {
        action.automap == automap && keymap::commands_equal(&action.command, command)
    }) {
        if !label.is_empty() {
            existing.label = label;
        }
        if existing.default_key.is_none() {
            existing.default_key = default_key;
        }
        return;
    }
    out.push(ModKeybindAction {
        label: if label.is_empty() {
            command.to_string()
        } else {
            label
        },
        command: command.to_string(),
        group,
        default_key,
        automap,
    });
}

#[derive(Debug, Clone)]
struct DynamicMenuItem {
    class: String,
    args: Vec<String>,
}

fn split_zscript_call_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in raw.chars() {
        if let Some(q) = quote {
            current.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' && q == '"' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => {
                out.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() || !out.is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

fn parse_zscript_dynamic_items(texts: &[String]) -> Vec<DynamicMenuItem> {
    let mut out = Vec::new();
    for text in texts {
        let cleaned = strip_comments(text);
        let chars: Vec<char> = cleaned.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '"' {
                i += 1;
                continue;
            }
            let start = i + 1;
            let mut j = start;
            let mut escape = false;
            while j < chars.len() {
                let ch = chars[j];
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    break;
                }
                j += 1;
            }
            if j >= chars.len() {
                break;
            }
            let class: String = chars[start..j].iter().collect();
            if class.starts_with("OptionMenuItem") && class.len() <= 64 {
                let mut k = j + 1;
                while k < chars.len() && (chars[k].is_whitespace() || matches!(chars[k], ')' | '.'))
                {
                    k += 1;
                }
                if let Some(end_init) = match_ident_at(&chars, k, "Init") {
                    let open = skip_ws(&chars, end_init);
                    if chars.get(open) == Some(&'(')
                        && let Some(close) = find_matching_delim(&chars, open, '(', ')')
                    {
                        let raw: String = chars[open + 1..close].iter().collect();
                        out.push(DynamicMenuItem {
                            class,
                            args: split_zscript_call_args(&raw),
                        });
                        i = close + 1;
                        continue;
                    }
                }
            }
            i = j + 1;
        }
    }
    out
}

fn dynamic_name_arg(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        let (value, rest) = take_menu_token(raw);
        if rest.trim().is_empty() && !value.is_empty() {
            return Some(value);
        }
        return None;
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        if !inner.is_empty()
            && inner.chars().all(|ch| {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+' | '=' | '.' | '[' | ']')
            })
        {
            return Some(inner.to_string());
        }
        return None;
    }
    if !raw.is_empty()
        && raw.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+' | '=' | '.' | '[' | ']')
        })
    {
        return Some(raw.to_string());
    }
    None
}

fn dynamic_number_arg(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok()
}

fn dynamic_label_arg(raw: &str, language: &HashMap<String, String>) -> Option<String> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        let (value, rest) = take_menu_token(raw);
        if rest.trim().is_empty() {
            let label = resolve_text(&value, language);
            return (!label.is_empty()).then_some(label);
        }
        return None;
    }
    dynamic_name_arg(raw).map(|value| clean_display_text(&value))
}

#[allow(clippy::too_many_arguments)]
fn push_option_def(
    out: &mut Vec<ModOptionDef>,
    seen_normal: &mut HashSet<String>,
    seen_flags: &mut HashSet<(String, u8)>,
    menu_cvars: &mut HashSet<String>,
    decl: &CvarDecl,
    item: &RawItem,
    group: &str,
    parsed: &ParsedMenuDef,
    language: &HashMap<String, String>,
) {
    let cvar_key = decl.name.to_ascii_lowercase();
    menu_cvars.insert(cvar_key.clone());
    if let RawItem::FlagOption { bit, .. } = item {
        if !seen_flags.insert((cvar_key, *bit)) {
            return;
        }
        let raw_label = match item {
            RawItem::FlagOption { label, .. } => label,
            _ => return,
        };
        let label = resolve_text(raw_label, language);
        let label = if label.is_empty() {
            pretty_cvar(&decl.name)
        } else {
            label
        };
        let desc = find_tooltip(language, &decl.name).unwrap_or_default();
        out.push(ModOptionDef {
            cvar: decl.name.clone(),
            label,
            desc,
            group: group.to_string(),
            kind: OptionKind::Enum,
            choices: bool_choices(),
            min: 0.0,
            max: 1.0,
            step: 1.0,
            decimals: 0,
            default: decl.default.clone(),
            flag_bit: Some(*bit),
        });
        return;
    }
    if !seen_normal.insert(cvar_key) {
        return;
    }
    out.push(build_menu_def(decl, item, group, parsed, language));
}

fn parse_mod_texts_full(
    _mod_name: &str,
    cvarinfo_texts: &[String],
    menudef_texts: &[String],
    language_texts: &[String],
    zscript_texts: &[String],
    context: &ModMenuContext,
) -> (Vec<ModOptionDef>, Vec<ModActionDef>, Vec<ModKeybindAction>) {
    let mut decls: Vec<CvarDecl> = Vec::new();
    let mut decl_index: HashMap<String, usize> = HashMap::new();
    for text in cvarinfo_texts {
        for decl in parse_cvarinfo(text) {
            let key = decl.name.to_ascii_lowercase();
            if let Some(&idx) = decl_index.get(&key) {
                decls[idx] = decl;
            } else {
                decl_index.insert(key, decls.len());
                decls.push(decl);
            }
        }
    }

    let mut language: HashMap<String, String> = HashMap::new();
    for text in language_texts {
        parse_language(text, &mut language);
    }

    let mut parsed_menu = ParsedMenuDef::default();
    for text in menudef_texts {
        let parsed = parse_menudef(text, context);
        for (key, choices) in parsed.choices {
            parsed_menu.choices.entry(key).or_insert(choices);
        }
        parsed_menu.menus.extend(parsed.menus);
    }

    let menu_groups = menu_groups(&parsed_menu, &language);
    let mut out: Vec<ModOptionDef> = Vec::new();
    let mut actions_out: Vec<ModActionDef> = Vec::new();
    let mut keybinds_out: Vec<ModKeybindAction> = Vec::new();
    let mut seen_actions: HashSet<(String, String)> = HashSet::new();
    let mut seen_normal: HashSet<String> = HashSet::new();
    let mut seen_flags: HashSet<(String, u8)> = HashSet::new();
    let mut menu_cvars: HashSet<String> = HashSet::new();
    let all_decl_names: Vec<String> = decls.iter().map(|decl| decl.name.clone()).collect();

    // Emit in traversed menu order so options and actions stay grouped like
    // the mod's own menu pages.
    for (menu_name, group) in &menu_groups {
        let Some(menu) = parsed_menu
            .menus
            .iter()
            .find(|menu| menu.name.eq_ignore_ascii_case(menu_name))
        else {
            continue;
        };
        let mut subtree_cvars: Option<Vec<String>> = None;
        for item in &menu.items {
            if let RawItem::Command {
                label,
                command,
                safe,
                prompt,
            } = item
            {
                let command = command.trim();
                if command.is_empty() {
                    continue;
                }
                if !seen_actions.insert((group.clone(), command.to_string())) {
                    continue;
                }
                let label = resolve_text(label, &language);
                let label = if label.is_empty() {
                    command.to_string()
                } else {
                    label
                };
                let desc = prompt
                    .as_deref()
                    .map(|prompt| resolve_text(prompt, &language))
                    .unwrap_or_default();
                let reset_cvars = if command_is_reset(command) {
                    let candidates = subtree_cvars.get_or_insert_with(|| {
                        collect_menu_cvars(&parsed_menu, menu_name, &decls, &decl_index)
                    });
                    if candidates.is_empty() {
                        all_decl_names.clone()
                    } else {
                        candidates.clone()
                    }
                } else {
                    Vec::new()
                };
                actions_out.push(ModActionDef {
                    label,
                    desc,
                    group: group.clone(),
                    command: command.to_string(),
                    safe: *safe,
                    reset_cvars,
                });
                continue;
            }
            if let RawItem::Control {
                label,
                command,
                automap,
            } = item
            {
                let command = command.trim();
                if command.is_empty() {
                    continue;
                }
                let label = resolve_text(label, &language);
                push_keybind_action(
                    &mut keybinds_out,
                    label,
                    command.to_string(),
                    if *automap {
                        "Automap controls".to_string()
                    } else {
                        "Controls".to_string()
                    },
                    None,
                    *automap,
                );
                continue;
            }
            let cvar_raw = match item {
                RawItem::Option { cvar, .. }
                | RawItem::Slider { cvar, .. }
                | RawItem::TextField { cvar, .. }
                | RawItem::ColorPicker { cvar, .. }
                | RawItem::FlagOption { cvar, .. } => cvar,
                RawItem::Command { .. } | RawItem::Control { .. } => continue,
            };
            let Some(&decl_idx) = decl_index.get(&cvar_raw.to_ascii_lowercase()) else {
                continue;
            };
            push_option_def(
                &mut out,
                &mut seen_normal,
                &mut seen_flags,
                &mut menu_cvars,
                &decls[decl_idx],
                item,
                group,
                &parsed_menu,
                &language,
            );
        }
    }

    // Dynamic menus built at runtime in ZScript commonly create
    // OptionMenuItem* instances with literal constructor arguments. Parse
    // those bounded literal calls (variables/expressions are skipped).
    for item in parse_zscript_dynamic_items(zscript_texts) {
        let class = item.class.as_str();
        match class {
            "OptionMenuItemCommand" | "OptionMenuItemSafeCommand" => {
                let Some(command) = item.args.get(1).and_then(|arg| dynamic_name_arg(arg)) else {
                    continue;
                };
                if command.trim().is_empty() {
                    continue;
                }
                let label = item
                    .args
                    .first()
                    .and_then(|arg| dynamic_label_arg(arg, &language))
                    .unwrap_or_else(|| command.clone());
                let desc = if class == "OptionMenuItemSafeCommand" {
                    item.args
                        .get(2)
                        .and_then(|arg| dynamic_label_arg(arg, &language))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let group = "Dynamic menu actions".to_string();
                if !seen_actions.insert((group.clone(), command.clone())) {
                    continue;
                }
                let reset_cvars = if command_is_reset(&command) {
                    all_decl_names.clone()
                } else {
                    Vec::new()
                };
                actions_out.push(ModActionDef {
                    label,
                    desc,
                    group,
                    command,
                    safe: class == "OptionMenuItemSafeCommand",
                    reset_cvars,
                });
            }
            "OptionMenuItemControl"
            | "OptionMenuItemMapControl"
            | "OptionMenuItemDoubleControl" => {
                let Some(command) = item.args.get(1).and_then(|arg| dynamic_name_arg(arg)) else {
                    continue;
                };
                let label = item
                    .args
                    .first()
                    .and_then(|arg| dynamic_label_arg(arg, &language))
                    .unwrap_or_else(|| command.clone());
                let automap = class == "OptionMenuItemMapControl";
                push_keybind_action(
                    &mut keybinds_out,
                    label,
                    command,
                    if automap {
                        "Automap controls".to_string()
                    } else {
                        "Controls".to_string()
                    },
                    None,
                    automap,
                );
            }
            "OptionMenuItemOption"
            | "OptionMenuItemFlagOption"
            | "OptionMenuItemSlider"
            | "OptionMenuItemScaleSlider"
            | "OptionMenuItemNumberField"
            | "OptionMenuItemTextField"
            | "OptionMenuItemColorPicker" => {
                let Some(cvar) = item.args.get(1).and_then(|arg| dynamic_name_arg(arg)) else {
                    continue;
                };
                let Some(&decl_idx) = decl_index.get(&cvar.to_ascii_lowercase()) else {
                    continue;
                };
                let label_raw = item.args.first().cloned().unwrap_or_default();
                let raw_item = match class {
                    "OptionMenuItemOption" => RawItem::Option {
                        label: label_raw,
                        cvar,
                        choice: item.args.get(2).and_then(|arg| dynamic_name_arg(arg)),
                    },
                    "OptionMenuItemFlagOption" => {
                        let Some(bit) = item
                            .args
                            .get(3)
                            .and_then(|arg| arg.trim().parse::<u8>().ok())
                        else {
                            continue;
                        };
                        RawItem::FlagOption {
                            label: label_raw,
                            cvar,
                            bit,
                        }
                    }
                    "OptionMenuItemSlider" | "OptionMenuItemScaleSlider" => {
                        let Some(min) = item.args.get(2).and_then(|arg| dynamic_number_arg(arg))
                        else {
                            continue;
                        };
                        let Some(max) = item.args.get(3).and_then(|arg| dynamic_number_arg(arg))
                        else {
                            continue;
                        };
                        let Some(step) = item.args.get(4).and_then(|arg| dynamic_number_arg(arg))
                        else {
                            continue;
                        };
                        RawItem::Slider {
                            label: label_raw,
                            cvar,
                            min,
                            max,
                            step,
                            decimals: item
                                .args
                                .get(5)
                                .and_then(|arg| arg.trim().parse::<u8>().ok()),
                        }
                    }
                    "OptionMenuItemNumberField" => {
                        let Some(min) = item.args.get(2).and_then(|arg| dynamic_number_arg(arg))
                        else {
                            continue;
                        };
                        let Some(max) = item.args.get(3).and_then(|arg| dynamic_number_arg(arg))
                        else {
                            continue;
                        };
                        let step = item
                            .args
                            .get(4)
                            .and_then(|arg| dynamic_number_arg(arg))
                            .unwrap_or(1.0);
                        RawItem::Slider {
                            label: label_raw,
                            cvar,
                            min,
                            max,
                            step,
                            decimals: None,
                        }
                    }
                    "OptionMenuItemTextField" => RawItem::TextField {
                        label: label_raw,
                        cvar,
                    },
                    _ => RawItem::ColorPicker {
                        label: label_raw,
                        cvar,
                    },
                };
                push_option_def(
                    &mut out,
                    &mut seen_normal,
                    &mut seen_flags,
                    &mut menu_cvars,
                    &decls[decl_idx],
                    &raw_item,
                    "Dynamic menu options",
                    &parsed_menu,
                    &language,
                );
            }
            _ => {}
        }
    }

    // CVARINFO entries that never appear in a menu are still available (as
    // "Other mod settings"), except nosave temporaries. They can be very
    // useful in mods that configure options only from scripts or keybinds.
    for decl in &decls {
        let key = decl.name.to_ascii_lowercase();
        if menu_cvars.contains(&key) || decl.nosave {
            continue;
        }
        out.push(fallback_def(decl));
    }

    (out, actions_out, keybinds_out)
}

fn command_is_reset(command: &str) -> bool {
    let first = command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(';')
        .to_ascii_lowercase();
    first == "reset2defaults"
        || first == "reset2saved"
        || first == "resetb2defaults"
        || first.starts_with("reset")
        || first.ends_with("_reset")
        || first.contains("_reset_")
}

fn collect_menu_cvars(
    parsed: &ParsedMenuDef,
    target: &str,
    decls: &[CvarDecl],
    decl_index: &HashMap<String, usize>,
) -> Vec<String> {
    fn visit(
        parsed: &ParsedMenuDef,
        target: &str,
        decls: &[CvarDecl],
        decl_index: &HashMap<String, usize>,
        visited: &mut HashSet<String>,
        seen: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        let key = target.to_ascii_lowercase();
        if !visited.insert(key.clone()) {
            return;
        }
        let Some(menu) = parsed
            .menus
            .iter()
            .find(|menu| menu.name.eq_ignore_ascii_case(target))
        else {
            return;
        };
        for item in &menu.items {
            let cvar = match item {
                RawItem::Option { cvar, .. }
                | RawItem::Slider { cvar, .. }
                | RawItem::TextField { cvar, .. }
                | RawItem::ColorPicker { cvar, .. }
                | RawItem::FlagOption { cvar, .. } => cvar,
                RawItem::Command { .. } | RawItem::Control { .. } => continue,
            };
            let Some(&idx) = decl_index.get(&cvar.to_ascii_lowercase()) else {
                continue;
            };
            let name = decls[idx].name.clone();
            if seen.insert(name.to_ascii_lowercase()) {
                out.push(name);
            }
        }
        for (_, submenu) in &menu.submenus {
            visit(parsed, submenu, decls, decl_index, visited, seen, out);
        }
    }
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut seen = HashSet::new();
    visit(
        parsed,
        target,
        decls,
        decl_index,
        &mut visited,
        &mut seen,
        &mut out,
    );
    out
}

fn bool_choices() -> Vec<(String, String)> {
    vec![
        ("false".to_string(), "Off".to_string()),
        ("true".to_string(), "On".to_string()),
    ]
}

fn builtin_offon_choices(name: &str) -> Option<Vec<(String, String)>> {
    let lower = name.trim().trim_matches('"').to_ascii_lowercase();
    match lower.as_str() {
        "yesno" => Some(vec![
            ("false".to_string(), "No".to_string()),
            ("true".to_string(), "Yes".to_string()),
        ]),
        "noyes" => Some(vec![
            ("false".to_string(), "Yes".to_string()),
            ("true".to_string(), "No".to_string()),
        ]),
        "onoff" => Some(vec![
            ("false".to_string(), "Off".to_string()),
            ("true".to_string(), "On".to_string()),
        ]),
        "offon" => Some(vec![
            ("false".to_string(), "On".to_string()),
            ("true".to_string(), "Off".to_string()),
        ]),
        _ => None,
    }
}

fn builtin_numeric_choices(name: &str) -> Option<Vec<(String, String)>> {
    let lower = name.trim().trim_matches('"').to_ascii_lowercase();
    let choices = match lower.as_str() {
        "yesno" => vec![("0", "No"), ("1", "Yes")],
        "noyes" => vec![("0", "Yes"), ("1", "No")],
        "onoff" => vec![("0", "Off"), ("1", "On")],
        "offon" => vec![("0", "On"), ("1", "Off")],
        _ => return None,
    };
    Some(
        choices
            .into_iter()
            .map(|(value, label)| (value.to_string(), label.to_string()))
            .collect(),
    )
}

fn build_menu_def(
    decl: &CvarDecl,
    item: &RawItem,
    group: &str,
    parsed: &ParsedMenuDef,
    language: &HashMap<String, String>,
) -> ModOptionDef {
    let (raw_label, choice_name, slider, text_field, color_picker) = match item {
        RawItem::Option { label, choice, .. } => (label, choice.clone(), None, false, false),
        RawItem::Slider {
            label,
            min,
            max,
            step,
            decimals,
            ..
        } => (
            label,
            None,
            Some((*min, *max, *step, *decimals)),
            false,
            false,
        ),
        RawItem::TextField { label, .. } => (label, None, None, true, false),
        RawItem::ColorPicker { label, .. } => (label, None, None, false, true),
        RawItem::FlagOption { label, .. }
        | RawItem::Command { label, .. }
        | RawItem::Control { label, .. } => (label, None, None, false, false),
    };
    let mut label = resolve_text(raw_label, language);
    if label.is_empty() {
        label = pretty_cvar(&decl.name);
    }
    let desc = find_tooltip(language, &decl.name).unwrap_or_default();
    let mut choices = Vec::new();
    let kind;
    let mut min = 0.0;
    let mut max = 1.0;
    let mut step = 1.0;
    let mut decimals: u8 = 0;

    if let Some((smin, smax, sstep, sdec)) = slider {
        kind = OptionKind::Number;
        min = smin;
        max = smax;
        step = if sstep > 0.0 { sstep } else { 1.0 };
        decimals = sdec.unwrap_or_else(|| infer_decimals(step));
    } else if text_field {
        kind = OptionKind::Text;
    } else if color_picker {
        kind = OptionKind::Color;
    } else {
        match decl.ty.as_str() {
            "bool" => {
                kind = OptionKind::Enum;
                choices = choice_name
                    .as_deref()
                    .and_then(|name| {
                        lookup_choice_set(parsed, name).map(|raw| resolve_choices(raw, language))
                    })
                    .filter(|resolved| !resolved.is_empty())
                    .or_else(|| choice_name.as_deref().and_then(builtin_offon_choices))
                    .unwrap_or_else(bool_choices);
            }
            "string" => {
                if let Some(raw_choices) = choice_name
                    .as_deref()
                    .and_then(|name| lookup_choice_set(parsed, name))
                {
                    choices = resolve_choices(raw_choices, language);
                    kind = OptionKind::Enum;
                } else {
                    kind = OptionKind::Text;
                }
            }
            "color" => {
                kind = OptionKind::Color;
            }
            "int" | "float" => {
                let resolved = choice_name.as_deref().and_then(|name| {
                    builtin_numeric_choices(name).or_else(|| {
                        lookup_choice_set(parsed, name).map(|raw| resolve_choices(raw, language))
                    })
                });
                if let Some(choices_resolved) = resolved.filter(|c| !c.is_empty()) {
                    choices = choices_resolved;
                    kind = OptionKind::Enum;
                } else {
                    // Unknown built-in choice set on a numeric cvar: keep it
                    // editable as a number instead of hiding it.
                    let (nmin, nmax, nstep, ndec) = numeric_fallback(decl);
                    kind = OptionKind::Number;
                    min = nmin;
                    max = nmax;
                    step = nstep;
                    decimals = ndec;
                }
            }
            _ => kind = OptionKind::Text,
        }
    }
    ModOptionDef {
        cvar: decl.name.clone(),
        label,
        desc,
        group: group.to_string(),
        kind,
        choices,
        min,
        max,
        step,
        decimals,
        default: decl.default.clone(),
        flag_bit: None,
    }
}

fn fallback_def(decl: &CvarDecl) -> ModOptionDef {
    let (kind, choices, min, max, step, decimals) = match decl.ty.as_str() {
        "bool" => (OptionKind::Enum, bool_choices(), 0.0, 1.0, 1.0, 0),
        "int" | "float" => {
            let (min, max, step, decimals) = numeric_fallback(decl);
            (OptionKind::Number, Vec::new(), min, max, step, decimals)
        }
        "color" => (OptionKind::Color, Vec::new(), 0.0, 1.0, 1.0, 0),
        _ => (OptionKind::Text, Vec::new(), 0.0, 1.0, 1.0, 0),
    };
    ModOptionDef {
        cvar: decl.name.clone(),
        label: pretty_cvar(&decl.name),
        desc: "Declared in this mod's CVARINFO (not exposed in its MENUDEF menus).".to_string(),
        group: "Other mod settings".to_string(),
        kind,
        choices,
        min,
        max,
        step,
        decimals,
        default: decl.default.clone(),
        flag_bit: None,
    }
}

fn numeric_fallback(decl: &CvarDecl) -> (f64, f64, f64, u8) {
    let default = decl.default.parse::<f64>().unwrap_or(0.0);
    let float = decl.ty == "float";
    let step = if float { 0.1 } else { 1.0 };
    let decimals = if float { 1 } else { 0 };
    if default < 0.0 {
        (default * 2.0, 100.0, step, decimals)
    } else {
        (0.0, (default * 2.0).max(100.0), step, decimals)
    }
}

fn lookup_choice_set<'a>(parsed: &'a ParsedMenuDef, name: &str) -> Option<&'a [RawChoice]> {
    let key = name.trim().trim_matches('"').to_ascii_lowercase();
    if matches!(key.as_str(), "yesno" | "noyes" | "onoff" | "offon") {
        return None;
    }
    parsed.choices.get(&key).map(Vec::as_slice)
}

fn resolve_choices(raw: &[RawChoice], language: &HashMap<String, String>) -> Vec<(String, String)> {
    raw.iter()
        .map(|choice| (choice.value.clone(), resolve_text(&choice.label, language)))
        .collect()
}

fn infer_decimals(step: f64) -> u8 {
    if !step.is_finite() || step <= 0.0 || step >= 1.0 {
        return 0;
    }
    let mut scaled = step;
    let mut decimals = 0u8;
    while decimals < 4 && (scaled - scaled.round()).abs() > 1e-9 {
        scaled *= 10.0;
        decimals += 1;
    }
    if (scaled - scaled.round()).abs() > 1e-6 {
        4
    } else {
        decimals
    }
}

fn pretty_cvar(name: &str) -> String {
    let words: Vec<String> = name
        .split(['_', '.'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        name.to_string()
    } else {
        words.join(" ")
    }
}

/// Build ordered (menu name, display group) pairs by walking the mod's option
/// menus from the engine's `OptionsMenu`/`OptionsMenuSimple` attachments.
fn menu_groups(
    parsed: &ParsedMenuDef,
    language: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut by_lower: HashMap<String, &MenuBlock> = HashMap::new();
    for menu in &parsed.menus {
        by_lower
            .entry(menu.name.to_ascii_lowercase())
            .or_insert(menu);
    }
    let mut out = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();

    fn visit(
        target: &str,
        parent_path: &[String],
        is_root: bool,
        by_lower: &HashMap<String, &MenuBlock>,
        language: &HashMap<String, String>,
        visited: &mut HashSet<String>,
        out: &mut Vec<(String, String)>,
    ) {
        let key = target.to_ascii_lowercase();
        if !visited.insert(key.clone()) {
            return;
        }
        let Some(menu) = by_lower.get(&key) else {
            return;
        };
        let title = if menu.title.trim().is_empty() {
            pretty_cvar(&menu.name)
        } else {
            resolve_text(&menu.title, language)
        };
        let group = if parent_path.is_empty() {
            title.clone()
        } else {
            format!("{} › {}", parent_path.join(" › "), title)
        };
        out.push((menu.name.clone(), group));
        let next_path = if is_root {
            Vec::new()
        } else {
            let mut path = parent_path.to_vec();
            path.push(title);
            path
        };
        for (_, submenu_target) in &menu.submenus {
            visit(
                submenu_target,
                &next_path,
                false,
                by_lower,
                language,
                visited,
                out,
            );
        }
    }

    let mut root_targets = Vec::new();
    for menu in &parsed.menus {
        let key = menu.name.to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "optionsmenu" | "optionsmenusimple" | "optionsmenufull"
        ) {
            for (_, target) in &menu.submenus {
                root_targets.push(target.clone());
            }
        }
    }
    for target in &root_targets {
        visit(
            target,
            &[],
            true,
            &by_lower,
            language,
            &mut visited,
            &mut out,
        );
    }
    // Menus not attached to OptionsMenu still surface as their own groups.
    let all_names: Vec<String> = parsed.menus.iter().map(|menu| menu.name.clone()).collect();
    for name in all_names {
        if !visited.contains(&name.to_ascii_lowercase()) {
            visit(
                &name,
                &[],
                false,
                &by_lower,
                language,
                &mut visited,
                &mut out,
            );
        }
    }
    out
}

// ── Low-level text helpers ─────────────────────────────────────────────────

fn strip_comments(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;
    let mut in_block = false;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        if in_block {
            if ch == '*' && next == Some('/') {
                in_block = false;
                i += 2;
                continue;
            }
            if ch == '\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if in_string {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == Some('*') {
            in_block = true;
            i += 2;
            continue;
        }
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn split_first_word(line: &str) -> (&str, &str) {
    let line = line.trim_start();
    let end = line
        .find(|ch: char| ch.is_whitespace() || ch == '{')
        .unwrap_or(line.len());
    (&line[..end], line[end..].trim_start())
}

fn take_menu_token(input: &str) -> (String, &str) {
    let input = input.trim_start();
    if let Some(rest) = input.strip_prefix('"') {
        let mut value = String::new();
        let mut esc = false;
        for (idx, ch) in rest.char_indices() {
            if esc {
                match ch {
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    '"' => value.push('"'),
                    '\\' => value.push('\\'),
                    other => {
                        // Keep ZDoom text escapes such as \c colour codes
                        // for clean_display_text() to strip later.
                        value.push('\\');
                        value.push(other);
                    }
                }
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                return (value, &rest[idx + 1..]);
            } else {
                value.push(ch);
            }
        }
        return (value, "");
    }
    let end = input
        .find(|ch: char| ch.is_whitespace() || ch == '{' || ch == ',' || ch == ';')
        .unwrap_or(input.len());
    (input[..end].to_string(), input[end..].trim_start())
}

fn collect_brace_block(first_rest: &str, lines: &[&str], cursor: &mut usize) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    let mut started = false;
    let mut first = Some(first_rest);
    loop {
        let segment = match first.take() {
            Some(segment) => segment,
            None => {
                if *cursor >= lines.len() {
                    break;
                }
                let segment = lines[*cursor];
                *cursor += 1;
                segment
            }
        };
        let mut in_string = false;
        let mut escape = false;
        for ch in segment.chars() {
            if in_string {
                if started && depth > 0 {
                    out.push(ch);
                }
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            match ch {
                '"' => {
                    in_string = true;
                    if started && depth > 0 {
                        out.push(ch);
                    }
                }
                '{' => {
                    if started && depth > 0 {
                        out.push(ch);
                    }
                    depth += 1;
                    started = true;
                }
                '}' => {
                    depth -= 1;
                    if started && depth <= 0 {
                        return out;
                    }
                    if started && depth > 0 {
                        out.push(ch);
                    }
                }
                _ => {
                    if started && depth > 0 {
                        out.push(ch);
                    }
                }
            }
        }
        if started && depth > 0 {
            out.push('\n');
        }
    }
    out
}

/// Split on commas outside quoted strings.
fn split_quoted_commas(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escape = false;
    for ch in input.chars() {
        if in_string {
            current.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                current.push(ch);
            }
            ',' => {
                out.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() || !out.is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

fn parse_menu_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in split_quoted_commas(input) {
        let arg = raw.trim();
        let arg = if arg.starts_with('"') {
            take_menu_token(arg).0
        } else {
            arg.trim_end_matches(';').trim().to_string()
        };
        out.push(arg);
    }
    out
}

fn parse_menu_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escape = false;
    for ch in input.chars() {
        if in_string {
            if escape {
                match ch {
                    'n' => current.push('\n'),
                    't' => current.push('\t'),
                    '"' => current.push('"'),
                    '\\' => current.push('\\'),
                    other => {
                        current.push('\\');
                        current.push(other);
                    }
                }
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if ch == ',' || ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_optionvalue_body(body: &str) -> Vec<RawChoice> {
    let tokens = parse_menu_tokens(body);
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < tokens.len() {
        out.push(RawChoice {
            value: tokens[i].clone(),
            label: tokens[i + 1].clone(),
        });
        i += 2;
    }
    out
}

fn parse_cvarinfo(text: &str) -> Vec<CvarDecl> {
    let cleaned = strip_comments(text);
    let mut out = Vec::new();
    for statement in split_statements(&cleaned) {
        let stmt = statement.trim();
        if stmt.is_empty() {
            continue;
        }
        let Some(eq) = find_unquoted_char(stmt, '=') else {
            continue;
        };
        let lhs = remove_parenthesized(&stmt[..eq]);
        let words: Vec<&str> = lhs.split_whitespace().collect();
        let Some(type_idx) = words.iter().position(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "bool" | "int" | "float" | "string" | "color"
            )
        }) else {
            continue;
        };
        let Some(name) = words.get(type_idx + 1) else {
            continue;
        };
        if !validate_cvar_name(name) {
            continue;
        }
        let ty = words[type_idx].to_ascii_lowercase();
        let flags = words[..type_idx].join(" ").to_ascii_lowercase();
        let mut default = unquote_simple(stmt[eq + 1..].trim());
        if ty == "bool" {
            default = match default.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => "true".to_string(),
                _ => "false".to_string(),
            };
        } else {
            default = default.trim().to_string();
        }
        out.push(CvarDecl {
            name: (*name).to_string(),
            ty,
            default,
            nosave: flags.contains("nosave"),
        });
    }
    out
}

fn split_statements(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escape = false;
    for ch in text.chars() {
        if in_string {
            current.push(ch);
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
            current.push(ch);
        } else if ch == ';' {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out
}

fn find_unquoted_char(text: &str, needle: char) -> Option<usize> {
    let mut in_string = false;
    let mut escape = false;
    for (idx, ch) in text.char_indices() {
        if in_string {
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
        } else if ch == needle {
            return Some(idx);
        }
    }
    None
}

fn remove_parenthesized(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0i32;
    for ch in input.chars() {
        match ch {
            '(' => {
                depth += 1;
                out.push(' ');
            }
            ')' => {
                depth = (depth - 1).max(0);
                out.push(' ');
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn unquote_simple(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut escape = false;
        for ch in rest.chars() {
            if escape {
                match ch {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                break;
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    raw.trim_end_matches(';').trim().to_string()
}

fn parse_language(text: &str, out: &mut HashMap<String, String>) {
    let cleaned = strip_comments(text);
    for line in cleaned.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some(eq) = find_unquoted_char(line, '=') else {
            continue;
        };
        let key = line[..eq]
            .trim()
            .trim_start_matches('$')
            .to_ascii_lowercase();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            continue;
        }
        let raw_value = line[eq + 1..].trim();
        let raw_value = raw_value.strip_suffix(';').unwrap_or(raw_value).trim();
        let value = unquote_simple(raw_value);
        out.entry(key).or_insert(value);
    }
}

fn parse_menudef(text: &str, context: &ModMenuContext) -> ParsedMenuDef {
    let cleaned = strip_comments(text);
    let lines: Vec<&str> = cleaned.lines().map(str::trim).collect();
    let mut parsed = ParsedMenuDef::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.is_empty() {
            i += 1;
            continue;
        }
        let (word, rest) = split_first_word(line);
        let lower = word.to_ascii_lowercase();
        match lower.as_str() {
            "optionvalue" | "optionstring" => {
                let (name, after) = take_menu_token(rest.trim_start());
                let mut cursor = i + 1;
                let body = collect_brace_block(after, &lines, &mut cursor);
                if !name.is_empty() {
                    parsed
                        .choices
                        .insert(name.to_ascii_lowercase(), parse_optionvalue_body(&body));
                }
                i = cursor;
            }
            "optionmenu" | "addoptionmenu" => {
                let (name, after) = take_menu_token(rest.trim_start());
                let mut cursor = i + 1;
                let body = collect_brace_block(after, &lines, &mut cursor);
                if !name.is_empty() {
                    parsed.menus.push(parse_menu_body(&name, &body, context));
                }
                i = cursor;
            }
            _ => i += 1,
        }
    }
    parsed
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

fn match_ident_at(chars: &[char], start: usize, word: &str) -> Option<usize> {
    if start > 0 && is_ident_char(chars[start - 1]) {
        return None;
    }
    let mut i = start;
    for expected in word.chars() {
        let ch = *chars.get(i)?;
        if !ch.eq_ignore_ascii_case(&expected) {
            return None;
        }
        i += 1;
    }
    if chars.get(i).is_some_and(|ch| is_ident_char(*ch)) {
        return None;
    }
    Some(i)
}

fn find_matching_delim(chars: &[char], open_idx: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    let mut i = open_idx;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn condition_arguments(raw: &str) -> Vec<String> {
    split_quoted_commas(raw)
        .into_iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let value = if trimmed.starts_with('"') {
                take_menu_token(trimmed).0
            } else {
                trimmed.trim_matches('"').to_string()
            };
            Some(value)
        })
        .collect()
}

fn game_arg_matches(arg: &str, game: GameFamily) -> bool {
    let lower = arg.trim().trim_matches('"').to_ascii_lowercase();
    match game {
        GameFamily::Doom1 => matches!(
            lower.as_str(),
            "doom" | "doom1" | "doom_1" | "ultimatedoom" | "ultimate_doom" | "freedoom1"
        ),
        GameFamily::Doom2 => matches!(
            lower.as_str(),
            "doom2"
                | "doom_2"
                | "finaldoom"
                | "final_doom"
                | "plutonia"
                | "tnt"
                | "freedoom2"
                | "freedm"
        ),
        GameFamily::Heretic => matches!(lower.as_str(), "heretic" | "heretic1"),
        GameFamily::Hexen => matches!(lower.as_str(), "hexen" | "hexdd"),
        GameFamily::Strife => matches!(lower.as_str(), "strife" | "strife1"),
        GameFamily::Chex => matches!(lower.as_str(), "chex" | "chexquest" | "chex_quest"),
        GameFamily::Unknown => true,
    }
}

fn option_flag_matches(arg: &str) -> bool {
    match arg.trim().trim_matches('"').to_ascii_lowercase().as_str() {
        "windows" | "win32" => cfg!(windows),
        "unix" | "linux" => cfg!(unix),
        "mac" | "macos" => cfg!(target_os = "macos"),
        // Official UZDoom builds are compiled with OpenAL and MMX on x86;
        // SWRender here means the software renderer is *completely* disabled.
        "openal" => true,
        "mmx" => cfg!(any(target_arch = "x86", target_arch = "x86_64")),
        "swrender" | "readthis" | "swapmenu" => false,
        _ => false,
    }
}

fn evaluate_menu_condition(keyword: &str, args: &[String], context: &ModMenuContext) -> bool {
    let any_game = args.iter().any(|arg| game_arg_matches(arg, context.game));
    let any_option = args.iter().any(|arg| option_flag_matches(arg));
    match keyword {
        "ifgame" => any_game,
        "ifnotgame" => !any_game,
        "ifoption" => any_option,
        "ifnotoption" => !any_option,
        _ => true,
    }
}

fn conditional_keyword_at(chars: &[char], i: usize) -> Option<(&'static str, usize)> {
    for keyword in ["ifnotoption", "ifnotgame", "ifoption", "ifgame"] {
        if let Some(end) = match_ident_at(chars, i, keyword) {
            return Some((keyword, end));
        }
    }
    None
}

/// Parse one compile-time conditional block (with optional `else { ... }`
/// or `else if...` chain) and return the raw chosen body plus the index after
/// the whole chain.
fn select_conditional_body(
    chars: &[char],
    keyword: &str,
    end_word: usize,
    context: &ModMenuContext,
) -> Option<(Option<String>, usize)> {
    let open_paren = skip_ws(chars, end_word);
    if chars.get(open_paren) != Some(&'(') {
        return None;
    }
    let close_paren = find_matching_delim(chars, open_paren, '(', ')')?;
    let args_raw: String = chars[open_paren + 1..close_paren].iter().collect();
    let block_start = skip_ws(chars, close_paren + 1);
    if chars.get(block_start) != Some(&'{') {
        return None;
    }
    let block_end = find_matching_delim(chars, block_start, '{', '}')?;
    let then_body: String = chars[block_start + 1..block_end].iter().collect();
    let args = condition_arguments(&args_raw);
    let condition = evaluate_menu_condition(keyword, &args, context);
    let mut chosen = condition.then_some(then_body);
    let mut after = block_end + 1;
    let else_start = skip_ws(chars, after);
    if let Some(else_end_word) = match_ident_at(chars, else_start, "else") {
        let next = skip_ws(chars, else_end_word);
        if chars.get(next) == Some(&'{') {
            let else_end = find_matching_delim(chars, next, '{', '}')?;
            if chosen.is_none() {
                chosen = Some(chars[next + 1..else_end].iter().collect());
            }
            after = else_end + 1;
        } else if let Some((nested_keyword, nested_end)) = conditional_keyword_at(chars, next) {
            let (nested_chosen, nested_after) =
                select_conditional_body(chars, nested_keyword, nested_end, context)?;
            if chosen.is_none() {
                chosen = nested_chosen;
            }
            after = nested_after;
        }
    }
    Some((chosen, after))
}

fn filter_menu_conditionals(input: &str, context: &ModMenuContext) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() {
            if let Some((keyword, end_word)) = conditional_keyword_at(&chars, i)
                && let Some((chosen, after)) =
                    select_conditional_body(&chars, keyword, end_word, context)
            {
                if let Some(body) = chosen {
                    out.push_str(&filter_menu_conditionals(&body, context));
                }
                i = after;
                continue;
            }
            let start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            out.extend(chars[start..i].iter());
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn split_menu_statements(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escape = false;
    for ch in line.chars() {
        if in_string {
            current.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                current.push(ch);
            }
            ';' => out.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() || out.is_empty() {
        out.push(current);
    }
    out
}

fn parse_menu_body(name: &str, body: &str, context: &ModMenuContext) -> MenuBlock {
    let mut block = MenuBlock {
        name: name.to_string(),
        title: String::new(),
        submenus: Vec::new(),
        items: Vec::new(),
    };
    let filtered = filter_menu_conditionals(body, context);
    let statements: Vec<String> = filtered.lines().flat_map(split_menu_statements).collect();
    for raw_line in &statements {
        let line = raw_line.trim();
        if line.is_empty() || line == "{" || line == "}" {
            continue;
        }
        let (word, rest) = split_first_word(line);
        let keyword = word.to_ascii_lowercase();
        let slider_widget = matches!(keyword.as_str(), "slider" | "scaleslider")
            || keyword.starts_with("slider_")
            || (keyword.ends_with("slider") && keyword != "slider");
        match keyword.as_str() {
            "title" => {
                let args = parse_menu_args(rest);
                if let Some(title) = args.first() {
                    block.title = title.clone();
                }
            }
            "submenu" | "submenucolor" | "labeledsubmenu" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 {
                    block.submenus.push((args[0].clone(), args[1].clone()));
                }
            }
            "option" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 {
                    block.items.push(RawItem::Option {
                        label: args[0].clone(),
                        cvar: args[1].clone(),
                        choice: args.get(2).cloned(),
                    });
                }
            }
            _ if slider_widget => {
                // Standard Slider/ScaleSlider plus mod-defined slider widgets
                // such as Project Brutality's `Slider_PBVP` (which add extra
                // trailing visibility-condition cvars after the standard
                // label, cvar, min, max, step and optional decimals).
                let args = parse_menu_args(rest);
                if args.len() >= 5
                    && let (Ok(min), Ok(max), Ok(step)) = (
                        args[2].parse::<f64>(),
                        args[3].parse::<f64>(),
                        args[4].parse::<f64>(),
                    )
                {
                    block.items.push(RawItem::Slider {
                        label: args[0].clone(),
                        cvar: args[1].clone(),
                        min,
                        max,
                        step,
                        decimals: args.get(5).and_then(|v| v.parse::<u8>().ok()),
                    });
                }
            }
            "textfield" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 {
                    block.items.push(RawItem::TextField {
                        label: args[0].clone(),
                        cvar: args[1].clone(),
                    });
                }
            }
            "colorpicker" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 {
                    block.items.push(RawItem::ColorPicker {
                        label: args[0].clone(),
                        cvar: args[1].clone(),
                    });
                }
            }
            "flagoption" => {
                let args = parse_menu_args(rest);
                if args.len() >= 4
                    && let Ok(bit) = args[3].parse::<u8>()
                {
                    block.items.push(RawItem::FlagOption {
                        label: args[0].clone(),
                        cvar: args[1].clone(),
                        bit,
                    });
                }
            }
            "command" | "safecommand" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 && !args[1].trim().is_empty() {
                    let safe = keyword == "safecommand";
                    block.items.push(RawItem::Command {
                        label: args[0].clone(),
                        command: args[1].clone(),
                        safe,
                        prompt: if safe { args.get(2).cloned() } else { None },
                    });
                }
            }
            "control" | "mapcontrol" => {
                let args = parse_menu_args(rest);
                if args.len() >= 2 && !args[1].trim().is_empty() {
                    block.items.push(RawItem::Control {
                        label: args[0].clone(),
                        command: args[1].clone(),
                        automap: keyword == "mapcontrol",
                    });
                }
            }
            _ => {}
        }
    }
    block
}

fn resolve_text(raw: &str, language: &HashMap<String, String>) -> String {
    let raw = raw.trim();
    let value = if let Some(key) = raw.strip_prefix('$') {
        let key = key.trim().trim_matches('"').to_ascii_lowercase();
        language
            .get(&key)
            .cloned()
            .unwrap_or_else(|| pretty_cvar(key.trim_matches('$')))
    } else {
        raw.trim_matches('"').to_string()
    };
    clean_display_text(&value)
}

fn find_tooltip(language: &HashMap<String, String>, cvar: &str) -> Option<String> {
    let key = cvar.to_ascii_lowercase();
    for prefix in ["tip_", "tooltip_", "desc_", "description_"] {
        let lookup = format!("{prefix}{key}");
        if let Some(value) = language.get(&lookup) {
            let text = clean_display_text(value);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn clean_display_text(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            match chars[i + 1] {
                'c' | 'C' => {
                    // UZDoom colour escape: \c followed by one code character.
                    i += 3;
                    continue;
                }
                'n' | 'N' => {
                    out.push(' ');
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cvarinfo_and_language_and_menudef() {
        let cvarinfo = r#"
            // comment
            server bool pb_simple = false;
            user float pb_scale = 1.0;
            nosave user bool pb_temp = true;
            user HandlerClass(MyHandler) string pb_callsign = "PB3";
            user int pb_filter = 0;
            user int pb_bits = 0;
            user color pb_colour = "22 22 CC";
        "#;
        let menudef = r#"
AddOptionMenu "OptionsMenu" { Submenu "$PB_ROOT", "PBSettings" }
OptionMenu "PBSettings" {
    Title "$PB_ROOT"
    Submenu "$PB_GAMEPLAY", "PB_Gameplay"
    Submenu "$PB_VISUAL", "PB_Visual"
}
OptionMenu "PB_Gameplay" {
    Title "$PB_GAMEPLAY"
    Option "Simplify Monsters", "pb_simple", "YesNo"
    Slider "Scale", "pb_scale", 0.0, 2.0, 0.1, 1
    Option "Filter", "pb_filter", "Filters"
    FlagOption "$FN_HELMET", "pb_bits", "NoYes", 0
    FlagOption "$FN_PISTOL", "pb_bits", "NoYes", 1
    TextField "Callsign", "pb_callsign", 1
}
OptionMenu "PB_Visual" {
    Title "Visual Settings"
    ColorPicker "Colour", "pb_colour"
}
OptionValue "Filters" {
    0, "$FILTER_OFF"
    1, "On"
}
"#;
        let language = r#"
[enu default]
PB_ROOT = "\cd☍\c- Project Brutality Settings";
PB_GAMEPLAY = "Gameplay Settings";
PB_VISUAL = "Visual Settings";
FN_HELMET = "Helmet Zombie";
FN_PISTOL = "Pistol Zombie";
FILTER_OFF = "Disabled";
TIP_PB_SIMPLE = "Simplify the monster behaviours.";
"#;
        let (defs, _) = parse_mod_texts(
            "Test",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[language.to_string()],
            &ModMenuContext::default(),
        );
        let mixed_case = parse_cvarinfo("Server Int v5_dist = 900;\nUser Bool v5_flag = true;\n");
        assert_eq!(mixed_case.len(), 2);
        assert_eq!(mixed_case[0].name, "v5_dist");
        assert_eq!(mixed_case[0].ty, "int");
        assert_eq!(mixed_case[0].default, "900");
        assert_eq!(mixed_case[1].ty, "bool");
        assert_eq!(mixed_case[1].default, "true");
        assert!(defs.iter().any(|d| d.cvar == "pb_simple"
            && d.label == "Simplify Monsters"
            && d.kind == OptionKind::Enum
            && d.desc == "Simplify the monster behaviours."));
        let flags: Vec<&ModOptionDef> = defs.iter().filter(|d| d.cvar == "pb_bits").collect();
        assert_eq!(flags.len(), 2);
        assert_eq!(flags[0].label, "Helmet Zombie");
        assert_eq!(flags[0].flag_bit, Some(0));
        assert_eq!(flags[1].flag_bit, Some(1));
        assert!(defs.iter().any(|d| d.cvar == "pb_scale"
            && d.kind == OptionKind::Number
            && d.max == 2.0
            && d.decimals == 1));
        assert!(
            defs.iter().any(|d| d.cvar == "pb_callsign"
                && d.kind == OptionKind::Text
                && d.default == "PB3")
        );
        assert!(defs.iter().any(|d| d.cvar == "pb_colour"
            && d.kind == OptionKind::Color
            && d.default == "22 22 CC"));
        assert!(!defs.iter().any(|d| d.cvar == "pb_temp"));
        let filter = defs.iter().find(|d| d.cvar == "pb_filter").unwrap();
        assert_eq!(filter.kind, OptionKind::Enum);
        assert_eq!(filter.choices[0], ("0".to_string(), "Disabled".to_string()));
        let simple = defs.iter().find(|d| d.cvar == "pb_simple").unwrap();
        assert_eq!(simple.group, "Gameplay Settings");
    }

    #[test]
    fn parses_comments_and_escaped_strings() {
        let decls =
            parse_cvarinfo("server string s = \"a;b // c\"; /* block */ user bool b = true;");
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].default, "a;b // c");
        assert_eq!(decls[1].default, "true");
        assert_eq!(clean_display_text("\\cdTitle\\c-"), "Title");
    }

    #[test]
    fn parses_scale_slider_submenu_variants_and_builtin_choices() {
        let cvarinfo = r#"
            user float ui_scale = 1.0;
            user int int_onoff = 0;
            user bool bool_yesno = false;
            user int nested_value = 0;
        "#;
        let menudef = r#"
OptionMenu "OptionsMenu" {
    Title "Options"
    SubmenuColor "$ROOT", "RootMenu"
}
OptionMenu "RootMenu" {
    Title "$ROOT"
    LabeledSubmenu "$NESTED", "NestedMenu"
    ScaleSlider "$SCALE", "ui_scale", -1.0, 8.0, 1.0, "$ADAPT"
    Option "$ONOFF", "int_onoff", "OnOff"
    Option "$YESNO", "bool_yesno", "YesNo"
}
OptionMenu "NestedMenu" {
    Title "$NESTED"
    Option "$NESTED_OPT", "nested_value", "OffOn"
}
"#;
        let language = r#"
[enu default]
ROOT = "Root Menu";
NESTED = "Nested Menu";
SCALE = "UI scale";
ADAPT = "Adapt";
ONOFF = "On or off";
YESNO = "Yes or no";
NESTED_OPT = "Nested option";
"#;
        let (defs, _) = parse_mod_texts(
            "Test",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[language.to_string()],
            &ModMenuContext::default(),
        );
        let scale = defs.iter().find(|d| d.cvar == "ui_scale").unwrap();
        assert_eq!(scale.label, "UI scale");
        assert_eq!(scale.kind, OptionKind::Number);
        assert_eq!(scale.min, -1.0);
        assert_eq!(scale.max, 8.0);
        assert_eq!(scale.step, 1.0);
        assert_eq!(scale.decimals, 0);
        assert_eq!(scale.group, "Root Menu");

        let int_onoff = defs.iter().find(|d| d.cvar == "int_onoff").unwrap();
        assert_eq!(int_onoff.kind, OptionKind::Enum);
        assert_eq!(
            int_onoff.choices,
            vec![
                ("0".to_string(), "Off".to_string()),
                ("1".to_string(), "On".to_string())
            ]
        );
        let bool_yesno = defs.iter().find(|d| d.cvar == "bool_yesno").unwrap();
        assert_eq!(bool_yesno.kind, OptionKind::Enum);
        assert_eq!(
            bool_yesno.choices,
            vec![
                ("false".to_string(), "No".to_string()),
                ("true".to_string(), "Yes".to_string())
            ]
        );
        let nested = defs.iter().find(|d| d.cvar == "nested_value").unwrap();
        assert_eq!(nested.label, "Nested option");
        assert_eq!(nested.group, "Nested Menu");
        assert_eq!(
            nested.choices,
            vec![
                ("0".to_string(), "On".to_string()),
                ("1".to_string(), "Off".to_string())
            ]
        );
    }

    #[test]
    fn discovers_options_and_keybinds_from_pk7() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pk7src");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("CVARINFO.txt"),
            br#"user bool pk7_mode = false;
user int pk7_level = 2;
"#,
        )
        .unwrap();
        fs::write(
            src.join("MENUDEF.txt"),
            br#"OptionMenu "OptionsMenu" {
    Submenu "$PK7_ROOT", "Pk7Menu"
}
OptionMenu "Pk7Menu" {
    Title "$PK7_ROOT"
    Option "$PK7_MODE", "pk7_mode", "YesNo"
    Slider "$PK7_LEVEL", "pk7_level", 0, 10, 1, 0
}
"#,
        )
        .unwrap();
        fs::write(
            src.join("LANGUAGE.enu"),
            br#"[enu default]
PK7_ROOT = "PK7 Settings";
PK7_MODE = "PK7 Mode";
PK7_LEVEL = "PK7 Level";
PK7_SPECIAL = "PK7 Special";
"#,
        )
        .unwrap();
        fs::write(
            src.join("KEYCONF"),
            br#"addmenukey "$PK7_SPECIAL" +pk7special
defaultbind P +pk7special
"#,
        )
        .unwrap();
        let archive = dir.path().join("cool.pk7");
        sevenz_rust2::compress_to_path(&src, &archive).unwrap();

        let mods = vec![ModEntry {
            path: archive,
            enabled: true,
            kind: ModKind::Pk7,
            title: Some("PK7 Cool Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),

            maps: Vec::new(),

            map_family: Default::default(),

            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }];
        let (options, keybinds) = discover_mod_configuration(&mods);
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].mod_name, "PK7 Cool Mod");
        assert!(options[0].options.iter().any(|o| o.cvar == "pk7_mode"
            && o.label == "PK7 Mode"
            && o.choices[0] == ("false".to_string(), "No".to_string())));
        assert!(
            options[0]
                .options
                .iter()
                .any(|o| o.cvar == "pk7_level" && o.label == "PK7 Level")
        );
        assert_eq!(keybinds.len(), 1);
        let action = &keybinds[0].actions[0];
        assert_eq!(action.command, "+pk7special");
        assert_eq!(action.label, "PK7 Special");
        assert_eq!(action.default_key.as_deref(), Some("p"));
    }

    #[test]
    fn discovers_options_from_wad_lumps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.wad");
        let lumps: [(&str, &[u8]); 3] = [
            (
                "CVARINFO",
                b"user bool cool_mode = false;\nuser int cool_level = 2;\n",
            ),
            (
                "MENUDEF",
                b"OptionMenu \"OptionsMenu\" { Submenu \"My Mod\", \"MyModOptions\" }\n\
                  OptionMenu \"MyModOptions\" { Title \"My Mod\"; Option \"Cool Mode\", \"cool_mode\", \"YesNo\"; Slider \"Cool Level\", \"cool_level\", 0, 10, 1, 0; }\n",
            ),
            ("LANGUAGE", b"[enu default]\n"),
        ];
        write_wad(&path, &lumps);
        let mods = vec![ModEntry {
            path,
            enabled: true,
            kind: ModKind::Wad,
            title: Some("Cool Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),

            maps: Vec::new(),

            map_family: Default::default(),

            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }];
        let discovered = discover_mod_options(&mods);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].mod_name, "Cool Mod");
        assert!(
            discovered[0]
                .options
                .iter()
                .any(|o| o.cvar == "cool_mode" && o.label == "Cool Mode")
        );
        assert!(
            discovered[0]
                .options
                .iter()
                .any(|o| o.cvar == "cool_level" && o.label == "Cool Level")
        );
    }

    #[test]
    fn discovers_mod_keybinds_and_resolves_language_labels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.wad");
        let lumps: [(&str, &[u8]); 3] = [
            (
                "KEYCONF",
                b"addkeysection \"Test Mod\" TestMod\n\
                  addmenukey \"$PB_SPECIAL\" +special\n\
                  alias +special \"event special\"\n\
                  defaultbind U +special\n\
                  addmenukey \"Kick\" +Kick\n\
                  defaultbind Q +Kick\n\
                  defaultbind L \"netevent EV_ClearGore\"\n",
            ),
            (
                "LANGUAGE",
                b"[enu default]\nPB_SPECIAL = \"Special attack\";\n",
            ),
            ("CVARINFO", b"user bool unused = false;\n"),
        ];
        write_wad(&path, &lumps);
        let mods = vec![ModEntry {
            path: path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            title: Some("Key Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),

            maps: Vec::new(),

            map_family: Default::default(),

            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }];
        let (_options, keybinds) = discover_mod_configuration(&mods);
        assert_eq!(keybinds.len(), 1);
        let actions = &keybinds[0].actions;
        let special = actions
            .iter()
            .find(|a| a.command == "+special")
            .expect("special action");
        assert_eq!(special.label, "Special attack");
        assert_eq!(special.group, "Test Mod");
        assert_eq!(special.default_key.as_deref(), Some("u"));
        let kick = actions.iter().find(|a| a.command == "+Kick").unwrap();
        assert_eq!(kick.label, "Kick");
        assert_eq!(kick.default_key.as_deref(), Some("q"));
        let clear = actions
            .iter()
            .find(|a| a.command == "netevent EV_ClearGore")
            .unwrap();
        assert_eq!(clear.default_key.as_deref(), Some("l"));
    }

    #[test]
    fn parses_custom_slider_widgets_custom_bool_choices_and_decimal_steps() {
        let cvarinfo = r#"
            user int custom_dist = 900;
            user float custom_bob = 0.25;
            user bool custom_bool = false;
        "#;
        let menudef = r#"
OptionMenu "OptionsMenu" { Submenu "Mod", "ModMenu" }
OptionMenu "ModMenu" {
    Title "Mod Menu"
    Slider_PBVP "Culling Distance", "custom_dist", 120, 1020, 60, 0, "V5_Models", "V5_Cull"
    CustomSlider "Bob Amount", "custom_bob", 0, 1, 0.25
    Option "Custom Bool", "custom_bool", "MyChoices"
}
OptionValue "MyChoices" {
    0, "Disabled label"
    1, "Enabled label"
}
"#;
        let (defs, _) = parse_mod_texts(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &ModMenuContext::default(),
        );
        let dist = defs.iter().find(|d| d.cvar == "custom_dist").unwrap();
        assert_eq!(dist.kind, OptionKind::Number);
        assert_eq!(dist.label, "Culling Distance");
        assert_eq!((dist.min, dist.max, dist.step), (120.0, 1020.0, 60.0));
        assert_eq!(dist.group, "Mod Menu");
        let bob = defs.iter().find(|d| d.cvar == "custom_bob").unwrap();
        assert_eq!(bob.kind, OptionKind::Number);
        assert_eq!(bob.step, 0.25);
        assert_eq!(bob.decimals, 2);
        let custom_bool = defs.iter().find(|d| d.cvar == "custom_bool").unwrap();
        assert_eq!(custom_bool.kind, OptionKind::Enum);
        assert_eq!(
            custom_bool.choices,
            vec![
                ("0".to_string(), "Disabled label".to_string()),
                ("1".to_string(), "Enabled label".to_string())
            ]
        );
        assert_eq!(infer_decimals(0.125), 3);
        assert_eq!(infer_decimals(0.5), 1);
        assert_eq!(infer_decimals(2.0), 0);
    }

    #[test]
    fn discovers_options_with_utf8_bom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bom.wad");
        let cvars = "\u{feff}user bool bom_mode = false;\n";
        let menu = concat!(
            "\u{feff}OptionMenu \"OptionsMenu\" {\n",
            "    Submenu \"BOM\", \"BomMenu\"\n",
            "}\n",
            "OptionMenu \"BomMenu\" {\n",
            "    Title \"BOM\"\n",
            "    Option \"BOM Mode\", \"bom_mode\", \"YesNo\"\n",
            "}\n",
        );
        let lumps: [(&str, &[u8]); 2] =
            [("CVARINFO", cvars.as_bytes()), ("MENUDEF", menu.as_bytes())];
        write_wad(&path, &lumps);
        let mods = vec![ModEntry {
            path,
            enabled: true,
            kind: ModKind::Wad,
            title: Some("BOM Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }];
        let discovered = discover_mod_options(&mods);
        assert_eq!(discovered.len(), 1);
        assert!(
            discovered[0]
                .options
                .iter()
                .any(|o| o.cvar == "bom_mode" && o.label == "BOM Mode")
        );
    }

    #[test]
    fn evaluates_ifgame_and_ifoption_branches() {
        let cvarinfo = r#"
            user bool opt_doom2 = false;
            user bool opt_doom1 = false;
            user bool opt_win = false;
            user bool opt_unix = false;
        "#;
        let menudef = r#"
OptionMenu "OptionsMenu" {
    Submenu "Root", "RootMenu"
}
OptionMenu "RootMenu" {
    Title "Root"
    IfGame(Doom2) {
        Option "Doom 2 only", "opt_doom2", "YesNo"
    } else {
        Option "Other games", "opt_doom1", "YesNo"
    }
    IfOption(Windows) {
        Option "Windows only", "opt_win", "YesNo"
    } else {
        Option "Unix only", "opt_unix", "YesNo"
    }
}
"#;
        let (doom2, _) = parse_mod_texts(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &ModMenuContext::for_game(GameFamily::Doom2),
        );
        let in_menu = |defs: &[ModOptionDef], cvar: &str| {
            defs.iter()
                .any(|def| def.cvar == cvar && def.group == "Root")
        };
        assert!(in_menu(&doom2, "opt_doom2"));
        assert!(!in_menu(&doom2, "opt_doom1"));
        assert_eq!(in_menu(&doom2, "opt_win"), cfg!(windows));
        assert_eq!(in_menu(&doom2, "opt_unix"), !cfg!(windows));

        let (doom1, _) = parse_mod_texts(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &ModMenuContext::for_game(GameFamily::Doom1),
        );
        assert!(in_menu(&doom1, "opt_doom1"));
        assert!(!in_menu(&doom1, "opt_doom2"));
    }

    #[test]
    fn discovers_command_and_reset_actions() {
        let cvarinfo = r#"
            user int pb_one = 1;
            user bool pb_two = false;
            user int pb_three = 0;
        "#;
        let menudef = r#"
OptionMenu "OptionsMenu" {
    Submenu "Project Brutality", "PB_Menu"
}
OptionMenu "PB_Menu" {
    Title "Project Brutality"
    Option "One", "pb_one", "YesNo"
    Option "Two", "pb_two", "YesNo"
    SafeCommand "$RESET", "ResetPB_Menu", "$RESET_PROMPT"
    Command "$PRESET", "pb_preset"
    Command "Map test", "map PBTEST"
}
"#;
        let language = r#"
RESET = "Reset this page";
RESET_PROMPT = "Reset every setting on this page?";
PRESET = "Full style";
"#;
        let (_, actions) = parse_mod_texts(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[language.to_string()],
            &ModMenuContext::default(),
        );
        assert_eq!(actions.len(), 3);
        let reset = &actions[0];
        assert_eq!(reset.label, "Reset this page");
        assert_eq!(reset.desc, "Reset every setting on this page?");
        assert_eq!(reset.command, "ResetPB_Menu");
        assert!(reset.safe);
        assert_eq!(reset.reset_cvars, vec!["pb_one", "pb_two"]);
        let preset = &actions[1];
        assert_eq!(preset.label, "Full style");
        assert_eq!(preset.command, "pb_preset");
        assert!(!preset.safe);
        assert!(preset.reset_cvars.is_empty());
        assert_eq!(actions[2].label, "Map test");
    }

    #[test]
    fn nested_else_if_chains_and_control_rows() {
        let cvarinfo = r#"
            user bool opt_doom2 = false;
            user bool opt_heretic = false;
            user bool opt_other = false;
        "#;
        let menudef = r#"
OptionMenu "OptionsMenu" {
    Submenu "Root", "RootMenu"
}
OptionMenu "RootMenu" {
    Title "Root"
    IfGame(Doom2) {
        Option "Doom 2 only", "opt_doom2", "YesNo"
    } else IfGame(Heretic) {
        Option "Heretic only", "opt_heretic", "YesNo"
    } else {
        Option "Other game", "opt_other", "YesNo"
        Control "Custom Fire", "+customfire"
        MapControl "Custom Zoom", "+customzoom"
    }
}
"#;
        let (doom2, _, keybinds_doom2) = parse_mod_texts_full(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &[],
            &ModMenuContext::for_game(GameFamily::Doom2),
        );
        let in_root = |defs: &[ModOptionDef], cvar: &str| {
            defs.iter()
                .any(|def| def.cvar == cvar && def.group == "Root")
        };
        assert!(in_root(&doom2, "opt_doom2"));
        assert!(!in_root(&doom2, "opt_heretic"));
        assert!(!in_root(&doom2, "opt_other"));
        assert!(keybinds_doom2.is_empty());

        let (heretic, _, _) = parse_mod_texts_full(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &[],
            &ModMenuContext::for_game(GameFamily::Heretic),
        );
        assert!(in_root(&heretic, "opt_heretic"));
        assert!(!in_root(&heretic, "opt_doom2"));

        let (other, _, keybinds) = parse_mod_texts_full(
            "Mod",
            &[cvarinfo.to_string()],
            &[menudef.to_string()],
            &[],
            &[],
            &ModMenuContext::for_game(GameFamily::Doom1),
        );
        assert!(in_root(&other, "opt_other"));
        let fire = keybinds
            .iter()
            .find(|action| action.command == "+customfire")
            .expect("Control action");
        assert_eq!(fire.label, "Custom Fire");
        assert!(!fire.automap);
        let zoom = keybinds
            .iter()
            .find(|action| action.command == "+customzoom")
            .expect("MapControl action");
        assert_eq!(zoom.label, "Custom Zoom");
        assert!(zoom.automap);
    }

    #[test]
    fn parses_dynamic_zscript_menu_items_and_controls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dynamic.wad");
        let cvarinfo =
            b"user bool dyn_toggle = false;\nuser int dyn_level = 2;\nuser int dyn_flags = 0;\n";
        let language =
            b"[enu default]\nDYN_RESET = \"Dynamic reset\";\nDYN_PROMPT = \"Really?\";\n";
        let zscript = br#"
class PB_DynamicMenu : OptionMenu {
    void BuildMenu() {
        mDesc.mItems.Push(new("OptionMenuItemOption").Init("Dynamic Toggle", "dyn_toggle", "YesNo"));
        mDesc.mItems.Push(new("OptionMenuItemSlider").Init("Dynamic Level", "dyn_level", 0, 10, 1, 0));
        mDesc.mItems.Push(new("OptionMenuItemFlagOption").Init("Dynamic Flag", "dyn_flags", "YesNo", 2));
        mDesc.mItems.Push(new("OptionMenuItemCommand").Init("Run Dynamic", "dyn_cmd"));
        mDesc.mItems.Push(new("OptionMenuItemSafeCommand").Init("$DYN_RESET", "dyn_reset", "$DYN_PROMPT"));
        mDesc.mItems.Push(new("OptionMenuItemControl").Init("Dyn Fire", "+dynfire"));
        mDesc.mItems.Push(new("OptionMenuItemMapControl").Init("Dyn Zoom", "+dynzoom"));
        // new("OptionMenuItemCommand").Init("Ignored", "ignored") is commented out
    }
}
"#;
        let lumps: [(&str, &[u8]); 3] = [
            ("CVARINFO", cvarinfo),
            ("LANGUAGE", language),
            ("ZSCRIPT", zscript),
        ];
        write_wad(&path, &lumps);
        let mods = vec![ModEntry {
            path,
            enabled: true,
            kind: ModKind::Wad,
            title: Some("Dynamic Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }];
        let (sources, keybinds) = discover_mod_configuration(&mods);
        assert_eq!(sources.len(), 1);
        let source = &sources[0];
        let toggle = source
            .options
            .iter()
            .find(|option| option.cvar == "dyn_toggle")
            .expect("dynamic toggle");
        assert_eq!(toggle.label, "Dynamic Toggle");
        assert_eq!(toggle.group, "Dynamic menu options");
        assert_eq!(toggle.choices[0], ("false".to_string(), "No".to_string()));
        let level = source
            .options
            .iter()
            .find(|option| option.cvar == "dyn_level")
            .expect("dynamic slider");
        assert_eq!((level.min, level.max, level.step), (0.0, 10.0, 1.0));
        let flag = source
            .options
            .iter()
            .find(|option| option.cvar == "dyn_flags" && option.flag_bit == Some(2))
            .expect("dynamic flag");
        assert_eq!(flag.label, "Dynamic Flag");
        let run = source
            .actions
            .iter()
            .find(|action| action.command == "dyn_cmd")
            .expect("dynamic command");
        assert_eq!(run.label, "Run Dynamic");
        assert!(!run.safe);
        let reset = source
            .actions
            .iter()
            .find(|action| action.command == "dyn_reset")
            .expect("dynamic safe command");
        assert_eq!(reset.label, "Dynamic reset");
        assert_eq!(reset.desc, "Really?");
        assert!(reset.safe);
        assert_eq!(keybinds.len(), 1);
        let fire = keybinds[0]
            .actions
            .iter()
            .find(|action| action.command == "+dynfire")
            .expect("dynamic control");
        assert_eq!(fire.label, "Dyn Fire");
        assert!(!fire.automap);
        let zoom = keybinds[0]
            .actions
            .iter()
            .find(|action| action.command == "+dynzoom")
            .expect("dynamic map control");
        assert_eq!(zoom.label, "Dyn Zoom");
        assert!(zoom.automap);
    }

    #[test]
    fn combined_scanners_match_separate_inspection_and_option_readers() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let cvarinfo = b"user bool combo_toggle = false;\n";
        let menudef = b"OptionMenu \"OptionsMenu\" { Submenu \"Combo\", \"ComboMenu\" }\n\
OptionMenu \"ComboMenu\" { Title \"Combo\"; Option \"Combo Toggle\", \"combo_toggle\", \"YesNo\"; }\n";
        let language = b"[enu default]\nCOMBO_TOGGLE = \"Combo Toggle\";\n";
        let keyconf = b"addmenukey \"Combo Key\" +combokey\ndefaultbind K +combokey\n";

        // WAD
        let wad_path = dir.path().join("combo.wad");
        write_wad(
            &wad_path,
            &[
                ("CVARINFO", cvarinfo),
                ("MENUDEF", menudef),
                ("LANGUAGE", language),
                ("KEYCONF", keyconf),
                ("MAP01", b""),
            ],
        );
        // PK3/ZIP
        let zip_path = dir.path().join("combo.pk3");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, bytes) in [
                ("CVARINFO", &cvarinfo[..]),
                ("MENUDEF", &menudef[..]),
                ("LANGUAGE", &language[..]),
                ("KEYCONF", &keyconf[..]),
                ("maps/map01/things", &b"x"[..]),
            ] {
                writer.start_file(name, options).unwrap();
                use std::io::Write;
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        // PK7
        let pk7_src = dir.path().join("pk7src");
        fs::create_dir_all(&pk7_src).unwrap();
        fs::write(pk7_src.join("CVARINFO"), cvarinfo).unwrap();
        fs::write(pk7_src.join("MENUDEF"), menudef).unwrap();
        fs::write(pk7_src.join("LANGUAGE"), language).unwrap();
        fs::write(pk7_src.join("KEYCONF"), keyconf).unwrap();
        fs::write(pk7_src.join("map01.wad"), b"not a real map but named").unwrap();
        let pk7_path = dir.path().join("combo.pk7");
        sevenz_rust2::compress_to_path(&pk7_src, &pk7_path).unwrap();

        for (path, kind) in [
            (wad_path, ModKind::Wad),
            (zip_path, ModKind::Archive),
            (pk7_path, ModKind::Pk7),
        ] {
            let entry = ModEntry {
                path: path.clone(),
                enabled: true,
                kind,
                title: Some(format!("Combined {kind:?}")),
                sha256: None,
                size: 0,
                file_mtime: None,
                file_ctime: None,
                note: String::new(),
                maps: Vec::new(),
                map_family: Default::default(),
                map_only: false,
                map_scan_version: 1,
                playlist_managed: false,
            };
            let context = ModMenuContext::default();
            let combined = scan_mod_configuration(&entry, &context, true, true);
            let separate_info = crate::wad::inspect_mod(&path);
            let info = combined.info.expect("combined info");
            assert_eq!(info.kind, separate_info.kind);
            assert_eq!(info.maps, separate_info.maps);
            assert_eq!(info.lumps, separate_info.lumps);
            assert_eq!(info.actors, separate_info.actors);
            assert_eq!(info.error, separate_info.error);
            assert!(info.maps.iter().any(|map| map == "MAP01"));

            let (expected_options, expected_keybinds) =
                discover_mod_configuration(std::slice::from_ref(&entry));
            assert!(
                combined
                    .options
                    .iter()
                    .any(|option| option.cvar == "combo_toggle")
            );
            assert!(
                combined
                    .keybinds
                    .iter()
                    .any(|action| action.command == "+combokey")
            );
            assert_eq!(expected_options.len(), 1);
            assert_eq!(expected_keybinds.len(), 1);
            assert_eq!(expected_options[0].options.len(), combined.options.len());
            assert_eq!(expected_keybinds[0].actions.len(), combined.keybinds.len());

            let texts_only = scan_mod_configuration(&entry, &context, false, true);
            assert!(texts_only.info.is_none());
            assert_eq!(texts_only.options.len(), combined.options.len());
            let info_only = scan_mod_configuration(&entry, &context, true, false);
            assert!(info_only.info.as_ref().is_some());
            assert!(info_only.options.is_empty());
        }
    }

    fn write_wad(path: &Path, lumps: &[(&str, &[u8])]) {
        let mut data = Vec::new();
        data.extend_from_slice(b"PWAD");
        data.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
        let dir_offset = 12 + lumps.iter().map(|(_, b)| b.len()).sum::<usize>();
        data.extend_from_slice(&(dir_offset as i32).to_le_bytes());
        let mut entries = Vec::new();
        for (name, bytes) in lumps {
            let offset = data.len() as i32;
            data.extend_from_slice(bytes);
            entries.push((offset, bytes.len() as i32, *name));
        }
        for (offset, size, name) in entries {
            data.extend_from_slice(&offset.to_le_bytes());
            data.extend_from_slice(&size.to_le_bytes());
            let mut lump_name = [0u8; 8];
            for (slot, byte) in lump_name.iter_mut().zip(name.bytes()) {
                *slot = byte;
            }
            data.extend_from_slice(&lump_name);
        }
        std::fs::write(path, data).unwrap();
    }
    #[test]
    fn mod_config_cache_roundtrips_and_rejects_stale_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached.ipk3");
        let stamp = FileStamp {
            len: 123,
            modified: Some(10),
            changed: Some(11),
        };
        let options = vec![ModOptionDef {
            cvar: "cached_toggle".into(),
            label: "Cached toggle".into(),
            desc: "From cache".into(),
            group: "Cached menu".into(),
            kind: OptionKind::Enum,
            choices: vec![("false".into(), "No".into()), ("true".into(), "Yes".into())],
            min: 0.0,
            max: 1.0,
            step: 1.0,
            decimals: 0,
            default: "false".into(),
            flag_bit: None,
        }];
        store_cached_mod_config(
            dir.path(),
            &path,
            stamp,
            GameFamily::Doom2,
            &options,
            &[],
            &[],
        );
        let loaded =
            load_cached_mod_config(dir.path(), &path, stamp, GameFamily::Doom2).expect("cache hit");
        assert_eq!(loaded.0.len(), 1);
        assert_eq!(loaded.0[0].cvar, "cached_toggle");
        assert!(loaded.1.is_empty() && loaded.2.is_empty());
        let stale = FileStamp {
            modified: Some(12),
            ..stamp
        };
        assert!(load_cached_mod_config(dir.path(), &path, stale, GameFamily::Doom2).is_none());
        assert!(load_cached_mod_config(dir.path(), &path, stamp, GameFamily::Doom1).is_none());
    }
}
