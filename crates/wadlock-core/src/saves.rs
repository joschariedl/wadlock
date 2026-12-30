//! Save-game summaries, backups, restore and automatic snapshots.
//!
//! Saves live in each profile's `saves/` folder. Manual backups are portable
//! ZIP archives; automatic snapshots are timestamped ZIPs in
//! `profiles/<id>/save-backups/` created before loadout changes and before a
//! restore replaces the current saves. Archives are validated before use:
//! no absolute paths, `..` traversal, backslashes, symlinks, encrypted entries
//! or oversized payloads are accepted.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::model::Profile;
use crate::paths::AppPaths;
use crate::util::{ensure_dir, file_stamp, now_unix, prefers_stored_zip, slugify, valid_id};

pub const MAX_SAVE_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_SAVE_ENTRIES: usize = 10_000;
const MAX_SNAPSHOTS: usize = 8;
const MAX_SCAN_DEPTH: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveSummary {
    pub file_count: usize,
    pub total_bytes: u64,
    pub latest_modified: Option<u64>,
    pub latest_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSnapshot {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<u64>,
    pub file_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFileEntry {
    pub relative: String,
    pub size: u64,
    /// Unix timestamp in seconds.
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveArchiveEntry {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveArchiveSummary {
    pub file_count: usize,
    pub total_bytes: u64,
}

fn checked_saves_dir(paths: &AppPaths, profile_id: &str) -> Result<PathBuf> {
    if !valid_id(profile_id) {
        bail!("The selected profile id isn't valid for save operations.");
    }
    Ok(paths.profile_saves(profile_id))
}

fn snapshots_dir(paths: &AppPaths, profile_id: &str) -> Result<PathBuf> {
    if !valid_id(profile_id) {
        bail!("The selected profile id isn't valid for save operations.");
    }
    Ok(paths.profile_dir(profile_id).join("save-backups"))
}

/// Scan a saves folder recursively for regular files. Symlinks and special
/// files are ignored; hidden files are included because UZDoom controls the
/// save naming scheme.
fn collect_save_files(root: &Path) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf)>) {
        if depth > MAX_SCAN_DEPTH || out.len() >= MAX_SAVE_ENTRIES {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if out.len() >= MAX_SAVE_ENTRIES {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file");
            let relative = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                walk(&path, &relative, depth + 1, out);
            } else if meta.is_file() {
                out.push((relative, path));
            }
        }
    }

    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, "", 0, &mut out);
    }
    out
}

/// Summary of a profile's current save files (count, size, newest file).
pub fn saves_summary(paths: &AppPaths, profile_id: &str) -> SaveSummary {
    let Ok(dir) = checked_saves_dir(paths, profile_id) else {
        return SaveSummary::default();
    };
    let files = collect_save_files(&dir);
    let mut summary = SaveSummary {
        file_count: files.len(),
        ..Default::default()
    };
    for (relative, path) in files {
        let Some(stamp) = file_stamp(&path) else {
            continue;
        };
        summary.total_bytes = summary.total_bytes.saturating_add(stamp.len);
        if let Some(modified) = stamp.modified.map(|nanos| nanos / 1_000_000_000)
            && summary
                .latest_modified
                .is_none_or(|latest| modified >= latest)
        {
            summary.latest_modified = Some(modified);
            summary.latest_name = Some(relative);
        }
    }
    summary
}

/// Validate that a ZIP entry name is a safe, relative path.
fn safe_entry_path(name: &str) -> Option<PathBuf> {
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

/// Validate a portable saves ZIP and report its file count/size without
/// extracting anything.
pub fn inspect_saves_zip(src: &Path) -> Result<SaveArchiveSummary> {
    let meta = fs::metadata(src)
        .with_context(|| format!("Couldn't read save archive {}", src.display()))?;
    if !meta.is_file() {
        bail!("The selected save archive isn't a file.");
    }
    if meta.len() > MAX_SAVE_ARCHIVE_BYTES {
        bail!("The save archive is larger than 4 GB and wasn't opened.");
    }
    let file =
        File::open(src).with_context(|| format!("Couldn't open save archive {}", src.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("{} isn't a valid ZIP archive", src.display()))?;
    if archive.len() > MAX_SAVE_ENTRIES {
        bail!("The save archive contains more than {MAX_SAVE_ENTRIES} entries.");
    }
    let mut summary = SaveArchiveSummary {
        file_count: 0,
        total_bytes: 0,
    };
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("Couldn't read an entry in {}", src.display()))?;
        if entry.encrypted() {
            bail!("Encrypted save archives aren't supported.");
        }
        let name = entry.name().context("ZIP entry name isn't valid UTF-8")?;
        if entry.is_dir() || name.ends_with('/') {
            let trimmed = name.trim_end_matches('/');
            if safe_entry_path(trimmed).is_none() {
                bail!("The save archive contains an unsafe entry path: {name}");
            }
            continue;
        }
        if safe_entry_path(&name).is_none() {
            bail!("The save archive contains an unsafe entry path: {name}");
        }
        if is_symlink_mode(entry.unix_mode()) {
            bail!("The save archive contains a symbolic link entry.");
        }
        summary.file_count += 1;
        summary.total_bytes = summary.total_bytes.saturating_add(entry.size());
        if summary.total_bytes > MAX_SAVE_ARCHIVE_BYTES {
            bail!("The save archive expands to more than 4 GB and was rejected.");
        }
    }
    if summary.file_count == 0 {
        bail!("The save archive doesn't contain any save files.");
    }
    Ok(summary)
}

fn unique_temp_sibling(dest: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("backup.zip");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(parent.join(format!(".{name}.{suffix}-{}-{nonce}", std::process::id())))
}

fn write_saves_zip(paths: &AppPaths, profile_id: &str, dest: &Path) -> Result<usize> {
    let dir = checked_saves_dir(paths, profile_id)?;
    let files = collect_save_files(&dir);
    if files.is_empty() {
        bail!("No save files found for this profile.");
    }
    let total: u64 = files
        .iter()
        .filter_map(|(_, path)| file_stamp(path).map(|stamp| stamp.len))
        .sum();
    if total > MAX_SAVE_ARCHIVE_BYTES {
        bail!("These saves total more than 4 GB; back them up separately from the saves folder.");
    }
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir(parent)?;
    }
    let temp = unique_temp_sibling(dest, "tmp")?;
    let result = (|| -> Result<usize> {
        let file = File::create(&temp)
            .with_context(|| format!("Couldn't create save archive {}", temp.display()))?;
        let mut writer = ZipWriter::new(file);
        let text_options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
            .unix_permissions(0o600);
        for (relative, path) in &files {
            let options = if prefers_stored_zip(path) {
                SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .unix_permissions(0o600)
            } else {
                text_options
            };
            writer
                .start_file(relative, options)
                .with_context(|| format!("Couldn't add {relative} to the archive"))?;
            let mut src = File::open(path)
                .with_context(|| format!("Couldn't read save file {}", path.display()))?;
            io::copy(&mut src, &mut writer)
                .with_context(|| format!("Couldn't write {relative} to the archive"))?;
        }
        let file = writer
            .finish()
            .context("Couldn't finish the save archive")?;
        file.sync_all().ok();
        fs::rename(&temp, dest)
            .with_context(|| format!("Couldn't move save archive into {}", dest.display()))?;
        Ok(files.len())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Write a portable saves backup ZIP to a user-chosen path.
pub fn backup_saves_to_zip(paths: &AppPaths, profile_id: &str, dest: &Path) -> Result<usize> {
    if dest.is_dir() {
        bail!("Choose a ZIP file path, not a directory.");
    }
    write_saves_zip(paths, profile_id, dest)
}

/// List automatic snapshots for a profile, newest first.
pub fn list_snapshots(paths: &AppPaths, profile_id: &str) -> Vec<SaveSnapshot> {
    let Ok(dir) = snapshots_dir(paths, profile_id) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut snapshots: Vec<SaveSnapshot> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("zip") {
                return None;
            }
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64);
            let file_count = inspect_saves_zip(&path)
                .map(|summary| summary.file_count)
                .unwrap_or(0);
            Some(SaveSnapshot {
                path,
                name,
                size: meta.len(),
                modified,
                file_count,
            })
        })
        .collect();
    snapshots.sort_by(|a, b| {
        b.modified
            .unwrap_or(0)
            .cmp(&a.modified.unwrap_or(0))
            .then_with(|| b.name.cmp(&a.name))
    });
    snapshots
}

fn prune_snapshots(paths: &AppPaths, profile_id: &str) {
    let snapshots = list_snapshots(paths, profile_id);
    for old in snapshots.into_iter().skip(MAX_SNAPSHOTS) {
        let _ = fs::remove_file(old.path);
    }
}

fn create_snapshot(paths: &AppPaths, profile_id: &str) -> Result<Option<SaveSnapshot>> {
    let saves_dir = checked_saves_dir(paths, profile_id)?;
    if collect_save_files(&saves_dir).is_empty() {
        return Ok(None);
    }
    let dir = snapshots_dir(paths, profile_id)?;
    ensure_dir(&dir)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("saves-{}-{nonce}.zip", now_unix());
    let path = dir.join(&name);
    let file_count = write_saves_zip(paths, profile_id, &path)?;
    prune_snapshots(paths, profile_id);
    let meta = fs::metadata(&path).ok();
    Ok(Some(SaveSnapshot {
        path: path.clone(),
        name,
        size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
        modified: meta
            .and_then(|m| m.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64),
        file_count,
    }))
}

/// Create an automatic snapshot before a loadout change (or restore).
/// Returns `None` when the profile has no save files yet.
pub fn auto_snapshot_saves(paths: &AppPaths, profile_id: &str) -> Result<Option<SaveSnapshot>> {
    create_snapshot(paths, profile_id)
}

/// Replace a profile's saves with the contents of a validated ZIP archive.
/// The previous saves are snapshotted first when any exist; extraction happens
/// in a temporary folder under the profile directory and is swapped in only
/// after every file was extracted successfully. Returns the restored file count.
pub fn restore_saves_from_zip(paths: &AppPaths, profile_id: &str, src: &Path) -> Result<usize> {
    let summary = inspect_saves_zip(src)?;
    let saves_dir = checked_saves_dir(paths, profile_id)?;
    let profile_dir = paths.profile_dir(profile_id);
    ensure_dir(&profile_dir)?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_dir = profile_dir.join(format!(".saves-restore-{}-{nonce}", std::process::id()));
    fs::create_dir(&temp_dir)
        .with_context(|| format!("Couldn't create restore folder {}", temp_dir.display()))?;

    let extract_result = (|| -> Result<usize> {
        let file = File::open(src)
            .with_context(|| format!("Couldn't open save archive {}", src.display()))?;
        let mut archive = ZipArchive::new(file)
            .with_context(|| format!("{} isn't a valid ZIP archive", src.display()))?;
        let mut restored = 0usize;
        let mut total_written = 0u64;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .with_context(|| format!("Couldn't read an entry in {}", src.display()))?;
            if entry.encrypted() {
                bail!("Encrypted save archives aren't supported.");
            }
            let name = entry.name().context("ZIP entry name isn't valid UTF-8")?;
            let is_dir = entry.is_dir() || name.ends_with('/');
            if entry.size() > 0 && is_dir {
                bail!("Invalid directory entry in save archive.");
            }
            let Some(relative) = safe_entry_path(&name) else {
                if is_dir && name.ends_with('/') {
                    // Directories themselves are validated too; reject traversal.
                    let trimmed = name.trim_end_matches('/');
                    if safe_entry_path(trimmed).is_some() {
                        continue;
                    }
                }
                bail!("The save archive contains an unsafe entry path: {name}");
            };
            if is_symlink_mode(entry.unix_mode()) {
                bail!("The save archive contains a symbolic link entry.");
            }
            let dest = temp_dir.join(&relative);
            if is_dir {
                fs::create_dir_all(&dest).with_context(|| {
                    format!(
                        "Couldn't create folder in save restore: {}",
                        relative.display()
                    )
                })?;
                continue;
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).with_context(|| {
                    format!(
                        "Couldn't create folder in save restore: {}",
                        parent.display()
                    )
                })?;
            }
            let mut out = File::create(&dest)
                .with_context(|| format!("Couldn't write restored save {}", relative.display()))?;
            let remaining = MAX_SAVE_ARCHIVE_BYTES.saturating_sub(total_written);
            let copied = io::copy(&mut (&mut entry).take(remaining + 1), &mut out)
                .with_context(|| format!("Couldn't restore save {}", relative.display()))?;
            total_written = total_written.saturating_add(copied);
            if total_written > MAX_SAVE_ARCHIVE_BYTES {
                bail!("The save archive expands to more than 4 GB and was rejected.");
            }
            restored += 1;
        }
        if restored == 0 {
            bail!("The save archive doesn't contain any save files.");
        }
        if restored != summary.file_count {
            bail!("The save archive changed while it was being restored.");
        }
        Ok(restored)
    })();

    let restored = match extract_result {
        Ok(count) => count,
        Err(err) => {
            let _ = fs::remove_dir_all(&temp_dir);
            return Err(err);
        }
    };

    // Safety snapshot of the current saves before replacing them.
    if let Err(err) = create_snapshot(paths, profile_id) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(err.context("Couldn't snapshot the current saves before restoring"));
    }

    let old_dir = profile_dir.join(format!(".saves-replaced-{}-{nonce}", std::process::id()));
    let had_old = saves_dir.exists();
    if had_old {
        fs::rename(&saves_dir, &old_dir).with_context(|| {
            format!(
                "Couldn't move the current saves folder {}",
                saves_dir.display()
            )
        })?;
    }
    if let Err(err) = fs::rename(&temp_dir, &saves_dir) {
        if had_old {
            let _ = fs::rename(&old_dir, &saves_dir);
        }
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(err).with_context(|| {
            format!(
                "Couldn't install restored saves into {}",
                saves_dir.display()
            )
        });
    }
    if had_old {
        let _ = fs::remove_dir_all(&old_dir);
    }
    Ok(restored)
}

/// List the profile's current save files, newest first (bounded by the save
/// scan limits). Timestamps are Unix seconds for display.
pub fn list_save_files(paths: &AppPaths, profile_id: &str) -> Vec<SaveFileEntry> {
    let Ok(dir) = checked_saves_dir(paths, profile_id) else {
        return Vec::new();
    };
    let mut entries: Vec<SaveFileEntry> = collect_save_files(&dir)
        .into_iter()
        .filter_map(|(relative, path)| {
            let stamp = file_stamp(&path)?;
            Some(SaveFileEntry {
                relative,
                size: stamp.len,
                modified: stamp.modified.map(|nanos| nanos / 1_000_000_000),
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.modified
            .unwrap_or(0)
            .cmp(&a.modified.unwrap_or(0))
            .then_with(|| a.relative.cmp(&b.relative))
    });
    entries
}

/// Delete one save file from a profile's saves folder. Only safe relative
/// paths inside the saves folder are accepted; the folder itself is kept.
pub fn delete_save_file(paths: &AppPaths, profile_id: &str, relative: &str) -> Result<()> {
    let dir = checked_saves_dir(paths, profile_id)?;
    let safe = safe_entry_path(relative).context("Invalid save file name.")?;
    let target = dir.join(&safe);
    let meta = fs::symlink_metadata(&target)
        .with_context(|| format!("Save file not found: {relative}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Only regular save files can be deleted.");
    }
    fs::remove_file(&target)
        .with_context(|| format!("Couldn't delete save file {}", target.display()))?;
    // Remove now-empty parent directories (but never the saves folder itself).
    let mut parent = target.parent();
    while let Some(dir_path) = parent
        && dir_path != dir
        && dir_path.starts_with(&dir)
    {
        if fs::remove_dir(dir_path).is_err() {
            break;
        }
        parent = dir_path.parent();
    }
    Ok(())
}

/// Validate a save archive and list its file entries without extracting.
pub fn list_save_archive_entries(src: &Path) -> Result<Vec<SaveArchiveEntry>> {
    let meta = fs::metadata(src)
        .with_context(|| format!("Couldn't read save archive {}", src.display()))?;
    if !meta.is_file() {
        bail!("The selected save archive isn't a file.");
    }
    if meta.len() > MAX_SAVE_ARCHIVE_BYTES {
        bail!("The save archive is larger than 4 GB and wasn't opened.");
    }
    let file =
        File::open(src).with_context(|| format!("Couldn't open save archive {}", src.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("{} isn't a valid ZIP archive", src.display()))?;
    if archive.len() > MAX_SAVE_ENTRIES {
        bail!("The save archive contains more than {MAX_SAVE_ENTRIES} entries.");
    }
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("Couldn't read an entry in {}", src.display()))?;
        if entry.encrypted() {
            bail!("Encrypted save archives aren't supported.");
        }
        let name = entry.name().context("ZIP entry name isn't valid UTF-8")?;
        let is_dir = entry.is_dir() || name.ends_with('/');
        if is_dir {
            let trimmed = name.trim_end_matches('/');
            if safe_entry_path(trimmed).is_none() {
                bail!("The save archive contains an unsafe entry path: {name}");
            }
            continue;
        }
        if safe_entry_path(&name).is_none() {
            bail!("The save archive contains an unsafe entry path: {name}");
        }
        if is_symlink_mode(entry.unix_mode()) {
            bail!("The save archive contains a symbolic link entry.");
        }
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_SAVE_ARCHIVE_BYTES {
            bail!("The save archive expands to more than 4 GB and was rejected.");
        }
        entries.push(SaveArchiveEntry {
            name: name.to_string(),
            size: entry.size(),
        });
    }
    if entries.is_empty() {
        bail!("The save archive doesn't contain any save files.");
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Restore a single save file from a validated archive or snapshot. Existing
/// saves are snapshotted first when the saves folder is non-empty.
pub fn restore_save_file_from_zip(
    paths: &AppPaths,
    profile_id: &str,
    src: &Path,
    relative: &str,
) -> Result<u64> {
    let safe = safe_entry_path(relative).context("Invalid save file name.")?;
    let meta = fs::metadata(src)
        .with_context(|| format!("Couldn't read save archive {}", src.display()))?;
    if !meta.is_file() || meta.len() > MAX_SAVE_ARCHIVE_BYTES {
        bail!("The selected save archive isn't a supported file.");
    }
    let saves_dir = checked_saves_dir(paths, profile_id)?;
    ensure_dir(&saves_dir)?;
    let target = saves_dir.join(&safe);
    if let Some(parent) = target.parent() {
        ensure_dir(parent)?;
    }
    let file =
        File::open(src).with_context(|| format!("Couldn't open save archive {}", src.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("{} isn't a valid ZIP archive", src.display()))?;
    let mut found = None;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("Couldn't read an entry in {}", src.display()))?;
        let name = entry.name().ok();
        if entry.is_dir() || name.as_deref() != Some(relative) {
            continue;
        }
        if entry.encrypted() || is_symlink_mode(entry.unix_mode()) {
            bail!("The save entry can't be restored safely.");
        }
        if entry.size() > MAX_SAVE_ARCHIVE_BYTES {
            bail!("The save entry is too large to restore.");
        }
        found = Some((index, entry.size()));
        break;
    }
    let Some((index, size)) = found else {
        bail!("The selected save file wasn't found in the archive.");
    };
    // Snapshot current saves before changing a non-empty saves folder.
    if !collect_save_files(&saves_dir).is_empty() {
        create_snapshot(paths, profile_id)?;
    }
    let mut entry = archive
        .by_index(index)
        .with_context(|| format!("Couldn't read the selected entry in {}", src.display()))?;
    let temp = unique_temp_sibling(&target, "restore")?;
    let result = (|| -> Result<u64> {
        let mut out = File::create(&temp)
            .with_context(|| format!("Couldn't create restore file {}", temp.display()))?;
        let copied = io::copy(&mut (&mut entry).take(size + 1), &mut out)
            .context("Couldn't extract the selected save file.")?;
        if copied > size {
            bail!("The save entry changed while it was being restored.");
        }
        out.sync_all().ok();
        drop(out);
        fs::rename(&temp, &target)
            .with_context(|| format!("Couldn't install restored save {}", target.display()))?;
        Ok(copied)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Delete one automatic snapshot from a profile's history. Only files inside
/// the profile's snapshot folder are accepted.
pub fn delete_snapshot(paths: &AppPaths, profile_id: &str, snapshot_path: &Path) -> Result<()> {
    let dir = snapshots_dir(paths, profile_id)?;
    if snapshot_path.parent() != Some(dir.as_path())
        || snapshot_path.extension().and_then(|e| e.to_str()) != Some("zip")
    {
        bail!("That snapshot isn't in this profile's snapshot history.");
    }
    let meta = fs::symlink_metadata(snapshot_path)
        .with_context(|| format!("Snapshot not found: {}", snapshot_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Only regular snapshot files can be deleted.");
    }
    fs::remove_file(snapshot_path)
        .with_context(|| format!("Couldn't delete snapshot {}", snapshot_path.display()))?;
    Ok(())
}

/// Default filename offered when exporting a profile's saves.
pub fn suggested_save_backup_name(profile: &Profile) -> String {
    format!("wadlock-{}-saves.zip", slugify(&profile.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn save_backup_restore_and_snapshots_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let profile_id = "abc123";
        let saves = paths.profile_saves(profile_id);
        fs::create_dir_all(saves.join("sub")).unwrap();
        fs::write(saves.join("save0.zds"), b"first save").unwrap();
        fs::write(saves.join("sub/nested.zds"), b"nested save").unwrap();
        let summary = saves_summary(&paths, profile_id);
        assert_eq!(summary.file_count, 2);
        assert!(summary.total_bytes > 0);
        assert!(summary.latest_modified.is_some());

        let backup = dir.path().join("manual.zip");
        assert_eq!(backup_saves_to_zip(&paths, profile_id, &backup).unwrap(), 2);
        {
            let mut archive = ZipArchive::new(File::open(&backup).unwrap()).unwrap();
            assert_eq!(
                archive.by_name("save0.zds").unwrap().compression(),
                CompressionMethod::Stored
            );
        }
        let inspected = inspect_saves_zip(&backup).unwrap();
        assert_eq!(inspected.file_count, 2);

        // Restore replaces the current contents (and snapshots them first).
        fs::remove_dir_all(&saves).unwrap();
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("different.zds"), b"changed").unwrap();
        let restored = restore_saves_from_zip(&paths, profile_id, &backup).unwrap();
        assert_eq!(restored, 2);
        assert_eq!(fs::read(saves.join("save0.zds")).unwrap(), b"first save");
        assert_eq!(
            fs::read(saves.join("sub/nested.zds")).unwrap(),
            b"nested save"
        );
        assert!(!saves.join("different.zds").exists());

        let snapshots = list_snapshots(&paths, profile_id);
        assert_eq!(snapshots.len(), 1);
        assert!(snapshots[0].path.is_file());
        assert!(auto_snapshot_saves(&paths, profile_id).unwrap().is_some());
        assert_eq!(list_snapshots(&paths, profile_id).len(), 2);
    }

    #[test]
    fn restore_rejects_zip_slip_entries() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let evil = dir.path().join("evil.zip");
        {
            let file = File::create(&evil).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../escape.zds", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"nope").unwrap();
            writer.finish().unwrap();
        }
        assert!(inspect_saves_zip(&evil).is_err());
        assert!(restore_saves_from_zip(&paths, "abc123", &evil).is_err());
        assert!(!paths.profile_dir("abc123").join("escape.zds").exists());
    }

    #[test]
    fn snapshots_are_pruned_to_limit() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let saves = paths.profile_saves("abc123");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("save0.zds"), b"save").unwrap();
        // Create snapshots with distinct names/timestamps; pruning happens in
        // auto_snapshot_saves after each one is written.
        for _ in 0..(MAX_SNAPSHOTS + 3) {
            auto_snapshot_saves(&paths, "abc123").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(list_snapshots(&paths, "abc123").len() <= MAX_SNAPSHOTS);
    }

    #[test]
    fn save_browser_lists_deletes_and_restores_individual_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let profile_id = "abc123";
        let saves = paths.profile_saves(profile_id);
        fs::create_dir_all(saves.join("sub")).unwrap();
        fs::write(saves.join("save0.zds"), b"first save").unwrap();
        fs::write(saves.join("sub/nested.zds"), b"nested save").unwrap();

        let listed = list_save_files(&paths, profile_id);
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|entry| entry.relative == "save0.zds"));
        assert!(listed.iter().all(|entry| entry.modified.is_some()));

        let snapshot = auto_snapshot_saves(&paths, profile_id).unwrap().unwrap();
        assert_eq!(snapshot.file_count, 2);
        let entries = list_save_archive_entries(&snapshot.path).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|entry| entry.name == "sub/nested.zds"));

        delete_save_file(&paths, profile_id, "sub/nested.zds").unwrap();
        assert!(!saves.join("sub/nested.zds").exists());
        assert!(!saves.join("sub").exists());
        assert!(list_save_files(&paths, profile_id).len() == 1);

        let restored =
            restore_save_file_from_zip(&paths, profile_id, &snapshot.path, "sub/nested.zds")
                .unwrap();
        assert_eq!(restored, b"nested save".len() as u64);
        assert_eq!(
            fs::read(saves.join("sub/nested.zds")).unwrap(),
            b"nested save"
        );
        // Restoring an existing file snapshotted the current saves first.
        assert!(list_snapshots(&paths, profile_id).len() >= 2);

        delete_snapshot(&paths, profile_id, &snapshot.path).unwrap();
        assert!(!snapshot.path.exists());
        assert!(delete_snapshot(&paths, profile_id, &snapshot.path).is_err());
        assert!(delete_save_file(&paths, profile_id, "../escape").is_err());
    }
}
