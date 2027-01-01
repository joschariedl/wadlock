//! Library mutations: adding IWADs, building profiles, managing load order
//! and keeping automatic artwork in sync.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use log::warn;
use uuid::Uuid;

use crate::artwork::{
    ARTWORK_VERSION, ArtSource, ProfileArtwork, ProfileArtworkChoices, auto_art_for_iwad,
    auto_art_for_profile_with_background, save_custom_background, save_custom_banner,
    save_custom_icon,
};
use crate::model::{
    ActivePlay, AppState, GameFamily, Iwad, IwadSource, MAP_SCAN_VERSION, MapPackName, MapPlaylist,
    MapPlaylistEntry, ModEntry, ModKind, ModPackName, Profile, ProfileSource,
};
use crate::paths::AppPaths;
use crate::util::{
    FileStamp, ensure_dir, file_stamp, hash_file, now_unix, parallel_map, title_from_path,
    truncate_chars,
};
use crate::wad::{ModInfo, WadKind, inspect_iwad, inspect_mod};

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn friendly_iwad_name(path: &Path) -> String {
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match file.as_str() {
        "doom.wad" | "doom1.wad" | "doomu.wad" => "DOOM".to_string(),
        "doom2.wad" => "DOOM II".to_string(),
        "tnt.wad" => "Final Doom: TNT: Evilution".to_string(),
        "plutonia.wad" => "Final Doom: The Plutonia Experiment".to_string(),
        "freedoom1.wad" => "Freedoom: Phase 1".to_string(),
        "freedoom2.wad" => "Freedoom: Phase 2".to_string(),
        "freedm.wad" => "FreeDM".to_string(),
        "heretic.wad" | "heretic1.wad" => "Heretic".to_string(),
        "hexen.wad" => "Hexen".to_string(),
        "strife1.wad" | "strife0.wad" => "Strife".to_string(),
        "chex.wad" => "Chex Quest".to_string(),
        _ => {
            let title = title_from_path(path);
            if title == "Untitled" {
                "Imported IWAD".to_string()
            } else {
                title
            }
        }
    }
}

/// Inspect an IWAD, hash it and generate its automatic artwork without
/// touching `AppState`. Safe to run on a background worker; install the result
/// with [`add_prepared_iwad`].
pub fn prepare_iwad(
    paths: &AppPaths,
    path: &Path,
    source: IwadSource,
    name: Option<&str>,
    version: Option<&str>,
) -> Result<Iwad> {
    paths.ensure()?;
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("Couldn't access IWAD {}", path.display()))?;
    let info = inspect_iwad(&canonical)?;
    let size = fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
    let sha256 = hash_file(&canonical).ok();
    let standalone = info.iwad_info.is_some();
    let info_name = info
        .iwad_info
        .as_ref()
        .and_then(|iwad| iwad.display_name())
        .map(|name| truncate_chars(name, 80));

    let game = if info.game != GameFamily::Unknown {
        info.game
    } else if info.map_family() != GameFamily::Unknown {
        info.map_family()
    } else {
        GameFamily::from_filename(&canonical.to_string_lossy())
    };

    let id = new_id();
    let label = name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(info_name)
        .unwrap_or_else(|| friendly_iwad_name(&canonical));

    let (banner, icon) = match auto_art_for_iwad(paths, &id, &canonical) {
        Ok(art) => (Some(art.banner), Some(art.icon)),
        Err(err) => {
            warn!(
                "Couldn't generate artwork for {}: {err:#}",
                canonical.display()
            );
            (None, None)
        }
    };

    Ok(Iwad {
        id,
        name: label,
        path: canonical,
        game,
        standalone,
        source,
        version: version.map(str::to_string),
        size,
        sha256,
        banner,
        icon,
        artwork_version: ARTWORK_VERSION,
        added_at: now_unix(),
    })
}

/// Register a prepared IWAD after rejecting duplicate canonical paths.
pub fn add_prepared_iwad(state: &mut AppState, iwad: Iwad) -> Result<()> {
    if let Some(existing) = state.iwads.iter().find(|w| w.path == iwad.path) {
        bail!(
            "This game IWAD is already in the library as '{}'.",
            existing.name
        );
    }
    state.iwads.push(iwad);
    Ok(())
}

/// Register an IWAD. `name`/`version` let catalog installs (Freedoom) provide
/// exact labels; imports fall back to a filename-derived title.
pub fn add_iwad(
    state: &mut AppState,
    paths: &AppPaths,
    path: &Path,
    source: IwadSource,
    name: Option<&str>,
    version: Option<&str>,
) -> Result<Iwad> {
    paths.ensure()?;
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("Couldn't access game IWAD {}", path.display()))?;
    if let Some(existing) = state.iwads.iter().find(|w| w.path == canonical) {
        bail!(
            "This game IWAD is already in the library as '{}'.",
            existing.name
        );
    }
    let iwad = prepare_iwad(paths, &canonical, source, name, version)?;
    state.iwads.push(iwad.clone());
    Ok(iwad)
}

/// Validate and hash one mod file. Safe to run on a background thread; the
/// resulting entry can be installed with [`add_prepared_mod_without_art`].
pub fn prepare_mod_entry(path: &Path) -> Result<ModEntry> {
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("Couldn't access mod file {}", path.display()))?;
    let kind = ModKind::from_path(&canonical);
    if !kind.extension_allowed() {
        bail!(
            "{} isn't a supported mod type. Use WAD, PK3/IPK3/PKE/ZIP, PK7, DEH or BEX.",
            canonical.display()
        );
    }
    let info = inspect_mod(&canonical);
    if kind == ModKind::Wad {
        if let Some(err) = info.error.as_deref() {
            bail!("{} isn't a readable WAD: {err}", canonical.display());
        }
        if info.header == Some(WadKind::Iwad) {
            bail!(
                "{} is a game IWAD, not a mod. Add game IWADs in Engine & IWADs.",
                canonical.display()
            );
        }
    }
    if info.iwad_info.is_some() && kind != ModKind::Wad {
        bail!(
            "{} is a standalone game IWAD, not a mod. Add it in Engine & IWADs.",
            canonical.display()
        );
    }
    let stamp = file_stamp(&canonical);
    let size = stamp
        .map(|stamp| stamp.len)
        .unwrap_or_else(|| fs::metadata(&canonical).map(|meta| meta.len()).unwrap_or(0));
    let sha256 = hash_file(&canonical).ok();
    Ok(ModEntry {
        path: canonical,
        enabled: true,
        kind,
        title: None,
        sha256,
        size,
        file_mtime: stamp.and_then(|stamp| stamp.modified),
        file_ctime: stamp.and_then(|stamp| stamp.changed),
        note: String::new(),
        maps: info.maps.clone(),
        map_family: info.map_family(),
        map_only: info.is_map_only(),
        map_scan_version: MAP_SCAN_VERSION,
        playlist_managed: false,
    })
}

/// Metadata refreshed for one modified mod file. Applied to `AppState` on the
/// UI thread after the background compatibility scan finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModMetadataUpdate {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: Option<String>,
    pub file_mtime: Option<u64>,
    pub file_ctime: Option<u64>,
    pub maps: Vec<String>,
    pub map_family: GameFamily,
    pub map_only: bool,
    pub map_scan_version: u8,
    /// True when the rehashed file's SHA-256 differs from the stored one (or
    /// no prior hash existed); false for timestamp-only changes/backfill.
    pub content_changed: bool,
}

/// Result of relinking one missing mod/map path to a replacement file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelinkOutcome {
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    pub profiles: Vec<String>,
    pub playlist_entries: usize,
    pub library_updated: bool,
}

fn apply_prepared_mod_fields(target: &mut ModEntry, prepared: &ModEntry) {
    target.path = prepared.path.clone();
    target.kind = prepared.kind;
    target.sha256 = prepared.sha256.clone();
    target.size = prepared.size;
    target.file_mtime = prepared.file_mtime;
    target.file_ctime = prepared.file_ctime;
    target.maps = prepared.maps.clone();
    target.map_family = prepared.map_family;
    target.map_only = prepared.map_only;
    target.map_scan_version = prepared.map_scan_version;
}

/// Point every reference to a missing mod/map file at a prepared replacement
/// file. Profiles, the shared Mod/Map Library and map playlists are all
/// updated together so relinking a single missing row repairs every place it
/// is used. Custom titles, notes and profile enable toggles are preserved.
fn relink_profile_entries(
    entries: &mut Vec<ModEntry>,
    old_path: &Path,
    new_path: &Path,
    relinked: &ModEntry,
    existing_new: bool,
    converted: &mut bool,
    old_enabled: &mut bool,
) -> bool {
    let mut changed = false;
    let mut kept = Vec::with_capacity(entries.len());
    for mut entry in entries.drain(..) {
        if entry.path == old_path {
            changed = true;
            *old_enabled |= entry.enabled;
            if old_path == new_path {
                apply_prepared_mod_fields(&mut entry, relinked);
                kept.push(entry);
            } else if !existing_new && !*converted {
                apply_prepared_mod_fields(&mut entry, relinked);
                kept.push(entry);
                *converted = true;
            }
        } else {
            kept.push(entry);
        }
    }
    *entries = kept;
    changed
}

pub fn apply_relink_mod(
    state: &mut AppState,
    old_path: &Path,
    mut prepared: ModEntry,
    require_maps: bool,
) -> Result<RelinkOutcome> {
    let new_path = fs::canonicalize(&prepared.path).with_context(|| {
        format!(
            "Couldn't access replacement file {}",
            prepared.path.display()
        )
    })?;
    prepared.path = new_path.clone();
    if !prepared.path.is_file() {
        bail!(
            "The replacement file is missing: {}",
            prepared.path.display()
        );
    }
    if require_maps && prepared.maps.is_empty() {
        bail!(
            "No map slots were found in {}. Choose a WAD, PK3/ZIP or PK7 file that contains maps.",
            prepared.path.display()
        );
    }
    let mut missing_slots = Vec::new();
    for playlist in &state.map_playlists {
        for entry in &playlist.entries {
            if entry.path == old_path
                && !prepared
                    .maps
                    .iter()
                    .any(|map| map.eq_ignore_ascii_case(&entry.map))
            {
                missing_slots.push(format!("{} ({})", playlist.name, entry.map));
            }
        }
    }
    if !missing_slots.is_empty() {
        bail!(
            "{} doesn't contain the map slot{} this playlist uses: {}. Choose a replacement with those maps or edit the playlist first.",
            prepared.path.display(),
            if missing_slots.len() == 1 { "" } else { "s" },
            missing_slots.join(", ")
        );
    }

    let old_library = state
        .mod_library
        .iter()
        .find(|entry| entry.path == old_path)
        .cloned();
    let old_profile_entry = state
        .profiles
        .iter()
        .flat_map(|profile| profile.all_mods())
        .find(|entry| entry.path == old_path)
        .cloned();
    let old_playlist_entry = state
        .map_playlists
        .iter()
        .flat_map(|playlist| playlist.entries.iter())
        .any(|entry| entry.path == old_path);
    if old_library.is_none() && old_profile_entry.is_none() && !old_playlist_entry {
        bail!("This file is no longer referenced by WADlock.");
    }

    let old_meta = old_library.as_ref().or(old_profile_entry.as_ref());
    let mut relinked = prepared;
    relinked.enabled = true;
    if let Some(old) = old_meta {
        relinked.title = old.title.clone();
        relinked.note = old.note.clone();
    }

    let mut touched_profiles = Vec::new();
    for profile in &mut state.profiles {
        let existing_new = old_path != new_path && profile.contains_mod_path(&new_path);
        let mut converted = false;
        let mut old_enabled = false;
        let changed_mods = relink_profile_entries(
            &mut profile.mods,
            old_path,
            &new_path,
            &relinked,
            existing_new,
            &mut converted,
            &mut old_enabled,
        );
        let changed_maps = relink_profile_entries(
            &mut profile.map_files,
            old_path,
            &new_path,
            &relinked,
            existing_new,
            &mut converted,
            &mut old_enabled,
        );
        if changed_mods || changed_maps {
            if existing_new {
                for entry in profile.all_mods_mut() {
                    if entry.path == new_path {
                        entry.enabled |= old_enabled;
                        apply_prepared_mod_fields(entry, &relinked);
                    }
                }
            }
            profile.touch();
            touched_profiles.push(profile.id.clone());
        }
    }

    let mut playlist_entries = 0usize;
    if old_path != new_path {
        for playlist in &mut state.map_playlists {
            for entry in &mut playlist.entries {
                if entry.path == old_path {
                    entry.path = new_path.clone();
                    playlist_entries += 1;
                }
            }
        }
    }

    let old_library_pos = state
        .mod_library
        .iter()
        .position(|entry| entry.path == old_path);
    let mut library_updated = false;
    if old_path == new_path {
        if let Some(entry) = state
            .mod_library
            .iter_mut()
            .find(|entry| entry.path == new_path)
        {
            apply_prepared_mod_fields(entry, &relinked);
            library_updated = true;
        } else {
            state.mod_library.push(relinked.clone());
            library_updated = true;
        }
    } else {
        let removed_library = old_library_pos.map(|pos| state.mod_library.remove(pos));
        if let Some(entry) = state
            .mod_library
            .iter_mut()
            .find(|entry| entry.path == new_path)
        {
            if entry.title.is_none()
                && removed_library
                    .as_ref()
                    .and_then(|old| old.title.clone())
                    .is_some()
            {
                entry.title = removed_library.as_ref().and_then(|old| old.title.clone());
            }
            if entry.note.trim().is_empty()
                && let Some(old) = removed_library.as_ref()
                && !old.note.trim().is_empty()
            {
                entry.note = old.note.clone();
            }
            apply_prepared_mod_fields(entry, &relinked);
            library_updated = true;
        } else if removed_library.is_some()
            || old_profile_entry.is_some()
            || !touched_profiles.is_empty()
            || playlist_entries > 0
        {
            state.mod_library.push(relinked);
            library_updated = true;
        }
    }

    Ok(RelinkOutcome {
        old_path: old_path.to_path_buf(),
        new_path,
        profiles: touched_profiles,
        playlist_entries,
        library_updated,
    })
}

/// Point a missing IWAD at a prepared replacement file while keeping its id,
/// name, source, profile links and artwork metadata coherent. Returns the
/// profiles that reference this IWAD so the caller can refresh reports/art.
pub fn apply_relink_iwad(
    state: &mut AppState,
    iwad_id: &str,
    prepared: Iwad,
) -> Result<Vec<String>> {
    let new_path = fs::canonicalize(&prepared.path).with_context(|| {
        format!(
            "Couldn't access replacement IWAD {}",
            prepared.path.display()
        )
    })?;
    if let Some(other) = state
        .iwads
        .iter()
        .find(|iwad| iwad.id != iwad_id && iwad.path == new_path)
    {
        bail!("That IWAD is already in the library as '{}'.", other.name);
    }
    let index = state
        .iwads
        .iter()
        .position(|iwad| iwad.id == iwad_id)
        .context("Game IWAD not found")?;
    let old = &mut state.iwads[index];
    old.path = new_path;
    old.game = prepared.game;
    old.standalone = prepared.standalone;
    old.size = prepared.size;
    old.sha256 = prepared.sha256;
    old.banner = prepared.banner;
    old.icon = prepared.icon;
    old.artwork_version = prepared.artwork_version;
    if old.version.is_none() {
        old.version = prepared.version;
    }
    Ok(state
        .profiles
        .iter()
        .filter(|profile| profile.iwad_id.as_deref() == Some(iwad_id))
        .map(|profile| profile.id.clone())
        .collect())
}

/// One refreshed metadata update plus the full inspection result reused by
/// the compatibility pass so changed files are only inspected once.
#[derive(Debug, Clone)]
pub struct RefreshedModMetadata {
    pub update: ModMetadataUpdate,
    pub info: ModInfo,
}

/// Rehash and inspect mod files whose size or timestamps no longer match the
/// metadata stored at import/last refresh. Work runs across up to four
/// bounded worker threads; results keep loadout order. Readable legacy entries
/// without timestamp metadata are adopted without forcing a rehash when their
/// size still matches.
pub fn refresh_changed_mod_metadata_with_info(profile: &mut Profile) -> Vec<RefreshedModMetadata> {
    struct Pending {
        index: usize,
        stamp: FileStamp,
        hash_needed: bool,
    }
    let pending: Vec<Pending> = (0..profile.all_mods_len())
        .filter_map(|index| {
            let entry = profile.all_mod_at(index)?;
            let stamp = file_stamp(&entry.path)?;
            let legacy_unknown_mtime = entry.file_mtime.is_none() && entry.file_ctime.is_none();
            let hash_needed = entry.sha256.is_none()
                || entry.size != stamp.len
                || (!legacy_unknown_mtime
                    && (entry.file_mtime != stamp.modified || entry.file_ctime != stamp.changed));
            let metadata_changed = entry.size != stamp.len
                || entry.file_mtime != stamp.modified
                || entry.file_ctime != stamp.changed;
            (hash_needed || metadata_changed).then_some(Pending {
                index,
                stamp,
                hash_needed,
            })
        })
        .collect();
    if pending.is_empty() {
        return Vec::new();
    }
    let refreshed: Vec<RefreshedModMetadata> = parallel_map(&pending, |pending| {
        let entry = profile
            .all_mod_at(pending.index)
            .expect("pending index came from the profile");
        let previous_hash = entry.sha256.clone();
        let info = inspect_mod(&entry.path);
        let sha256 = if pending.hash_needed {
            match hash_file(&entry.path) {
                Ok(hash) => Some(hash),
                Err(err) => {
                    warn!(
                        "Couldn't rehash modified mod {}: {err:#}",
                        entry.path.display()
                    );
                    None
                }
            }
        } else {
            previous_hash.clone()
        };
        let content_changed = pending.hash_needed && sha256 != previous_hash;
        let update = ModMetadataUpdate {
            path: entry.path.clone(),
            size: pending.stamp.len,
            sha256,
            file_mtime: pending.stamp.modified,
            file_ctime: pending.stamp.changed,
            maps: info.maps.clone(),
            map_family: info.map_family(),
            map_only: info.is_map_only(),
            map_scan_version: MAP_SCAN_VERSION,
            content_changed,
        };
        RefreshedModMetadata { update, info }
    });
    for (pending, refreshed) in pending.iter().zip(refreshed.iter()) {
        let entry = profile
            .all_mod_at_mut(pending.index)
            .expect("pending index came from the profile");
        entry.size = refreshed.update.size;
        entry.sha256 = refreshed.update.sha256.clone();
        entry.file_mtime = refreshed.update.file_mtime;
        entry.file_ctime = refreshed.update.file_ctime;
        entry.maps = refreshed.update.maps.clone();
        entry.map_family = refreshed.update.map_family;
        entry.map_only = refreshed.update.map_only;
        entry.map_scan_version = refreshed.update.map_scan_version;
    }
    refreshed
}

/// Rehash mod files whose size or timestamps no longer match the metadata
/// stored at import/last refresh. Intended for a background worker before
/// compatibility scanning; returns only entries that changed.
pub fn refresh_changed_mod_metadata(profile: &mut Profile) -> Vec<ModMetadataUpdate> {
    refresh_changed_mod_metadata_with_info(profile)
        .into_iter()
        .map(|refreshed| refreshed.update)
        .collect()
}

/// Synchronize the shared mod metadata library from profile entries, filling
/// missing library entries without discarding existing hashes/timestamps.
pub fn populate_mod_library(state: &mut AppState) {
    let mut library = std::mem::take(&mut state.mod_library);
    for entry in &mut library {
        entry.enabled = true;
    }
    // Index the library once so loading many profiles does not rescan it for
    // every loadout entry.
    let mut index: HashMap<PathBuf, usize> = HashMap::with_capacity(library.len());
    for (position, entry) in library.iter().enumerate() {
        index.entry(entry.path.clone()).or_insert(position);
    }
    for profile in &state.profiles {
        for entry in profile.all_mods() {
            if let Some(&position) = index.get(&entry.path) {
                let existing = &mut library[position];
                if existing.sha256.is_none() && entry.sha256.is_some() {
                    existing.sha256 = entry.sha256.clone();
                }
                if existing.size == 0 && entry.size > 0 {
                    existing.size = entry.size;
                }
                if existing.file_mtime.is_none() {
                    existing.file_mtime = entry.file_mtime;
                }
                if existing.file_ctime.is_none() {
                    existing.file_ctime = entry.file_ctime;
                }
                if existing.maps.is_empty() && !entry.maps.is_empty() {
                    existing.maps = entry.maps.clone();
                }
                if existing.map_family == GameFamily::Unknown
                    && entry.map_family != GameFamily::Unknown
                {
                    existing.map_family = entry.map_family;
                }
                if existing.map_scan_version < entry.map_scan_version {
                    existing.maps = entry.maps.clone();
                    existing.map_family = entry.map_family;
                    existing.map_only = entry.map_only;
                    existing.map_scan_version = entry.map_scan_version;
                }
            } else {
                let mut copy = entry.clone();
                copy.enabled = true;
                copy.playlist_managed = false;
                let position = library.len();
                index.insert(copy.path.clone(), position);
                library.push(copy);
            }
        }
    }
    state.mod_library = library;
}

fn upsert_library_entry(state: &mut AppState, entry: &ModEntry) {
    let mut lib = entry.clone();
    lib.enabled = true;
    lib.playlist_managed = false;
    if let Some(existing) = state
        .mod_library
        .iter_mut()
        .find(|existing| existing.path == lib.path)
    {
        *existing = lib;
    } else {
        state.mod_library.push(lib);
    }
}

/// Library mods not yet in this profile and still present on disk.
pub fn library_candidates_for_profile(state: &AppState, profile: &Profile) -> Vec<ModEntry> {
    let profile_paths: HashSet<&Path> = profile
        .all_mods()
        .map(|entry| entry.path.as_path())
        .collect();
    let mut out: Vec<ModEntry> = state
        .mod_library
        .iter()
        .filter(|entry| {
            entry.path.is_file() && !entry.map_only && !profile_paths.contains(entry.path.as_path())
        })
        .cloned()
        .map(|mut entry| {
            entry.enabled = true;
            entry
        })
        .collect();
    out.sort_by_cached_key(|entry| (entry.display_name().to_lowercase(), entry.path.clone()));
    out
}

/// Return a reusable library entry when the file's current size/timestamps
/// still match the stored metadata and a hash is known. Changed/unknown files
/// return `None` so the caller hashes them fresh off-thread.
pub fn reusable_library_entry(state: &AppState, path: &Path) -> Option<ModEntry> {
    let canonical = fs::canonicalize(path).ok()?;
    let entry = state
        .mod_library
        .iter()
        .find(|entry| entry.path == canonical)?;
    let stamp = file_stamp(&entry.path)?;
    let metadata_matches = entry.sha256.is_some()
        && entry.size == stamp.len
        && entry
            .file_mtime
            .is_none_or(|mtime| Some(mtime) == stamp.modified)
        && entry
            .file_ctime
            .is_none_or(|ctime| Some(ctime) == stamp.changed);
    metadata_matches.then(|| {
        let mut copy = entry.clone();
        copy.enabled = true;
        copy
    })
}

/// Add an already-known library mod to a profile without rehashing it or
/// changing the shared metadata library.
pub fn add_library_mod_without_art(
    state: &mut AppState,
    profile_id: &str,
    path: &Path,
) -> Result<()> {
    let mut entry = state
        .mod_library
        .iter()
        .find(|entry| entry.path == path)
        .cloned()
        .context("That mod is no longer in the library.")?;
    if !entry.path.is_file() {
        bail!("The mod file is missing: {}", entry.path.display());
    }
    entry.enabled = true;
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    if profile.contains_mod_path(&entry.path) {
        bail!("That file is already in this profile.");
    }
    profile.mods.push(entry);
    profile.touch();
    Ok(())
}

/// Add a Map Library file to a profile's hidden map-file list (selected from
/// the profile Maps tab). It loads with the profile but stays out of Loadout.
pub fn add_profile_map_file(state: &mut AppState, profile_id: &str, path: &Path) -> Result<()> {
    let mut entry = state
        .mod_library
        .iter()
        .find(|entry| entry.path == path)
        .cloned()
        .context("That map file is no longer in the Map Library.")?;
    if !entry.path.is_file() {
        bail!("The map file is missing: {}", entry.path.display());
    }
    entry.enabled = true;
    entry.playlist_managed = false;
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    if profile
        .mods
        .iter()
        .any(|existing| existing.path == entry.path)
    {
        bail!("That file is already in this profile's loadout.");
    }
    if let Some(existing) = profile
        .map_files
        .iter_mut()
        .find(|existing| existing.path == entry.path)
    {
        existing.enabled = true;
        existing.maps = entry.maps.clone();
        existing.map_family = entry.map_family;
        existing.map_only = entry.map_only;
        existing.map_scan_version = entry.map_scan_version;
    } else {
        profile.map_files.push(entry);
    }
    profile.touch();
    Ok(())
}

/// Enable or disable one profile map file selected in the Maps tab.
pub fn set_profile_map_file_enabled(
    state: &mut AppState,
    profile_id: &str,
    index: usize,
    enabled: bool,
) -> Result<()> {
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let entry = profile
        .map_files
        .get_mut(index)
        .context("That map file is no longer selected for this profile.")?;
    entry.enabled = enabled;
    profile.touch();
    Ok(())
}

/// Apply externally refreshed mod metadata across the shared mod library and
/// every profile that uses the same path. Returns the touched profile ids.
fn apply_mod_metadata_fields(target: &mut ModEntry, update: &ModMetadataUpdate) -> bool {
    if target.sha256 == update.sha256
        && target.size == update.size
        && target.file_mtime == update.file_mtime
        && target.file_ctime == update.file_ctime
        && target.maps == update.maps
        && target.map_family == update.map_family
        && target.map_only == update.map_only
        && target.map_scan_version == update.map_scan_version
    {
        return false;
    }
    target.sha256 = update.sha256.clone();
    target.size = update.size;
    target.file_mtime = update.file_mtime;
    target.file_ctime = update.file_ctime;
    target.maps = update.maps.clone();
    target.map_family = update.map_family;
    target.map_only = update.map_only;
    target.map_scan_version = update.map_scan_version;
    true
}

pub fn apply_mod_metadata_updates(
    state: &mut AppState,
    updates: &[ModMetadataUpdate],
) -> Vec<String> {
    if updates.is_empty() {
        return Vec::new();
    }
    let update_by_path: HashMap<&Path, &ModMetadataUpdate> = updates
        .iter()
        .map(|update| (update.path.as_path(), update))
        .collect();
    let mut library_index: HashMap<PathBuf, usize> =
        HashMap::with_capacity(state.mod_library.len());
    for (position, entry) in state.mod_library.iter().enumerate() {
        library_index.entry(entry.path.clone()).or_insert(position);
    }
    for update in updates {
        if let Some(&position) = library_index.get(&update.path) {
            apply_mod_metadata_fields(&mut state.mod_library[position], update);
        }
    }
    let mut changed_profiles = Vec::new();
    for profile in &mut state.profiles {
        let mut changed = false;
        for entry in profile.all_mods_mut() {
            if let Some(update) = update_by_path.get(entry.path.as_path()) {
                changed |= apply_mod_metadata_fields(entry, update);
            }
        }
        if changed {
            profile.touch();
            changed_profiles.push(profile.id.clone());
        }
    }
    changed_profiles
}
/// True when the file's current size/timestamps no longer match the metadata
/// stored for this mod entry (the next background scan refreshes it).
pub fn mod_changed_on_disk(entry: &ModEntry) -> bool {
    let Some(stamp) = file_stamp(&entry.path) else {
        return false;
    };
    entry.size != stamp.len
        || entry
            .file_mtime
            .is_some_and(|mtime| Some(mtime) != stamp.modified)
        || entry
            .file_ctime
            .is_some_and(|ctime| Some(ctime) != stamp.changed)
}

/// Install a prepared mod entry into the shared mods library without adding
/// it to a profile. Rejects missing files and updates existing entries in place.
pub fn add_prepared_library_mod(state: &mut AppState, entry: ModEntry) -> Result<()> {
    if !entry.path.is_file() {
        bail!("The mod file is missing: {}", entry.path.display());
    }
    upsert_library_entry(state, &entry);
    Ok(())
}

/// How many profiles currently contain this canonical mod path.
pub fn library_mod_usage(state: &AppState, path: &Path) -> usize {
    state
        .profiles
        .iter()
        .filter(|profile| profile.contains_mod_path(path))
        .count()
}

/// Result of forgetting one or more shared Mod/Map Library files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForgetFilesOutcome {
    /// Canonical library paths removed from the shared metadata cache.
    pub forgotten: Vec<PathBuf>,
    /// Removed files that exist in both the Mod and Map Library.
    pub hybrid_files: usize,
    /// Profiles whose loadout or map selection changed.
    pub changed_profiles: Vec<String>,
    /// Profiles reset to Manual map selection + Default (menu).
    pub reset_profile_maps: Vec<String>,
    /// Entries removed from visible profile loadouts.
    pub removed_loadout_entries: usize,
    /// Entries removed from profile map-file lists (including cleared playlist-managed maps).
    pub removed_profile_map_entries: usize,
    /// Entries removed from map playlists.
    pub removed_playlist_entries: usize,
    /// Map playlists whose entries changed (the playlists themselves stay).
    pub changed_playlists: Vec<String>,
    /// Custom Map Pack names cleared because their folder lost its last map file.
    pub removed_map_pack_names: usize,
    /// Custom Mod Pack names cleared because their folder lost its last visible mod.
    pub removed_mod_pack_names: usize,
}

struct ForgetPlan {
    removed_entries: Vec<ModEntry>,
    removed_paths: HashSet<PathBuf>,
    changed_playlists: HashSet<String>,
    removed_playlist_entries: usize,
    profile_mod_removals: std::collections::HashMap<String, usize>,
    profile_map_removals: std::collections::HashMap<String, usize>,
    reset_profiles: HashSet<String>,
    map_pack_names_to_remove: HashSet<PathBuf>,
    mod_pack_names_to_remove: HashSet<PathBuf>,
    hybrid_files: usize,
}

fn canonical_forget_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn plan_forget_files(state: &AppState, paths: &[PathBuf]) -> Result<ForgetPlan> {
    let targets: HashSet<PathBuf> = paths
        .iter()
        .map(|path| canonical_forget_path(path))
        .collect();
    let removed_entries: Vec<ModEntry> = state
        .mod_library
        .iter()
        .filter(|entry| targets.contains(&entry.path))
        .cloned()
        .collect();
    if removed_entries.is_empty() {
        bail!("Those files are no longer in the library.");
    }
    let removed_paths: HashSet<PathBuf> = removed_entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    let removed_map_slots: HashSet<String> = removed_entries
        .iter()
        .flat_map(|entry| entry.maps.iter())
        .map(|map| map.to_ascii_uppercase())
        .collect();
    let hybrid_files = removed_entries
        .iter()
        .filter(|entry| !entry.maps.is_empty() && !entry.map_only)
        .count();

    let mut changed_playlists = HashSet::new();
    let mut removed_playlist_entries = 0usize;
    for playlist in &state.map_playlists {
        let removed = playlist
            .entries
            .iter()
            .filter(|entry| removed_paths.contains(&entry.path))
            .count();
        if removed > 0 {
            changed_playlists.insert(playlist.id.clone());
            removed_playlist_entries += removed;
        }
    }

    let mut profile_mod_removals = std::collections::HashMap::new();
    let mut profile_map_removals = std::collections::HashMap::new();
    let mut reset_profiles = HashSet::new();
    for profile in &state.profiles {
        let removed_mods = profile
            .mods
            .iter()
            .filter(|entry| removed_paths.contains(&entry.path))
            .count();
        let selected_playlist_affected = profile
            .launch
            .map_playlist_id
            .as_deref()
            .is_some_and(|id| changed_playlists.contains(id));
        let lost_playlist_managed = profile
            .map_files
            .iter()
            .any(|entry| entry.playlist_managed && removed_paths.contains(&entry.path));
        let selected_map = profile.launch.map.trim().to_ascii_uppercase();
        let had_removed_map_source = profile
            .all_mods()
            .any(|entry| removed_paths.contains(&entry.path) && !entry.maps.is_empty());
        let start_map_removed = !selected_map.is_empty()
            && had_removed_map_source
            && removed_map_slots.contains(&selected_map);
        let reset = selected_playlist_affected || lost_playlist_managed || start_map_removed;
        let removed_maps = profile
            .map_files
            .iter()
            .filter(|entry| {
                removed_paths.contains(&entry.path) || (reset && entry.playlist_managed)
            })
            .count();
        if removed_mods > 0 || removed_maps > 0 || reset {
            if removed_mods > 0 {
                profile_mod_removals.insert(profile.id.clone(), removed_mods);
            }
            if removed_maps > 0 {
                profile_map_removals.insert(profile.id.clone(), removed_maps);
            }
            if reset {
                reset_profiles.insert(profile.id.clone());
            }
        }
    }

    let map_parents: HashSet<PathBuf> = removed_entries
        .iter()
        .filter(|entry| !entry.maps.is_empty())
        .filter_map(|entry| entry.path.parent().map(Path::to_path_buf))
        .collect();
    let mod_parents: HashSet<PathBuf> = removed_entries
        .iter()
        .filter(|entry| !entry.map_only)
        .filter_map(|entry| entry.path.parent().map(Path::to_path_buf))
        .collect();
    let map_pack_names_to_remove: HashSet<PathBuf> = state
        .map_pack_names
        .iter()
        .filter(|pack| {
            map_parents.contains(&pack.path)
                && !state.mod_library.iter().any(|entry| {
                    !removed_paths.contains(&entry.path)
                        && !entry.maps.is_empty()
                        && entry.path.parent() == Some(pack.path.as_path())
                })
        })
        .map(|pack| pack.path.clone())
        .collect();
    let mod_pack_names_to_remove: HashSet<PathBuf> = state
        .mod_pack_names
        .iter()
        .filter(|pack| {
            mod_parents.contains(&pack.path)
                && !state.mod_library.iter().any(|entry| {
                    !removed_paths.contains(&entry.path)
                        && !entry.map_only
                        && entry.path.parent() == Some(pack.path.as_path())
                })
        })
        .map(|pack| pack.path.clone())
        .collect();

    Ok(ForgetPlan {
        removed_entries,
        removed_paths,
        changed_playlists,
        removed_playlist_entries,
        profile_mod_removals,
        profile_map_removals,
        reset_profiles,
        map_pack_names_to_remove,
        mod_pack_names_to_remove,
        hybrid_files,
    })
}

fn forget_outcome_from_plan(state: &AppState, plan: &ForgetPlan) -> ForgetFilesOutcome {
    let mut changed_profiles: Vec<String> = state
        .profiles
        .iter()
        .filter(|profile| {
            plan.profile_mod_removals.contains_key(&profile.id)
                || plan.profile_map_removals.contains_key(&profile.id)
                || plan.reset_profiles.contains(&profile.id)
        })
        .map(|profile| profile.id.clone())
        .collect();
    changed_profiles.sort();
    let mut reset_profile_maps: Vec<String> = plan.reset_profiles.iter().cloned().collect();
    reset_profile_maps.sort();
    let mut changed_playlists: Vec<String> = plan.changed_playlists.iter().cloned().collect();
    changed_playlists.sort();
    ForgetFilesOutcome {
        forgotten: plan
            .removed_entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect(),
        hybrid_files: plan.hybrid_files,
        changed_profiles,
        reset_profile_maps,
        removed_loadout_entries: plan.profile_mod_removals.values().sum(),
        removed_profile_map_entries: plan.profile_map_removals.values().sum(),
        removed_playlist_entries: plan.removed_playlist_entries,
        changed_playlists,
        removed_map_pack_names: plan.map_pack_names_to_remove.len(),
        removed_mod_pack_names: plan.mod_pack_names_to_remove.len(),
    }
}

/// Preview exactly what [`forget_library_files`] would remove/reset without
/// changing any library or profile state.
pub fn preview_forget_library_files(
    state: &AppState,
    paths: &[PathBuf],
) -> Result<ForgetFilesOutcome> {
    let plan = plan_forget_files(state, paths)?;
    Ok(forget_outcome_from_plan(state, &plan))
}

/// Forget one or more shared Mod/Map Library files, removing every profile,
/// map-file and playlist reference along the way. Files on disk are never
/// deleted. Profiles whose selected start map or playlist depends on a
/// forgotten map are reset to Manual map selection and Default (menu).
pub fn forget_library_files(state: &mut AppState, paths: &[PathBuf]) -> Result<ForgetFilesOutcome> {
    let plan = plan_forget_files(state, paths)?;
    let outcome = forget_outcome_from_plan(state, &plan);
    for profile in &mut state.profiles {
        let had_mods = plan.profile_mod_removals.contains_key(&profile.id);
        let had_maps = plan.profile_map_removals.contains_key(&profile.id);
        let reset = plan.reset_profiles.contains(&profile.id);
        if !had_mods && !had_maps && !reset {
            continue;
        }
        profile
            .mods
            .retain(|entry| !plan.removed_paths.contains(&entry.path));
        profile
            .map_files
            .retain(|entry| !plan.removed_paths.contains(&entry.path));
        if reset {
            profile.clear_playlist_map_files();
            profile.launch.map_playlist_id = None;
            profile.launch.map.clear();
        }
        profile.touch();
    }
    for playlist in &mut state.map_playlists {
        playlist
            .entries
            .retain(|entry| !plan.removed_paths.contains(&entry.path));
    }
    state
        .mod_library
        .retain(|entry| !plan.removed_paths.contains(&entry.path));
    state
        .map_pack_names
        .retain(|pack| !plan.map_pack_names_to_remove.contains(&pack.path));
    state
        .mod_pack_names
        .retain(|pack| !plan.mod_pack_names_to_remove.contains(&pack.path));
    Ok(outcome)
}

/// True when the library entry has no hash yet or the file's size/timestamps
/// differ from the stored metadata (a background refresh will rehash it).
pub fn library_entry_needs_refresh(entry: &ModEntry) -> bool {
    entry.sha256.is_none() || mod_changed_on_disk(entry)
}

/// True for WAD/PK3/zip/PK7 entries whose map slots have not been scanned at
/// the current inspection version (including entries created before the Map
/// Library or before PK7 map discovery).
pub fn map_entry_needs_scan(entry: &ModEntry) -> bool {
    entry.map_scan_version < MAP_SCAN_VERSION
        && matches!(entry.kind, ModKind::Wad | ModKind::Archive | ModKind::Pk7)
}

/// Hash one library entry from disk and return the updated metadata. Safe to
/// run on a background job; apply the result with [`apply_mod_metadata_updates`].
pub fn refresh_library_mod_metadata(entry: &ModEntry) -> Result<ModMetadataUpdate> {
    let stamp = file_stamp(&entry.path)
        .with_context(|| format!("Couldn't access mod file {}", entry.path.display()))?;
    let sha256 = Some(hash_file(&entry.path)?);
    let info = inspect_mod(&entry.path);
    Ok(ModMetadataUpdate {
        path: entry.path.clone(),
        size: stamp.len,
        sha256: sha256.clone(),
        file_mtime: stamp.modified,
        file_ctime: stamp.changed,
        maps: info.maps.clone(),
        map_family: info.map_family(),
        map_only: info.is_map_only(),
        map_scan_version: MAP_SCAN_VERSION,
        content_changed: entry.sha256 != sha256,
    })
}

/// Update the user-editable title and note for a Mod Library entry and every
/// profile loadout entry that shares its canonical path. The file itself, path,
/// hash and metadata timestamps are never touched. Returns the number of
/// profiles updated.
pub fn update_mod_text(
    state: &mut AppState,
    path: &Path,
    title: &str,
    note: &str,
) -> Result<usize> {
    let canonical = state
        .mod_library
        .iter()
        .find(|entry| entry.path == path)
        .map(|entry| entry.path.clone())
        .or_else(|| {
            fs::canonicalize(path).ok().filter(|canonical| {
                state
                    .mod_library
                    .iter()
                    .any(|entry| entry.path == *canonical)
            })
        })
        .with_context(|| "That mod is no longer in the Mod Library.")?;
    let title = crate::util::single_line(title, 80);
    let note = crate::util::single_line(note, 300);
    let clean_title = if title.is_empty() { None } else { Some(title) };
    if let Some(entry) = state
        .mod_library
        .iter_mut()
        .find(|entry| entry.path == canonical)
    {
        entry.title = clean_title.clone();
        entry.note = note.clone();
    }
    let mut touched = 0usize;
    for profile in &mut state.profiles {
        let mut changed = false;
        for entry in profile.all_mods_mut() {
            if entry.path == canonical {
                entry.title = clean_title.clone();
                entry.note = note.clone();
                changed = true;
            }
        }
        if changed {
            profile.touch();
            touched += 1;
        }
    }
    Ok(touched)
}

/// Expand dropped files and folders into supported mod files (bounded depth
/// and count, skipping hidden/symlink entries) for drag-and-drop import.
pub fn collect_mod_drop_paths(dropped: &[PathBuf]) -> Vec<PathBuf> {
    const MAX_FILES: usize = 256;
    const MAX_DEPTH: usize = 4;
    fn visit(
        path: &Path,
        depth: usize,
        out: &mut Vec<PathBuf>,
        seen: &mut std::collections::HashSet<PathBuf>,
    ) {
        if out.len() >= MAX_FILES {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        if meta.is_file() {
            if ModKind::from_path(path).extension_allowed() {
                let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                if seen.insert(canonical.clone()) {
                    out.push(canonical);
                }
            }
            return;
        }
        if !meta.is_dir() || depth >= MAX_DEPTH {
            return;
        }
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|child| {
                child
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
            })
            .collect();
        children.sort();
        for child in children {
            visit(&child, depth + 1, out, seen);
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in dropped {
        visit(path, 0, &mut out, &mut seen);
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out
}

fn unique_duplicate_title(state: &AppState, original: &str) -> String {
    let first = truncate_chars(&format!("{original} (copy)"), 80);
    if !state.profiles.iter().any(|p| p.title == first) {
        return first;
    }
    for number in 2..1000 {
        let candidate = truncate_chars(&format!("{original} (copy {number})"), 80);
        if !state.profiles.iter().any(|p| p.title == candidate) {
            return candidate;
        }
    }
    truncate_chars(&format!("{original} (copy {})", now_unix()), 80)
}

/// Duplicate a profile with a new id, copied artwork and fresh save/play
/// state. Mod files/IWADs are reused by path; desktop preference is copied but
/// the new profile has no shortcut file until the caller creates one.
pub fn duplicate_profile(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<Profile> {
    paths.ensure()?;
    let original = state
        .profile(profile_id)
        .with_context(|| "Profile not found.")?
        .clone();
    let new_id = new_id();
    let now = now_unix();
    ensure_profile_dir(paths, &new_id)?;
    let copy_art = |src: &Option<PathBuf>, suffix: &str| -> Option<PathBuf> {
        let src = src.as_ref()?;
        if !src.is_file() {
            return None;
        }
        ensure_dir(&paths.artwork_dir).ok()?;
        let dest = paths
            .artwork_dir
            .join(format!("profile-{new_id}-{suffix}.png"));
        fs::copy(src, &dest).ok()?;
        Some(dest)
    };
    let banner = copy_art(&original.banner, "banner-copy");
    let icon = copy_art(&original.icon, "icon-copy");
    let background = copy_art(&original.background, "background-copy");
    let mut copy = original.clone();
    copy.id = new_id;
    copy.title = unique_duplicate_title(state, &original.title);
    copy.banner = banner;
    copy.icon = icon;
    copy.background = background;
    copy.banner_choices.clear();
    copy.banner_choices_scanned = false;
    copy.selected_banner = original.selected_banner;
    copy.background_choices.clear();
    copy.selected_background = original.selected_background;
    copy.artwork_version = 0;
    copy.created_at = now;
    copy.updated_at = now;
    copy.last_played = None;
    copy.playtime_secs = 0;
    copy.active_play = None;
    copy.ingame_cvars.clear();
    copy.ingame_bindings.clear();
    copy.desktop.desktop_file = None;
    copy.desktop.icon_file = None;
    copy.desktop.desktop_folder_file = None;
    state.profiles.push(copy.clone());
    populate_mod_library(state);
    Ok(copy)
}

/// Create a profile from an IWAD, optional mod files and descriptions.
pub fn create_profile(
    state: &mut AppState,
    paths: &AppPaths,
    title: Option<&str>,
    description: Option<&str>,
    iwad_id: &str,
    mod_paths: &[PathBuf],
    source: ProfileSource,
) -> Result<Profile> {
    paths.ensure()?;
    let iwad = state
        .iwad(iwad_id)
        .with_context(|| format!("Unknown IWAD id '{iwad_id}'"))?
        .clone();
    if !iwad.path.is_file() {
        bail!("The IWAD file is missing: {}", iwad.path.display());
    }

    let mut mods = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in mod_paths {
        let entry = prepare_mod_entry(path)?;
        if seen.insert(entry.path.clone()) {
            mods.push(entry);
        }
    }

    let generated_title = if mods.is_empty() {
        iwad.name.clone()
    } else {
        format!(
            "{} + {}",
            iwad.name,
            title_from_path(&mods.last().unwrap().path)
        )
    };
    let title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 80))
        .unwrap_or_else(|| truncate_chars(&generated_title, 80));
    let description = description.map(str::trim).unwrap_or("").to_string();
    let description = if description.is_empty() {
        if mods.is_empty() {
            format!("{} running on UZDoom.", iwad.name)
        } else {
            format!(
                "{} mod{} on {}.",
                mods.len(),
                if mods.len() == 1 { "" } else { "s" },
                iwad.name
            )
        }
    } else {
        truncate_chars(&description, 600)
    };

    let id = new_id();
    ensure_profile_dir(paths, &id)?;
    let now = now_unix();
    let mut profile = Profile {
        id,
        title,
        description,
        iwad_id: Some(iwad.id.clone()),
        mods,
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
        tags: if iwad.game != GameFamily::Unknown {
            vec![iwad.game.short().to_string()]
        } else {
            Vec::new()
        },
        source: if source == ProfileSource::Custom && mod_paths.is_empty() {
            ProfileSource::IwadOnly
        } else {
            source
        },
        created_at: now,
        updated_at: now,
        last_played: None,
        playtime_secs: 0,
        active_play: None,
        ingame_cvars: Default::default(),
        ingame_bindings: Default::default(),
    };
    refresh_auto_art(&mut profile, &iwad, paths);
    for entry in &profile.mods {
        upsert_library_entry(state, entry);
    }
    state.profiles.push(profile.clone());
    Ok(profile)
}

fn enabled_art_sources(profile: &Profile) -> Vec<ArtSource> {
    // Only visible loadout mods supply profile artwork. Profile map files
    // (including playlist-managed mapsets in `map_files`) are loaded after the
    // mods for maps/resources, but must never replace the profile banner,
    // background or logo artwork when a playlist is applied.
    profile
        .mods
        .iter()
        .filter(|m| m.enabled && !m.map_only)
        .map(|m| ArtSource {
            name: m.display_name(),
            path: m.path.clone(),
        })
        .collect()
}

/// Replace banner/icon with freshly generated art and refresh the extracted
/// banner choices. Callers check `artwork_auto`; this function itself always
/// writes auto art. A previously chosen banner option is preserved when its
/// asset is still present after a loadout change.
pub fn refresh_auto_art(profile: &mut Profile, iwad: &Iwad, paths: &AppPaths) {
    refresh_auto_art_with_iwad(profile, Some(iwad), paths);
}

/// Compute automatic artwork without mutating the profile. Safe to run on a
/// background worker; apply the result on the UI thread with
/// [`apply_profile_art`] once the loadout is still current.
pub fn prepare_profile_art(
    profile: &Profile,
    iwad: Option<&Iwad>,
    paths: &AppPaths,
) -> Result<ProfileArtwork> {
    let mods = enabled_art_sources(profile);
    let iwad_source = iwad.map(|iwad| ArtSource {
        name: iwad.name.clone(),
        path: iwad.path.clone(),
    });
    let background_override = if profile.background_auto {
        None
    } else {
        profile.background.as_deref()
    };
    let custom_logo = crate::artwork::profile_custom_logo_path(paths, &profile.id);
    let (icon_override, header_uses_icon_background) = if profile.icon_bg_header {
        let custom_icon = if profile.icon_auto {
            None
        } else {
            profile.icon.clone().filter(|path| path.is_file())
        };
        (custom_icon, true)
    } else if profile.icon_auto {
        (None, false)
    } else if custom_logo.is_file() {
        (Some(custom_logo), false)
    } else {
        (profile.icon.clone(), false)
    };
    auto_art_for_profile_with_background(
        paths,
        &profile.id,
        iwad_source.as_ref(),
        &mods,
        profile.selected_banner.as_deref(),
        profile.selected_background.as_deref(),
        background_override,
        icon_override.as_deref(),
        header_uses_icon_background,
    )
}

/// Scan enabled mods and the game IWAD for artwork options without replacing
/// the profile's currently active banner, background, icon or hero.
pub fn prepare_profile_art_choices(
    profile: &Profile,
    iwad: Option<&Iwad>,
    paths: &AppPaths,
) -> Result<ProfileArtworkChoices> {
    let mods = enabled_art_sources(profile);
    let iwad_source = iwad.map(|iwad| ArtSource {
        name: iwad.name.clone(),
        path: iwad.path.clone(),
    });
    crate::artwork::scan_profile_art_choices(paths, &profile.id, iwad_source.as_ref(), &mods)
}

/// Apply refreshed artwork option galleries while preserving the profile's
/// currently set artwork paths. Only if a current file has disappeared do we
/// fall back to the matching selected option or the first available choice.
pub fn apply_profile_art_choices(
    profile: &mut Profile,
    result: Result<ProfileArtworkChoices>,
) -> Result<()> {
    match result {
        Ok(art) => {
            let previous_banner = profile.banner.clone();
            let previous_background = profile.background.clone();
            profile.banner_choices = art.banner_choices;
            profile.background_choices = art.background_choices;
            profile.selected_banner = profile
                .selected_banner
                .take()
                .filter(|id| profile.banner_choices.iter().any(|choice| &choice.id == id));
            profile.selected_background = profile.selected_background.take().filter(|id| {
                profile
                    .background_choices
                    .iter()
                    .any(|choice| &choice.id == id)
            });
            if !previous_banner.as_ref().is_some_and(|path| path.is_file()) {
                let fallback = profile
                    .selected_banner
                    .as_ref()
                    .and_then(|id| {
                        profile
                            .banner_choices
                            .iter()
                            .find(|choice| &choice.id == id)
                    })
                    .or_else(|| profile.banner_choices.first())
                    .map(|choice| choice.path.clone());
                if let Some(path) = fallback {
                    profile.banner = Some(path);
                } else {
                    profile.banner = previous_banner;
                }
            }
            if !previous_background
                .as_ref()
                .is_some_and(|path| path.is_file())
            {
                let fallback = profile
                    .selected_background
                    .as_ref()
                    .and_then(|id| {
                        profile
                            .background_choices
                            .iter()
                            .find(|choice| &choice.id == id)
                    })
                    .or_else(|| profile.background_choices.first())
                    .map(|choice| choice.path.clone());
                if let Some(path) = fallback {
                    profile.background = Some(path);
                } else {
                    profile.background = previous_background;
                }
            }
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            Ok(())
        }
        Err(err) => {
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            warn!(
                "Couldn't scan artwork options for profile '{}': {err:#}",
                profile.title
            );
            Err(err)
        }
    }
}

/// Apply artwork produced by [`prepare_profile_art`]. On failure the previous
/// banner/icon are kept, but the profile is marked scanned so it does not loop.
pub fn apply_profile_art(profile: &mut Profile, result: Result<ProfileArtwork>) -> Result<()> {
    match result {
        Ok(art) => {
            let apply_banner = profile.artwork_auto;
            let apply_icon = profile.icon_auto;
            let apply_background = profile.background_auto
                || profile
                    .background
                    .as_ref()
                    .is_none_or(|path| !path.is_file());
            profile.banner_choices = art.choices;
            profile.selected_banner = art.selected_banner;
            profile.background_choices = art.background_choices;
            profile.selected_background = art.selected_background;
            if apply_banner {
                profile.banner = Some(art.banner);
            }
            if apply_icon {
                profile.icon = Some(art.icon);
            }
            if apply_background {
                profile.background = Some(art.background);
                profile.background_auto = true;
            }
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            Ok(())
        }
        Err(err) => {
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            warn!(
                "Couldn't generate artwork for profile '{}': {err:#}",
                profile.title
            );
            Err(err)
        }
    }
}

fn refresh_auto_art_with_iwad(profile: &mut Profile, iwad: Option<&Iwad>, paths: &AppPaths) {
    let result = prepare_profile_art(profile, iwad, paths);
    let _ = apply_profile_art(profile, result);
}

/// Lazily scan banner choices for profiles created before banner-choice
/// extraction existed. Custom banner/icon files and `artwork_auto` are kept
/// untouched when custom art is active.
pub fn ensure_profile_banner_choices(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<()> {
    let Some(profile) = state.profile(profile_id) else {
        return Ok(());
    };
    if profile.banner_choices_scanned && profile.artwork_version >= ARTWORK_VERSION {
        return Ok(());
    }
    let auto = profile.artwork_auto || profile.icon_auto || profile.background_auto;
    let iwad = iwad_for(state, profile).cloned();
    if auto && let Some(iwad) = &iwad {
        let profile = state.profile_mut(profile_id).context("Profile not found")?;
        refresh_auto_art(profile, iwad, paths);
        profile.touch();
        return Ok(());
    }
    let art = prepare_profile_art(
        state.profile(profile_id).context("Profile not found")?,
        iwad.as_ref(),
        paths,
    )?;
    let hero_inputs = {
        let profile = state.profile_mut(profile_id).context("Profile not found")?;
        profile.banner_choices = art.choices;
        profile.selected_banner = art.selected_banner;
        profile.background_choices = art.background_choices;
        profile.selected_background = art.selected_background;
        if profile
            .background
            .as_ref()
            .is_none_or(|path| !path.is_file())
        {
            profile.background_auto = true;
        }
        if profile.background_auto {
            profile.background = Some(art.background);
        }
        if profile.banner.as_ref().is_none_or(|path| !path.is_file()) {
            profile.banner = Some(art.banner);
        }
        if profile.icon.as_ref().is_none_or(|path| !path.is_file()) {
            profile.icon = Some(art.icon);
            profile.icon_auto = true;
        }
        profile.banner_choices_scanned = true;
        profile.artwork_version = ARTWORK_VERSION;
        profile.touch();
        if auto {
            None
        } else {
            let logo = hero_logo_for_profile(paths, profile);
            profile
                .background
                .clone()
                .filter(|path| path.is_file())
                .map(|background| (background, profile.icon.clone(), logo))
        }
    };
    // Custom artwork profiles need a fresh hero pass after migration; keep
    // the extracted WAD logo unless a custom profile icon is active.
    if let Some((background, icon, logo)) = hero_inputs
        && let Err(err) = crate::artwork::refresh_profile_hero(
            paths,
            profile_id,
            &background,
            icon.as_deref(),
            logo.as_deref(),
        )
    {
        warn!("Couldn't render profile hero for '{profile_id}': {err:#}");
    }
    Ok(())
}

/// Switch a profile to one of its extracted banner options. Choosing extracted
/// artwork returns the banner to automatic mode while keeping any custom icon.
pub fn select_profile_banner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    choice_id: &str,
) -> Result<()> {
    let iwad = state.profile(profile_id).and_then(|profile| {
        profile
            .iwad_id
            .as_deref()
            .and_then(|id| state.iwad(id))
            .cloned()
    });
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let Some(choice) = profile
        .banner_choices
        .iter()
        .find(|choice| choice.id == choice_id)
        .cloned()
    else {
        bail!("That banner option is no longer available. Regenerate artwork and try again.");
    };
    let was_auto = profile.artwork_auto;
    profile.selected_banner = Some(choice_id.to_string());
    profile.artwork_auto = true;
    profile.artwork_version = ARTWORK_VERSION;
    if was_auto {
        // Already in automatic mode: switch instantly between the extracted
        // banners without rescanning mods or re-rendering every choice.
        profile.banner = Some(choice.path);
    } else {
        // Leaving custom-banner mode: restore automatic banner art. The
        // refresh respects `icon_auto`, so a custom icon is preserved.
        refresh_auto_art_with_iwad(profile, iwad.as_ref(), paths);
    }
    profile.touch();
    Ok(())
}

/// Switch a profile to one of its extracted background options. Background
/// selection is independent from the banner/icon artwork and keeps the
/// profile's current banner unchanged.
pub fn select_profile_background(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    choice_id: &str,
) -> Result<()> {
    let (background, icon, logo) = {
        let profile = state.profile(profile_id).context("Profile not found")?;
        let Some(choice) = profile
            .background_choices
            .iter()
            .find(|choice| choice.id == choice_id)
            .cloned()
        else {
            bail!(
                "That background option is no longer available. Regenerate artwork and try again."
            );
        };
        let logo = hero_logo_for_profile(paths, profile);
        (choice.path, profile.icon.clone(), logo)
    };
    crate::artwork::refresh_profile_hero(
        paths,
        profile_id,
        &background,
        icon.as_deref(),
        logo.as_deref(),
    )?;
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.selected_background = Some(choice_id.to_string());
    profile.background_auto = true;
    profile.background = Some(background);
    profile.artwork_version = ARTWORK_VERSION;
    profile.touch();
    Ok(())
}

/// Return a profile to automatic background artwork without changing its
/// banner or icon selection. The caller schedules the background refresh.
pub fn reset_profile_background(state: &mut AppState, profile_id: &str) -> Result<()> {
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.background_auto = true;
    profile.selected_background = None;
    // Mark the artwork stale until the scheduled background refresh completes
    // so quitting before it runs is repaired on the next startup.
    profile.artwork_version = 0;
    profile.touch();
    Ok(())
}

/// Record that a profile was launched at `at` (never moves `last_played`
/// backwards) and persist an active play session until the game exits.
pub fn record_play_start(profile: &mut Profile, at: u64) {
    let previous = profile.last_played.unwrap_or(0);
    profile.last_played = Some(previous.max(at));
    profile.active_play = Some(ActivePlay {
        started_at: at,
        owner_pid: std::process::id(),
    });
}

/// Add a completed session's duration to the profile total and clear the
/// active-play marker. Returns true when stored state changed (including
/// clearing a zero-second session marker).
pub fn record_playtime(profile: &mut Profile, secs: u64) -> bool {
    let had_active = profile.active_play.take().is_some();
    if secs > 0 {
        profile.playtime_secs = profile.playtime_secs.saturating_add(secs);
    }
    had_active || secs > 0
}

/// Finalize persisted active-play sessions whose owning WADlock process is no
/// longer alive. This recovers playtime after a crash, kill or force-quit
/// while leaving sessions owned by another live WADlock process (such as a
/// headless shortcut launch) untouched.
pub fn reconcile_unfinished_play_sessions(
    state: &mut AppState,
    now: u64,
    process_alive: impl Fn(u32) -> bool,
) -> bool {
    let mut changed = false;
    for profile in &mut state.profiles {
        let Some(session) = profile.active_play.clone() else {
            continue;
        };
        if session.owner_pid != 0 && process_alive(session.owner_pid) {
            continue;
        }
        let elapsed = now.saturating_sub(session.started_at);
        if session.started_at > profile.last_played.unwrap_or(0) {
            profile.last_played = Some(session.started_at);
        }
        if elapsed > 0 {
            profile.playtime_secs = profile.playtime_secs.saturating_add(elapsed);
        }
        profile.active_play = None;
        changed = true;
    }
    changed
}

/// Kind of missing file being relinked. Used for extension filtering and for
/// remembering the last folder per file type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelinkFileKind {
    Mod,
    Map,
    Iwad,
}

impl RelinkFileKind {
    fn accepts_extension(self, ext: &str) -> bool {
        match self {
            Self::Iwad => matches!(ext, "wad" | "ipk3" | "iwad"),
            Self::Map => matches!(ext, "wad" | "pk3" | "ipk3" | "pke" | "zip" | "pk7"),
            Self::Mod => matches!(
                ext,
                "wad" | "pk3" | "ipk3" | "pke" | "zip" | "pk7" | "deh" | "bex"
            ),
        }
    }
}

/// Maximum number of same-name relink suggestions returned to the UI.
pub const MAX_RELINK_SUGGESTIONS: usize = 6;

/// Search WADlock's known library roots (explicit `library_roots`, folders of
/// registered Mod/Map Library files and IWADs, plus the missing file's old
/// folder) for existing files with the same filename and a compatible
/// extension. Bounded in depth and directory count so it is safe to run when
/// the user clicks Relink.
pub fn find_relink_candidates(
    state: &AppState,
    old_path: &Path,
    kind: RelinkFileKind,
) -> Vec<PathBuf> {
    use std::collections::{HashSet, VecDeque};

    let Some(file_name) = old_path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let wanted = file_name.to_ascii_lowercase();
    if wanted.is_empty() {
        return Vec::new();
    }
    let old_canonical = fs::canonicalize(old_path).ok();

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_root = |path: &Path| {
        if path.is_dir() {
            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
    };
    for root in &state.library_roots {
        push_root(root);
    }
    for entry in &state.mod_library {
        if let Some(parent) = entry.path.parent() {
            push_root(parent);
        }
    }
    for iwad in &state.iwads {
        if let Some(parent) = iwad.path.parent() {
            push_root(parent);
        }
    }
    if let Some(parent) = old_path.parent() {
        push_root(parent);
    }

    const MAX_DIRS: usize = 1200;
    const MAX_DEPTH: usize = 5;
    let mut queue: VecDeque<(PathBuf, usize)> =
        roots.into_iter().map(|root| (root, 0usize)).collect();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut found: Vec<PathBuf> = Vec::new();

    while let Some((dir, depth)) = queue.pop_front() {
        if found.len() >= MAX_RELINK_SUGGESTIONS || visited.len() >= MAX_DIRS {
            break;
        }
        let canonical_dir = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !visited.insert(canonical_dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                if !name.eq_ignore_ascii_case(&wanted) {
                    continue;
                }
                let ext = child
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !kind.accepts_extension(&ext) {
                    continue;
                }
                let canonical = fs::canonicalize(&child).unwrap_or_else(|_| child.clone());
                if old_canonical.as_ref() == Some(&canonical) || found.contains(&canonical) {
                    continue;
                }
                found.push(canonical);
                if found.len() >= MAX_RELINK_SUGGESTIONS {
                    break;
                }
            } else if meta.is_dir() && depth < MAX_DEPTH {
                queue.push_back((child, depth + 1));
            }
        }
    }
    found
}

/// One missing file's same-name matches inside a user-chosen replacement
/// folder. Multiple candidates mean the name was ambiguous; the UI asks the
/// user to pick one manually.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRelinkMatch {
    pub old_path: PathBuf,
    pub candidates: Vec<PathBuf>,
}

/// Recursively match missing file names inside a replacement folder. Matching
/// is case-insensitive and ignores hidden entries and symlinks; the scan is
/// bounded so choosing a very large folder stays responsive.
pub fn find_relink_folder_matches(
    old_paths: &[PathBuf],
    kind: RelinkFileKind,
    folder: &Path,
) -> Result<Vec<FolderRelinkMatch>> {
    use std::collections::{HashMap, HashSet, VecDeque};

    if !folder.is_dir() {
        bail!(
            "The selected replacement folder is missing: {}",
            folder.display()
        );
    }
    if fs::read_dir(folder).is_err() {
        bail!("Couldn't read the selected folder: {}", folder.display());
    }
    const MAX_DIRS: usize = 2000;
    const MAX_DEPTH: usize = 8;
    const MAX_CANDIDATES: usize = 8;

    let mut wanted: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, old_path) in old_paths.iter().enumerate() {
        if let Some(name) = old_path.file_name().and_then(|name| name.to_str()) {
            let lower = name.to_ascii_lowercase();
            if !lower.is_empty() {
                wanted.entry(lower).or_default().push(index);
            }
        }
    }
    let mut candidates: Vec<Vec<PathBuf>> = vec![Vec::new(); old_paths.len()];
    if wanted.is_empty() {
        return Ok(old_paths
            .iter()
            .map(|old_path| FolderRelinkMatch {
                old_path: old_path.clone(),
                candidates: Vec::new(),
            })
            .collect());
    }

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::from([(folder.to_path_buf(), 0usize)]);
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut visited_dirs = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        if visited_dirs >= MAX_DIRS {
            break;
        }
        let canonical_dir = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !visited.insert(canonical_dir) {
            continue;
        }
        visited_dirs += 1;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                let lower = name.to_ascii_lowercase();
                let Some(indices) = wanted.get(&lower) else {
                    continue;
                };
                let ext = child
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !kind.accepts_extension(&ext) {
                    continue;
                }
                let canonical = fs::canonicalize(&child).unwrap_or_else(|_| child.clone());
                for &index in indices {
                    let list = &mut candidates[index];
                    if list.len() < MAX_CANDIDATES && !list.contains(&canonical) {
                        list.push(canonical.clone());
                    }
                }
            } else if meta.is_dir() && depth < MAX_DEPTH {
                queue.push_back((child, depth + 1));
            }
        }
    }
    Ok(old_paths
        .iter()
        .enumerate()
        .map(|(index, old_path)| {
            let mut found = std::mem::take(&mut candidates[index]);
            found.sort();
            FolderRelinkMatch {
                old_path: old_path.clone(),
                candidates: found,
            }
        })
        .collect())
}

/// Display icon path for a profile context. With `with_background` this is
/// the normal generated-background icon; otherwise the transparent logo
/// artifact is used when available (falling back to the normal icon).
pub fn profile_icon_path(
    paths: &AppPaths,
    profile: &Profile,
    with_background: bool,
) -> Option<PathBuf> {
    let icon = profile.icon.as_ref()?;
    if with_background {
        return Some(icon.clone());
    }
    let clear = crate::artwork::profile_clear_icon_path(paths, &profile.id);
    if clear.is_file() {
        return Some(clear);
    }
    let source_logo = if profile.icon_auto {
        crate::artwork::profile_logo_path(paths, &profile.id)
    } else {
        crate::artwork::profile_custom_logo_path(paths, &profile.id)
    };
    if source_logo.is_file()
        && let Some(clear) =
            crate::artwork::ensure_profile_clear_icon(paths, &profile.id, &source_logo)
    {
        return Some(clear);
    }
    Some(icon.clone())
}

fn hero_logo_for_profile(paths: &AppPaths, profile: &Profile) -> Option<PathBuf> {
    // When the profile header is set to use the icon background, leave the
    // logo empty so the hero draws the rounded generated-background icon.
    if profile.icon_bg_header {
        return None;
    }
    // A custom profile icon is drawn as a clean hero logo just like the
    // extracted transparent WAD/mod logo; with automatic artwork keep the WAD
    // logo so changing the background never swaps the header emblem for the
    // square profile icon/banner crop.
    if !profile.icon_auto {
        let custom_logo = crate::artwork::profile_custom_logo_path(paths, &profile.id);
        if custom_logo.is_file() {
            return Some(custom_logo);
        }
        return profile.icon.clone().filter(|path| path.is_file());
    }
    let path = crate::artwork::profile_logo_path(paths, &profile.id);
    path.is_file().then_some(path)
}

/// Re-render a profile's dedicated hero from its current background/icon using
/// its header icon-background preference. Used when that preference changes.
pub fn refresh_profile_hero_for_profile(
    state: &AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<()> {
    let profile = state.profile(profile_id).context("Profile not found")?;
    let Some(background) = profile
        .background
        .as_ref()
        .filter(|path| path.is_file())
        .cloned()
    else {
        return Ok(());
    };
    let logo = hero_logo_for_profile(paths, profile);
    crate::artwork::refresh_profile_hero(
        paths,
        profile_id,
        &background,
        profile.icon.as_deref(),
        logo.as_deref(),
    )
}

fn refresh_if_auto(profile: &mut Profile, iwad: Option<&Iwad>, paths: &AppPaths) {
    if !profile.artwork_auto && !profile.icon_auto && !profile.background_auto {
        return;
    }
    refresh_auto_art_with_iwad(profile, iwad, paths);
}

fn iwad_for<'a>(state: &'a AppState, profile: &Profile) -> Option<&'a Iwad> {
    profile
        .iwad_id
        .as_deref()
        .and_then(|id| state.iwad(id))
        .filter(|w| w.path.is_file())
}

/// Add a mod to an existing profile at the end of the load order.
/// Install a mod entry prepared by [`prepare_mod_entry`] without regenerating
/// artwork. Still rejects entries whose canonical path is already in the
/// profile.
pub fn add_prepared_mod_without_art(
    state: &mut AppState,
    profile_id: &str,
    entry: ModEntry,
) -> Result<()> {
    if state
        .profile(profile_id)
        .context("Profile not found")?
        .contains_mod_path(&entry.path)
    {
        bail!("That file is already in this profile.");
    }
    upsert_library_entry(state, &entry);
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.mods.push(entry);
    profile.touch();
    Ok(())
}

fn add_mod_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    path: &Path,
    refresh_art: bool,
) -> Result<()> {
    let entry = prepare_mod_entry(path)?;
    let iwad = state
        .profile(profile_id)
        .context("Profile not found")?
        .iwad_id
        .as_deref()
        .and_then(|id| state.iwad(id))
        .cloned();
    if state
        .profile(profile_id)
        .context("Profile not found")?
        .contains_mod_path(&entry.path)
    {
        bail!("That file is already in this profile.");
    }
    upsert_library_entry(state, &entry);
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.mods.push(entry);
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

pub fn add_mod(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    path: &Path,
) -> Result<()> {
    add_mod_inner(state, paths, profile_id, path, true)
}

/// Add a mod without regenerating artwork synchronously; the UI schedules a
/// background refresh afterwards.
pub fn add_mod_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    path: &Path,
) -> Result<()> {
    add_mod_inner(state, paths, profile_id, path, false)
}

fn remove_mod_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    if index >= profile.mods.len() {
        bail!("Mod index out of range.");
    }
    profile.mods.remove(index);
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

pub fn remove_mod(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
) -> Result<()> {
    remove_mod_inner(state, paths, profile_id, index, true)
}

pub fn remove_mod_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
) -> Result<()> {
    remove_mod_inner(state, paths, profile_id, index, false)
}

fn set_mod_enabled_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    enabled: bool,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let entry = profile
        .mods
        .get_mut(index)
        .context("Mod index out of range")?;
    entry.enabled = enabled;
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

pub fn set_mod_enabled(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    enabled: bool,
) -> Result<()> {
    set_mod_enabled_inner(state, paths, profile_id, index, enabled, true)
}

pub fn set_mod_enabled_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    enabled: bool,
) -> Result<()> {
    set_mod_enabled_inner(state, paths, profile_id, index, enabled, false)
}

/// Move a mod by `delta` positions (-1 = earlier, +1 = later).
fn move_mod_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    delta: isize,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let len = profile.mods.len();
    if index >= len {
        bail!("Mod index out of range.");
    }
    let target = index as isize + delta;
    if target < 0 || target >= len as isize {
        return Ok(());
    }
    profile.mods.swap(index, target as usize);
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

pub fn move_mod(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    delta: isize,
) -> Result<()> {
    move_mod_inner(state, paths, profile_id, index, delta, true)
}

pub fn move_mod_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    index: usize,
    delta: isize,
) -> Result<()> {
    move_mod_inner(state, paths, profile_id, index, delta, false)
}

fn move_mod_to_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    from: usize,
    to: usize,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let len = profile.mods.len();
    if from >= len || to >= len {
        bail!("Mod index out of range.");
    }
    if from == to {
        return Ok(());
    }
    let entry = profile.mods.remove(from);
    profile.mods.insert(to, entry);
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

/// Move a mod to an absolute load-order position (drag-and-drop reorder).
pub fn move_mod_to(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    from: usize,
    to: usize,
) -> Result<()> {
    move_mod_to_inner(state, paths, profile_id, from, to, true)
}

pub fn move_mod_to_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    from: usize,
    to: usize,
) -> Result<()> {
    move_mod_to_inner(state, paths, profile_id, from, to, false)
}

fn apply_suggested_order_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    let checked = crate::compat::inspect_profile(profile);
    let order = crate::compat::suggested_order(&checked);
    let old = profile.mods.clone();
    profile.mods = order
        .into_iter()
        .filter_map(|i| old.get(i).cloned())
        .collect();
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    Ok(())
}

/// Apply the compatibility engine's heuristic order to the profile.
pub fn apply_suggested_order(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<()> {
    apply_suggested_order_inner(state, paths, profile_id, true)
}

pub fn apply_suggested_order_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<()> {
    apply_suggested_order_inner(state, paths, profile_id, false)
}

fn regenerate_art_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    refresh_art: bool,
) -> Result<()> {
    let iwad = iwad_for(
        state,
        state.profile(profile_id).context("Profile not found")?,
    )
    .cloned();
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.artwork_auto = true;
    profile.icon_auto = true;
    profile.background_auto = true;
    profile.selected_banner = None;
    profile.selected_background = None;
    if refresh_art {
        refresh_if_auto(profile, iwad.as_ref(), paths);
    }
    profile.touch();
    Ok(())
}

/// Explicit "Regenerate artwork" action. Always re-enables auto art.
pub fn regenerate_art(state: &mut AppState, paths: &AppPaths, profile_id: &str) -> Result<()> {
    regenerate_art_inner(state, paths, profile_id, true)
}

pub fn regenerate_art_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<()> {
    regenerate_art_inner(state, paths, profile_id, false)
}

/// Decode/center-crop custom artwork to 1280×800 / 512×512 PNGs without
/// mutating state. Safe to run on a background thread; apply the returned
/// paths with [`apply_prepared_custom_art`]. Background images use
/// [`prepare_custom_background`] separately so they stay decoupled from the
/// banner and icon.
pub fn prepare_custom_art(
    paths: &AppPaths,
    profile_id: &str,
    banner_src: Option<&Path>,
    icon_src: Option<&Path>,
) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    if banner_src.is_none() && icon_src.is_none() {
        bail!("No image selected.");
    }
    let banner = match banner_src {
        Some(src) => Some(save_custom_banner(paths, profile_id, src)?),
        None => None,
    };
    let icon = match icon_src {
        Some(src) => Some(save_custom_icon(paths, profile_id, src)?),
        None => None,
    };
    Ok((banner, icon))
}

/// Apply files already written by [`prepare_custom_art`].
pub fn apply_prepared_custom_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    banner: Option<PathBuf>,
    icon: Option<PathBuf>,
) -> Result<()> {
    let mut icon_changed = false;
    let hero_inputs = {
        let profile = state.profile_mut(profile_id).context("Profile not found")?;
        if let Some(dest) = banner {
            profile.banner = Some(dest);
            profile.selected_banner = None;
            profile.artwork_auto = false;
        }
        if let Some(dest) = icon {
            profile.icon = Some(dest);
            profile.icon_auto = false;
            icon_changed = true;
        }
        profile.artwork_version = ARTWORK_VERSION;
        profile.touch();
        if icon_changed {
            profile
                .background
                .clone()
                .filter(|path| path.is_file())
                .map(|background| (background, profile.icon.clone()))
        } else {
            None
        }
    };
    // The hero header follows the background artwork, not the banner. A new
    // custom icon replaces the hero emblem even when the background itself is
    // automatic; a banner-only change leaves the existing hero intact.
    if let Some((background, icon)) = hero_inputs {
        let logo = state
            .profile(profile_id)
            .and_then(|profile| hero_logo_for_profile(paths, profile));
        if let Err(err) = crate::artwork::refresh_profile_hero(
            paths,
            profile_id,
            &background,
            icon.as_deref(),
            logo.as_deref(),
        ) {
            warn!("Couldn't render profile hero for '{profile_id}': {err:#}");
        }
    }
    Ok(())
}

/// Decode/center-crop a custom background image to 1600×900 (16:9) without
/// mutating state. Safe to run on a background thread.
pub fn prepare_custom_background(
    paths: &AppPaths,
    profile_id: &str,
    source: &Path,
) -> Result<PathBuf> {
    save_custom_background(paths, profile_id, source)
}

/// Apply a background file already written by [`prepare_custom_background`].
/// Keeps the banner and icon selections untouched and re-renders the profile
/// hero from the custom background.
pub fn apply_prepared_custom_background(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    background: PathBuf,
) -> Result<()> {
    let (background, icon, logo) = {
        let profile = state.profile_mut(profile_id).context("Profile not found")?;
        profile.background = Some(background);
        profile.background_auto = false;
        profile.selected_background = None;
        profile.artwork_version = ARTWORK_VERSION;
        profile.touch();
        let logo = hero_logo_for_profile(paths, profile);
        (
            profile.background.clone().expect("just set"),
            profile.icon.clone(),
            logo,
        )
    };
    if let Err(err) = crate::artwork::refresh_profile_hero(
        paths,
        profile_id,
        &background,
        icon.as_deref(),
        logo.as_deref(),
    ) {
        warn!("Couldn't render profile hero from custom background for '{profile_id}': {err:#}");
    }
    Ok(())
}

/// Install custom artwork. `banner_src`/`icon_src` are optional; passing one
/// replaces only that image and turns off automatic refresh for that artwork
/// kind alone, leaving the other kind (and the background) untouched.
pub fn apply_custom_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    banner_src: Option<&Path>,
    icon_src: Option<&Path>,
) -> Result<()> {
    let (banner, icon) = prepare_custom_art(paths, profile_id, banner_src, icon_src)?;
    apply_prepared_custom_art(state, paths, profile_id, banner, icon)
}

/// Parse comma/newline separated editable tags: trimmed, case-insensitively
/// deduplicated, up to 16 tags of 32 characters.
pub fn parse_tags_input(input: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for raw in input.split([',', '\n']) {
        let tag = truncate_chars(raw.trim(), 32);
        if tag.is_empty() || tags.len() >= 16 {
            continue;
        }
        if !tags
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&tag))
        {
            tags.push(tag);
        }
    }
    tags
}

pub fn update_profile_details(
    profile: &mut Profile,
    title: &str,
    description: &str,
    tags_input: &str,
) -> Result<()> {
    let title = title.trim();
    if title.is_empty() {
        bail!("A profile needs a title.");
    }
    profile.title = truncate_chars(title, 80);
    profile.description = truncate_chars(description.trim(), 600);
    profile.tags = parse_tags_input(tags_input);
    profile.touch();
    Ok(())
}

pub fn update_profile_text(profile: &mut Profile, title: &str, description: &str) -> Result<()> {
    let tags = profile.tags.clone();
    let title = title.trim();
    if title.is_empty() {
        bail!("A profile needs a title.");
    }
    profile.title = truncate_chars(title, 80);
    profile.description = truncate_chars(description.trim(), 600);
    profile.tags = tags;
    profile.touch();
    Ok(())
}

fn set_profile_iwad_inner(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    iwad_id: &str,
    refresh_art: bool,
) -> Result<()> {
    let iwad = state
        .iwad(iwad_id)
        .cloned()
        .with_context(|| format!("Unknown IWAD id '{iwad_id}'"))?;
    let old_game_tag = state
        .profile(profile_id)
        .and_then(|profile| profile.iwad_id.as_deref())
        .and_then(|id| state.iwad(id))
        .filter(|iwad| iwad.game != GameFamily::Unknown)
        .map(|iwad| iwad.game.short().to_string());
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.iwad_id = Some(iwad.id.clone());
    // Keep the automatic game-family tag in sync only while the profile has
    // no custom tags; never overwrite user-edited tags.
    let only_auto_tag = profile.tags.is_empty()
        || old_game_tag.as_ref().is_some_and(|tag| {
            profile.tags.len() == 1 && profile.tags[0].eq_ignore_ascii_case(tag)
        });
    if only_auto_tag {
        profile.tags = if iwad.game == GameFamily::Unknown {
            Vec::new()
        } else {
            vec![iwad.game.short().to_string()]
        };
    }
    profile.touch();
    if refresh_art {
        refresh_if_auto(profile, Some(&iwad), paths);
    }
    Ok(())
}

pub fn set_profile_iwad(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    iwad_id: &str,
) -> Result<()> {
    set_profile_iwad_inner(state, paths, profile_id, iwad_id, true)
}

pub fn set_profile_iwad_without_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    iwad_id: &str,
) -> Result<()> {
    set_profile_iwad_inner(state, paths, profile_id, iwad_id, false)
}

pub fn regenerate_iwad_art(state: &mut AppState, paths: &AppPaths, iwad_id: &str) -> Result<()> {
    let iwad = state.iwad(iwad_id).cloned().context("IWAD not found")?;
    let art = auto_art_for_iwad(paths, &iwad.id, &iwad.path)?;
    if let Some(iwad) = state.iwad_mut(iwad_id) {
        iwad.banner = Some(art.banner);
        iwad.icon = Some(art.icon);
        iwad.artwork_version = ARTWORK_VERSION;
    }
    Ok(())
}

pub fn remove_iwad(state: &mut AppState, iwad_id: &str) -> Result<()> {
    let used_by: Vec<String> = state
        .profiles
        .iter()
        .filter(|p| p.iwad_id.as_deref() == Some(iwad_id))
        .map(|p| p.title.clone())
        .collect();
    if !used_by.is_empty() {
        bail!(
            "This game IWAD is used by {} profile{}: {}. Switch or delete those profiles first.",
            used_by.len(),
            if used_by.len() == 1 { "" } else { "s" },
            used_by
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let before = state.iwads.len();
    state.iwads.retain(|w| w.id != iwad_id);
    if state.iwads.len() == before {
        bail!("Game IWAD not found.");
    }
    Ok(())
}

/// Delete a profile from the library. Its files (saves/config/art) stay on
/// disk; the caller is responsible for removing the desktop entry first.
pub fn delete_profile(state: &mut AppState, profile_id: &str) -> Result<Profile> {
    state
        .remove_profile(profile_id)
        .context("Profile not found")
}

/// Permanently delete a profile's WADlock-owned folder (`profiles/<id>/`:
/// saves, snapshots, runtime config, sandbox home) and its generated/custom
/// artwork files (`artwork/profile-<id>-*`). Shared WAD/mod/game IWAD files
/// and no other profile's data are touched.
pub fn delete_profile_files(paths: &AppPaths, profile_id: &str) -> Result<()> {
    if !crate::util::valid_id(profile_id) {
        bail!("Invalid profile id.");
    }
    remove_path(&paths.profile_dir(profile_id))?;

    let prefix = format!("profile-{profile_id}-");
    if paths.artwork_dir.is_dir() {
        for entry in fs::read_dir(&paths.artwork_dir)
            .with_context(|| format!("Couldn't read {}", paths.artwork_dir.display()))?
        {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
            {
                remove_path(&entry.path())?;
            }
        }
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let result = if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            result.with_context(|| format!("Couldn't delete {}", path.display()))?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("Couldn't inspect {}", path.display()));
        }
    }
    Ok(())
}

/// Ensure the profile has an existing icon file on disk, generating art if
/// needed. Used before creating a .desktop entry.
pub fn ensure_profile_icon(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<PathBuf> {
    let profile = state.profile(profile_id).context("Profile not found")?;
    if profile.icon.as_ref().is_some_and(|icon| icon.is_file()) {
        return profile_icon_path(paths, profile, profile.icon_bg_shortcut)
            .filter(|path| path.is_file())
            .context("Couldn't resolve the profile icon.");
    }
    regenerate_art(state, paths, profile_id)?;
    let profile = state
        .profile(profile_id)
        .context("Couldn't create an icon for this profile.")?;
    profile_icon_path(paths, profile, profile.icon_bg_shortcut)
        .filter(|path| path.is_file())
        .context("Couldn't create an icon for this profile.")
}

/// Fallback folder-based display name for a Map Pack.
pub fn map_pack_folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let text = folder.to_string_lossy();
            if text.trim().is_empty() {
                "Map files".to_string()
            } else {
                text.into_owned()
            }
        })
}

/// Display name for one folder-based Map Pack: custom name when set, else the
/// folder basename. The underlying folder path remains the pack key.
pub fn map_pack_name(state: &AppState, folder: &Path) -> String {
    state
        .map_pack_names
        .iter()
        .find(|pack| pack.path == folder)
        .map(|pack| pack.name.clone())
        .unwrap_or_else(|| map_pack_folder_name(folder))
}

/// Set or clear (empty input) the custom display name for a Map Pack folder.
/// Rejects folders that no longer contain any Map Library files.
pub fn set_map_pack_name(state: &mut AppState, folder: &Path, raw: &str) -> Result<()> {
    if !state
        .mod_library
        .iter()
        .any(|entry| !entry.maps.is_empty() && entry.path.parent() == Some(folder))
    {
        bail!("That map folder is no longer in the Map Library.");
    }
    let name = crate::util::single_line(raw, 80);
    if name.is_empty() {
        state.map_pack_names.retain(|pack| pack.path != folder);
        return Ok(());
    }
    if let Some(pack) = state
        .map_pack_names
        .iter_mut()
        .find(|pack| pack.path == folder)
    {
        pack.name = name;
    } else {
        state.map_pack_names.push(MapPackName {
            path: folder.to_path_buf(),
            name,
        });
    }
    Ok(())
}

/// Fallback folder-based display name for a Mod Pack.
pub fn mod_pack_folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let text = folder.to_string_lossy();
            if text.trim().is_empty() {
                "Mod files".to_string()
            } else {
                text.into_owned()
            }
        })
}

/// Display name for one folder-based Mod Pack: custom name when set, else the
/// folder basename. The underlying folder path remains the pack key.
pub fn mod_pack_name(state: &AppState, folder: &Path) -> String {
    state
        .mod_pack_names
        .iter()
        .find(|pack| pack.path == folder)
        .map(|pack| pack.name.clone())
        .unwrap_or_else(|| mod_pack_folder_name(folder))
}

/// Set or clear (empty input) the custom display name for a Mod Pack folder.
/// Rejects folders that no longer contain any visible Mod Library files.
pub fn set_mod_pack_name(state: &mut AppState, folder: &Path, raw: &str) -> Result<()> {
    if !state
        .mod_library
        .iter()
        .any(|entry| !entry.map_only && entry.path.parent() == Some(folder))
    {
        bail!("That mod folder is no longer in the Mod Library.");
    }
    let name = crate::util::single_line(raw, 80);
    if name.is_empty() {
        state.mod_pack_names.retain(|pack| pack.path != folder);
        return Ok(());
    }
    if let Some(pack) = state
        .mod_pack_names
        .iter_mut()
        .find(|pack| pack.path == folder)
    {
        pack.name = name;
    } else {
        state.mod_pack_names.push(ModPackName {
            path: folder.to_path_buf(),
            name,
        });
    }
    Ok(())
}

/// Install or refresh a profile's desktop shortcut(s), generating its icon
/// artwork first if needed. Runs against `state` and `paths`; callers can run
/// this on a background worker with a minimal state containing the profile
/// and its game IWAD, then merge the returned/updated profile on the UI thread.
pub fn prepare_desktop_shortcut(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    exe: &Path,
) -> Result<PathBuf> {
    let icon = ensure_profile_icon(state, paths, profile_id)?;
    let profile = state
        .profile(profile_id)
        .cloned()
        .context("Profile not found.")?;
    let old_primary = profile.desktop.desktop_file.clone();
    let old_folder = profile.desktop.desktop_folder_file.clone();
    let installed = crate::desktop::install_desktop_shortcuts(&profile, exe, &icon, paths)?;
    // The shortcut is named after the profile title, so a rename leaves the
    // previous shortcut at its old path; clean it up after the new one is in
    // place.
    if let Some(old) = old_primary.as_deref()
        && old != installed.primary.as_path()
        && let Err(err) = crate::desktop::remove_desktop(paths, profile_id, old)
    {
        eprintln!(
            "WADlock: couldn't remove old shortcut {}: {err:#}",
            old.display()
        );
    }
    if let Some(old) = old_folder.as_deref()
        && installed.desktop_folder.as_deref() != Some(old)
        && let Err(err) = crate::desktop::remove_desktop_folder_shortcut(paths, profile_id, old)
    {
        eprintln!(
            "WADlock: couldn't remove old Desktop shortcut {}: {err:#}",
            old.display()
        );
    }
    let primary = installed.primary.clone();
    if let Some(p) = state.profile_mut(profile_id) {
        p.desktop.enabled = true;
        p.desktop.desktop_file = Some(installed.primary);
        p.desktop.desktop_folder_file = installed.desktop_folder;
        if !cfg!(windows) {
            p.desktop.desktop_folder = false;
            p.desktop.desktop_folder_file = None;
        }
        p.desktop.icon_file = Some(icon);
    }
    Ok(primary)
}

/// All map-containing files currently registered in the shared library.
pub fn map_library_entries(state: &AppState) -> Vec<ModEntry> {
    let mut entries: Vec<ModEntry> = state
        .mod_library
        .iter()
        .filter(|entry| !entry.maps.is_empty())
        .cloned()
        .collect();
    entries.sort_by_cached_key(|entry| (entry.display_name().to_lowercase(), entry.path.clone()));
    entries
}

/// How many map playlists reference this canonical file path.
pub fn map_playlist_usage(state: &AppState, path: &Path) -> usize {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    state
        .map_playlists
        .iter()
        .filter(|playlist| {
            playlist
                .entries
                .iter()
                .any(|entry| entry.path == canonical || entry.path == path)
        })
        .count()
}

pub fn create_map_playlist(state: &mut AppState, name: &str, description: &str) -> Result<String> {
    let name = crate::util::single_line(name, 80);
    if name.is_empty() {
        bail!("A playlist needs a name.");
    }
    let description = crate::util::single_line(description, 300);
    let id = new_id();
    state.map_playlists.push(MapPlaylist {
        id: id.clone(),
        name,
        description,
        entries: Vec::new(),
    });
    Ok(id)
}

pub fn update_map_playlist(
    state: &mut AppState,
    playlist_id: &str,
    name: &str,
    description: &str,
) -> Result<()> {
    let name = crate::util::single_line(name, 80);
    if name.is_empty() {
        bail!("A playlist needs a name.");
    }
    let description = crate::util::single_line(description, 300);
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    playlist.name = name;
    playlist.description = description;
    Ok(())
}

/// Apply an inline playlist edit atomically: name, description and the edited
/// ordered map list are validated first and committed together on Apply.
pub fn apply_map_playlist_edit(
    state: &mut AppState,
    playlist_id: &str,
    name: &str,
    description: &str,
    entries: &[MapPlaylistEntry],
) -> Result<()> {
    let name = crate::util::single_line(name, 80);
    if name.is_empty() {
        bail!("A playlist needs a name.");
    }
    let description = crate::util::single_line(description, 300);
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(entries.len());
    for entry in entries {
        let map = entry.map.trim().to_ascii_uppercase();
        if !crate::util::valid_map_name(&map) {
            bail!("Map names may only contain letters, digits, '_' or '-'.");
        }
        if !seen.insert((entry.path.clone(), map.clone())) {
            bail!("That map is already in the playlist.");
        }
        normalized.push(MapPlaylistEntry {
            path: entry.path.clone(),
            map,
        });
    }
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    playlist.name = name;
    playlist.description = description;
    playlist.entries = normalized;
    Ok(())
}

pub fn remove_map_playlist(state: &mut AppState, playlist_id: &str) -> Result<()> {
    let before = state.map_playlists.len();
    state
        .map_playlists
        .retain(|playlist| playlist.id != playlist_id);
    if state.map_playlists.len() == before {
        bail!("That playlist no longer exists.");
    }
    for profile in &mut state.profiles {
        if profile.launch.map_playlist_id.as_deref() == Some(playlist_id) {
            profile.launch.map_playlist_id = None;
            profile.launch.map.clear();
            profile.clear_playlist_map_files();
            profile.touch();
        }
    }
    Ok(())
}

pub fn map_playlist_add_entry(
    state: &mut AppState,
    playlist_id: &str,
    path: &Path,
    map: &str,
) -> Result<()> {
    let map = map.trim().to_ascii_uppercase();
    if !crate::util::valid_map_name(&map) {
        bail!("Map names may only contain letters, digits, '_' or '-'.");
    }
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(library_entry) = state
        .mod_library
        .iter()
        .find(|entry| entry.path == canonical)
    else {
        bail!("That map file isn't in the Map Library.");
    };
    if !library_entry
        .maps
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(&map))
    {
        bail!(
            "{} doesn't provide map {}.",
            library_entry.display_name(),
            map
        );
    }
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    if playlist
        .entries
        .iter()
        .any(|entry| entry.path == canonical && entry.map.eq_ignore_ascii_case(&map))
    {
        bail!("That map is already in the playlist.");
    }
    playlist.entries.push(MapPlaylistEntry {
        path: canonical,
        map,
    });
    Ok(())
}

/// Add every map provided by one Map Library file to a playlist in the
/// file's detected slot order, skipping maps already present for that file.
/// Returns the number of entries added.
pub fn map_playlist_add_all_maps(
    state: &mut AppState,
    playlist_id: &str,
    path: &Path,
) -> Result<usize> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (canonical, entry_name, maps) = {
        let Some(library_entry) = state
            .mod_library
            .iter()
            .find(|entry| entry.path == canonical)
        else {
            bail!("That map file isn't in the Map Library.");
        };
        (
            library_entry.path.clone(),
            library_entry.display_name(),
            library_entry.maps.clone(),
        )
    };
    if maps.is_empty() {
        bail!("{entry_name} doesn't provide any maps.");
    }
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    let mut existing: std::collections::HashSet<String> = playlist
        .entries
        .iter()
        .filter(|entry| entry.path == canonical)
        .map(|entry| entry.map.to_ascii_uppercase())
        .collect();
    let mut added = 0usize;
    for raw_map in maps {
        let map = raw_map.trim().to_ascii_uppercase();
        if !crate::util::valid_map_name(&map) || !existing.insert(map.clone()) {
            continue;
        }
        playlist.entries.push(MapPlaylistEntry {
            path: canonical.clone(),
            map,
        });
        added += 1;
    }
    Ok(added)
}

pub fn map_playlist_remove_entry(
    state: &mut AppState,
    playlist_id: &str,
    index: usize,
) -> Result<()> {
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    if index >= playlist.entries.len() {
        bail!("That playlist entry no longer exists.");
    }
    playlist.entries.remove(index);
    Ok(())
}

pub fn map_playlist_move_entry(
    state: &mut AppState,
    playlist_id: &str,
    index: usize,
    delta: isize,
) -> Result<()> {
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    let Some(target) = index.checked_add_signed(delta) else {
        return Ok(());
    };
    if index >= playlist.entries.len() || target >= playlist.entries.len() {
        return Ok(());
    }
    playlist.entries.swap(index, target);
    Ok(())
}

/// Move one playlist entry to an explicit final index (used by Map Library
/// drag reordering after mapping the visual drop gap).
pub fn map_playlist_move_to_entry(
    state: &mut AppState,
    playlist_id: &str,
    from: usize,
    to: usize,
) -> Result<()> {
    let playlist = state
        .map_playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .context("That playlist no longer exists.")?;
    if from >= playlist.entries.len() || to >= playlist.entries.len() {
        bail!("That playlist entry no longer exists.");
    }
    if from != to {
        let entry = playlist.entries.remove(from);
        playlist.entries.insert(to, entry);
    }
    Ok(())
}

/// Apply a Map Library playlist to a profile: move its map files to the end of
/// the load order in playlist order (enabling them and adding missing files
/// from the library), select the playlist, and set the start map to its first
/// entry. Passing `None` clears the playlist selection without changing maps.
pub fn apply_map_playlist_to_profile(
    state: &mut AppState,
    profile_id: &str,
    playlist_id: Option<&str>,
) -> Result<()> {
    let Some(playlist_id) = playlist_id else {
        let profile = state
            .profile_mut(profile_id)
            .context("Profile not found.")?;
        profile.launch.map_playlist_id = None;
        profile.clear_playlist_map_files();
        profile.touch();
        return Ok(());
    };
    let playlist = state
        .map_playlists
        .iter()
        .find(|playlist| playlist.id == playlist_id)
        .cloned()
        .context("That playlist no longer exists.")?;
    if playlist.entries.is_empty() {
        bail!("Playlist '{}' has no maps yet.", playlist.name);
    }
    let start_map = playlist.entries[0].map.clone();
    if !crate::util::valid_map_name(&start_map) {
        bail!("The playlist's first map name is invalid.");
    }
    let mut ordered_library_entries: Vec<ModEntry> = Vec::new();
    let mut ordered_paths: Vec<PathBuf> = Vec::new();
    for entry in &playlist.entries {
        let Some(lib_entry) = state
            .mod_library
            .iter()
            .find(|candidate| candidate.path == entry.path)
            .cloned()
        else {
            bail!(
                "Map file {} is no longer in the Map Library.",
                entry.path.display()
            );
        };
        if !lib_entry.path.is_file() {
            bail!("The map file is missing: {}", lib_entry.path.display());
        }
        if !ordered_paths.contains(&lib_entry.path) {
            ordered_paths.push(lib_entry.path.clone());
            ordered_library_entries.push(lib_entry);
        }
    }
    let profile = state
        .profile_mut(profile_id)
        .context("Profile not found.")?;
    // Replace only the previous playlist's implicit map files; manually
    // selected profile map files and visible loadout entries stay in place.
    profile.clear_playlist_map_files();
    for lib_entry in &ordered_library_entries {
        if let Some(existing) = profile
            .mods
            .iter_mut()
            .find(|existing| existing.path == lib_entry.path)
        {
            existing.enabled = true;
            existing.maps = lib_entry.maps.clone();
            existing.map_family = lib_entry.map_family;
            existing.map_only = lib_entry.map_only;
            existing.map_scan_version = lib_entry.map_scan_version;
            continue;
        }
        if let Some(existing) = profile
            .map_files
            .iter_mut()
            .find(|existing| existing.path == lib_entry.path)
        {
            existing.enabled = true;
            existing.maps = lib_entry.maps.clone();
            existing.map_family = lib_entry.map_family;
            existing.map_only = lib_entry.map_only;
            existing.map_scan_version = lib_entry.map_scan_version;
            continue;
        }
        let mut entry = lib_entry.clone();
        entry.enabled = true;
        entry.playlist_managed = true;
        profile.map_files.push(entry);
    }
    profile.launch.map = start_map;
    profile.launch.map_playlist_id = Some(playlist.id);
    profile.touch();
    Ok(())
}

pub fn ensure_profile_dir(paths: &AppPaths, id: &str) -> Result<()> {
    ensure_dir(&paths.profile_dir(id))
}

#[cfg(test)]
#[path = "library/tests.rs"]
mod tests;
