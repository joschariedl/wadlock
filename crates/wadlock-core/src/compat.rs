//! Advisory compatibility checks.
//!
//! These checks are deliberately explainable and conservative. They never
//! claim a loadout is guaranteed to work; they surface the problems that can be
//! detected without running UZDoom or parsing every scripting language.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use log::warn;

use crate::keymap::ModKeybindSource;
use crate::library::ModMetadataUpdate;
use crate::mod_options::{
    ModMenuContext, ModOptionSource, ScannedModConfig, aggregate_mod_configurations,
    scan_mod_configuration,
};
use crate::model::{GameFamily, Iwad, MAP_SCAN_VERSION, ModKind, Profile};
use crate::paths::AppPaths;
use crate::util::{
    FileStamp, atomic_write, atomic_write_json, ensure_dir, file_stamp, hash_file, parallel_map,
    valid_id,
};
use crate::wad::{ModInfo, inspect_mod};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub severity: Severity,
    pub code: String,
    pub title: String,
    pub detail: String,
}

impl Issue {
    fn new(
        severity: Severity,
        code: impl Into<String>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            code: code.into(),
            title: title.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckedMod {
    pub index: usize,
    pub path: PathBuf,
    pub name: String,
    pub enabled: bool,
    pub missing: bool,
    pub info: Option<Arc<ModInfo>>,
    pub sha256: Option<String>,
}

impl CheckedMod {
    pub fn maps(&self) -> &[String] {
        self.info.as_ref().map(|i| i.maps.as_slice()).unwrap_or(&[])
    }

    pub fn actors(&self) -> &[String] {
        self.info
            .as_ref()
            .map(|i| i.actors.as_slice())
            .unwrap_or(&[])
    }

    pub fn kind(&self) -> ModKind {
        self.info
            .as_ref()
            .map(|i| i.kind)
            .unwrap_or_else(|| ModKind::from_path(&self.path))
    }

    pub fn map_family(&self) -> GameFamily {
        self.info
            .as_ref()
            .map(|i| i.map_family())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchStatus {
    Ready,
    Warnings,
    Blocked,
}

impl LaunchStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Warnings => "Check loadout",
            Self::Blocked => "Can't launch",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub issues: Vec<Issue>,
    pub checked: Vec<CheckedMod>,
    pub enabled_count: usize,
    pub maps: Vec<String>,
    /// Map slots provided by the selected IWAD itself.
    #[serde(default)]
    pub iwad_maps: Vec<String>,
}

impl CompatibilityReport {
    pub fn status(&self) -> LaunchStatus {
        if self.issues.iter().any(|i| i.severity == Severity::Error) {
            LaunchStatus::Blocked
        } else if self.issues.iter().any(|i| i.severity == Severity::Warning) {
            LaunchStatus::Warnings
        } else {
            LaunchStatus::Ready
        }
    }

    pub fn errors(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Warning)
            .count()
    }

    pub fn infos(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Info)
            .count()
    }
}

/// Version of the on-disk compatibility/mod-options cache. Bump when the
/// inspection or option-discovery format/logic changes so old caches refetch.
pub const REPORT_CACHE_VERSION: u32 = 12;
pub const MAX_LUMP_OVERLAPS: usize = 300;

/// One lump name contained in multiple enabled mods; the last mod in load
/// order is the one UZDoom ends up using for that lump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LumpOverlap {
    pub lump: String,
    pub winner_index: usize,
    pub winner_name: String,
    pub owners: Vec<(usize, String)>,
}

/// Collect lump names shared by two or more enabled, inspected mods. Owners
/// are ordered by load position (later wins). Returns the first `limit`
/// overlaps plus the total overlap count.
/// Whether a checked profile entry is map content rather than a visible
/// loadout mod: all `Profile::map_files` entries (manual maps and
/// playlist-managed mapsets), map-only files, or playlist-managed entries.
fn is_profile_map_content(profile: &Profile, checked: &CheckedMod) -> bool {
    profile.all_mod_at(checked.index).is_some_and(|entry| {
        entry.map_only || entry.playlist_managed || checked.index >= profile.mods.len()
    })
}

fn collect_lump_overlaps(
    checked: &[CheckedMod],
    limit: usize,
    include: impl Fn(&CheckedMod) -> bool,
) -> (Vec<LumpOverlap>, usize) {
    let mut enabled: Vec<&CheckedMod> = checked
        .iter()
        .filter(|m| m.enabled && !m.missing && m.info.is_some() && include(m))
        .collect();
    enabled.sort_by_key(|m| m.index);
    let mut map: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    let mut display: HashMap<String, String> = HashMap::new();
    for m in enabled {
        let Some(info) = &m.info else {
            continue;
        };
        let mut seen = HashSet::new();
        for lump in &info.lumps {
            let display_name = lump.trim();
            if display_name.is_empty() {
                continue;
            }
            let key = display_name.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            display
                .entry(key.clone())
                .or_insert_with(|| display_name.to_string());
            map.entry(key).or_default().push((m.index, m.name.clone()));
        }
    }
    let mut overlaps: Vec<LumpOverlap> = map
        .into_iter()
        .filter(|(_, owners)| owners.len() >= 2)
        .map(|(key, owners)| {
            let (winner_index, winner_name) = owners
                .last()
                .cloned()
                .expect("filtered to at least two owners");
            LumpOverlap {
                lump: display.remove(&key).unwrap_or(key),
                winner_index,
                winner_name,
                owners,
            }
        })
        .collect();
    overlaps.sort_by(|a, b| {
        a.lump
            .to_ascii_lowercase()
            .cmp(&b.lump.to_ascii_lowercase())
            .then_with(|| a.winner_index.cmp(&b.winner_index))
    });
    let total = overlaps.len();
    overlaps.truncate(limit);
    (overlaps, total)
}

/// Collect lump overlaps for a profile's visible loadout mods. Profile map
/// files and playlist-managed mapsets are excluded so the Lump winners
/// inspector does not show expected map resources as loadout conflicts.
pub fn loadout_lump_overlaps_for_profile(
    profile: &Profile,
    checked: &[CheckedMod],
    limit: usize,
) -> (Vec<LumpOverlap>, usize) {
    collect_lump_overlaps(checked, limit, |m| !is_profile_map_content(profile, m))
}

/// Collect lump names shared by two or more enabled, inspected checked files
/// regardless of profile map-content status (used by focused core tests).
pub fn loadout_lump_overlaps(checked: &[CheckedMod], limit: usize) -> (Vec<LumpOverlap>, usize) {
    collect_lump_overlaps(checked, limit, |_| true)
}

/// Persisted result of one background profile scan (compatibility report +
/// discovered mod options), keyed by the profile's loadout fingerprint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedReport {
    pub version: u32,
    pub profile_id: String,
    pub key: u64,
    pub report: CompatibilityReport,
    #[serde(default)]
    pub mod_options: Vec<ModOptionSource>,
    #[serde(default)]
    pub mod_keybinds: Vec<ModKeybindSource>,
    #[serde(default)]
    pub lump_overlaps: Vec<LumpOverlap>,
    #[serde(default)]
    pub lump_overlap_count: usize,
}

pub fn report_cache_path(paths: &AppPaths, profile_id: &str) -> Option<PathBuf> {
    if !valid_id(profile_id) {
        return None;
    }
    Some(
        paths
            .cache_dir
            .join("compat")
            .join(format!("{profile_id}.json")),
    )
}

fn report_cache_key_path(paths: &AppPaths, profile_id: &str) -> Option<PathBuf> {
    if !valid_id(profile_id) {
        return None;
    }
    Some(
        paths
            .cache_dir
            .join("compat")
            .join(format!("{profile_id}.key")),
    )
}

pub fn load_cached_report(paths: &AppPaths, profile_id: &str, key: u64) -> Option<CachedReport> {
    let path = report_cache_path(paths, profile_id)?;
    // The tiny sidecar lets loadouts with a different fingerprint reject a
    // stale cache without deserializing the full (often multi-megabyte) report.
    if let Some(key_path) = report_cache_key_path(paths, profile_id)
        && let Ok(stored_key) = fs::read_to_string(key_path)
        && stored_key.trim() != key.to_string()
    {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let cached: CachedReport = serde_json::from_str(&text).ok()?;
    if cached.version != REPORT_CACHE_VERSION
        || cached.profile_id != profile_id
        || cached.key != key
    {
        return None;
    }
    Some(cached)
}

pub fn save_cached_report(paths: &AppPaths, cached: &CachedReport) -> Result<()> {
    let path = report_cache_path(paths, &cached.profile_id)
        .context("Profile id is unsafe for a report cache path")?;
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    atomic_write_json(&path, cached)?;
    if let Some(key_path) = report_cache_key_path(paths, &cached.profile_id) {
        atomic_write(&key_path, format!("{}\n", cached.key).as_bytes())?;
    }
    Ok(())
}

pub fn remove_cached_report(paths: &AppPaths, profile_id: &str) {
    if let Some(path) = report_cache_path(paths, profile_id) {
        let _ = fs::remove_file(path);
    }
    if let Some(key_path) = report_cache_key_path(paths, profile_id) {
        let _ = fs::remove_file(key_path);
    }
}

/// Inspect every file in a profile. Disabled files are inspected too so the UI
/// can show what they are, but they do not affect the verdict.
pub fn inspect_profile(profile: &Profile) -> Vec<CheckedMod> {
    inspect_profile_reusing(profile, None, &HashSet::new())
}

/// Like [`inspect_profile`], but reuse per-file inspection data from an earlier
/// report for files whose metadata has not changed. Reordering mods or toggling
/// them should only re-rank already inspected files and inspect new paths, not
/// re-read every archive on disk. `changed_paths` must list files whose
/// metadata changed (or was refreshed) before this call.
pub fn inspect_profile_reusing(
    profile: &Profile,
    previous: Option<&[CheckedMod]>,
    changed_paths: &HashSet<PathBuf>,
) -> Vec<CheckedMod> {
    inspect_profile_reusing_with_info(profile, previous, changed_paths, &HashMap::new())
}

/// Like [`inspect_profile_reusing`], but also reuses freshly inspected
/// [`ModInfo`] values from the metadata refresh pass so changed files are not
/// opened and parsed twice in one background scan.
pub fn inspect_profile_reusing_with_info(
    profile: &Profile,
    previous: Option<&[CheckedMod]>,
    changed_paths: &HashSet<PathBuf>,
    preinspected: &HashMap<PathBuf, Arc<ModInfo>>,
) -> Vec<CheckedMod> {
    let known: HashMap<&PathBuf, &CheckedMod> = previous
        .unwrap_or(&[])
        .iter()
        .filter(|checked| !checked.missing && checked.info.is_some())
        .map(|checked| (&checked.path, checked))
        .collect();
    let indices: Vec<usize> = (0..profile.all_mods_len()).collect();
    parallel_map(&indices, |&index| {
        let entry = profile
            .all_mod_at(index)
            .expect("index came from the profile length");
        let missing = !entry.path.is_file();
        let info = if missing {
            None
        } else if let Some(info) = preinspected.get(&entry.path) {
            Some(Arc::clone(info))
        } else if !changed_paths.contains(&entry.path)
            && let Some(checked) = known.get(&entry.path)
        {
            checked.info.clone()
        } else {
            Some(Arc::new(inspect_mod(&entry.path)))
        };
        CheckedMod {
            index,
            path: entry.path.clone(),
            name: entry.display_name(),
            enabled: entry.enabled,
            missing,
            info,
            sha256: entry.sha256.clone(),
        }
    })
}

/// Result of one combined background profile pass: metadata refreshes,
/// compatibility inspection and mod option/keybind discovery. Each changed or
/// newly seen archive is opened and parsed once for all three.
#[derive(Debug, Clone)]
pub struct ProfileScanResult {
    pub metadata_updates: Vec<ModMetadataUpdate>,
    pub checked: Vec<CheckedMod>,
    pub mod_options: Vec<ModOptionSource>,
    pub mod_keybinds: Vec<ModKeybindSource>,
}

struct PendingMetadata {
    stamp: FileStamp,
    hash_needed: bool,
}

struct ModScanOutcome {
    info: Option<Arc<ModInfo>>,
    config: Option<ScannedModConfig>,
    update: Option<ModMetadataUpdate>,
}

/// Refresh changed mod metadata, inspect the profile, and extract mod options
/// in one bounded parallel pass. Unchanged files reuse [`ModInfo`] from the
/// previous report; enabled files are opened once for both inspection and
/// option/keybind text extraction. Disabled files are still inspected so the
/// profile view can describe them, but their menu texts are not read.
pub fn scan_profile_with_mod_options(
    profile: &mut Profile,
    previous: Option<&[CheckedMod]>,
    context: &ModMenuContext,
) -> ProfileScanResult {
    scan_profile_with_mod_options_cached(profile, previous, context, None)
}

/// Like [`scan_profile_with_mod_options`], optionally reusing per-mod parsed
/// option/keybind results from `cache_dir/mod-config/` while file stamps stay
/// unchanged. This avoids re-reading every enabled archive on loadout changes.
pub fn scan_profile_with_mod_options_cached(
    profile: &mut Profile,
    previous: Option<&[CheckedMod]>,
    context: &ModMenuContext,
    cache_dir: Option<&Path>,
) -> ProfileScanResult {
    let timing_started = std::time::Instant::now();
    let known: HashMap<&PathBuf, &CheckedMod> = previous
        .unwrap_or(&[])
        .iter()
        .filter(|checked| !checked.missing && checked.info.is_some())
        .map(|checked| (&checked.path, checked))
        .collect();
    let stamps: Vec<Option<FileStamp>> = profile
        .all_mods()
        .map(|entry| file_stamp(&entry.path))
        .collect();
    let missing: Vec<bool> = profile
        .all_mods()
        .map(|entry| !entry.path.is_file())
        .collect();
    let pending: Vec<Option<PendingMetadata>> = profile
        .all_mods()
        .zip(stamps.iter())
        .map(|(entry, stamp)| {
            let stamp = (*stamp)?;
            let legacy_unknown_mtime = entry.file_mtime.is_none() && entry.file_ctime.is_none();
            let hash_needed = entry.sha256.is_none()
                || entry.size != stamp.len
                || (!legacy_unknown_mtime
                    && (entry.file_mtime != stamp.modified || entry.file_ctime != stamp.changed));
            let metadata_changed = entry.size != stamp.len
                || entry.file_mtime != stamp.modified
                || entry.file_ctime != stamp.changed;
            (hash_needed || metadata_changed).then_some(PendingMetadata { stamp, hash_needed })
        })
        .collect();
    let indices: Vec<usize> = (0..profile.all_mods_len()).collect();
    let outcomes: Vec<ModScanOutcome> = parallel_map(&indices, |&index| {
        let entry = profile
            .all_mod_at(index)
            .expect("index came from the profile length");
        if missing[index] {
            return ModScanOutcome {
                info: None,
                config: None,
                update: None,
            };
        }
        let changed = pending[index].is_some();
        let reused_info = if !changed {
            known
                .get(&entry.path)
                .and_then(|checked| checked.info.clone())
        } else {
            None
        };
        let known_map_only = !changed
            && (entry.map_only || reused_info.as_deref().is_some_and(ModInfo::is_map_only));
        let need_info = changed || reused_info.is_none();
        let need_texts = entry.enabled && !known_map_only;
        let cached_config = if need_texts {
            cache_dir.and_then(|dir| {
                let stamp = stamps[index]?;
                let (options, actions, keybinds) = crate::mod_options::load_cached_mod_config(
                    dir,
                    &entry.path,
                    stamp,
                    context.game,
                )?;
                Some((options, actions, keybinds))
            })
        } else {
            None
        };
        let (info, config) = if let Some((options, actions, keybinds)) = cached_config {
            let info = if need_info {
                scan_mod_configuration(entry, context, true, false)
                    .info
                    .map(Arc::new)
            } else {
                reused_info
            };
            (
                info,
                Some(ScannedModConfig {
                    mod_name: entry.display_name(),
                    mod_path: entry.path.clone(),
                    info: None,
                    options,
                    actions,
                    keybinds,
                }),
            )
        } else if need_info || need_texts {
            let mut config = scan_mod_configuration(entry, context, need_info, need_texts);
            let info = if need_info {
                config.info.take().map(Arc::new)
            } else {
                reused_info
            };
            if need_texts && let (Some(dir), Some(stamp)) = (cache_dir, stamps[index]) {
                crate::mod_options::store_cached_mod_config(
                    dir,
                    &entry.path,
                    stamp,
                    context.game,
                    &config.options,
                    &config.actions,
                    &config.keybinds,
                );
            }
            (info, need_texts.then_some(config))
        } else {
            (reused_info, None)
        };
        let update = pending[index].as_ref().map(|pending| {
            let sha256 = if pending.hash_needed {
                match hash_file(&entry.path) {
                    Ok(hash) => Some(hash),
                    Err(err) => {
                        warn!(
                            "Couldn't rehash modified mod {}: {err:#}",
                            entry.path.display()
                        );
                        entry.sha256.clone()
                    }
                }
            } else {
                entry.sha256.clone()
            };
            let content_changed = pending.hash_needed && sha256 != entry.sha256;
            let info_ref = info.as_deref();
            ModMetadataUpdate {
                path: entry.path.clone(),
                size: pending.stamp.len,
                sha256,
                file_mtime: pending.stamp.modified,
                file_ctime: pending.stamp.changed,
                maps: info_ref.map(|info| info.maps.clone()).unwrap_or_default(),
                map_family: info_ref.map(ModInfo::map_family).unwrap_or_default(),
                map_only: info_ref.is_some_and(ModInfo::is_map_only),
                map_scan_version: MAP_SCAN_VERSION,
                content_changed,
            }
        });
        ModScanOutcome {
            info,
            config,
            update,
        }
    });

    let mut metadata_updates = Vec::new();
    let mut checked = Vec::with_capacity(profile.all_mods_len());
    let mut configs: Vec<Option<ScannedModConfig>> = Vec::with_capacity(profile.all_mods_len());
    for (index, outcome) in outcomes.into_iter().enumerate() {
        if let Some(update) = &outcome.update {
            let entry = profile
                .all_mod_at_mut(index)
                .expect("index came from the profile length");
            entry.size = update.size;
            entry.sha256 = update.sha256.clone();
            entry.file_mtime = update.file_mtime;
            entry.file_ctime = update.file_ctime;
            entry.maps = update.maps.clone();
            entry.map_family = update.map_family;
            entry.map_only = update.map_only;
            entry.map_scan_version = update.map_scan_version;
            metadata_updates.push(update.clone());
        }
        let entry = profile
            .all_mod_at(index)
            .expect("index came from the profile length");
        checked.push(CheckedMod {
            index,
            path: entry.path.clone(),
            name: entry.display_name(),
            enabled: entry.enabled,
            missing: missing[index],
            info: outcome.info,
            sha256: entry.sha256.clone(),
        });
        if let Some(config) = outcome.config {
            configs.push(Some(config));
        } else {
            configs.push(None);
        }
    }
    let (mod_options, mod_keybinds) = aggregate_mod_configurations(configs);
    crate::util::log_timing(
        &format!(
            "profile scan+mod options {} ({} mods, {} option groups)",
            profile.id,
            profile.all_mods_len(),
            mod_options.len()
        ),
        timing_started,
    );
    ProfileScanResult {
        metadata_updates,
        checked,
        mod_options,
        mod_keybinds,
    }
}

pub fn check_profile(
    profile: &Profile,
    iwad: Option<&Iwad>,
    iwad_info: Option<&ModInfo>,
    checked: &[CheckedMod],
) -> CompatibilityReport {
    let mut report = CompatibilityReport {
        checked: checked.to_vec(),
        ..Default::default()
    };

    let enabled: Vec<&CheckedMod> = checked.iter().filter(|m| m.enabled).collect();
    report.enabled_count = enabled.len();

    let Some(iwad) = iwad else {
        report.issues.push(Issue::new(
            Severity::Error,
            "missing-iwad",
            "No game IWAD selected",
            "Choose a game IWAD, such as Freedoom, Doom, Heretic or Hexen, before launching.",
        ));
        return report;
    };

    if !iwad.path.is_file() {
        report.issues.push(Issue::new(
            Severity::Error,
            "iwad-file-missing",
            "The selected game IWAD is missing",
            format!("{} no longer exists.", iwad.path.display()),
        ));
    }

    let iwad_family = iwad_info
        .map(|i| i.game)
        .filter(|g| *g != GameFamily::Unknown)
        .unwrap_or(iwad.game);
    if let Some(info) = iwad_info {
        report.iwad_maps = info.maps.clone();
        if let Some(error) = &info.error {
            report.issues.push(Issue::new(
                Severity::Error,
                "iwad-invalid",
                "The game IWAD can't be read",
                error.clone(),
            ));
        }
        if !info.is_iwad() {
            report.issues.push(Issue::new(
                Severity::Error,
                "iwad-not-iwad",
                "That file isn't a game IWAD",
                "A profile must start from a game IWAD or a standalone .ipk3/.iwad game with IWADINFO. PWADs and mods belong in the mod list.",
            ));
        }
    }

    let mut map_union = BTreeSet::new();
    for m in &enabled {
        map_union.extend(m.maps().iter().cloned());
    }
    report.maps = map_union.into_iter().collect();

    // Missing and unreadable enabled mods.
    for m in &enabled {
        if m.missing {
            report.issues.push(Issue::new(
                Severity::Error,
                "mod-missing",
                format!("Missing file: {}", m.name),
                format!(
                    "{} no longer exists. Remove it or point the entry at the new file.",
                    m.path.display()
                ),
            ));
            continue;
        }
        if let Some(info) = &m.info {
            if let Some(error) = &info.error {
                report.issues.push(Issue::new(
                    Severity::Error,
                    "mod-invalid",
                    format!("Unreadable mod: {}", m.name),
                    error.clone(),
                ));
            }
            if info.is_iwad() {
                let detail = if info.iwad_info.is_some() {
                    "A standalone game IWAD (with IWADINFO) must not be loaded as a mod. Move it to the game IWAD slot."
                } else {
                    "A game IWAD must not be loaded as a mod. Move it to the game IWAD slot."
                };
                report.issues.push(Issue::new(
                    Severity::Error,
                    "iwad-in-mods",
                    format!("Game IWAD in the mod list: {}", m.name),
                    detail,
                ));
            }
        }
        if m.kind() == ModKind::Other {
            report.issues.push(Issue::new(
                Severity::Warning,
                "unknown-file-type",
                format!("Unknown file type: {}", m.name),
                "UZDoom may ignore this file. Supported types are WAD, PK3/IPK3/PKE/ZIP, PK7, DEH and BEX.",
            ));
        }
    }

    // Duplicate paths or identical content.
    let mut seen_paths: HashMap<&PathBuf, usize> = HashMap::new();
    let mut seen_hashes: HashMap<&str, usize> = HashMap::new();
    for m in &enabled {
        if let Some(previous) = seen_paths.insert(&m.path, m.index) {
            report.issues.push(Issue::new(
                Severity::Warning,
                "duplicate-path",
                format!("File added twice: {}", m.name),
                format!("Already added as entry #{previous}. Duplicate paths slow loading and can confuse overrides."),
            ));
        }
        if let Some(hash) = m.sha256.as_deref().filter(|h| !h.is_empty())
            && let Some(previous) = seen_hashes.insert(hash, m.index)
        {
            report.issues.push(Issue::new(
                    Severity::Warning,
                    "duplicate-content",
                    format!("Identical file content: {}", m.name),
                    format!("This file has the same SHA-256 as entry #{previous}. Remove one copy unless you know why both are needed."),
                ));
        }
    }

    // Map family mismatch.
    let iwad_doom_style = matches!(
        iwad_family,
        GameFamily::Doom1 | GameFamily::Doom2 | GameFamily::Chex | GameFamily::Unknown
    );
    if iwad_doom_style {
        let iwad_doom1 = matches!(iwad_family, GameFamily::Doom1 | GameFamily::Chex);
        let iwad_doom2 = iwad_family == GameFamily::Doom2;
        for m in &enabled {
            let family = m.map_family();
            if m.maps().is_empty() || family == GameFamily::Unknown {
                continue;
            }
            if iwad_doom1 && family == GameFamily::Doom2 {
                report.issues.push(Issue::new(
                    Severity::Warning,
                    "map-family-doom2-on-doom1",
                    format!("Doom 2 map format in a Doom 1 loadout: {}", m.name),
                    "This file defines MAP## maps, but the profile uses a Doom 1 game IWAD. The maps may load, but Doom 2 resources or actors can be missing.",
                ));
            } else if iwad_doom2 && family == GameFamily::Doom1 {
                report.issues.push(Issue::new(
                    Severity::Warning,
                    "map-family-doom1-on-doom2",
                    format!("Doom 1 map format in a Doom 2 loadout: {}", m.name),
                    "This file defines E#M# maps, but the profile uses a Doom 2 game IWAD. The maps may load, but the intended resources can differ.",
                ));
            }
        }
    }

    // GAMEINFO IWAD requirements.
    for m in &enabled {
        let Some(info) = &m.info else { continue };
        let Some(required) = &info.gameinfo_iwad else {
            continue;
        };
        let required_family = GameFamily::from_filename(
            std::path::Path::new(required)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(required),
        );
        if required_family != GameFamily::Unknown
            && iwad_family != GameFamily::Unknown
            && required_family != iwad_family
        {
            report.issues.push(Issue::new(
                Severity::Warning,
                "gameinfo-iwad-mismatch",
                format!("GAMEINFO expects a different game: {}", m.name),
                format!(
                    "The mod declares IWAD = \"{required}\", but the profile uses {}. The engine may refuse to start or fall back to another game.",
                    iwad_family.short()
                ),
            ));
        }
    }

    // Two standalone/total-conversion candidates.
    let conversions: Vec<&CheckedMod> = enabled
        .iter()
        .copied()
        .filter(|m| {
            m.info
                .as_ref()
                .and_then(|i| i.gameinfo_name.as_ref())
                .is_some()
        })
        .collect();
    if conversions.len() >= 2 {
        report.issues.push(Issue::new(
            Severity::Warning,
            "multiple-total-conversions",
            "Multiple total-conversion candidates",
            format!(
                "{} files declare a GAMENAME. Loading two standalone conversions together usually produces a broken or unpredictable game.",
                conversions.len()
            ),
        ));
    }

    // Actor/class collisions between enabled files.
    let mut actor_owners: HashMap<&str, Vec<&CheckedMod>> = HashMap::new();
    for m in &enabled {
        for actor in m.actors() {
            actor_owners.entry(actor.as_str()).or_default().push(m);
        }
    }
    let mut collisions: Vec<(&str, Vec<&CheckedMod>)> = actor_owners
        .into_iter()
        .filter(|(_, owners)| {
            let unique: HashSet<usize> = owners.iter().map(|m| m.index).collect();
            unique.len() >= 2
        })
        .collect();
    collisions.sort_by(|a, b| a.0.cmp(b.0));
    if !collisions.is_empty() {
        let names = collisions
            .iter()
            .take(8)
            .map(|(name, _)| name.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if collisions.len() > 8 { " …" } else { "" };
        report.issues.push(Issue::new(
            Severity::Warning,
            "actor-collision",
            format!("{} overlapping actor/class names", collisions.len()),
            format!(
                "Two or more enabled files define the same actors/classes: {names}{suffix}. This can be normal for a compatibility patch, but is a warning sign between two gameplay mods."
            ),
        ));
    }

    // Broad resource overlap. Exclude the very common metadata/art lumps so
    // this stays useful instead of warning on every well-behaved loadout.
    let ignored: HashSet<&str> = [
        "PLAYPAL", "COLORMAP", "TITLEPIC", "M_DOOM", "INTERPIC", "ENDOOM", "MAPINFO", "GAMEINFO",
        "ZSCRIPT", "DECORATE", "KEYCONF", "MENUDEF", "SNDINFO", "ANIMDEFS", "TEXTURES", "LANGUAGE",
        "CVARINFO", "SECRETS", "DEHACKED", "UDMF", "MAP01", "MAP02", "MAP03", "MAP04", "MAP05",
        "MAP06", "MAP07", "MAP08", "MAP09", "MAP10", "E1M1", "E1M2", "E1M3",
    ]
    .into_iter()
    .collect();
    // Profile map files (manual maps and playlist-managed mapsets) are
    // intentionally selected content, not competing gameplay mods. Their
    // shared lump names should not raise a heavy-resource-overlap warning or
    // flip the profile status to "Check loadout".
    let is_map_content = |m: &CheckedMod| is_profile_map_content(profile, m);
    let candidates: Vec<&CheckedMod> = enabled
        .iter()
        .copied()
        .filter(|m| {
            m.info
                .as_ref()
                .map(|i| !i.lumps.is_empty() && i.kind != ModKind::Dehacked)
                .unwrap_or(false)
        })
        .filter(|m| !is_map_content(m))
        .collect();
    for i in 0..candidates.len() {
        for j in i + 1..candidates.len() {
            let a = &candidates[i];
            let b = &candidates[j];
            let (Some(ai), Some(bi)) = (&a.info, &b.info) else {
                continue;
            };
            let aset: BTreeSet<&str> = ai
                .lumps
                .iter()
                .map(String::as_str)
                .filter(|l| !ignored.contains(l))
                .collect();
            let bset: BTreeSet<&str> = bi
                .lumps
                .iter()
                .map(String::as_str)
                .filter(|l| !ignored.contains(l))
                .collect();
            if aset.is_empty() || bset.is_empty() {
                continue;
            }
            let intersection = aset.intersection(&bset).count();
            let smaller = aset.len().min(bset.len());
            if intersection >= 8 && intersection * 100 >= smaller * 15 {
                report.issues.push(Issue::new(
                    Severity::Warning,
                    "resource-overlap",
                    format!("Heavy resource overlap: {} + {}", a.name, b.name),
                    format!(
                        "{intersection} shared resource names. The later file wins those lumps; put the file that should take priority last."
                    ),
                ));
            }
        }
    }

    if !report.maps.is_empty() {
        report.issues.push(Issue::new(
            Severity::Info,
            "maps-found",
            format!(
                "{} map{} detected",
                report.maps.len(),
                if report.maps.len() == 1 { "" } else { "s" }
            ),
            format!(
                "First maps: {}. Use the map field to jump straight in, or leave it empty to use the menu.",
                report.maps.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
            ),
        ));
    }

    report
}

/// Heuristic, user-triggered ordering: map packs first, then resources, then
/// gameplay/total conversions, with DeHackEd patches last. The `-deh` flag is
/// emitted separately by the launch planner, so this only affects `-file` order.
pub fn suggested_order(checked: &[CheckedMod]) -> Vec<usize> {
    let mut entries: Vec<(u8, usize)> = checked
        .iter()
        .map(|m| {
            let info = m.info.as_ref();
            let score = if m.kind() == ModKind::Dehacked {
                4
            } else if info.map(|i| !i.maps.is_empty()).unwrap_or(false) {
                0
            } else if info
                .map(|i| !i.actors.is_empty() || i.gameinfo_name.is_some())
                .unwrap_or(false)
            {
                3
            } else if info
                .map(|i| {
                    i.lumps.iter().any(|l| {
                        l.contains("texture")
                            || l.contains("flats")
                            || l.contains("sprites")
                            || l.contains("sounds")
                            || l.contains("music")
                    })
                })
                .unwrap_or(false)
            {
                2
            } else {
                1
            };
            (score, m.index)
        })
        .collect();
    entries.sort_by_key(|(score, index)| (*score, *index));
    entries.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IwadSource, ModEntry, ModKind};

    fn iwad(game: GameFamily) -> Iwad {
        Iwad {
            id: "iwad".into(),
            name: "Test".into(),
            path: PathBuf::from("/tmp/doom2.wad"),
            game,
            standalone: false,
            source: IwadSource::Imported,
            version: None,
            size: 1,
            sha256: None,
            banner: None,
            icon: None,
            artwork_version: 0,
            added_at: 0,
        }
    }

    fn profile(mods: Vec<ModEntry>) -> Profile {
        Profile {
            id: "p".into(),
            title: "P".into(),
            description: String::new(),
            iwad_id: Some("iwad".into()),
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
            tags: vec![],
            source: Default::default(),
            created_at: 0,
            updated_at: 0,
            last_played: None,
            playtime_secs: 0,
            active_play: None,
            ingame_cvars: Default::default(),
            ingame_bindings: Default::default(),
        }
    }

    #[test]
    fn missing_iwad_blocks() {
        let report = check_profile(&profile(vec![]), None, None, &[]);
        assert_eq!(report.status(), LaunchStatus::Blocked);
    }

    #[test]
    fn map_family_warning() {
        let p = profile(vec![ModEntry {
            path: PathBuf::from("/tmp/maps.wad"),
            enabled: true,
            kind: ModKind::Wad,
            title: None,
            sha256: None,
            size: 1,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),

            maps: Vec::new(),

            map_family: Default::default(),

            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }]);
        let checked = vec![CheckedMod {
            index: 0,
            path: PathBuf::from("/tmp/maps.wad"),
            name: "maps.wad".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(ModInfo {
                kind: ModKind::Wad,
                maps: vec!["MAP01".into()],
                game: GameFamily::Doom2,
                ..Default::default()
            })),
            sha256: None,
        }];
        let info = ModInfo {
            kind: ModKind::Wad,
            game: GameFamily::Doom1,
            header: Some(crate::wad::WadKind::Iwad),
            ..Default::default()
        };
        let report = check_profile(&p, Some(&iwad(GameFamily::Doom1)), Some(&info), &checked);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "map-family-doom2-on-doom1")
        );
    }

    #[test]
    fn suggested_order_puts_maps_before_actors() {
        let checked = vec![
            CheckedMod {
                index: 0,
                path: "actor.pk3".into(),
                name: "actor".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    actors: vec!["imp".into()],
                    ..Default::default()
                })),
                sha256: None,
            },
            CheckedMod {
                index: 1,
                path: "maps.wad".into(),
                name: "maps".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    maps: vec!["MAP01".into()],
                    ..Default::default()
                })),
                sha256: None,
            },
        ];
        assert_eq!(suggested_order(&checked), vec![1, 0]);
    }
    #[test]
    fn inspect_profile_reuses_unchanged_file_info_and_reinspects_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.wad");
        std::fs::write(&path, b"not a wad").unwrap();
        let p = profile(vec![ModEntry {
            path: path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            title: None,
            sha256: None,
            size: 9,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }]);
        let previous = vec![CheckedMod {
            index: 0,
            path: path.clone(),
            name: "Old name".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(ModInfo {
                kind: ModKind::Wad,
                lumps: vec!["REUSED".into()],
                ..Default::default()
            })),
            sha256: None,
        }];

        // Unchanged metadata: reuse the old inspection without re-reading disk,
        // but refresh order-dependent fields from the current profile entry.
        let reused = inspect_profile_reusing(&p, Some(&previous), &HashSet::new());
        assert_eq!(reused[0].info.as_ref().unwrap().lumps, vec!["REUSED"]);
        assert_eq!(reused[0].name, "mod.wad");

        // Metadata changed: inspect the file again instead of reusing stale data.
        let changed = HashSet::from([path]);
        let fresh = inspect_profile_reusing(&p, Some(&previous), &changed);
        let info = fresh[0].info.as_ref().unwrap();
        assert!(!info.lumps.iter().any(|lump| lump == "REUSED"));
        assert!(info.error.is_some());
    }

    #[test]
    fn inspect_profile_uses_preinspected_changed_info() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.wad");
        std::fs::write(&path, b"not a wad").unwrap();
        let p = profile(vec![ModEntry {
            path: path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            title: None,
            sha256: None,
            size: 9,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }]);
        let mut preinspected = HashMap::new();
        preinspected.insert(
            path.clone(),
            Arc::new(ModInfo {
                kind: ModKind::Wad,
                lumps: vec!["PREINSPECTED".into()],
                ..Default::default()
            }),
        );
        let changed = HashSet::from([path]);
        let checked = inspect_profile_reusing_with_info(&p, None, &changed, &preinspected);
        assert_eq!(
            checked[0].info.as_ref().unwrap().lumps,
            vec!["PREINSPECTED"]
        );
    }

    #[test]
    fn cached_report_roundtrips_and_rejects_stale_keys() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let report = CompatibilityReport {
            issues: vec![Issue::new(Severity::Warning, "test", "Title", "Detail")],
            checked: vec![CheckedMod {
                index: 0,
                path: PathBuf::from("/tmp/a.pk3"),
                name: "a.pk3".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    maps: vec!["MAP01".into()],
                    lumps: vec!["MAPINFO".into()],
                    ..Default::default()
                })),
                sha256: None,
            }],
            enabled_count: 1,
            maps: vec!["MAP01".into()],

            iwad_maps: Vec::new(),
        };
        let cached = CachedReport {
            version: REPORT_CACHE_VERSION,
            profile_id: "profile1".into(),
            key: 42,
            report,
            mod_options: Vec::new(),
            mod_keybinds: Vec::new(),
            lump_overlaps: Vec::new(),
            lump_overlap_count: 0,
        };
        save_cached_report(&paths, &cached).unwrap();
        let loaded = load_cached_report(&paths, "profile1", 42).unwrap();
        assert_eq!(loaded.report.maps, vec!["MAP01".to_string()]);
        assert_eq!(loaded.report.issues[0].code, "test");
        assert_eq!(
            loaded.report.checked[0].info.as_ref().unwrap().maps,
            vec!["MAP01".to_string()]
        );
        assert_eq!(
            loaded.report.checked[0].info.as_ref().unwrap().lumps,
            vec!["MAPINFO".to_string()]
        );
        assert!(load_cached_report(&paths, "profile1", 43).is_none());
        assert!(load_cached_report(&paths, "other", 42).is_none());
        remove_cached_report(&paths, "profile1");
        assert!(load_cached_report(&paths, "profile1", 42).is_none());
    }

    #[test]
    fn lump_overlaps_report_last_loaded_mod_as_winner() {
        let checked = vec![
            CheckedMod {
                index: 0,
                path: PathBuf::from("/tmp/a.pk3"),
                name: "A".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    kind: ModKind::Archive,
                    lumps: vec![
                        "MAP01".into(),
                        "scripts/thing.zs".into(),
                        "lumps/a.txt".into(),
                        "MAP01".into(),
                    ],
                    ..Default::default()
                })),
                sha256: None,
            },
            CheckedMod {
                index: 1,
                path: PathBuf::from("/tmp/disabled.pk3"),
                name: "Disabled".into(),
                enabled: false,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    kind: ModKind::Archive,
                    lumps: vec!["lumps/a.txt".into(), "scripts/thing.zs".into()],
                    ..Default::default()
                })),
                sha256: None,
            },
            CheckedMod {
                index: 2,
                path: PathBuf::from("/tmp/b.wad"),
                name: "B".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    kind: ModKind::Wad,
                    lumps: vec![
                        "map01".into(),
                        "LUMPA/LUMPA.LMP".into(),
                        "Scripts/Thing.zs".into(),
                    ],
                    ..Default::default()
                })),
                sha256: None,
            },
        ];
        let (overlaps, total) = loadout_lump_overlaps(&checked, 10);
        assert_eq!(total, 2);
        // Duplicate entries inside one mod are not conflicts; disabled mods ignored.
        let map = overlaps
            .iter()
            .find(|o| o.lump.eq_ignore_ascii_case("MAP01"))
            .unwrap();
        assert_eq!(map.winner_index, 2);
        assert_eq!(map.winner_name, "B");
        assert_eq!(map.owners.len(), 2);
        assert!(
            overlaps
                .iter()
                .all(|o| !o.owners.iter().any(|(_, name)| name == "Disabled"))
        );
        assert_eq!(loadout_lump_overlaps(&checked, 1).0.len(), 1);
    }

    #[test]
    fn lump_overlaps_ignore_profile_map_files_and_playlists() {
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "id": "p1",
            "title": "Playlist profile",
            "created_at": 0,
            "updated_at": 0,
            "mods": [{"path": "/tmp/mod.pk3"}],
            "map_files": [{
                "path": "/tmp/playlist.wad",
                "map_only": true,
                "playlist_managed": true,
            }],
        }))
        .unwrap();
        let mod_entry = CheckedMod {
            index: 0,
            path: PathBuf::from("/tmp/mod.pk3"),
            name: "Mod".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(ModInfo {
                kind: ModKind::Archive,
                lumps: vec!["MAPINFO".into(), "SHARED".into()],
                ..Default::default()
            })),
            sha256: None,
        };
        let playlist_entry = CheckedMod {
            index: 1,
            path: PathBuf::from("/tmp/playlist.wad"),
            name: "Playlist Map".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(ModInfo {
                kind: ModKind::Wad,
                lumps: vec!["MAPINFO".into(), "SHARED".into()],
                ..Default::default()
            })),
            sha256: None,
        };
        let checked = vec![mod_entry.clone(), playlist_entry.clone()];
        let (overlaps, total) = loadout_lump_overlaps_for_profile(&profile, &checked, 10);
        assert_eq!(total, 0);
        assert!(overlaps.is_empty());

        // Visible loadout mods still report overlaps; the map file remains
        // outside the inspector at its all_mods index after the second mod.
        let mut with_second_mod = profile.clone();
        with_second_mod
            .mods
            .push(serde_json::from_value(serde_json::json!({"path": "/tmp/second.pk3"})).unwrap());
        let checked_with_second = vec![
            mod_entry,
            CheckedMod {
                index: 1,
                path: PathBuf::from("/tmp/second.pk3"),
                name: "Second".into(),
                enabled: true,
                missing: false,
                info: Some(Arc::new(ModInfo {
                    kind: ModKind::Archive,
                    lumps: vec!["SHARED".into()],
                    ..Default::default()
                })),
                sha256: None,
            },
            CheckedMod {
                index: 2,
                ..playlist_entry
            },
        ];
        let (overlaps, total) =
            loadout_lump_overlaps_for_profile(&with_second_mod, &checked_with_second, 10);
        assert_eq!(total, 1);
        assert_eq!(overlaps[0].winner_name, "Second");
        assert!(
            overlaps[0]
                .owners
                .iter()
                .all(|(_, name)| name == "Mod" || name == "Second")
        );
    }

    #[test]
    fn pk7_mods_participate_in_actor_and_resource_checks() {
        let dir = tempfile::tempdir().unwrap();
        let iwad_path = dir.path().join("doom2.wad");
        std::fs::write(&iwad_path, b"IWAD").unwrap();
        let make =
            |index: usize, path: &str, kind: ModKind, actors: Vec<&str>, lumps: Vec<&str>| {
                CheckedMod {
                    index,
                    path: PathBuf::from(path),
                    name: path.rsplit('/').next().unwrap().to_string(),
                    enabled: true,
                    missing: false,
                    info: Some(Arc::new(ModInfo {
                        kind,
                        actors: actors.into_iter().map(str::to_string).collect(),
                        lumps: lumps.into_iter().map(str::to_string).collect(),
                        game: GameFamily::Doom2,
                        ..Default::default()
                    })),
                    sha256: None,
                }
            };
        let shared: Vec<&str> = (0..12)
            .map(|i| match i {
                0 => "graphics/particle1",
                1 => "graphics/particle2",
                2 => "graphics/particle3",
                3 => "sprites/thinga0",
                4 => "sprites/thingb0",
                5 => "sprites/thingc0",
                6 => "flats/water1",
                7 => "flats/water2",
                8 => "flats/water3",
                9 => "sounds/boom",
                10 => "music/song",
                _ => "textures/wall1",
            })
            .collect();
        let checked = vec![
            make(
                0,
                "/tmp/a.pk3",
                ModKind::Archive,
                vec!["imp"],
                shared.clone(),
            ),
            make(1, "/tmp/b.pk7", ModKind::Pk7, vec!["imp"], shared.clone()),
        ];
        let mut iw = iwad(GameFamily::Doom2);
        iw.path = iwad_path;
        let iw_info = ModInfo {
            kind: ModKind::Wad,
            header: Some(crate::wad::WadKind::Iwad),
            ..Default::default()
        };
        let report = check_profile(&profile(vec![]), Some(&iw), Some(&iw_info), &checked);
        assert!(!report.issues.iter().any(|i| i.code == "pk7-uninspected"));
        assert!(report.issues.iter().any(|i| i.code == "actor-collision"));
        assert!(report.issues.iter().any(|i| i.code == "resource-overlap"));

        // Playlist/manual profile map files do not trigger the heavy resource
        // overlap warning against the active mod, so the status stays Ready
        // when no other warning exists.
        let map_profile = Profile {
            mods: vec![ModEntry {
                path: PathBuf::from("/tmp/a.pk3"),
                enabled: true,
                ..Default::default()
            }],
            map_files: vec![ModEntry {
                path: PathBuf::from("/tmp/b.pk7"),
                enabled: true,
                map_only: true,
                playlist_managed: true,
                ..Default::default()
            }],
            ..profile(vec![])
        };
        let checked_without_actors = vec![
            make(0, "/tmp/a.pk3", ModKind::Archive, vec![], shared.clone()),
            make(1, "/tmp/b.pk7", ModKind::Pk7, vec![], {
                let mut lumps = shared;
                lumps.push("MAP01");
                lumps
            }),
        ];
        let map_report = check_profile(
            &map_profile,
            Some(&iw),
            Some(&iw_info),
            &checked_without_actors,
        );
        assert!(
            !map_report
                .issues
                .iter()
                .any(|i| i.code == "resource-overlap")
        );
        assert_eq!(map_report.status(), LaunchStatus::Ready);
    }

    #[test]
    fn profile_scan_combines_inspection_and_mod_options() {
        let dir = tempfile::tempdir().unwrap();
        let wad_path = dir.path().join("scanned.wad");
        let lumps: [(&str, &[u8]); 5] = [
            ("CVARINFO", b"user bool scan_toggle = false;\n"),
            (
                "MENUDEF",
                b"OptionMenu \"OptionsMenu\" { Submenu \"Scan\", \"ScanMenu\" }\n\
                  OptionMenu \"ScanMenu\" { Title \"Scan\"; Option \"Scan Toggle\", \"scan_toggle\", \"YesNo\"; }\n",
            ),
            ("LANGUAGE", b"[enu default]\nSCAN_TOGGLE = \"Scan Toggle\";\n"),
            ("MAP01", b""),
            ("ZSCRIPT", b"class ScanThing : Actor {}\n"),
        ];
        let mut data = Vec::new();
        data.extend_from_slice(b"PWAD");
        data.extend_from_slice(&(lumps.len() as i32).to_le_bytes());
        let dir_offset = 12 + lumps.iter().map(|(_, b)| b.len()).sum::<usize>();
        data.extend_from_slice(&(dir_offset as i32).to_le_bytes());
        let mut entries = Vec::new();
        for (name, bytes) in &lumps {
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
        std::fs::write(&wad_path, data).unwrap();

        let mut p = profile(vec![ModEntry {
            path: wad_path.clone(),
            enabled: true,
            kind: ModKind::Wad,
            title: Some("Scanned Mod".into()),
            sha256: None,
            size: 0,
            file_mtime: None,
            file_ctime: None,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 0,
            playlist_managed: false,
        }]);
        let context = ModMenuContext::default();
        let first = scan_profile_with_mod_options(&mut p, None, &context);
        assert_eq!(first.metadata_updates.len(), 1);
        assert_eq!(first.metadata_updates[0].maps, vec!["MAP01".to_string()]);
        assert!(p.mods[0].sha256.is_some());
        assert_eq!(first.checked.len(), 1);
        assert!(
            first.checked[0]
                .info
                .as_ref()
                .unwrap()
                .actors
                .iter()
                .any(|actor| actor.eq_ignore_ascii_case("scanthing"))
        );
        assert_eq!(first.mod_options.len(), 1);
        assert!(
            first.mod_options[0]
                .options
                .iter()
                .any(|option| option.cvar == "scan_toggle")
        );
        // Same metadata on the next pass: no metadata rewrite, info reused,
        // and mod options still discovered from the enabled file.
        let previous_checked = first.checked.clone();
        let second = scan_profile_with_mod_options(&mut p, Some(&previous_checked), &context);
        assert!(second.metadata_updates.is_empty());
        assert_eq!(
            second.checked[0].info.as_ref().unwrap().maps,
            vec!["MAP01".to_string()]
        );
        assert_eq!(second.mod_options.len(), 1);
    }

    #[test]
    fn custom_iwad_archive_is_accepted_and_rejected_in_mod_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("standalone.ipk3");
        std::fs::write(&path, b"zip placeholder").unwrap();
        let mut iw = iwad(GameFamily::Doom2);
        iw.path = path.clone();
        iw.name = "Standalone Game".into();
        iw.standalone = true;
        let info = ModInfo {
            kind: ModKind::Archive,
            header: None,
            game: GameFamily::Doom2,
            iwad_info: Some(crate::wad::IWadInfo {
                name: Some("Standalone Game".into()),
                auto_name: Some("Standalone".into()),
                game: Some("Doom".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let p = profile(vec![]);
        let report = check_profile(&p, Some(&iw), Some(&info), &[]);
        assert!(
            !report.issues.iter().any(|i| i.code == "iwad-not-iwad"),
            "custom IWAD should be accepted: {:?}",
            report.issues
        );
        let checked = vec![CheckedMod {
            index: 0,
            path,
            name: "standalone.ipk3".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(info.clone())),
            sha256: None,
        }];
        let report = check_profile(&p, Some(&iw), Some(&info), &checked);
        assert!(report.issues.iter().any(|i| i.code == "iwad-in-mods"));
    }

    #[test]
    fn cached_scan_reuses_unchanged_mod_configuration_without_reopening_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached.pk3");
        std::fs::write(&path, b"not a zip archive").unwrap();
        let stamp = file_stamp(&path).unwrap();
        let cache_dir = dir.path().join("cache");
        let option = crate::mod_options::ModOptionDef {
            cvar: "cached_toggle".into(),
            label: "Cached toggle".into(),
            desc: "Cached option".into(),
            group: "Cached menu".into(),
            kind: crate::catalog::OptionKind::Enum,
            choices: vec![("false".into(), "No".into()), ("true".into(), "Yes".into())],
            min: 0.0,
            max: 1.0,
            step: 1.0,
            decimals: 0,
            default: "false".into(),
            flag_bit: None,
        };
        crate::mod_options::store_cached_mod_config(
            &cache_dir,
            &path,
            stamp,
            GameFamily::Doom2,
            std::slice::from_ref(&option),
            &[],
            &[],
        );
        let mut p = profile(vec![ModEntry {
            path: path.clone(),
            enabled: true,
            kind: ModKind::Archive,
            title: Some("Cached Mod".into()),
            sha256: Some("cached-hash".into()),
            size: stamp.len,
            file_mtime: stamp.modified,
            file_ctime: stamp.changed,
            note: String::new(),
            maps: Vec::new(),
            map_family: Default::default(),
            map_only: false,
            map_scan_version: 1,
            playlist_managed: false,
        }]);
        let previous = vec![CheckedMod {
            index: 0,
            path,
            name: "Cached Mod".into(),
            enabled: true,
            missing: false,
            info: Some(Arc::new(ModInfo {
                kind: ModKind::Archive,
                ..Default::default()
            })),
            sha256: Some("cached-hash".into()),
        }];
        let result = scan_profile_with_mod_options_cached(
            &mut p,
            Some(&previous),
            &ModMenuContext::for_game(GameFamily::Doom2),
            Some(&cache_dir),
        );
        assert!(result.metadata_updates.is_empty());
        assert_eq!(result.mod_options.len(), 1);
        assert_eq!(result.mod_options[0].options[0].cvar, "cached_toggle");
        assert!(result.mod_options[0].options[0].label == "Cached toggle");
    }
}
