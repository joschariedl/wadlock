//! Portable full-library export/import.
//!
//! Archive format: a ZIP containing `manifest.json`, `state.json`, every
//! profile's data directory (saves, snapshots, runtime config/snapshot) and
//! the generated artwork folder. Actual game IWADs, mods, engines and
//! downloads are never copied; their paths remain metadata in `state.json` and
//! can be relinked after importing on another machine.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::model::{AppState, STATE_VERSION};
use crate::paths::AppPaths;
use crate::state;
use crate::util::{now_unix, prefers_stored_zip, valid_id};

pub const LIBRARY_ARCHIVE_FORMAT: &str = "wadlock-library-archive";
pub const LIBRARY_ARCHIVE_VERSION: u32 = 1;
pub const MAX_LIBRARY_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_LIBRARY_ARCHIVE_ENTRIES: usize = 50_000;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_STATE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 12;
const MANIFEST_NAME: &str = "manifest.json";
const STATE_NAME: &str = "state.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryArchiveManifest {
    pub format: String,
    pub format_version: u32,
    #[serde(default)]
    pub app_version: String,
    pub created_at: u64,
    pub profile_count: usize,
    pub iwad_count: usize,
    pub map_playlist_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryArchiveSummary {
    pub manifest: LibraryArchiveManifest,
    pub profile_titles: Vec<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    /// State JSON copied aside before an import replaced the local state.
    pub safety_backup: Option<PathBuf>,
}

impl LibraryArchiveSummary {
    pub fn profile_count(&self) -> usize {
        self.manifest.profile_count
    }

    pub fn iwad_count(&self) -> usize {
        self.manifest.iwad_count
    }

    pub fn map_playlist_count(&self) -> usize {
        self.manifest.map_playlist_count
    }
}

pub fn suggested_library_archive_name() -> String {
    "wadlock-library-backup.zip".to_string()
}

fn unique_temp_sibling(dest: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("library.zip");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(parent.join(format!(".{name}.{suffix}-{}-{nonce}", std::process::id())))
}

fn safe_archive_path(name: &str) -> Option<PathBuf> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.chars().any(|c| c.is_control() || c == '\0')
    {
        return None;
    }
    let mut out = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => {
                let text = part.to_str()?;
                if text.is_empty() || text == "." || text == ".." {
                    return None;
                }
                out.push(part);
            }
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_symlink_mode(mode: Option<u32>) -> bool {
    mode.is_some_and(|mode| mode & 0o170000 == 0o120000)
}

fn collect_files(root: &Path) -> Vec<(String, PathBuf, u64)> {
    collect_files_excluding(root, &[])
}

fn collect_files_excluding(root: &Path, skip_top_level: &[&str]) -> Vec<(String, PathBuf, u64)> {
    fn walk(
        dir: &Path,
        prefix: &str,
        depth: usize,
        skip_top_level: &[&str],
        out: &mut Vec<(String, PathBuf, u64)>,
    ) {
        if depth > MAX_SCAN_DEPTH || out.len() >= MAX_LIBRARY_ARCHIVE_ENTRIES {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if out.len() >= MAX_LIBRARY_ARCHIVE_ENTRIES {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file");
            if depth == 0 && skip_top_level.contains(&name) {
                continue;
            }
            let relative = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if meta.is_dir() {
                walk(&path, &relative, depth + 1, skip_top_level, out);
            } else if meta.is_file() {
                out.push((relative, path, meta.len()));
            }
        }
    }

    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, "", 0, skip_top_level, &mut out);
    }
    out
}

/// The Bubblewrap AppImage sandbox keeps shader caches, cookies and temporary
/// runtime files under `<profile>/sandbox-home`. They are machine-local cache
/// noise, not library data, so library archives exclude them on export and
/// ignore them when importing older archives.
fn is_profile_runtime_cache(path: &Path) -> bool {
    let mut parts = path.components().filter_map(|component| match component {
        Component::Normal(part) => part.to_str(),
        _ => None,
    });
    parts.next() == Some("profiles")
        && parts.next().is_some()
        && parts.next() == Some("sandbox-home")
}

fn validate_state(state: &AppState) -> Result<()> {
    if state.version > STATE_VERSION {
        bail!(
            "This library state is from a newer WADlock (state version {}; this build supports {}).",
            state.version,
            STATE_VERSION
        );
    }
    let mut profile_ids = HashSet::new();
    for profile in &state.profiles {
        if !valid_id(&profile.id) {
            bail!("The library contains an invalid profile id.");
        }
        if !profile_ids.insert(profile.id.as_str()) {
            bail!(
                "The library contains duplicate profile id '{}'.",
                profile.id
            );
        }
    }
    let mut iwad_ids = HashSet::new();
    for iwad in &state.iwads {
        if !valid_id(&iwad.id) {
            bail!("The library contains an invalid IWAD id.");
        }
        if !iwad_ids.insert(iwad.id.as_str()) {
            bail!("The library contains duplicate IWAD id '{}'.", iwad.id);
        }
    }
    Ok(())
}

fn build_manifest(state: &AppState) -> LibraryArchiveManifest {
    LibraryArchiveManifest {
        format: LIBRARY_ARCHIVE_FORMAT.to_string(),
        format_version: LIBRARY_ARCHIVE_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: now_unix(),
        profile_count: state.profiles.len(),
        iwad_count: state.iwads.len(),
        map_playlist_count: state.map_playlists.len(),
    }
}

fn validate_manifest(manifest: &LibraryArchiveManifest) -> Result<()> {
    if manifest.format != LIBRARY_ARCHIVE_FORMAT {
        bail!("This file isn't a WADlock library archive.");
    }
    if manifest.format_version != LIBRARY_ARCHIVE_VERSION {
        bail!(
            "Unsupported library archive version {} (this WADlock supports version {}).",
            manifest.format_version,
            LIBRARY_ARCHIVE_VERSION
        );
    }
    if manifest.app_version.len() > 64 || manifest.app_version.chars().any(char::is_control) {
        bail!("The library archive contains an invalid version.");
    }
    Ok(())
}

fn read_entry_bounded<R: Read + ?Sized>(
    entry: &mut zip::read::ZipFile<'_, R>,
    max: u64,
    what: &str,
) -> Result<Vec<u8>> {
    if entry.size() > max {
        bail!("{what} is larger than the allowed limit.");
    }
    let mut bytes = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry
        .take(max + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Couldn't read {what} from the library archive"))?;
    if bytes.len() as u64 > max {
        bail!("{what} is larger than the allowed limit.");
    }
    Ok(bytes)
}

/// Export the current library metadata, profile data and artwork to a ZIP
/// archive. WAD/IWAD/mod/engine files themselves are never copied.
pub fn write_library_archive(
    paths: &AppPaths,
    state: &AppState,
    dest: &Path,
) -> Result<LibraryArchiveSummary> {
    validate_state(state)?;
    if dest.is_dir() {
        bail!("Choose a ZIP file path, not a directory.");
    }
    let manifest = build_manifest(state);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    let state_bytes = serde_json::to_vec_pretty(state)?;
    if state_bytes.len() as u64 > MAX_STATE_BYTES {
        bail!("The library state is larger than 64 MB and can't be exported.");
    }
    let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut total_bytes = manifest_bytes.len() as u64 + state_bytes.len() as u64;
    let mut file_count = 0usize;
    for profile in &state.profiles {
        let dir = paths.profile_dir(&profile.id);
        for (relative, path, size) in collect_files_excluding(&dir, &["sandbox-home"]) {
            let name = format!("profiles/{}/{}", profile.id, relative);
            total_bytes = total_bytes.saturating_add(size);
            file_count += 1;
            files.push((name, path, size));
        }
    }
    for (relative, path, size) in collect_files(&paths.artwork_dir) {
        let name = format!("artwork/{}", relative);
        total_bytes = total_bytes.saturating_add(size);
        file_count += 1;
        files.push((name, path, size));
    }
    if file_count + 2 > MAX_LIBRARY_ARCHIVE_ENTRIES {
        bail!(
            "This library has more than {} files; split or clean it before exporting.",
            MAX_LIBRARY_ARCHIVE_ENTRIES - 2
        );
    }
    if total_bytes > MAX_LIBRARY_ARCHIVE_BYTES {
        bail!("This library exceeds the 8 GB library archive size limit.");
    }
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Couldn't create folder {}", parent.display()))?;
    }
    let temp = unique_temp_sibling(dest, "tmp")?;
    let result = (|| -> Result<()> {
        let file = File::create(&temp)
            .with_context(|| format!("Couldn't create library archive {}", temp.display()))?;
        let mut writer = ZipWriter::new(file);
        let text_options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
            .unix_permissions(0o600);
        writer
            .start_file(MANIFEST_NAME, text_options)
            .context("Couldn't write archive manifest")?;
        writer
            .write_all(&manifest_bytes)
            .context("Couldn't write archive manifest")?;
        writer
            .start_file(STATE_NAME, text_options)
            .context("Couldn't write library state")?;
        writer
            .write_all(&state_bytes)
            .context("Couldn't write library state")?;
        for (name, path, _) in &files {
            let options = if prefers_stored_zip(path) {
                SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .unix_permissions(0o600)
            } else {
                text_options
            };
            writer
                .start_file(name, options)
                .with_context(|| format!("Couldn't add {name} to the library archive"))?;
            let mut src = File::open(path)
                .with_context(|| format!("Couldn't read library file {}", path.display()))?;
            let copied = io::copy(&mut src, &mut writer)
                .with_context(|| format!("Couldn't write {name} to the library archive"))?;
            let _ = copied;
        }
        let file = writer
            .finish()
            .context("Couldn't finish the library archive")?;
        file.sync_all().ok();
        fs::rename(&temp, dest)
            .with_context(|| format!("Couldn't move library archive into {}", dest.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    Ok(LibraryArchiveSummary {
        manifest,
        profile_titles: state.profiles.iter().map(|p| p.title.clone()).collect(),
        file_count,
        total_bytes,
        safety_backup: None,
    })
}

#[derive(Debug)]
struct ArchiveEntryInfo {
    index: usize,
    path: PathBuf,
    size: u64,
}

fn read_archive(
    src: &Path,
    extract_dir: Option<&Path>,
) -> Result<(LibraryArchiveSummary, AppState)> {
    let meta =
        fs::metadata(src).with_context(|| format!("Couldn't read archive {}", src.display()))?;
    if !meta.is_file() {
        bail!("The selected library archive isn't a file.");
    }
    if meta.len() > MAX_LIBRARY_ARCHIVE_BYTES {
        bail!("The library archive is larger than 8 GB and wasn't opened.");
    }
    let file =
        File::open(src).with_context(|| format!("Couldn't open archive {}", src.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("{} isn't a valid ZIP archive", src.display()))?;
    if archive.len() > MAX_LIBRARY_ARCHIVE_ENTRIES {
        bail!("The library archive contains more than {MAX_LIBRARY_ARCHIVE_ENTRIES} entries.");
    }
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut state_bytes: Option<Vec<u8>> = None;
    let mut entries = Vec::new();
    let mut seen_names = HashSet::new();
    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("Couldn't read an entry in {}", src.display()))?;
        if entry.encrypted() {
            bail!("Encrypted library archives aren't supported.");
        }
        let name = entry.name().context("ZIP entry name isn't valid UTF-8")?;
        if is_symlink_mode(entry.unix_mode()) {
            bail!("The library archive contains a symbolic link entry.");
        }
        let is_dir = entry.is_dir() || name.ends_with('/');
        let trimmed = if is_dir {
            name.trim_end_matches('/')
        } else {
            &name
        };
        let Some(path) = safe_archive_path(trimmed) else {
            bail!("The library archive contains an unsafe entry path: {name}");
        };
        if is_profile_runtime_cache(&path) {
            continue;
        }
        if !seen_names.insert(trimmed.to_string()) {
            bail!("The library archive contains a duplicate entry: {name}");
        }
        if is_dir {
            continue;
        }
        file_count += 1;
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_LIBRARY_ARCHIVE_BYTES {
            bail!("The library archive expands to more than 8 GB and was rejected.");
        }
        match trimmed {
            MANIFEST_NAME => {
                manifest_bytes = Some(read_entry_bounded(
                    &mut entry,
                    MAX_MANIFEST_BYTES,
                    "the archive manifest",
                )?);
            }
            STATE_NAME => {
                state_bytes = Some(read_entry_bounded(
                    &mut entry,
                    MAX_STATE_BYTES,
                    "the library state",
                )?);
            }
            _ => entries.push(ArchiveEntryInfo {
                index,
                path,
                size: entry.size(),
            }),
        }
    }
    let manifest_bytes = manifest_bytes.context("The library archive has no manifest.json.")?;
    let state_bytes = state_bytes.context("The library archive has no state.json.")?;
    let manifest: LibraryArchiveManifest = serde_json::from_slice(&manifest_bytes)
        .context("The library archive manifest isn't valid JSON.")?;
    validate_manifest(&manifest)?;
    let mut state: AppState = serde_json::from_slice(&state_bytes)
        .context("The library archive state isn't valid JSON.")?;
    if state.version > STATE_VERSION {
        bail!("The library archive was created by a newer WADlock version.");
    }
    validate_state(&state)?;
    let profile_ids: HashSet<String> = state.profiles.iter().map(|p| p.id.clone()).collect();
    for entry in &entries {
        let components: Vec<&str> = entry
            .path
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        match components.as_slice() {
            ["profiles", id, ..] => {
                if !valid_id(id) || !profile_ids.contains(*id) {
                    bail!("The library archive references an unknown profile folder.");
                }
            }
            ["artwork", _, ..] => {}
            _ => bail!("The library archive contains an unexpected file path."),
        }
    }
    if manifest.profile_count != state.profiles.len()
        || manifest.iwad_count != state.iwads.len()
        || manifest.map_playlist_count != state.map_playlists.len()
    {
        bail!("The library archive manifest doesn't match its state.");
    }
    let warnings = state::normalize_imported_state(&mut state);
    for warning in warnings {
        eprintln!("Library import warning: {warning}");
    }

    if let Some(extract_dir) = extract_dir {
        fs::create_dir_all(extract_dir).with_context(|| {
            format!(
                "Couldn't create library import staging folder {}",
                extract_dir.display()
            )
        })?;
        let mut written = 0u64;
        for entry in &entries {
            let mut zip_entry = archive
                .by_index(entry.index)
                .with_context(|| "Couldn't read a library archive entry")?;
            if zip_entry.size() != entry.size {
                bail!("The library archive changed while it was being imported.");
            }
            let dest = extract_dir.join(&entry.path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("Couldn't create import folder {}", parent.display())
                })?;
            }
            let mut out = File::create(&dest).with_context(|| {
                format!("Couldn't create staged import file {}", dest.display())
            })?;
            let remaining = MAX_LIBRARY_ARCHIVE_BYTES.saturating_sub(written);
            let copied = io::copy(&mut (&mut zip_entry).take(remaining + 1), &mut out)
                .with_context(|| format!("Couldn't stage {}", entry.path.display()))?;
            written = written.saturating_add(copied);
            if written > MAX_LIBRARY_ARCHIVE_BYTES {
                bail!("The library archive expands to more than 8 GB and was rejected.");
            }
            out.sync_all().ok();
        }
        let _ = entries;
    }

    let summary = LibraryArchiveSummary {
        manifest,
        profile_titles: state.profiles.iter().map(|p| p.title.clone()).collect(),
        file_count,
        total_bytes,
        safety_backup: None,
    };
    Ok((summary, state))
}

/// Validate a library archive and return a summary without extracting it.
pub fn inspect_library_archive(src: &Path) -> Result<LibraryArchiveSummary> {
    let (summary, _) = read_archive(src, None)?;
    Ok(summary)
}

fn copy_tree_files(source: &Path, dest_root: &Path) -> Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    for (relative, path, _) in collect_files(source) {
        let dest = dest_root.join(relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Couldn't create folder {}", parent.display()))?;
        }
        if dest.exists() {
            let _ = fs::remove_file(&dest);
        }
        fs::copy(&path, &dest)
            .with_context(|| format!("Couldn't copy {} to {}", path.display(), dest.display()))?;
    }
    Ok(())
}

/// Replace the local library with the contents of a validated library archive.
/// Returns the imported state and summary. The previous state file is kept as
/// a `state-before-library-import-*.json` safety copy; old profile directories
/// for replaced ids are moved into a hidden `.pre-import-*` folder.
pub fn import_library_archive(
    paths: &AppPaths,
    src: &Path,
) -> Result<(AppState, LibraryArchiveSummary)> {
    paths.ensure()?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_root = paths
        .data_dir
        .join(format!(".library-import-{}-{nonce}", std::process::id()));
    let result = (|| -> Result<(AppState, LibraryArchiveSummary)> {
        let (mut summary, mut state) = read_archive(src, Some(&temp_root))?;
        let safety_backup = if paths.state_file.exists() {
            let backup = paths.config_dir.join(format!(
                "state-before-library-import-{}-{nonce}.json",
                now_unix()
            ));
            fs::copy(&paths.state_file, &backup).with_context(|| {
                format!(
                    "Couldn't create safety backup {} before importing",
                    backup.display()
                )
            })?;
            Some(backup)
        } else {
            None
        };
        let safety_dir = paths.profiles_dir.join(format!(".pre-import-{nonce}"));
        let mut moved_old: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut moved_new: Vec<(PathBuf, PathBuf)> = Vec::new();
        let apply_result = (|| -> Result<()> {
            fs::create_dir_all(&paths.profiles_dir)?;
            fs::create_dir_all(&paths.artwork_dir)?;
            let profile_ids: Vec<String> = state.profiles.iter().map(|p| p.id.clone()).collect();
            for profile_id in &profile_ids {
                let old = paths.profiles_dir.join(profile_id);
                if old.exists() {
                    fs::create_dir_all(&safety_dir)?;
                    let backup = safety_dir.join(profile_id);
                    fs::rename(&old, &backup).with_context(|| {
                        format!(
                            "Couldn't move existing profile folder {} aside",
                            old.display()
                        )
                    })?;
                    moved_old.push((old.clone(), backup));
                }
                let staged = temp_root.join("profiles").join(profile_id);
                if staged.is_dir() {
                    fs::rename(&staged, &old).with_context(|| {
                        format!("Couldn't install imported profile folder {}", old.display())
                    })?;
                    moved_new.push((staged, old));
                }
                if let Some(profile) = state.profile_mut(profile_id) {
                    profile.active_play = None;
                }
            }
            copy_tree_files(&temp_root.join("artwork"), &paths.artwork_dir)?;
            state.ui.selected_profile = None;
            state::save_state(paths, &mut state)?;
            Ok(())
        })();
        if let Err(err) = apply_result {
            // Best-effort rollback of anything already moved.
            for (staged, installed) in moved_new.into_iter().rev() {
                if installed.exists() {
                    let _ = fs::rename(&installed, &staged);
                }
            }
            for (original, backup) in moved_old.into_iter().rev() {
                if backup.exists() {
                    let _ = fs::rename(&backup, &original);
                }
            }
            let _ = fs::remove_dir_all(&safety_dir);
            return Err(err);
        }
        summary.safety_backup = safety_backup;
        Ok((state, summary))
    })();
    let _ = fs::remove_dir_all(&temp_root);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Profile, ProfileSource};
    use crate::state::load_state;

    fn profile(id: &str, title: &str) -> Profile {
        Profile {
            id: id.to_string(),
            title: title.to_string(),
            description: "Imported profile".to_string(),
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
            tags: vec!["imported".to_string()],
            source: ProfileSource::Custom,
            created_at: 1,
            updated_at: 1,
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        }
    }

    #[test]
    fn library_archive_roundtrips_profiles_artwork_and_saves_without_mod_files() {
        let source_dir = tempfile::tempdir().unwrap();
        let source_paths = AppPaths::with_root(source_dir.path());
        source_paths.ensure().unwrap();
        let mut state = AppState::default();
        state.profiles.push(profile("abc123", "Archived Profile"));
        state.map_pack_names.push(crate::model::MapPackName {
            path: PathBuf::from("/maps/pack"),
            name: "Archive Pack".to_string(),
        });
        state.mod_pack_names.push(crate::model::ModPackName {
            path: PathBuf::from("/mods/pack"),
            name: "Archive Mods".to_string(),
        });
        state.first_run_complete = true;
        let profile_dir = source_paths.profile_dir("abc123");
        let saves = source_paths.profile_saves("abc123");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("save0.zds"), b"save data").unwrap();
        fs::write(profile_dir.join("uzdoom.ini"), b"[Doom]\n").unwrap();
        fs::create_dir_all(profile_dir.join("sandbox-home/.cache")).unwrap();
        fs::write(
            profile_dir.join("sandbox-home/.cache/shader-cache.bin"),
            b"local cache noise",
        )
        .unwrap();
        fs::create_dir_all(profile_dir.join("sandbox-home/.config/pulse")).unwrap();
        fs::write(
            profile_dir.join("sandbox-home/.config/pulse/cookie"),
            b"local cookie",
        )
        .unwrap();
        fs::write(
            source_paths.artwork_dir.join("profile-abc123-banner.png"),
            b"art",
        )
        .unwrap();
        // A mod file outside the library folders must never be included.
        let mod_path = source_dir.path().join("huge_mod.pk3");
        fs::write(&mod_path, b"not copied").unwrap();
        state::save_state(&source_paths, &mut state).unwrap();

        let archive = source_dir.path().join("library.zip");
        let exported = write_library_archive(&source_paths, &state, &archive).unwrap();
        assert_eq!(exported.profile_count(), 1);
        assert!(exported.file_count >= 2);
        {
            let file = File::open(&archive).unwrap();
            let mut zip = ZipArchive::new(file).unwrap();
            let names: Vec<String> = (0..zip.len())
                .map(|index| zip.by_index(index).unwrap().name().unwrap().to_string())
                .collect();
            assert!(names.iter().all(|name| !name.contains("sandbox-home")));
            assert!(names.iter().any(|name| name.ends_with("uzdoom.ini")));
            let mut stored =
                |name: &str| zip.by_name(name).unwrap().compression() == CompressionMethod::Stored;
            assert!(stored("profiles/abc123/saves/save0.zds"));
            assert!(stored("artwork/profile-abc123-banner.png"));
            assert!(!stored("profiles/abc123/uzdoom.ini"));
        }
        assert!(is_profile_runtime_cache(Path::new(
            "profiles/abc123/sandbox-home/.cache/shader-cache.bin"
        )));
        assert!(!is_profile_runtime_cache(Path::new(
            "profiles/abc123/saves/auto00.zds"
        )));
        let inspected = inspect_library_archive(&archive).unwrap();
        assert_eq!(
            inspected.profile_titles,
            vec!["Archived Profile".to_string()]
        );
        assert_eq!(inspected.safety_backup, None);

        // Reject a tampered archive with an unsafe path.
        let evil = source_dir.path().join("evil.zip");
        {
            let file = File::create(&evil).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"nope").unwrap();
            writer.finish().unwrap();
        }
        assert!(inspect_library_archive(&evil).is_err());

        // Import into a fresh library folder.
        let dest_dir = tempfile::tempdir().unwrap();
        let dest_paths = AppPaths::with_root(dest_dir.path());
        dest_paths.ensure().unwrap();
        fs::write(&dest_paths.state_file, b"{}").unwrap();
        let (imported, summary) = import_library_archive(&dest_paths, &archive).unwrap();
        assert_eq!(imported.profiles.len(), 1);
        assert_eq!(imported.profiles[0].title, "Archived Profile");
        assert!(summary.safety_backup.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(
            fs::read(dest_paths.profile_saves("abc123").join("save0.zds")).unwrap(),
            b"save data"
        );
        assert_eq!(
            fs::read(dest_paths.artwork_dir.join("profile-abc123-banner.png")).unwrap(),
            b"art"
        );
        let loaded = load_state(&dest_paths).unwrap();
        assert_eq!(loaded.state.profiles[0].title, "Archived Profile");
        assert_eq!(loaded.state.map_pack_names.len(), 1);
        assert_eq!(loaded.state.map_pack_names[0].name, "Archive Pack");
        assert_eq!(loaded.state.mod_pack_names.len(), 1);
        assert_eq!(loaded.state.mod_pack_names[0].name, "Archive Mods");
    }
}
