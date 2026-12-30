//! Native Rust playlist campaigns inspired by WadSmoosh's map-slot wrapping.
//!
//! UZDoom has one global map namespace per session, so two files that both
//! define `MAP01` cannot coexist normally. For an active Map Library playlist
//! we generate a small temporary PK3 that contains each requested map renamed
//! to a unique virtual map name plus generated `ZMAPINFO` entries linking the
//! virtual maps in playlist order. Original files stay loaded for their
//! textures, flats, sprites, music and mod resources; the wrapper is loaded
//! last and gives UZDoom a continuous, ordered campaign in one session.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::model::{AppState, GameFamily, Iwad, ModKind, Profile};
use crate::paths::AppPaths;
use crate::util::{self, ensure_dir, file_stamp};

/// Format version of generated playlist campaign archives.
pub const CAMPAIGN_VERSION: u32 = 1;
const VIRTUAL_MAP_PREFIX: &str = "WLP";
const MAX_WAD_LUMPS: usize = 1_000_000;
const MAX_MAP_WAD_BYTES: usize = 512 * 1024 * 1024;
const MAX_META_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_META_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_ARCHIVE_CANDIDATES: usize = 64;
const MAX_PK7_CANDIDATES: usize = 8;

/// Result of preparing a continuous playlist campaign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistCampaign {
    /// Generated PK3 loaded last by UZDoom.
    pub archive_path: PathBuf,
    /// Virtual first map (`WLP00001`) passed to the engine's `+map`.
    pub start_map: String,
    /// Number of playlist entries represented in the wrapper.
    pub map_count: usize,
}

/// Prepare (or reuse a cached) generated campaign wrapper for the profile's
/// active map playlist. Returns `None` when the profile isn't using a playlist.
pub fn prepare_playlist_campaign(
    state: &AppState,
    profile: &Profile,
    paths: &AppPaths,
    iwad: &Iwad,
) -> Result<Option<PlaylistCampaign>> {
    let Some(playlist_id) = profile.launch.map_playlist_id.as_deref() else {
        return Ok(None);
    };
    let playlist = state
        .map_playlists
        .iter()
        .find(|playlist| playlist.id == playlist_id)
        .with_context(|| "The selected map playlist no longer exists.")?;
    if playlist.entries.is_empty() {
        bail!("The selected map playlist has no maps yet.");
    }
    if playlist.entries.len() > 99_999 {
        bail!("This playlist has too many maps for a campaign wrapper.");
    }
    for entry in &playlist.entries {
        if !entry.path.is_file() {
            bail!(
                "Map file for playlist entry {} is missing: {}",
                entry.map,
                entry.path.display()
            );
        }
        if !util::valid_map_name(&entry.map) {
            bail!("Playlist map name '{}' isn't valid.", entry.map);
        }
    }

    let fingerprint = campaign_fingerprint(playlist, iwad);
    let cache_dir = paths.cache_dir.join("playlists");
    let key_name = cache_stem(&playlist.id);
    let archive_path = cache_dir.join(format!("{key_name}.pk3"));
    let key_path = cache_dir.join(format!("{key_name}.key"));
    let start_map = virtual_map_name(0);
    if archive_path.is_file()
        && fs::read_to_string(&key_path)
            .ok()
            .is_some_and(|value| value.trim() == fingerprint)
    {
        return Ok(Some(PlaylistCampaign {
            archive_path,
            start_map,
            map_count: playlist.entries.len(),
        }));
    }

    ensure_dir(&cache_dir)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = cache_dir.join(format!(
        ".{key_name}.tmp-{}-{nonce}.pk3",
        std::process::id()
    ));
    let result = (|| -> Result<()> {
        let virtual_names: Vec<String> =
            (0..playlist.entries.len()).map(virtual_map_name).collect();
        let mut metas = Vec::with_capacity(playlist.entries.len());
        for entry in &playlist.entries {
            metas.push(read_map_metadata(&entry.path, &entry.map));
        }

        let file = File::create(&temp_path)
            .with_context(|| format!("Couldn't create {}", temp_path.display()))?;
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (entry, virtual_name) in playlist.entries.iter().zip(&virtual_names) {
            let map_wad =
                extract_map_wad(&entry.path, &entry.map, virtual_name).with_context(|| {
                    format!(
                        "Couldn't prepare playlist map {} from {}",
                        entry.map,
                        entry.path.display()
                    )
                })?;
            zip.start_file(format!("maps/{virtual_name}.wad"), options)?;
            zip.write_all(&map_wad)?;
        }
        let zmapinfo = build_zmapinfo(playlist, &virtual_names, &metas, iwad.game);
        zip.start_file("ZMAPINFO", options)?;
        zip.write_all(zmapinfo.as_bytes())?;
        let file = zip.finish()?;
        file.sync_all().ok();
        drop(file);
        replace_file(&temp_path, &archive_path)?;
        util::atomic_write(&key_path, format!("{fingerprint}\n").as_bytes())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result?;
    Ok(Some(PlaylistCampaign {
        archive_path,
        start_map,
        map_count: playlist.entries.len(),
    }))
}

/// Remove any cached campaign wrapper for a deleted playlist.
pub fn remove_cached_playlist_campaign(paths: &AppPaths, playlist_id: &str) {
    let cache_dir = paths.cache_dir.join("playlists");
    let key_name = cache_stem(playlist_id);
    let _ = fs::remove_file(cache_dir.join(format!("{key_name}.pk3")));
    let _ = fs::remove_file(cache_dir.join(format!("{key_name}.key")));
}

fn cache_stem(playlist_id: &str) -> String {
    if util::valid_id(playlist_id) {
        playlist_id.to_string()
    } else {
        hex::encode(Sha256::digest(playlist_id.as_bytes()))
    }
}

fn virtual_map_name(index: usize) -> String {
    format!("{VIRTUAL_MAP_PREFIX}{:05}", index + 1)
}

fn campaign_fingerprint(playlist: &crate::model::MapPlaylist, iwad: &Iwad) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CAMPAIGN_VERSION.to_le_bytes());
    hasher.update(playlist.id.as_bytes());
    hasher.update([0]);
    hasher.update(playlist.name.as_bytes());
    hasher.update([0]);
    hasher.update(format!("{:?}", iwad.game).as_bytes());
    hasher.update([0]);
    hasher.update((playlist.entries.len() as u64).to_le_bytes());
    for entry in &playlist.entries {
        hasher.update(entry.path.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(entry.map.as_bytes());
        hasher.update([0]);
        if let Some(stamp) = file_stamp(&entry.path) {
            hasher.update(stamp.len.to_le_bytes());
            hasher.update(stamp.modified.unwrap_or(0).to_le_bytes());
            hasher.update(stamp.changed.unwrap_or(0).to_le_bytes());
        } else {
            hasher.update([0u8; 24]);
        }
    }
    hex::encode(hasher.finalize())
}

fn replace_file(temp: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    if dest.exists() {
        fs::remove_file(dest).with_context(|| format!("Couldn't replace {}", dest.display()))?;
    }
    fs::rename(temp, dest)
        .with_context(|| format!("Couldn't move campaign archive to {}", dest.display()))
}

#[derive(Debug, Clone)]
struct RawLump {
    name: String,
    offset: usize,
    size: usize,
}

fn parse_wad_directory_bytes(bytes: &[u8], source: &Path) -> Result<Vec<RawLump>> {
    if bytes.len() < 12 {
        bail!("{} is too short to be a WAD", source.display());
    }
    if &bytes[0..4] != b"PWAD" && &bytes[0..4] != b"IWAD" {
        bail!("{} is not a WAD file", source.display());
    }
    let count = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if count < 0 || count as usize > MAX_WAD_LUMPS {
        bail!("{} has an invalid WAD lump count", source.display());
    }
    if dir_offset < 12 {
        bail!("{} has an invalid WAD directory offset", source.display());
    }
    let count = count as usize;
    let dir_start = dir_offset as usize;
    let dir_len = count
        .checked_mul(16)
        .context("WAD directory size overflow")?;
    if dir_start
        .checked_add(dir_len)
        .is_none_or(|end| end > bytes.len())
    {
        bail!("{} has a truncated WAD directory", source.display());
    }
    let mut lumps = Vec::with_capacity(count);
    for index in 0..count {
        let base = dir_start + index * 16;
        let offset = i32::from_le_bytes(bytes[base..base + 4].try_into().unwrap());
        let size = i32::from_le_bytes(bytes[base + 4..base + 8].try_into().unwrap());
        if offset < 0 || size < 0 {
            bail!("{} has an invalid WAD lump", source.display());
        }
        let offset = offset as usize;
        let size = size as usize;
        if offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
            bail!(
                "{} has a WAD lump outside the file bounds",
                source.display()
            );
        }
        let name = String::from_utf8_lossy(&bytes[base + 8..base + 16])
            .trim_end_matches('\0')
            .to_ascii_uppercase();
        lumps.push(RawLump { name, offset, size });
    }
    Ok(lumps)
}

fn read_wad_file_lumps(file: &mut File, source: &Path) -> Result<Vec<RawLump>> {
    let file_len = file.metadata()?.len();
    if file_len < 12 {
        bail!("{} is too short to be a WAD", source.display());
    }
    let mut header = [0u8; 12];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    if &header[0..4] != b"PWAD" && &header[0..4] != b"IWAD" {
        bail!("{} is not a WAD file", source.display());
    }
    let count = i32::from_le_bytes(header[4..8].try_into().unwrap());
    let dir_offset = i32::from_le_bytes(header[8..12].try_into().unwrap());
    if count < 0 || count as usize > MAX_WAD_LUMPS || dir_offset < 12 {
        bail!("{} has an invalid WAD directory", source.display());
    }
    let count = count as usize;
    let dir_start = dir_offset as u64;
    let dir_len = (count as u64)
        .checked_mul(16)
        .context("WAD directory size overflow")?;
    if dir_start
        .checked_add(dir_len)
        .is_none_or(|end| end > file_len)
    {
        bail!("{} has a truncated WAD directory", source.display());
    }
    file.seek(SeekFrom::Start(dir_start))?;
    let mut lumps = Vec::with_capacity(count);
    for _ in 0..count {
        let mut entry = [0u8; 16];
        file.read_exact(&mut entry)?;
        let offset = i32::from_le_bytes(entry[0..4].try_into().unwrap());
        let size = i32::from_le_bytes(entry[4..8].try_into().unwrap());
        if offset < 0 || size < 0 {
            bail!("{} has an invalid WAD lump", source.display());
        }
        let offset = offset as u64;
        let size = size as usize;
        if offset
            .checked_add(size as u64)
            .is_none_or(|end| end > file_len)
        {
            bail!(
                "{} has a WAD lump outside the file bounds",
                source.display()
            );
        }
        let name = String::from_utf8_lossy(&entry[8..16])
            .trim_end_matches('\0')
            .to_ascii_uppercase();
        lumps.push(RawLump {
            name,
            offset: offset as usize,
            size,
        });
    }
    Ok(lumps)
}

fn is_map_lump_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "THINGS"
            | "LINEDEFS"
            | "SIDEDEFS"
            | "VERTEXES"
            | "SEGS"
            | "SSECTORS"
            | "NODES"
            | "SECTORS"
            | "REJECT"
            | "BLOCKMAP"
            | "BEHAVIOR"
            | "LEAFS"
            | "TEXTMAP"
            | "ENDMAP"
            | "ZNODES"
            | "ZGL1"
            | "ZGL2"
            | "ZGL3"
            | "GL_VERT"
            | "GL_SEGS"
            | "GL_SSECT"
            | "GL_NODES"
            | "GL_PVS"
            | "LIGHTMAP"
            | "DIALOGUE"
            | "ACS"
            | "SCRIPTS"
    )
}

fn map_lump_range(dir: &[RawLump], map: &str, source: &Path) -> Result<(usize, usize)> {
    let map_upper = map.to_ascii_uppercase();
    let start = dir
        .iter()
        .position(|lump| lump.name.eq_ignore_ascii_case(&map_upper))
        .with_context(|| {
            format!(
                "Map {} was not found inside {}",
                map_upper,
                source.display()
            )
        })?;
    let mut end = start + 1;
    while end < dir.len() && end - start <= 4096 {
        let name = dir[end].name.as_str();
        if !is_map_lump_name(name) {
            break;
        }
        let is_endmap = name.eq_ignore_ascii_case("ENDMAP");
        end += 1;
        if is_endmap {
            break;
        }
    }
    if end == start + 1 {
        bail!(
            "Map {} in {} has no map lumps to copy",
            map_upper,
            source.display()
        );
    }
    Ok((start, end))
}

fn build_map_wad(
    lumps: &[RawLump],
    virtual_name: &str,
    read_lump: &mut dyn FnMut(&RawLump) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let mut total = 12usize
        .checked_add(lumps.len().saturating_mul(16))
        .context("Map WAD size overflow")?;
    for lump in lumps {
        total = total
            .checked_add(lump.size)
            .context("Map WAD size overflow")?;
        if total > MAX_MAP_WAD_BYTES {
            bail!("Map is larger than the playlist campaign size limit.");
        }
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"PWAD");
    out.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    let mut directory = Vec::with_capacity(lumps.len() * 16);
    for (index, lump) in lumps.iter().enumerate() {
        let data = read_lump(lump)?;
        let offset = out.len();
        if offset > i32::MAX as usize || data.len() > i32::MAX as usize {
            bail!("Map is too large for the WAD format.");
        }
        out.extend_from_slice(&data);
        let name = if index == 0 {
            virtual_name
        } else {
            lump.name.as_str()
        };
        let mut padded = [0u8; 8];
        let bytes = name.as_bytes();
        padded[..bytes.len().min(8)].copy_from_slice(&bytes[..bytes.len().min(8)]);
        directory.extend_from_slice(&(offset as i32).to_le_bytes());
        directory.extend_from_slice(&(data.len() as i32).to_le_bytes());
        directory.extend_from_slice(&padded);
    }
    let dir_offset = out.len();
    if dir_offset > i32::MAX as usize {
        bail!("Map is too large for the WAD format.");
    }
    out[8..12].copy_from_slice(&(dir_offset as i32).to_le_bytes());
    out.extend_from_slice(&directory);
    Ok(out)
}

fn extract_map_from_wad_bytes(
    bytes: &[u8],
    map: &str,
    virtual_name: &str,
    source: &Path,
) -> Result<Vec<u8>> {
    let dir = parse_wad_directory_bytes(bytes, source)?;
    let (start, end) = map_lump_range(&dir, map, source)?;
    let selected = dir[start..end].to_vec();
    let mut read_lump = |lump: &RawLump| -> Result<Vec<u8>> {
        Ok(bytes[lump.offset..lump.offset + lump.size].to_vec())
    };
    build_map_wad(&selected, virtual_name, &mut read_lump)
}

fn extract_map_from_wad_file(source: &Path, map: &str, virtual_name: &str) -> Result<Vec<u8>> {
    let mut file = File::open(source)
        .with_context(|| format!("Couldn't open map WAD {}", source.display()))?;
    let dir = read_wad_file_lumps(&mut file, source)?;
    let (start, end) = map_lump_range(&dir, map, source)?;
    let selected = dir[start..end].to_vec();
    let mut read_lump = |lump: &RawLump| -> Result<Vec<u8>> {
        let mut data = vec![0u8; lump.size];
        file.seek(SeekFrom::Start(lump.offset as u64))?;
        file.read_exact(&mut data)?;
        Ok(data)
    };
    build_map_wad(&selected, virtual_name, &mut read_lump)
}

fn entry_map_score(lower: &str, map_lower: &str) -> u32 {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    let stem = base.strip_suffix(".wad").unwrap_or(base);
    if stem == map_lower {
        return 0;
    }
    if lower
        .split('/')
        .any(|part| part == map_lower || part == format!("{map_lower}.wad"))
    {
        return 1;
    }
    2
}

fn extract_map_from_zip(source: &Path, map: &str, virtual_name: &str) -> Result<Vec<u8>> {
    let file = File::open(source)
        .with_context(|| format!("Couldn't open map archive {}", source.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("Not a readable zip archive: {}", source.display()))?;
    if archive.len() > crate::wad::MAX_ZIP_ENTRIES {
        bail!("{} contains too many archive entries", source.display());
    }
    let map_lower = map.to_ascii_lowercase();
    let mut candidates: Vec<(u32, usize, String, u64)> = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".wad") || entry.size() < 12 {
            continue;
        }
        if entry.size() > MAX_MAP_WAD_BYTES as u64 {
            continue;
        }
        let score = entry_map_score(&lower, &map_lower);
        candidates.push((score, index, name, entry.size()));
    }
    candidates.sort_by_key(|(score, index, ..)| (*score, *index));
    candidates.truncate(MAX_ARCHIVE_CANDIDATES);
    let mut errors = Vec::new();
    for (_, index, name, size) in candidates {
        let mut entry = archive.by_index(index)?;
        let mut bytes = Vec::with_capacity(size.min(MAX_MAP_WAD_BYTES as u64) as usize);
        entry
            .by_ref()
            .take(MAX_MAP_WAD_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_MAP_WAD_BYTES {
            errors.push(format!("{name}: map is too large"));
            continue;
        }
        match extract_map_from_wad_bytes(&bytes, map, virtual_name, source) {
            Ok(wad) => return Ok(wad),
            Err(err) => errors.push(format!("{name}: {err:#}")),
        }
    }
    let detail = if errors.is_empty() {
        "no embedded map WAD entries were found".to_string()
    } else {
        format!(
            "tried {} embedded WAD entr{}; loose map directories in PK3/ZIP files aren't supported for playlist campaigns yet",
            errors.len(),
            if errors.len() == 1 { "y" } else { "ies" }
        )
    };
    bail!(
        "Couldn't find map {} inside {} ({detail}).",
        map,
        source.display()
    )
}

fn extract_map_from_pk7(source: &Path, map: &str, virtual_name: &str) -> Result<Vec<u8>> {
    let map_lower = map.to_ascii_lowercase();
    let candidates = crate::wad::read_pk7_entries_matching(
        source,
        MAX_MAP_WAD_BYTES,
        MAX_PK7_CANDIDATES,
        |lower| {
            if !lower.ends_with(".wad") {
                return None;
            }
            Some(entry_map_score(lower, &map_lower))
        },
    )?;
    for (name, bytes) in candidates {
        match extract_map_from_wad_bytes(&bytes, map, virtual_name, source) {
            Ok(wad) => return Ok(wad),
            Err(err) => {
                log::debug!("Skipping PK7 entry {name} for {map}: {err:#}");
            }
        }
    }
    bail!(
        "Couldn't find map {} as an embedded map WAD inside PK7 archive {}.",
        map,
        source.display()
    )
}

fn extract_map_wad(source: &Path, map: &str, virtual_name: &str) -> Result<Vec<u8>> {
    match ModKind::from_path(source) {
        ModKind::Wad => extract_map_from_wad_file(source, map, virtual_name),
        ModKind::Archive => extract_map_from_zip(source, map, virtual_name),
        ModKind::Pk7 => extract_map_from_pk7(source, map, virtual_name),
        ModKind::Dehacked | ModKind::Other => {
            bail!("{} isn't a WAD, PK3/ZIP or PK7 map file.", source.display())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MapTitle {
    Literal(String),
    Lookup(String),
}

#[derive(Debug, Clone, Default)]
struct SourceMapMeta {
    title: Option<MapTitle>,
    music: Option<String>,
    sky: Option<String>,
    par: Option<u32>,
    author: Option<String>,
    flags: Vec<String>,
}

fn is_mapinfo_entry(lower: &str) -> bool {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    matches!(
        base,
        "mapinfo" | "mapinfo.txt" | "zmapinfo" | "zmapinfo.txt" | "umapinfo" | "umapinfo.txt"
    ) || (lower.starts_with("mapinfo/") && (lower.ends_with(".txt") || lower.ends_with(".lmp")))
}

fn read_map_metadata(source: &Path, map: &str) -> SourceMapMeta {
    let mut meta = SourceMapMeta::default();
    match ModKind::from_path(source) {
        ModKind::Wad => {
            for lump in ["MAPINFO", "ZMAPINFO", "UMAPINFO"] {
                if let Ok(Some(bytes)) =
                    crate::wad::read_lump_limited(source, lump, MAX_META_TEXT_BYTES)
                {
                    parse_mapinfo_text(&String::from_utf8_lossy(&bytes), map, &mut meta);
                }
            }
        }
        ModKind::Archive => {
            let mut total = 0usize;
            if let Ok(file) = File::open(source)
                && let Ok(mut archive) = ZipArchive::new(file)
            {
                for index in 0..archive.len().min(16_384) {
                    let Ok(entry) = archive.by_index(index) else {
                        break;
                    };
                    if entry.is_dir() {
                        continue;
                    }
                    let name = entry.name().unwrap_or_default().replace('\\', "/");
                    let lower = name.to_ascii_lowercase();
                    if !is_mapinfo_entry(&lower)
                        || entry.size() > MAX_META_TEXT_BYTES as u64
                        || total > MAX_META_TOTAL_BYTES
                    {
                        continue;
                    }
                    let mut bytes = Vec::new();
                    if entry
                        .take(MAX_META_TEXT_BYTES as u64)
                        .read_to_end(&mut bytes)
                        .is_ok()
                    {
                        total += bytes.len();
                        parse_mapinfo_text(&String::from_utf8_lossy(&bytes), map, &mut meta);
                    }
                }
            }
        }
        ModKind::Pk7 => {
            if let Ok(entries) =
                crate::wad::read_pk7_entries_matching(source, MAX_META_TEXT_BYTES, 16, |lower| {
                    is_mapinfo_entry(lower).then_some(0)
                })
            {
                let mut total = 0usize;
                for (_, bytes) in entries {
                    if total > MAX_META_TOTAL_BYTES {
                        break;
                    }
                    total += bytes.len();
                    parse_mapinfo_text(&String::from_utf8_lossy(&bytes), map, &mut meta);
                }
            }
        }
        ModKind::Dehacked | ModKind::Other => {}
    }
    meta
}

fn strip_mapinfo_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_string = false;
    let mut escape = false;
    let mut chars = line.chars().peekable();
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
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            break;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

fn map_header_rest(line: &str) -> Option<&str> {
    if line.len() < 4 || !line[..3].eq_ignore_ascii_case("map") {
        return None;
    }
    let rest = &line[3..];
    rest.chars().next().filter(|ch| ch.is_ascii_whitespace())?;
    Some(rest.trim_start())
}

fn take_token(input: &str) -> (String, &str) {
    let input = input.trim_start();
    if let Some(rest) = input.strip_prefix('"') {
        let mut value = String::new();
        let mut escape = false;
        let mut used = 1;
        for ch in rest.chars() {
            used += ch.len_utf8();
            if escape {
                value.push(ch);
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                break;
            } else {
                value.push(ch);
            }
        }
        let tail = input.get(used..).unwrap_or("");
        return (value, tail);
    }
    let split = input
        .find(char::is_whitespace)
        .or_else(|| input.find('{'))
        .unwrap_or(input.len());
    (input[..split].to_string(), &input[split..])
}

fn parse_mapinfo_text(text: &str, target: &str, meta: &mut SourceMapMeta) {
    let target = target.to_ascii_uppercase();
    let mut current_match = false;
    let mut depth = 0i32;
    for raw in text.lines() {
        let line = strip_mapinfo_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = map_header_rest(&line) {
            let (name, tail) = take_token(rest);
            current_match = name.trim_matches('"').eq_ignore_ascii_case(&target);
            depth = if tail.contains('{') { 1 } else { 0 };
            if current_match {
                parse_map_header_title(tail.trim(), meta);
            }
            continue;
        }
        let opens = line.matches('{').count() as i32;
        let closes = line.matches('}').count() as i32;
        if current_match && depth > 0 {
            let content = line
                .trim_end_matches('}')
                .trim()
                .trim_end_matches(';')
                .trim();
            if !content.is_empty() {
                parse_map_property(content, meta);
            }
        }
        depth += opens - closes;
        if depth <= 0 {
            depth = 0;
            if closes > 0 {
                current_match = false;
            }
        } else if !current_match && opens > 0 && line.starts_with('{') {
            // Keep brace counting for unrelated blocks.
        }
    }
}

fn parse_map_header_title(tail: &str, meta: &mut SourceMapMeta) {
    let tail = tail.trim().trim_end_matches('{').trim();
    if tail.is_empty() {
        return;
    }
    if let Some(rest) = tail.strip_prefix("lookup")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        let (key, _) = take_token(rest);
        if !key.is_empty() {
            meta.title = Some(MapTitle::Lookup(key));
        }
        return;
    }
    let (token, _) = take_token(tail);
    if let Some(key) = token.strip_prefix('$') {
        if !key.is_empty() {
            meta.title = Some(MapTitle::Lookup(key.to_string()));
        }
    } else if !token.is_empty() {
        meta.title = Some(MapTitle::Literal(token));
    }
}

fn parse_map_property(line: &str, meta: &mut SourceMapMeta) {
    if let Some((key, value)) = line.split_once('=') {
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "levelname" => {
                let (token, _) = take_token(value);
                if let Some(lookup) = token.strip_prefix('$') {
                    if !lookup.is_empty() {
                        meta.title = Some(MapTitle::Lookup(lookup.to_string()));
                    }
                } else if !token.is_empty() {
                    meta.title = Some(MapTitle::Literal(token));
                }
            }
            "music" => {
                let (token, _) = take_token(value);
                if !token.is_empty() {
                    meta.music = Some(token);
                }
            }
            "skytexture" | "sky1" => {
                let (token, _) = take_token(value);
                if !token.is_empty() {
                    meta.sky = Some(token);
                }
            }
            "partime" | "par" => {
                let token = value
                    .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';')
                    .next()
                    .unwrap_or("");
                if let Ok(number) = token.parse::<f32>() {
                    meta.par = Some(number.max(0.0).round() as u32);
                }
            }
            "author" => {
                let (token, _) = take_token(value);
                if !token.is_empty() {
                    meta.author = Some(token);
                }
            }
            _ => {}
        }
        return;
    }
    for token in line.split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';') {
        let flag = token.trim().to_ascii_lowercase();
        if is_copyable_map_flag(&flag) && !meta.flags.iter().any(|existing| existing == &flag) {
            meta.flags.push(flag);
        }
    }
}

fn is_copyable_map_flag(flag: &str) -> bool {
    matches!(
        flag,
        "map07special"
            | "baronspecial"
            | "cyberdemonspecial"
            | "spidermastermindspecial"
            | "minotaurspecial"
            | "dsparilspecial"
            | "ironlichspecial"
            | "e1m8special"
            | "e2m8special"
            | "e3m8special"
            | "e4m8special"
            | "e4m6special"
            | "allowmonstertelefrags"
            | "noallies"
            | "allowfreelook"
            | "nofreelook"
            | "allowjump"
            | "nojump"
            | "fallingdamage"
            | "nofallingdamage"
            | "autosequences"
            | "noautosequences"
            | "activateowndeathspecials"
            | "killeractivatesdeathspecials"
            | "missilesactivateimpactlines"
            | "missileshootersactivateimpactlines"
            | "allowcrouch"
            | "nocrouch"
            | "resetinventory"
            | "resethealth"
            | "noinfighting"
            | "normalinfighting"
            | "totalinfighting"
            | "infiniteflightpowerup"
            | "noinfiniteflightpowerup"
            | "clipmidtextures"
            | "wrapmidtextures"
            | "forceworldpanning"
            | "propermonsterfallingdamage"
            | "monsterfallingdamage"
            | "nomonsterfallingdamage"
    )
}

fn sanitize_mapinfo_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn quote_mapinfo(text: &str) -> String {
    let clean = sanitize_mapinfo_text(text, 160);
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('"');
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn ending_sequence(game: GameFamily) -> &'static str {
    match game {
        GameFamily::Doom1 | GameFamily::Heretic => "EndGame4",
        GameFamily::Strife => "EndGameS",
        GameFamily::Doom2 | GameFamily::Chex | GameFamily::Hexen | GameFamily::Unknown => {
            "EndGameC"
        }
    }
}

fn fallback_sky(game: GameFamily) -> Option<&'static str> {
    match game {
        GameFamily::Doom1
        | GameFamily::Doom2
        | GameFamily::Heretic
        | GameFamily::Hexen
        | GameFamily::Chex => Some("SKY1"),
        GameFamily::Strife | GameFamily::Unknown => None,
    }
}

fn fallback_music(game: GameFamily, map: &str) -> Option<String> {
    let map = map.to_ascii_uppercase();
    match game {
        GameFamily::Doom2 => {
            let index = map
                .strip_prefix("MAP")
                .and_then(|rest| rest.parse::<usize>().ok())?;
            const MUSIC: [&str; 32] = [
                "D_RUNNIN", "D_STALKS", "D_COUNTD", "D_BETWEE", "D_DOOM", "D_THE_DA", "D_SHAWN",
                "D_DDTBLU", "D_IN_CIT", "D_DEAD", "D_STLKS2", "D_THEDA2", "D_DOOM2", "D_DDTBL2",
                "D_RUNNI2", "D_DEAD2", "D_STLKS3", "D_ROMERO", "D_SHAWN2", "D_MESSAG", "D_COUNT2",
                "D_DDTBL3", "D_AMPIE", "D_THEDA3", "D_ADRIAN", "D_MESSG2", "D_ROMER2", "D_TENSE",
                "D_SHAWN3", "D_OPENIN", "D_EVIL", "D_ULTIMA",
            ];
            let index = index.max(1).saturating_sub(1);
            Some(MUSIC.get(index).copied().unwrap_or("D_RUNNIN").to_string())
        }
        GameFamily::Doom1 => Some("D_E1M1".to_string()),
        GameFamily::Heretic => Some("MUS_E1M1".to_string()),
        _ => None,
    }
}

fn legacy_slot_flags(map: &str) -> Vec<&'static str> {
    match map.to_ascii_uppercase().as_str() {
        "MAP07" => vec!["map07special"],
        "E1M8" => vec!["e1m8special"],
        "E2M8" => vec!["e2m8special"],
        "E3M8" => vec!["e3m8special"],
        "E4M8" => vec!["e4m8special"],
        "E4M6" => vec!["e4m6special"],
        _ => Vec::new(),
    }
}

fn build_zmapinfo(
    playlist: &crate::model::MapPlaylist,
    virtual_names: &[String],
    metas: &[SourceMapMeta],
    game: GameFamily,
) -> String {
    let mut out = String::new();
    out.push_str("// Generated by WADlock playlist campaigns.\n");
    out.push_str(
        "// Map-slot wrapping is a native Rust implementation inspired by WadSmoosh (MIT).\n",
    );
    out.push_str(&format!(
        "// Playlist: {}\n\n",
        sanitize_mapinfo_text(&playlist.name, 80)
    ));
    let ending = ending_sequence(game);
    let label = {
        let name = sanitize_mapinfo_text(&playlist.name, 48);
        if name.is_empty() {
            "Playlist".to_string()
        } else {
            name
        }
    };
    for (index, entry) in playlist.entries.iter().enumerate() {
        let virtual_name = &virtual_names[index];
        let meta = metas.get(index).cloned().unwrap_or_default();
        let title = meta
            .title
            .clone()
            .unwrap_or_else(|| MapTitle::Literal(sanitize_mapinfo_text(&entry.map, 48)));
        match title {
            MapTitle::Literal(text) => {
                let _ = writeln!(out, "map {virtual_name} {}", quote_mapinfo(&text));
            }
            MapTitle::Lookup(key) => {
                let _ = writeln!(out, "map {virtual_name} lookup {}", quote_mapinfo(&key));
            }
        }
        out.push_str("{\n");
        let next = virtual_names
            .get(index + 1)
            .map(String::as_str)
            .unwrap_or(ending);
        let _ = writeln!(out, "    next = {}", quote_mapinfo(next));
        let _ = writeln!(out, "    secretnext = {}", quote_mapinfo(next));
        let _ = writeln!(out, "    label = {}", quote_mapinfo(&label));
        let sky = meta
            .sky
            .clone()
            .or_else(|| fallback_sky(game).map(str::to_string));
        if let Some(sky) = sky {
            let _ = writeln!(out, "    sky1 = {}", quote_mapinfo(&sky));
        }
        let music = meta
            .music
            .clone()
            .or_else(|| fallback_music(game, &entry.map));
        if let Some(music) = music {
            let _ = writeln!(out, "    music = {}", quote_mapinfo(&music));
        }
        if let Some(par) = meta.par {
            let _ = writeln!(out, "    par = {par}");
        }
        if let Some(author) = meta.author.clone() {
            let _ = writeln!(out, "    author = {}", quote_mapinfo(&author));
        }
        let mut flags: Vec<String> = meta.flags.clone();
        for flag in legacy_slot_flags(&entry.map) {
            if !flags.iter().any(|existing| existing == flag) {
                flags.push(flag.to_string());
            }
        }
        let mut seen = HashSet::new();
        for flag in flags {
            if seen.insert(flag.clone()) && is_copyable_map_flag(&flag) {
                let _ = writeln!(out, "    {flag}");
            }
        }
        out.push_str("}\n\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_umapinfo_and_zmapinfo_metadata_for_target_map() {
        let mut meta = SourceMapMeta::default();
        let umap = r#"
            MAP MAP01
            {
                levelname = "Hangar Revisited"
                skytexture = "SKY2"
                music = "D_E1M1"
                partime = 90
                author = "Tester"
                map07special
            }
        "#;
        parse_mapinfo_text(umap, "MAP01", &mut meta);
        assert_eq!(
            meta.title,
            Some(MapTitle::Literal("Hangar Revisited".into()))
        );
        assert_eq!(meta.sky.as_deref(), Some("SKY2"));
        assert_eq!(meta.music.as_deref(), Some("D_E1M1"));
        assert_eq!(meta.par, Some(90));
        assert_eq!(meta.author.as_deref(), Some("Tester"));
        assert!(meta.flags.iter().any(|flag| flag == "map07special"));

        let mut meta = SourceMapMeta::default();
        let zmap = r#"
            map MAP03 lookup "HUSTR_3"
            {
                next = "MAP04"
                sky1 = "SKY1", 0.0
                music = "$MUSIC_COUNTD"
                par = 120
                nojump
            }
        "#;
        parse_mapinfo_text(zmap, "MAP03", &mut meta);
        assert_eq!(meta.title, Some(MapTitle::Lookup("HUSTR_3".into())));
        assert_eq!(meta.sky.as_deref(), Some("SKY1"));
        assert_eq!(meta.music.as_deref(), Some("$MUSIC_COUNTD"));
        assert_eq!(meta.par, Some(120));
        assert!(meta.flags.iter().any(|flag| flag == "nojump"));
    }

    fn write_wad_bytes(lumps: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(b"PWAD");
        data.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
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
        data[8..12].copy_from_slice(&dir_offset.to_le_bytes());
        data.extend_from_slice(&directory);
        data
    }

    fn map_wad(map: &str, things: &[u8], extra: &[(&str, &[u8])]) -> Vec<u8> {
        let mut lumps: Vec<(&str, &[u8])> = vec![(map, &[]), ("THINGS", things), ("LINEDEFS", &[])];
        lumps.extend_from_slice(extra);
        write_wad_bytes(&lumps)
    }

    fn read_zip_entry(path: &Path, name: &str) -> Vec<u8> {
        let file = File::open(path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let mut entry = archive.by_name(name).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn test_iwad(game: GameFamily) -> Iwad {
        serde_json::from_value(serde_json::json!({
            "id": "iwad1",
            "name": "Test IWAD",
            "path": "/tmp/test-iwad.wad",
            "game": game,
        }))
        .unwrap()
    }

    fn test_profile() -> Profile {
        serde_json::from_value(serde_json::json!({
            "id": "profile1",
            "title": "Test",
            "launch": {"map": "MAP01", "map_playlist_id": "playlist1"},
            "created_at": 1,
            "updated_at": 1,
        }))
        .unwrap()
    }

    fn playlist(entries: Vec<(&Path, &str)>) -> crate::model::MapPlaylist {
        crate::model::MapPlaylist {
            id: "playlist1".into(),
            name: "Weekend Run".into(),
            description: String::new(),
            entries: entries
                .into_iter()
                .map(|(path, map)| crate::model::MapPlaylistEntry {
                    path: path.to_path_buf(),
                    map: map.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn prepares_cached_campaign_wrapper_with_cloned_maps_and_ordered_zmapinfo() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let first = dir.path().join("first.wad");
        let second = dir.path().join("second.wad");
        let umap = br#"MAP MAP01
        {
            levelname = "Hangar Redux"
            music = "D_RUNAWAY"
            skytexture = "SKY3"
            partime = 75
            author = "Unit Test"
        }"#;
        fs::write(
            &first,
            map_wad("MAP01", b"FIRST-THINGS", &[("UMAPINFO", umap)]),
        )
        .unwrap();
        fs::write(&second, map_wad("MAP01", b"SECOND-THINGS", &[])).unwrap();
        let mut state = AppState::default();
        state
            .map_playlists
            .push(playlist(vec![(&first, "MAP01"), (&second, "MAP01")]));
        let profile = test_profile();
        let iwad = test_iwad(GameFamily::Doom2);

        let campaign = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert_eq!(campaign.start_map, "WLP00001");
        assert_eq!(campaign.map_count, 2);
        assert!(campaign.archive_path.is_file());
        let first_wad = read_zip_entry(&campaign.archive_path, "maps/WLP00001.wad");
        let first_lumps = parse_wad_directory_bytes(&first_wad, Path::new("wrapper")).unwrap();
        assert_eq!(first_lumps[0].name, "WLP00001");
        let things = &first_lumps[1];
        assert_eq!(things.name, "THINGS");
        assert_eq!(
            &first_wad[things.offset..things.offset + things.size],
            b"FIRST-THINGS"
        );
        let second_wad = read_zip_entry(&campaign.archive_path, "maps/WLP00002.wad");
        let second_lumps = parse_wad_directory_bytes(&second_wad, Path::new("wrapper")).unwrap();
        assert_eq!(second_lumps[0].name, "WLP00002");
        let things = &second_lumps[1];
        assert_eq!(
            &second_wad[things.offset..things.offset + things.size],
            b"SECOND-THINGS"
        );
        let zmapinfo =
            String::from_utf8(read_zip_entry(&campaign.archive_path, "ZMAPINFO")).unwrap();
        assert!(zmapinfo.contains("map WLP00001 \"Hangar Redux\""));
        assert!(zmapinfo.contains("next = \"WLP00002\""));
        assert!(zmapinfo.contains("secretnext = \"WLP00002\""));
        assert!(zmapinfo.contains("music = \"D_RUNAWAY\""));
        assert!(zmapinfo.contains("sky1 = \"SKY3\""));
        assert!(zmapinfo.contains("par = 75"));
        assert!(zmapinfo.contains("author = \"Unit Test\""));
        assert!(zmapinfo.contains("map WLP00002 \"MAP01\""));
        assert!(zmapinfo.contains("next = \"EndGameC\""));
        assert!(zmapinfo.contains("music = \"D_RUNNIN\""));

        // Unchanged inputs reuse the cached wrapper.
        let cached = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert_eq!(cached.archive_path, campaign.archive_path);

        // Adding another playlist entry changes the fingerprint and regenerates.
        let third = dir.path().join("third.wad");
        fs::write(&third, map_wad("MAP02", b"THIRD-THINGS", &[])).unwrap();
        state.map_playlists[0]
            .entries
            .push(crate::model::MapPlaylistEntry {
                path: third,
                map: "MAP02".into(),
            });
        let updated = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert_eq!(updated.map_count, 3);
        let zmapinfo =
            String::from_utf8(read_zip_entry(&updated.archive_path, "ZMAPINFO")).unwrap();
        assert!(zmapinfo.contains("map WLP00003 \"MAP02\""));
        assert!(zmapinfo.contains("next = \"WLP00003\""));

        remove_cached_playlist_campaign(&paths, "playlist1");
        assert!(!campaign.archive_path.exists());
        assert!(
            !paths
                .cache_dir
                .join("playlists")
                .join("playlist1.key")
                .exists()
        );
    }

    #[test]
    fn extracts_embedded_map_wad_from_pk3_archive() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let pk3 = dir.path().join("maps.pk3");
        {
            let file = File::create(&pk3).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("maps/MAP01.wad", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&map_wad("MAP01", b"PK3-THINGS", &[]))
                .unwrap();
            zip.start_file("MAPINFO", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"map MAP01 \"Archive Map\"\n{\n music = \"D_STALKS\"\n}\n")
                .unwrap();
            zip.finish().unwrap();
        }
        let mut state = AppState::default();
        state.map_playlists.push(playlist(vec![(&pk3, "MAP01")]));
        let profile = test_profile();
        let iwad = test_iwad(GameFamily::Doom2);
        let campaign = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        let wad = read_zip_entry(&campaign.archive_path, "maps/WLP00001.wad");
        let lumps = parse_wad_directory_bytes(&wad, Path::new("wrapper")).unwrap();
        assert_eq!(lumps[0].name, "WLP00001");
        assert_eq!(
            &wad[lumps[1].offset..lumps[1].offset + lumps[1].size],
            b"PK3-THINGS"
        );
        let zmapinfo =
            String::from_utf8(read_zip_entry(&campaign.archive_path, "ZMAPINFO")).unwrap();
        assert!(zmapinfo.contains("map WLP00001 \"Archive Map\""));
        assert!(zmapinfo.contains("music = \"D_STALKS\""));
    }

    #[test]
    fn builds_virtual_playlist_transitions_and_uses_last_entry_as_finish() {
        let playlist = crate::model::MapPlaylist {
            id: "p".into(),
            name: "Weekend Run".into(),
            description: String::new(),
            entries: vec![
                crate::model::MapPlaylistEntry {
                    path: PathBuf::from("/maps/a.WAD"),
                    map: "MAP01".into(),
                },
                crate::model::MapPlaylistEntry {
                    path: PathBuf::from("/maps/b.WAD"),
                    map: "MAP01".into(),
                },
            ],
        };
        let names = vec!["WLP00001".to_string(), "WLP00002".to_string()];
        let metas = vec![SourceMapMeta::default(), SourceMapMeta::default()];
        let text = build_zmapinfo(&playlist, &names, &metas, GameFamily::Doom2);
        assert!(text.contains("map WLP00001 \"MAP01\""));
        assert!(text.contains("map WLP00002 \"MAP01\""));
        assert!(text.contains("next = \"WLP00002\""));
        assert!(text.contains("next = \"EndGameC\""));
        assert!(text.contains("secretnext = \"EndGameC\""));
        assert!(text.contains("music = \"D_RUNNIN\""));
    }
}
