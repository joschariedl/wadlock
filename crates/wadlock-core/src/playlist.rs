//! Native Rust playlist campaigns inspired by WadSmoosh's map-slot wrapping.
//!
//! UZDoom has one global map namespace per session, so two files that both
//! define `MAP01` cannot coexist normally. For an active Map Library playlist
//! we generate a small temporary PK3 that contains each requested map renamed
//! to a unique virtual map name plus generated `ZMAPINFO` entries linking the
//! virtual maps in playlist order. Original files stay loaded for their
//! textures, flats, sprites, music and mod resources; the wrapper is loaded
//! last and gives UZDoom a continuous, ordered campaign in one session.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::model::{AppState, GameFamily, Iwad, MapPlaylist, ModKind, Profile};
use crate::paths::AppPaths;
use crate::util::{self, ensure_dir, file_stamp};

/// Format version of generated playlist campaign archives and cache manifests.
pub const CAMPAIGN_VERSION: u32 = 2;
const VIRTUAL_MAP_PREFIX: &str = "WLP";
const MAX_WAD_LUMPS: usize = 1_000_000;
const MAX_MAP_WAD_BYTES: usize = 512 * 1024 * 1024;
const MAX_ARCHIVE_SCAN_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_PK7_SCAN_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_META_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_META_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_ARCHIVE_CANDIDATES: usize = 64;
const MAX_PK7_CANDIDATES: usize = 32;
const MAX_CAMPAIGN_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_CAMPAIGN_CACHE_FILES: usize = 48;
/// Fast deflate gives a big archive size win over Stored without spending the
/// CPU time of default level 6 on first launch.
const CAMPAIGN_DEFLATE_LEVEL: i64 = 1;
/// Serializes wrapper validation/builds within this process so background
/// prewarming and a Launch click for the same playlist never race to replace
/// the cached archive and manifest.
static CAMPAIGN_PREPARE_LOCK: Mutex<()> = Mutex::new(());
const MAX_SOURCE_META_CACHE_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceMetaCacheKey {
    path: PathBuf,
    len: u64,
    modified: Option<u64>,
    changed: Option<u64>,
}

type SourceMetaCache = HashMap<SourceMetaCacheKey, Arc<HashMap<String, SourceMapMeta>>>;

fn source_meta_cache() -> &'static Mutex<SourceMetaCache> {
    static CACHE: OnceLock<Mutex<SourceMetaCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn source_meta_cache_key(path: &Path) -> Option<SourceMetaCacheKey> {
    let stamp = file_stamp(path)?;
    Some(SourceMetaCacheKey {
        path: path.to_path_buf(),
        len: stamp.len,
        modified: stamp.modified,
        changed: stamp.changed,
    })
}

fn load_source_meta(
    key: &Option<SourceMetaCacheKey>,
) -> Option<Arc<HashMap<String, SourceMapMeta>>> {
    let key = key.as_ref()?;
    source_meta_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .cloned()
}

fn save_source_meta(key: Option<SourceMetaCacheKey>, parsed: &Arc<HashMap<String, SourceMapMeta>>) {
    let Some(key) = key else {
        return;
    };
    let mut cache = source_meta_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= MAX_SOURCE_META_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, Arc::clone(parsed));
}
const GAME_TAGS: [&str; 7] = [
    "doom1", "doom2", "heretic", "hexen", "strife", "chex", "unknown",
];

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CampaignManifest {
    format: String,
    version: u32,
    fingerprint: String,
    playlist_id: String,
    playlist_name: String,
    game: String,
    map_count: usize,
    archive_size: u64,
    created_at: u64,
    entries: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestEntry {
    path: String,
    map: String,
    size: u64,
    modified: Option<u64>,
    changed: Option<u64>,
}

struct CampaignTarget<'a> {
    playlist: &'a MapPlaylist,
    fingerprint: String,
    stem: String,
    archive_path: PathBuf,
    key_path: PathBuf,
    manifest_entries: Vec<ManifestEntry>,
}

fn game_cache_tag(game: GameFamily) -> &'static str {
    match game {
        GameFamily::Doom1 => "doom1",
        GameFamily::Doom2 => "doom2",
        GameFamily::Heretic => "heretic",
        GameFamily::Hexen => "hexen",
        GameFamily::Strife => "strife",
        GameFamily::Chex => "chex",
        GameFamily::Unknown => "unknown",
    }
}

fn safe_playlist_stem(playlist_id: &str) -> String {
    if util::valid_id(playlist_id) {
        playlist_id.to_string()
    } else {
        hex::encode(Sha256::digest(playlist_id.as_bytes()))
    }
}

fn cache_stem_for_tag(playlist_id: &str, game_tag: &str) -> String {
    format!("{}--{game_tag}", safe_playlist_stem(playlist_id))
}

fn cache_stem(playlist_id: &str, game: GameFamily) -> String {
    cache_stem_for_tag(playlist_id, game_cache_tag(game))
}

fn campaign_target<'a>(
    state: &'a AppState,
    profile: &Profile,
    paths: &AppPaths,
    iwad: &Iwad,
) -> Result<Option<CampaignTarget<'a>>> {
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
    let mut hasher = Sha256::new();
    hasher.update(CAMPAIGN_VERSION.to_le_bytes());
    hasher.update(playlist.id.as_bytes());
    hasher.update([0]);
    hasher.update(playlist.name.as_bytes());
    hasher.update([0]);
    hasher.update(format!("{:?}", iwad.game).as_bytes());
    hasher.update([0]);
    hasher.update((playlist.entries.len() as u64).to_le_bytes());
    let mut manifest_entries = Vec::with_capacity(playlist.entries.len());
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
        hasher.update(entry.path.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(entry.map.as_bytes());
        hasher.update([0]);
        let stamp = file_stamp(&entry.path);
        let size = stamp.as_ref().map(|stamp| stamp.len).unwrap_or(0);
        let modified = stamp.as_ref().and_then(|stamp| stamp.modified);
        let changed = stamp.as_ref().and_then(|stamp| stamp.changed);
        hasher.update(size.to_le_bytes());
        hasher.update(modified.unwrap_or(0).to_le_bytes());
        hasher.update(changed.unwrap_or(0).to_le_bytes());
        manifest_entries.push(ManifestEntry {
            path: entry.path.to_string_lossy().into_owned(),
            map: entry.map.clone(),
            size,
            modified,
            changed,
        });
    }
    let stem = cache_stem(playlist_id, iwad.game);
    let cache_dir = paths.cache_dir.join("playlists");
    Ok(Some(CampaignTarget {
        playlist,
        fingerprint: hex::encode(hasher.finalize()),
        archive_path: cache_dir.join(format!("{stem}.pk3")),
        key_path: cache_dir.join(format!("{stem}.key")),
        stem,
        manifest_entries,
    }))
}

/// Return the campaign wrapper path/arguments that a launch would use without
/// creating or rewriting any cached files. Used by the command preview so
/// editing launch options does not materialize large map wrappers.
pub fn planned_playlist_campaign(
    state: &AppState,
    profile: &Profile,
    paths: &AppPaths,
    iwad: &Iwad,
) -> Result<Option<PlaylistCampaign>> {
    let Some(target) = campaign_target(state, profile, paths, iwad)? else {
        return Ok(None);
    };
    Ok(Some(PlaylistCampaign {
        archive_path: target.archive_path,
        start_map: virtual_map_name(0),
        map_count: target.playlist.entries.len(),
    }))
}

/// Prepare (or reuse a cached) generated campaign wrapper for the profile's
/// active map playlist. Returns `None` when the profile isn't using a playlist.
pub fn prepare_playlist_campaign(
    state: &AppState,
    profile: &Profile,
    paths: &AppPaths,
    iwad: &Iwad,
) -> Result<Option<PlaylistCampaign>> {
    let Some(target) = campaign_target(state, profile, paths, iwad)? else {
        return Ok(None);
    };
    let _prepare_guard = CAMPAIGN_PREPARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let cache_dir = paths.cache_dir.join("playlists");
    ensure_dir(&cache_dir)?;
    let mut valid_stems = HashSet::new();
    for playlist in &state.map_playlists {
        for tag in GAME_TAGS {
            valid_stems.insert(cache_stem_for_tag(&playlist.id, tag));
        }
    }
    prune_playlist_campaign_cache(&cache_dir, &valid_stems, &target.stem);
    if target.archive_path.is_file()
        && manifest_matches(&target.key_path, &target.archive_path, &target.fingerprint)
    {
        return Ok(Some(PlaylistCampaign {
            archive_path: target.archive_path,
            start_map: virtual_map_name(0),
            map_count: target.playlist.entries.len(),
        }));
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = cache_dir.join(format!(
        ".{}.tmp-{}-{nonce}.pk3",
        target.stem,
        std::process::id()
    ));
    let build_started = Instant::now();
    let result = (|| -> Result<()> {
        let virtual_names: Vec<String> = (0..target.playlist.entries.len())
            .map(virtual_map_name)
            .collect();
        let mut metas = vec![SourceMapMeta::default(); target.playlist.entries.len()];
        let groups = group_playlist_sources(target.playlist);

        let file = File::create(&temp_path)
            .with_context(|| format!("Couldn't create {}", temp_path.display()))?;
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(CAMPAIGN_DEFLATE_LEVEL));
        for group in &groups {
            match group.kind {
                ModKind::Wad => {
                    process_wad_group(group, &virtual_names, &mut metas, &mut zip, options)?
                }
                ModKind::Archive => {
                    process_zip_group(group, &virtual_names, &mut metas, &mut zip, options)?
                }
                ModKind::Pk7 => {
                    process_pk7_group(group, &virtual_names, &mut metas, &mut zip, options)?
                }
                ModKind::Dehacked | ModKind::Other => bail!(
                    "{} isn't a WAD, PK3/ZIP or PK7 map file.",
                    group.path.display()
                ),
            }
        }
        let zmapinfo = build_zmapinfo(target.playlist, &virtual_names, &metas, iwad.game);
        zip.start_file("ZMAPINFO", options)?;
        zip.write_all(zmapinfo.as_bytes())?;
        let file = zip.finish()?;
        file.sync_all().ok();
        let archive_size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        drop(file);
        replace_file(&temp_path, &target.archive_path)?;
        let manifest = CampaignManifest {
            format: "wadlock-playlist-campaign".into(),
            version: CAMPAIGN_VERSION,
            fingerprint: target.fingerprint.clone(),
            playlist_id: target.playlist.id.clone(),
            playlist_name: target.playlist.name.clone(),
            game: game_cache_tag(iwad.game).to_string(),
            map_count: target.playlist.entries.len(),
            archive_size,
            created_at: util::now_unix(),
            entries: target.manifest_entries.clone(),
        };
        util::atomic_write_json(&target.key_path, &manifest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result?;
    util::log_timing(
        &format!(
            "playlist campaign build ({}, {} maps)",
            target.playlist.name,
            target.playlist.entries.len()
        ),
        build_started,
    );
    Ok(Some(PlaylistCampaign {
        archive_path: target.archive_path,
        start_map: virtual_map_name(0),
        map_count: target.playlist.entries.len(),
    }))
}

/// Remove every cached campaign wrapper for a deleted playlist.
pub fn remove_cached_playlist_campaign(paths: &AppPaths, playlist_id: &str) {
    let cache_dir = paths.cache_dir.join("playlists");
    for tag in GAME_TAGS {
        let stem = cache_stem_for_tag(playlist_id, tag);
        let _ = fs::remove_file(cache_dir.join(format!("{stem}.pk3")));
        let _ = fs::remove_file(cache_dir.join(format!("{stem}.key")));
    }
}

fn manifest_matches(key_path: &Path, archive_path: &Path, fingerprint: &str) -> bool {
    fs::read(key_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CampaignManifest>(&bytes).ok())
        .is_some_and(|manifest| {
            manifest.format == "wadlock-playlist-campaign"
                && manifest.version == CAMPAIGN_VERSION
                && manifest.fingerprint == fingerprint
                && fs::metadata(archive_path)
                    .map(|meta| meta.len() == manifest.archive_size)
                    .unwrap_or(false)
        })
}

/// Remove cached playlist campaign wrappers whose playlist no longer exists
/// (and cap cache size). Safe to call at startup or after deleting playlists.
pub fn prune_cached_playlist_campaigns(state: &AppState, paths: &AppPaths) {
    let cache_dir = paths.cache_dir.join("playlists");
    if !cache_dir.is_dir() {
        return;
    }
    let _prepare_guard = CAMPAIGN_PREPARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut valid_stems = HashSet::new();
    for playlist in &state.map_playlists {
        for tag in GAME_TAGS {
            valid_stems.insert(cache_stem_for_tag(&playlist.id, tag));
        }
    }
    prune_playlist_campaign_cache(&cache_dir, &valid_stems, "");
}

fn prune_playlist_campaign_cache(
    cache_dir: &Path,
    valid_stems: &HashSet<String>,
    protect_stem: &str,
) {
    let Ok(read_dir) = fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut groups: HashMap<String, (Option<PathBuf>, Option<PathBuf>, SystemTime, u64)> =
        HashMap::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let meta = entry.metadata().ok();
        if name.starts_with('.') {
            if name.contains(".tmp-")
                && meta
                    .as_ref()
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age.as_secs() > 3600)
            {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        let (stem, is_key) = if let Some(stem) = name.strip_suffix(".pk3") {
            (stem, false)
        } else if let Some(stem) = name.strip_suffix(".key") {
            (stem, true)
        } else {
            continue;
        };
        let modified = meta
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .unwrap_or(UNIX_EPOCH);
        let size = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
        let group = groups
            .entry(stem.to_string())
            .or_insert((None, None, UNIX_EPOCH, 0));
        if is_key {
            group.1 = Some(path);
        } else {
            group.0 = Some(path);
            group.3 = size;
        }
        if modified > group.2 {
            group.2 = modified;
        }
    }
    let mut kept = Vec::new();
    for (stem, (pk3, key, modified, size)) in groups {
        if !valid_stems.contains(&stem) && stem != protect_stem {
            if let Some(path) = pk3 {
                let _ = fs::remove_file(path);
            }
            if let Some(path) = key {
                let _ = fs::remove_file(path);
            }
        } else {
            kept.push((stem, pk3, key, modified, size));
        }
    }
    let mut total_bytes: u64 = kept.iter().map(|(_, _, _, _, size)| *size).sum();
    let mut over_count = kept.len().saturating_sub(MAX_CAMPAIGN_CACHE_FILES);
    if total_bytes <= MAX_CAMPAIGN_CACHE_BYTES && over_count == 0 {
        return;
    }
    kept.sort_by_key(|(_, _, _, modified, _)| *modified);
    for (stem, pk3, key, _, size) in kept {
        if total_bytes <= MAX_CAMPAIGN_CACHE_BYTES && over_count == 0 {
            break;
        }
        if stem == protect_stem {
            continue;
        }
        if let Some(path) = pk3 {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = key {
            let _ = fs::remove_file(path);
        }
        total_bytes = total_bytes.saturating_sub(size);
        over_count = over_count.saturating_sub(1);
    }
}

fn virtual_map_name(index: usize) -> String {
    format!("{VIRTUAL_MAP_PREFIX}{:05}", index + 1)
}

fn replace_file(temp: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    if dest.exists() {
        fs::remove_file(dest).with_context(|| format!("Couldn't replace {}", dest.display()))?;
    }
    if let Err(err) = fs::rename(temp, dest) {
        // A concurrent preview/launch/prewarm may have installed the same
        // archive first. On Windows remove-and-retry once before failing.
        if dest.is_file() {
            #[cfg(windows)]
            {
                let _ = fs::remove_file(dest);
                if fs::rename(temp, dest).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(temp);
            return Ok(());
        }
        return Err(err)
            .with_context(|| format!("Couldn't move campaign archive to {}", dest.display()));
    }
    Ok(())
}

struct SourceGroup {
    path: PathBuf,
    kind: ModKind,
    entries: Vec<(usize, String)>,
}

fn group_playlist_sources(playlist: &MapPlaylist) -> Vec<SourceGroup> {
    let mut groups: Vec<SourceGroup> = Vec::new();
    let mut by_path: HashMap<PathBuf, usize> = HashMap::new();
    for (index, entry) in playlist.entries.iter().enumerate() {
        let position = *by_path.entry(entry.path.clone()).or_insert_with(|| {
            groups.push(SourceGroup {
                path: entry.path.clone(),
                kind: ModKind::from_path(&entry.path),
                entries: Vec::new(),
            });
            groups.len() - 1
        });
        groups[position].entries.push((index, entry.map.clone()));
    }
    groups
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

fn map_wad_geometry(lumps: &[RawLump]) -> Result<(usize, usize)> {
    let body: usize = lumps
        .iter()
        .try_fold(0usize, |total, lump| total.checked_add(lump.size))
        .context("Map WAD size overflow")?;
    let dir_offset = 12usize.checked_add(body).context("Map WAD size overflow")?;
    let total = dir_offset
        .checked_add(lumps.len().saturating_mul(16))
        .context("Map WAD size overflow")?;
    if total > MAX_MAP_WAD_BYTES || dir_offset > i32::MAX as usize {
        bail!("Map is larger than the playlist campaign size limit.");
    }
    Ok((dir_offset, total))
}

fn wad_directory_entry(name: &str, offset: usize, size: usize) -> Result<[u8; 16]> {
    if offset > i32::MAX as usize || size > i32::MAX as usize {
        bail!("Map is too large for the WAD format.");
    }
    let mut entry = [0u8; 16];
    entry[0..4].copy_from_slice(&(offset as i32).to_le_bytes());
    entry[4..8].copy_from_slice(&(size as i32).to_le_bytes());
    let bytes = name.as_bytes();
    entry[8..16][..bytes.len().min(8)].copy_from_slice(&bytes[..bytes.len().min(8)]);
    Ok(entry)
}

fn write_wad_header(writer: &mut impl Write, lump_count: usize, dir_offset: usize) -> Result<()> {
    writer.write_all(b"PWAD")?;
    writer.write_all(&(lump_count as i32).to_le_bytes())?;
    writer.write_all(&(dir_offset as i32).to_le_bytes())?;
    Ok(())
}

fn write_map_wad_from_file(
    writer: &mut ZipWriter<File>,
    file: &mut File,
    lumps: &[RawLump],
    virtual_name: &str,
    dir_offset: usize,
) -> Result<()> {
    write_wad_header(writer, lumps.len(), dir_offset)?;
    let mut directory = Vec::with_capacity(lumps.len() * 16);
    let mut offset = 12usize;
    for (index, lump) in lumps.iter().enumerate() {
        file.seek(SeekFrom::Start(lump.offset as u64))?;
        let mut reader = Read::by_ref(file).take(lump.size as u64);
        let copied = io::copy(&mut reader, writer)?;
        if copied != lump.size as u64 {
            bail!("Map lump {} ended unexpectedly.", lump.name);
        }
        let name = if index == 0 {
            virtual_name
        } else {
            lump.name.as_str()
        };
        directory.extend_from_slice(&wad_directory_entry(name, offset, lump.size)?);
        offset += lump.size;
    }
    writer.write_all(&directory)?;
    Ok(())
}

fn write_map_wad_from_bytes(
    writer: &mut ZipWriter<File>,
    bytes: &[u8],
    lumps: &[RawLump],
    virtual_name: &str,
    dir_offset: usize,
) -> Result<()> {
    write_wad_header(writer, lumps.len(), dir_offset)?;
    let mut directory = Vec::with_capacity(lumps.len() * 16);
    let mut offset = 12usize;
    for (index, lump) in lumps.iter().enumerate() {
        writer.write_all(&bytes[lump.offset..lump.offset + lump.size])?;
        let name = if index == 0 {
            virtual_name
        } else {
            lump.name.as_str()
        };
        directory.extend_from_slice(&wad_directory_entry(name, offset, lump.size)?);
        offset += lump.size;
    }
    writer.write_all(&directory)?;
    Ok(())
}

fn read_wad_file_lump_limited(
    file: &mut File,
    dir: &[RawLump],
    wanted: &str,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let Some(lump) = dir
        .iter()
        .find(|lump| lump.name.eq_ignore_ascii_case(wanted))
    else {
        return Ok(None);
    };
    if lump.size > limit {
        return Ok(None);
    }
    let mut data = vec![0u8; lump.size];
    file.seek(SeekFrom::Start(lump.offset as u64))?;
    file.read_exact(&mut data)?;
    Ok(Some(data))
}

fn fill_group_metas(
    group: &SourceGroup,
    parsed: &HashMap<String, SourceMapMeta>,
    metas: &mut [SourceMapMeta],
) {
    for (index, map) in &group.entries {
        if let Some(meta) = parsed.get(&map.to_ascii_uppercase()) {
            metas[*index] = meta.clone();
        }
    }
}

fn process_wad_group(
    group: &SourceGroup,
    virtual_names: &[String],
    metas: &mut [SourceMapMeta],
    zip: &mut ZipWriter<File>,
    options: SimpleFileOptions,
) -> Result<()> {
    let source = &group.path;
    let mut file = File::open(source)
        .with_context(|| format!("Couldn't open map WAD {}", source.display()))?;
    let dir = read_wad_file_lumps(&mut file, source)?;
    let meta_key = source_meta_cache_key(source);
    let parsed = if let Some(cached) = load_source_meta(&meta_key) {
        cached
    } else {
        let mut parsed = HashMap::new();
        for lump in ["MAPINFO", "ZMAPINFO", "UMAPINFO"] {
            if let Some(bytes) =
                read_wad_file_lump_limited(&mut file, &dir, lump, MAX_META_TEXT_BYTES)?
            {
                parse_mapinfo_all(&String::from_utf8_lossy(&bytes), &mut parsed);
            }
        }
        let parsed = Arc::new(parsed);
        save_source_meta(meta_key, &parsed);
        parsed
    };
    fill_group_metas(group, parsed.as_ref(), metas);
    for (index, map) in &group.entries {
        let virtual_name = &virtual_names[*index];
        let (start, end) = map_lump_range(&dir, map, source).with_context(|| {
            format!(
                "Couldn't prepare playlist map {} from {}",
                map,
                source.display()
            )
        })?;
        let selected = &dir[start..end];
        let (dir_offset, _) = map_wad_geometry(selected)?;
        zip.start_file(format!("maps/{virtual_name}.wad"), options)?;
        write_map_wad_from_file(zip, &mut file, selected, virtual_name, dir_offset)?;
    }
    Ok(())
}

fn entry_any_map_score(lower: &str, requested_lower: &HashSet<String>) -> u32 {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    let stem = base.strip_suffix(".wad").unwrap_or(base);
    if requested_lower.contains(stem) {
        return 0;
    }
    if lower.split('/').any(|part| {
        let part = part.strip_suffix(".wad").unwrap_or(part);
        requested_lower.contains(part)
    }) {
        return 1;
    }
    2
}

struct BufferMapExtractor<'a> {
    source: &'a Path,
    virtual_names: &'a [String],
    remaining: &'a mut HashMap<String, Vec<usize>>,
    zip: &'a mut ZipWriter<File>,
    options: SimpleFileOptions,
    errors: &'a mut Vec<String>,
}

impl BufferMapExtractor<'_> {
    fn extract(&mut self, bytes: &[u8], entry_name: &str) -> Result<()> {
        let dir = match parse_wad_directory_bytes(bytes, self.source) {
            Ok(dir) => dir,
            Err(err) => {
                self.errors.push(format!("{entry_name}: {err:#}"));
                return Ok(());
            }
        };
        let maps: Vec<String> = self.remaining.keys().cloned().collect();
        for map in maps {
            let Ok((start, end)) = map_lump_range(&dir, &map, self.source) else {
                continue;
            };
            let selected = &dir[start..end];
            let (dir_offset, _) = map_wad_geometry(selected)?;
            let Some(indices) = self.remaining.remove(&map) else {
                continue;
            };
            for index in indices {
                let virtual_name = &self.virtual_names[index];
                self.zip
                    .start_file(format!("maps/{virtual_name}.wad"), self.options)?;
                write_map_wad_from_bytes(self.zip, bytes, selected, virtual_name, dir_offset)?;
            }
        }
        Ok(())
    }
}

fn process_zip_group(
    group: &SourceGroup,
    virtual_names: &[String],
    metas: &mut [SourceMapMeta],
    zip: &mut ZipWriter<File>,
    options: SimpleFileOptions,
) -> Result<()> {
    let source = &group.path;
    let file = File::open(source)
        .with_context(|| format!("Couldn't open map archive {}", source.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("Not a readable zip archive: {}", source.display()))?;
    if archive.len() > crate::wad::MAX_ZIP_ENTRIES {
        bail!("{} contains too many archive entries", source.display());
    }
    let requested_lower: HashSet<String> = group
        .entries
        .iter()
        .map(|(_, map)| map.to_ascii_lowercase())
        .collect();
    let meta_key = source_meta_cache_key(source);
    let cached_meta = load_source_meta(&meta_key);
    let mut meta_indices = Vec::new();
    let mut candidate_wads = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if cached_meta.is_none()
            && is_mapinfo_entry(&lower)
            && entry.size() <= MAX_META_TEXT_BYTES as u64
        {
            meta_indices.push((index, entry.size()));
        } else if lower.ends_with(".wad")
            && entry.size() >= 12
            && entry.size() <= MAX_MAP_WAD_BYTES as u64
        {
            let score = entry_any_map_score(&lower, &requested_lower);
            candidate_wads.push((score, index, name, entry.size()));
        }
    }
    candidate_wads.sort_by_key(|(score, index, ..)| (*score, *index));

    let parsed = if let Some(cached) = cached_meta {
        cached
    } else {
        let mut parsed = HashMap::new();
        let mut meta_total = 0usize;
        for (index, size) in meta_indices {
            if meta_total >= MAX_META_TOTAL_BYTES {
                break;
            }
            let mut entry = archive.by_index(index)?;
            let mut bytes = Vec::with_capacity(size.min(MAX_META_TEXT_BYTES as u64) as usize);
            entry
                .by_ref()
                .take(MAX_META_TEXT_BYTES as u64)
                .read_to_end(&mut bytes)?;
            meta_total += bytes.len();
            parse_mapinfo_all(&String::from_utf8_lossy(&bytes), &mut parsed);
        }
        let parsed = Arc::new(parsed);
        save_source_meta(meta_key, &parsed);
        parsed
    };
    fill_group_metas(group, parsed.as_ref(), metas);

    let mut remaining: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, map) in &group.entries {
        remaining
            .entry(map.to_ascii_uppercase())
            .or_default()
            .push(*index);
    }
    let mut scanned_bytes = 0u64;
    let mut errors = Vec::new();
    let mut tried = 0usize;
    {
        let mut extractor = BufferMapExtractor {
            source,
            virtual_names,
            remaining: &mut remaining,
            zip,
            options,
            errors: &mut errors,
        };
        for (_, index, name, size) in candidate_wads.into_iter().take(MAX_ARCHIVE_CANDIDATES) {
            if extractor.remaining.is_empty() {
                break;
            }
            if tried > 0 && scanned_bytes.saturating_add(size) > MAX_ARCHIVE_SCAN_BYTES {
                break;
            }
            let mut entry = archive.by_index(index)?;
            let mut bytes = Vec::with_capacity(size.min(MAX_MAP_WAD_BYTES as u64) as usize);
            entry
                .by_ref()
                .take(MAX_MAP_WAD_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_MAP_WAD_BYTES {
                extractor.errors.push(format!("{name}: map is too large"));
                continue;
            }
            scanned_bytes = scanned_bytes.saturating_add(bytes.len() as u64);
            tried += 1;
            extractor.extract(&bytes, &name)?;
        }
    }
    if !remaining.is_empty() {
        let mut missing: Vec<&str> = remaining.keys().map(String::as_str).collect();
        missing.sort_unstable();
        let detail = if errors.is_empty() {
            format!(
                "tried {} embedded WAD entr{}; loose map directories in PK3/ZIP files aren't supported for playlist campaigns yet",
                tried,
                if tried == 1 { "y" } else { "ies" }
            )
        } else {
            format!(
                "tried {} WAD entr{} ({}); loose map directories in PK3/ZIP files aren't supported for playlist campaigns yet",
                tried,
                if tried == 1 { "y" } else { "ies" },
                errors
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        bail!(
            "Couldn't find map{} {} inside {} ({detail}).",
            if missing.len() == 1 { "" } else { "s" },
            missing.join(", "),
            source.display()
        );
    }
    Ok(())
}

fn process_pk7_group(
    group: &SourceGroup,
    virtual_names: &[String],
    metas: &mut [SourceMapMeta],
    zip: &mut ZipWriter<File>,
    options: SimpleFileOptions,
) -> Result<()> {
    use sevenz_rust2::EntryDecision;

    let source = &group.path;
    let meta_key = source_meta_cache_key(source);
    let cached_meta = load_source_meta(&meta_key);
    let need_meta = cached_meta.is_none();
    let mut meta_texts: Vec<Vec<u8>> = Vec::new();
    let mut meta_total = 0usize;
    let mut remaining: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, map) in &group.entries {
        remaining
            .entry(map.to_ascii_uppercase())
            .or_default()
            .push(*index);
    }
    let mut reader = crate::wad::pk7_open(source)?;
    let solid = reader.archive().is_solid;
    let mut failure: Option<anyhow::Error> = None;
    let mut candidate_wads = 0usize;
    let mut scanned_bytes = 0u64;
    let mut errors = Vec::new();
    let mut extractor = BufferMapExtractor {
        source,
        virtual_names,
        remaining: &mut remaining,
        zip,
        options,
        errors: &mut errors,
    };
    let result = reader.for_each_entries_with_decision(|entry, data| {
        if failure.is_some() {
            return Ok(EntryDecision::Stop);
        }
        let skip = if solid {
            EntryDecision::Continue
        } else {
            EntryDecision::SkipBlock
        };
        if entry.is_directory() || entry.is_anti_item() || !entry.has_stream() {
            return Ok(skip);
        }
        let raw = entry.name().replace('\\', "/");
        let lower = raw.to_ascii_lowercase();
        if need_meta
            && is_mapinfo_entry(&lower)
            && entry.size <= MAX_META_TEXT_BYTES as u64
            && meta_total < MAX_META_TOTAL_BYTES
        {
            let take = entry.size.min((MAX_META_TOTAL_BYTES - meta_total) as u64) as usize;
            let mut bytes = Vec::with_capacity(take);
            if let Err(err) = data.take(take as u64).read_to_end(&mut bytes) {
                failure = Some(anyhow::anyhow!(
                    "Couldn't read playlist metadata from {}: {err}",
                    source.display()
                ));
                return Ok(EntryDecision::Stop);
            }
            meta_total += bytes.len();
            meta_texts.push(bytes);
            return Ok(skip);
        }
        if !extractor.remaining.is_empty()
            && lower.ends_with(".wad")
            && entry.size >= 12
            && entry.size <= MAX_MAP_WAD_BYTES as u64
            && candidate_wads < MAX_PK7_CANDIDATES
            && (candidate_wads == 0
                || scanned_bytes.saturating_add(entry.size) <= MAX_PK7_SCAN_BYTES)
        {
            candidate_wads += 1;
            scanned_bytes = scanned_bytes.saturating_add(entry.size);
            let mut bytes = Vec::with_capacity(entry.size as usize);
            if let Err(err) = data.take(entry.size).read_to_end(&mut bytes) {
                failure = Some(anyhow::anyhow!(
                    "Couldn't read embedded map WAD {} from {}: {err}",
                    raw,
                    source.display()
                ));
                return Ok(EntryDecision::Stop);
            }
            if let Err(err) = extractor.extract(&bytes, &raw) {
                failure = Some(err);
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(skip)
    });
    if let Some(err) = failure {
        return Err(err);
    }
    result.map_err(|err| {
        anyhow::anyhow!(
            "Couldn't read playlist maps from PK7 archive {}: {err}",
            source.display()
        )
    })?;

    let parsed = if let Some(cached) = cached_meta {
        cached
    } else {
        let mut parsed = HashMap::new();
        for bytes in meta_texts {
            parse_mapinfo_all(&String::from_utf8_lossy(&bytes), &mut parsed);
        }
        let parsed = Arc::new(parsed);
        save_source_meta(meta_key, &parsed);
        parsed
    };
    fill_group_metas(group, parsed.as_ref(), metas);
    if !remaining.is_empty() {
        let mut missing: Vec<&str> = remaining.keys().map(String::as_str).collect();
        missing.sort_unstable();
        bail!(
            "Couldn't find map{} {} as embedded map WADs inside PK7 archive {}.",
            if missing.len() == 1 { "" } else { "s" },
            missing.join(", "),
            source.display()
        );
    }
    Ok(())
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
    let bytes = line.as_bytes();
    if bytes.len() < 4 || !bytes[..3].eq_ignore_ascii_case(b"map") {
        return None;
    }
    let rest = line.get(3..)?;
    let mut chars = rest.chars();
    if !chars.next()?.is_ascii_whitespace() {
        return None;
    }
    Some(chars.as_str().trim_start())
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

fn parse_mapinfo_all(text: &str, out: &mut HashMap<String, SourceMapMeta>) {
    let mut current: Option<String> = None;
    let mut depth = 0i32;
    for raw in text.lines() {
        let line = strip_mapinfo_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = map_header_rest(&line) {
            let (name, tail) = take_token(rest);
            let key = name.trim_matches('"').to_ascii_uppercase();
            if !key.is_empty() {
                let meta = out.entry(key.clone()).or_default();
                if !tail.trim().is_empty() {
                    parse_map_header_title(tail.trim(), meta);
                }
                current = Some(key);
            } else {
                current = None;
            }
            depth = if tail.contains('{') { 1 } else { 0 };
            continue;
        }
        let opens = line.matches('{').count() as i32;
        let closes = line.matches('}').count() as i32;
        if let Some(name) = current.as_deref()
            && depth > 0
        {
            let content = line
                .trim_end_matches('}')
                .trim()
                .trim_end_matches(';')
                .trim();
            if !content.is_empty()
                && let Some(meta) = out.get_mut(name)
            {
                parse_map_property(content, meta);
            }
        }
        depth += opens - closes;
        if depth <= 0 {
            depth = 0;
            if closes > 0 {
                current = None;
            }
        }
    }
}

/// Parse one MAPINFO/UMAPINFO text and extract only the requested map. Used
/// by unit tests and simple callers; source processing parses whole texts once
/// into a `map name -> metadata` table.
#[cfg(test)]
fn parse_mapinfo_text(text: &str, target: &str, meta: &mut SourceMapMeta) {
    let mut all = HashMap::new();
    parse_mapinfo_all(text, &mut all);
    if let Some(found) = all.remove(&target.to_ascii_uppercase()) {
        *meta = found;
    }
}

fn parse_map_header_title(tail: &str, meta: &mut SourceMapMeta) {
    let tail = tail.trim().trim_end_matches('{').trim();
    if tail.is_empty() {
        return;
    }
    let tail_bytes = tail.as_bytes();
    if tail_bytes.len() >= 6
        && tail_bytes[..6].eq_ignore_ascii_case(b"lookup")
        && (tail_bytes.len() == 6 || tail_bytes[6].is_ascii_whitespace())
    {
        let (key, _) = take_token(&tail[6..]);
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
    let empty_meta = SourceMapMeta::default();
    for (index, entry) in playlist.entries.iter().enumerate() {
        let virtual_name = &virtual_names[index];
        let meta = metas.get(index).unwrap_or(&empty_meta);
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
        if let Some(sky) = meta.sky.as_deref().or_else(|| fallback_sky(game)) {
            let _ = writeln!(out, "    sky1 = {}", quote_mapinfo(sky));
        }
        if let Some(music) = meta.music.as_deref() {
            let _ = writeln!(out, "    music = {}", quote_mapinfo(music));
        } else if let Some(music) = fallback_music(game, &entry.map) {
            let _ = writeln!(out, "    music = {}", quote_mapinfo(&music));
        }
        if let Some(par) = meta.par {
            let _ = writeln!(out, "    par = {par}");
        }
        if let Some(author) = meta.author.as_deref() {
            let _ = writeln!(out, "    author = {}", quote_mapinfo(author));
        }
        let mut flags: Vec<&str> = meta.flags.iter().map(String::as_str).collect();
        flags.extend(legacy_slot_flags(&entry.map));
        let mut seen = HashSet::new();
        for flag in flags {
            if seen.insert(flag) && is_copyable_map_flag(flag) {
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
        let cached_meta = load_source_meta(&source_meta_cache_key(&first))
            .expect("source metadata should be cached by file stamp");
        assert!(cached_meta.contains_key("MAP01"));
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

        // A damaged/truncated cache archive is detected via the manifest size
        // and rebuilt instead of being handed to the engine.
        fs::write(&campaign.archive_path, b"truncated").unwrap();
        let repaired = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert!(fs::metadata(&repaired.archive_path).unwrap().len() > 9);
        let repaired_zmapinfo =
            String::from_utf8(read_zip_entry(&repaired.archive_path, "ZMAPINFO")).unwrap();
        assert!(repaired_zmapinfo.contains("map WLP00001 \"Hangar Redux\""));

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

        let manifest: CampaignManifest =
            serde_json::from_slice(&fs::read(campaign.archive_path.with_extension("key")).unwrap())
                .unwrap();
        assert_eq!(manifest.playlist_name, "Weekend Run");
        assert_eq!(manifest.map_count, 3);
        assert_eq!(manifest.game, "doom2");
        assert_eq!(manifest.entries.len(), 3);
        assert_eq!(
            manifest.archive_size,
            fs::metadata(&campaign.archive_path).unwrap().len()
        );

        remove_cached_playlist_campaign(&paths, "playlist1");
        assert!(!campaign.archive_path.exists());
        assert!(!campaign.archive_path.with_extension("key").exists());
    }

    #[test]
    fn groups_multiple_maps_from_one_wad_and_prunes_orphaned_cache_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let cache = paths.cache_dir.join("playlists");
        fs::create_dir_all(&cache).unwrap();
        let orphan_pk3 = cache.join("deleted--doom2.pk3");
        let orphan_key = cache.join("deleted--doom2.key");
        fs::write(&orphan_pk3, b"old").unwrap();
        fs::write(&orphan_key, b"old").unwrap();

        let multi = dir.path().join("multi.wad");
        let mapinfo = br#"
            map MAP01 "First Map"
            {
                music = "D_STALKS"
            }
            map MAP02 "Second Map"
            {
                music = "D_COUNTD"
            }
        "#;
        fs::write(
            &multi,
            write_wad_bytes(&[
                ("MAP01", &[]),
                ("THINGS", b"A-THINGS"),
                ("MAP02", &[]),
                ("THINGS", b"B-THINGS"),
                ("MAPINFO", mapinfo),
            ]),
        )
        .unwrap();
        let mut state = AppState::default();
        state
            .map_playlists
            .push(playlist(vec![(&multi, "MAP01"), (&multi, "MAP02")]));
        let profile = test_profile();
        let iwad = test_iwad(GameFamily::Doom2);
        let campaign = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert_eq!(campaign.map_count, 2);
        assert!(!orphan_pk3.exists());
        assert!(!orphan_key.exists());

        let first = read_zip_entry(&campaign.archive_path, "maps/WLP00001.wad");
        let lumps = parse_wad_directory_bytes(&first, Path::new("wrapper")).unwrap();
        assert_eq!(
            &first[lumps[1].offset..lumps[1].offset + lumps[1].size],
            b"A-THINGS"
        );
        let second = read_zip_entry(&campaign.archive_path, "maps/WLP00002.wad");
        let lumps = parse_wad_directory_bytes(&second, Path::new("wrapper")).unwrap();
        assert_eq!(
            &second[lumps[1].offset..lumps[1].offset + lumps[1].size],
            b"B-THINGS"
        );
        let zmapinfo =
            String::from_utf8(read_zip_entry(&campaign.archive_path, "ZMAPINFO")).unwrap();
        assert!(zmapinfo.contains("map WLP00001 \"First Map\""));
        assert!(zmapinfo.contains("music = \"D_STALKS\""));
        assert!(zmapinfo.contains("map WLP00002 \"Second Map\""));
        assert!(zmapinfo.contains("music = \"D_COUNTD\""));
    }

    #[test]
    fn extracts_multiple_maps_from_pk7_in_one_streaming_pass() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let src = dir.path().join("pk7src");
        fs::create_dir_all(src.join("maps")).unwrap();
        fs::write(src.join("maps/a.wad"), map_wad("MAP01", b"PK7-A", &[])).unwrap();
        fs::write(src.join("maps/b.wad"), map_wad("MAP02", b"PK7-B", &[])).unwrap();
        fs::write(
            src.join("MAPINFO"),
            b"map MAP01 \"PK7 First\"\n{\n music = \"D_STALKS\"\n}\nmap MAP02 \"PK7 Second\"\n{\n}\n",
        )
        .unwrap();
        let pk7 = dir.path().join("maps.pk7");
        sevenz_rust2::compress_to_path(&src, &pk7).unwrap();

        let mut state = AppState::default();
        state
            .map_playlists
            .push(playlist(vec![(&pk7, "MAP01"), (&pk7, "MAP02")]));
        let profile = test_profile();
        let iwad = test_iwad(GameFamily::Doom2);
        let campaign = prepare_playlist_campaign(&state, &profile, &paths, &iwad)
            .unwrap()
            .unwrap();
        assert_eq!(campaign.map_count, 2);
        let first = read_zip_entry(&campaign.archive_path, "maps/WLP00001.wad");
        let lumps = parse_wad_directory_bytes(&first, Path::new("wrapper")).unwrap();
        assert_eq!(
            &first[lumps[1].offset..lumps[1].offset + lumps[1].size],
            b"PK7-A"
        );
        let second = read_zip_entry(&campaign.archive_path, "maps/WLP00002.wad");
        let lumps = parse_wad_directory_bytes(&second, Path::new("wrapper")).unwrap();
        assert_eq!(
            &second[lumps[1].offset..lumps[1].offset + lumps[1].size],
            b"PK7-B"
        );
        let zmapinfo =
            String::from_utf8(read_zip_entry(&campaign.archive_path, "ZMAPINFO")).unwrap();
        assert!(zmapinfo.contains("map WLP00001 \"PK7 First\""));
        assert!(zmapinfo.contains("music = \"D_STALKS\""));
        assert!(zmapinfo.contains("map WLP00002 \"PK7 Second\""));
        let cached = load_source_meta(&source_meta_cache_key(&pk7))
            .expect("PK7 metadata should be cached by stamp");
        assert!(cached.contains_key("MAP01"));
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
        let cached = load_source_meta(&source_meta_cache_key(&pk3))
            .expect("PK3 metadata should be cached by stamp");
        assert!(cached.contains_key("MAP01"));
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
