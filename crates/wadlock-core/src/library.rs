//! Library mutations: adding IWADs, building profiles, managing load order
//! and keeping automatic artwork in sync.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use log::warn;
use uuid::Uuid;

use crate::artwork::{
    ARTWORK_VERSION, ArtSource, ProfileArtwork, auto_art_for_iwad, auto_art_for_profile,
    save_custom_banner, save_custom_icon,
};
use crate::model::{
    AppState, GameFamily, Iwad, IwadSource, ModEntry, ModKind, Profile, ProfileSource,
};
use crate::paths::AppPaths;
use crate::util::{ensure_dir, file_stamp, hash_file, now_unix, title_from_path, truncate_chars};
use crate::wad::{WadKind, inspect_iwad, read_wad_info};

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
    let canonical =
        fs::canonicalize(path).with_context(|| format!("Cannot access IWAD {}", path.display()))?;
    let info = inspect_iwad(&canonical)?;
    let size = fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
    let sha256 = hash_file(&canonical).ok();

    let game = if info.game != GameFamily::Unknown {
        info.game
    } else {
        GameFamily::from_filename(&canonical.to_string_lossy())
    };

    let id = new_id();
    let label = name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| friendly_iwad_name(&canonical));

    let (banner, icon) = match auto_art_for_iwad(paths, &id, &canonical) {
        Ok(art) => (Some(art.banner), Some(art.icon)),
        Err(err) => {
            warn!(
                "Could not generate artwork for {}: {err:#}",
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
        source,
        version: version.map(str::to_string),
        size,
        sha256,
        banner,
        icon,
        added_at: now_unix(),
    })
}

/// Register a prepared IWAD after rejecting duplicate canonical paths.
pub fn add_prepared_iwad(state: &mut AppState, iwad: Iwad) -> Result<()> {
    if let Some(existing) = state.iwads.iter().find(|w| w.path == iwad.path) {
        bail!(
            "This IWAD is already in the library as '{}'.",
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
    let canonical =
        fs::canonicalize(path).with_context(|| format!("Cannot access IWAD {}", path.display()))?;
    if let Some(existing) = state.iwads.iter().find(|w| w.path == canonical) {
        bail!(
            "This IWAD is already in the library as '{}'.",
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
        .with_context(|| format!("Cannot access mod file {}", path.display()))?;
    let kind = ModKind::from_path(&canonical);
    if !kind.extension_allowed() {
        bail!(
            "{} is not a supported mod type. Use WAD, PK3/IPK3/PKE/ZIP, PK7, DEH or BEX.",
            canonical.display()
        );
    }
    if kind == ModKind::Wad {
        let info = read_wad_info(&canonical)
            .with_context(|| format!("{} is not a readable WAD", canonical.display()))?;
        if info.header == WadKind::Iwad {
            bail!(
                "{} is an IWAD, not a mod. Add core game IWADs in Engine & IWADs.",
                canonical.display()
            );
        }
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
    /// True when the rehashed file's SHA-256 differs from the stored one (or
    /// no prior hash existed); false for timestamp-only changes/backfill.
    pub content_changed: bool,
}

/// Rehash mod files whose size or timestamps no longer match the metadata
/// stored at import/last refresh. Intended for a background worker before
/// compatibility scanning; returns only entries that changed. Readable legacy
/// entries without timestamp metadata are adopted without forcing a rehash
/// when their size still matches.
pub fn refresh_changed_mod_metadata(profile: &mut Profile) -> Vec<ModMetadataUpdate> {
    let mut updates = Vec::new();
    for entry in &mut profile.mods {
        let Some(stamp) = file_stamp(&entry.path) else {
            continue;
        };
        let legacy_unknown_mtime = entry.file_mtime.is_none() && entry.file_ctime.is_none();
        let hash_needed = entry.sha256.is_none()
            || entry.size != stamp.len
            || (!legacy_unknown_mtime
                && (entry.file_mtime != stamp.modified || entry.file_ctime != stamp.changed));
        let metadata_changed = entry.size != stamp.len
            || entry.file_mtime != stamp.modified
            || entry.file_ctime != stamp.changed;
        if !hash_needed && !metadata_changed {
            continue;
        }
        let previous_hash = entry.sha256.clone();
        let sha256 = if hash_needed {
            match hash_file(&entry.path) {
                Ok(hash) => Some(hash),
                Err(err) => {
                    warn!(
                        "Could not rehash modified mod {}: {err:#}",
                        entry.path.display()
                    );
                    None
                }
            }
        } else {
            previous_hash.clone()
        };
        let content_changed = hash_needed && sha256 != previous_hash;
        entry.size = stamp.len;
        entry.sha256 = sha256.clone();
        entry.file_mtime = stamp.modified;
        entry.file_ctime = stamp.changed;
        updates.push(ModMetadataUpdate {
            path: entry.path.clone(),
            size: entry.size,
            sha256,
            file_mtime: entry.file_mtime,
            file_ctime: entry.file_ctime,
            content_changed,
        });
    }
    updates
}

/// Synchronize the shared mod metadata library from profile entries, filling
/// missing library entries without discarding existing hashes/timestamps.
pub fn populate_mod_library(state: &mut AppState) {
    let mut library = std::mem::take(&mut state.mod_library);
    for entry in &mut library {
        entry.enabled = true;
    }
    for profile in &state.profiles {
        for entry in &profile.mods {
            if let Some(existing) = library.iter_mut().find(|m| m.path == entry.path) {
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
            } else {
                let mut copy = entry.clone();
                copy.enabled = true;
                library.push(copy);
            }
        }
    }
    state.mod_library = library;
}

fn upsert_library_entry(state: &mut AppState, entry: &ModEntry) {
    let mut lib = entry.clone();
    lib.enabled = true;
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
    let mut out: Vec<ModEntry> = state
        .mod_library
        .iter()
        .filter(|entry| {
            entry.path.is_file()
                && !profile
                    .mods
                    .iter()
                    .any(|existing| existing.path == entry.path)
        })
        .cloned()
        .map(|mut entry| {
            entry.enabled = true;
            entry
        })
        .collect();
    out.sort_by(|a, b| {
        a.display_name()
            .to_lowercase()
            .cmp(&b.display_name().to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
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
    if profile.mods.iter().any(|m| m.path == entry.path) {
        bail!("That file is already in this profile.");
    }
    profile.mods.push(entry);
    profile.touch();
    Ok(())
}

/// Apply externally refreshed mod metadata across the shared mod library and
/// every profile that uses the same path. Returns the touched profile ids.
pub fn apply_mod_metadata_updates(
    state: &mut AppState,
    updates: &[ModMetadataUpdate],
) -> Vec<String> {
    let mut changed_profiles = Vec::new();
    for update in updates {
        if let Some(existing) = state
            .mod_library
            .iter_mut()
            .find(|entry| entry.path == update.path)
            && (existing.sha256 != update.sha256
                || existing.size != update.size
                || existing.file_mtime != update.file_mtime
                || existing.file_ctime != update.file_ctime)
        {
            existing.sha256 = update.sha256.clone();
            existing.size = update.size;
            existing.file_mtime = update.file_mtime;
            existing.file_ctime = update.file_ctime;
        }
        for profile in &mut state.profiles {
            let mut changed = false;
            for entry in &mut profile.mods {
                if entry.path == update.path
                    && (entry.sha256 != update.sha256
                        || entry.size != update.size
                        || entry.file_mtime != update.file_mtime
                        || entry.file_ctime != update.file_ctime)
                {
                    entry.sha256 = update.sha256.clone();
                    entry.size = update.size;
                    entry.file_mtime = update.file_mtime;
                    entry.file_ctime = update.file_ctime;
                    changed = true;
                }
            }
            if changed {
                profile.touch();
                if !changed_profiles.contains(&profile.id) {
                    changed_profiles.push(profile.id.clone());
                }
            }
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
        .filter(|profile| profile.mods.iter().any(|entry| entry.path == path))
        .count()
}

/// Remove one entry from the shared mods library metadata cache. Refuses
/// while any profile still uses that path (remove it from their loadouts
/// first) and never deletes the mod file itself.
pub fn remove_library_mod(state: &mut AppState, path: &Path) -> Result<()> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let users = library_mod_usage(state, &canonical);
    if users > 0 {
        bail!(
            "This mod is still used by {} profile{}. Remove it from {} loadout{} first; the file itself is never deleted.",
            users,
            if users == 1 { "" } else { "s" },
            if users == 1 { "that" } else { "those" },
            if users == 1 { "" } else { "s" }
        );
    }
    let before = state.mod_library.len();
    state.mod_library.retain(|entry| entry.path != canonical);
    if state.mod_library.len() == before {
        bail!("That mod is no longer in the Mods library.");
    }
    Ok(())
}

/// True when the library entry has no hash yet or the file's size/timestamps
/// differ from the stored metadata (a background refresh will rehash it).
pub fn library_entry_needs_refresh(entry: &ModEntry) -> bool {
    entry.sha256.is_none() || mod_changed_on_disk(entry)
}

/// Hash one library entry from disk and return the updated metadata. Safe to
/// run on a background job; apply the result with [`apply_mod_metadata_updates`].
pub fn refresh_library_mod_metadata(entry: &ModEntry) -> Result<ModMetadataUpdate> {
    let stamp = file_stamp(&entry.path)
        .with_context(|| format!("Cannot access mod file {}", entry.path.display()))?;
    let sha256 = Some(hash_file(&entry.path)?);
    Ok(ModMetadataUpdate {
        path: entry.path.clone(),
        size: stamp.len,
        sha256: sha256.clone(),
        file_mtime: stamp.modified,
        file_ctime: stamp.changed,
        content_changed: entry.sha256 != sha256,
    })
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
    let mut copy = original.clone();
    copy.id = new_id;
    copy.title = unique_duplicate_title(state, &original.title);
    copy.banner = banner;
    copy.icon = icon;
    copy.banner_choices.clear();
    copy.banner_choices_scanned = false;
    copy.selected_banner = original.selected_banner;
    copy.artwork_version = 0;
    copy.created_at = now;
    copy.updated_at = now;
    copy.last_played = None;
    copy.playtime_secs = 0;
    copy.ingame_cvars.clear();
    copy.ingame_bindings.clear();
    copy.desktop.desktop_file = None;
    copy.desktop.icon_file = None;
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
    let now = now_unix();
    let mut profile = Profile {
        id,
        title,
        description,
        iwad_id: Some(iwad.id.clone()),
        mods,
        banner: None,
        icon: None,
        artwork_auto: true,
        banner_choices: Vec::new(),
        selected_banner: None,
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
    profile
        .mods
        .iter()
        .filter(|m| m.enabled)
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
    auto_art_for_profile(
        paths,
        &profile.id,
        iwad_source.as_ref(),
        &mods,
        profile.selected_banner.as_deref(),
    )
}

/// Apply artwork produced by [`prepare_profile_art`]. On failure the previous
/// banner/icon are kept, but the profile is marked scanned so it does not loop.
pub fn apply_profile_art(profile: &mut Profile, result: Result<ProfileArtwork>) -> Result<()> {
    match result {
        Ok(art) => {
            profile.banner = Some(art.banner);
            profile.icon = Some(art.icon);
            profile.banner_choices = art.choices;
            profile.selected_banner = art.selected_banner;
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            Ok(())
        }
        Err(err) => {
            profile.banner_choices_scanned = true;
            profile.artwork_version = ARTWORK_VERSION;
            warn!(
                "Could not generate artwork for profile '{}': {err:#}",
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
    let auto = profile.artwork_auto;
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
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    profile.banner_choices = art.choices;
    profile.selected_banner = art.selected_banner;
    if profile.banner.as_ref().is_none_or(|path| !path.is_file()) {
        profile.banner = Some(art.banner);
    }
    if profile.icon.as_ref().is_none_or(|path| !path.is_file()) {
        profile.icon = Some(art.icon);
    }
    profile.banner_choices_scanned = true;
    profile.artwork_version = ARTWORK_VERSION;
    profile.touch();
    Ok(())
}

/// Switch a profile to one of its extracted banner options. Choosing extracted
/// artwork returns the profile to automatic artwork mode.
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
        // Leaving custom artwork: also restore the automatic icon. The just
        // selected banner id is preserved by the refresh.
        refresh_auto_art_with_iwad(profile, iwad.as_ref(), paths);
    }
    profile.touch();
    Ok(())
}

/// Record that a profile was launched at `at` (never moves it backwards).
pub fn record_play_start(profile: &mut Profile, at: u64) {
    let previous = profile.last_played.unwrap_or(0);
    profile.last_played = Some(previous.max(at));
}

/// Add a completed session's duration to the profile total. Returns true when
/// the stored total changed.
pub fn record_playtime(profile: &mut Profile, secs: u64) -> bool {
    if secs == 0 {
        return false;
    }
    profile.playtime_secs = profile.playtime_secs.saturating_add(secs);
    true
}

fn refresh_if_auto(profile: &mut Profile, iwad: Option<&Iwad>, paths: &AppPaths) {
    if !profile.artwork_auto {
        return;
    }
    if let Some(iwad) = iwad {
        refresh_auto_art(profile, iwad, paths);
    }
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
        .mods
        .iter()
        .any(|m| m.path == entry.path)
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
        .mods
        .iter()
        .any(|m| m.path == entry.path)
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
    profile.selected_banner = None;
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
/// paths with [`apply_prepared_custom_art`].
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
    profile_id: &str,
    banner: Option<PathBuf>,
    icon: Option<PathBuf>,
) -> Result<()> {
    let profile = state.profile_mut(profile_id).context("Profile not found")?;
    if let Some(dest) = banner {
        profile.banner = Some(dest);
        profile.selected_banner = None;
    }
    if let Some(dest) = icon {
        profile.icon = Some(dest);
    }
    profile.artwork_auto = false;
    profile.artwork_version = ARTWORK_VERSION;
    profile.touch();
    Ok(())
}

/// Install custom artwork. `banner_src`/`icon_src` are optional; passing one
/// replaces only that image. Turns automatic artwork off.
pub fn apply_custom_art(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
    banner_src: Option<&Path>,
    icon_src: Option<&Path>,
) -> Result<()> {
    let (banner, icon) = prepare_custom_art(paths, profile_id, banner_src, icon_src)?;
    apply_prepared_custom_art(state, profile_id, banner, icon)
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
            "This IWAD is used by {} profile(s): {}. Change or delete those first.",
            used_by.len(),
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
        bail!("IWAD not found.");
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

/// Ensure the profile has an existing icon file on disk, generating art if
/// needed. Used before creating a .desktop entry.
pub fn ensure_profile_icon(
    state: &mut AppState,
    paths: &AppPaths,
    profile_id: &str,
) -> Result<PathBuf> {
    let profile = state.profile(profile_id).context("Profile not found")?;
    if let Some(icon) = &profile.icon
        && icon.is_file()
    {
        return Ok(icon.clone());
    }
    regenerate_art(state, paths, profile_id)?;
    state
        .profile(profile_id)
        .and_then(|p| p.icon.clone())
        .filter(|p| p.is_file())
        .context("Could not create an icon for this profile.")
}

pub fn ensure_profile_dir(paths: &AppPaths, id: &str) -> Result<()> {
    ensure_dir(&paths.profile_dir(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Iwad, IwadSource};

    fn write_minimal_wad(path: &Path, header: &[u8; 4]) {
        let mut data = Vec::new();
        data.extend_from_slice(header);
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&12i32.to_le_bytes());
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
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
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
        assert!(select_profile_banner(&mut state, &paths, &profile.id, "missing").is_err());

        // Picking an extracted banner while custom artwork is active returns
        // the profile to automatic mode and restores the automatic icon.
        {
            let current = state.profile_mut(&profile.id).unwrap();
            current.artwork_auto = false;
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
        assert_eq!(
            restored.icon,
            Some(
                paths
                    .artwork_dir
                    .join(format!("profile-{}-icon-auto.png", profile.id))
            )
        );

        // Explicit regeneration returns to the automatic default banner.
        regenerate_art(&mut state, &paths, &profile.id).unwrap();
        let regenerated = state.profile(&profile.id).unwrap();
        assert_eq!(regenerated.selected_banner, None);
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
        let err = remove_library_mod(&mut state, &canonical).unwrap_err();
        assert!(err.to_string().contains("still used by 1 profile"));
        assert_eq!(state.mod_library.len(), 1);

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
        remove_library_mod(&mut state, &canonical).unwrap();
        assert!(state.mod_library.is_empty());
        assert!(mod_path.is_file());
        assert!(remove_library_mod(&mut state, &canonical).is_err());
    }
}
