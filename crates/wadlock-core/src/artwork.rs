//! Artwork pipeline.
//!
//! The best artwork for a Doom mod is usually already inside it. WADlock reads
//! TITLEPIC / M_DOOM from the selected IWAD or the last loaded mod, decodes the
//! Doom picture format with the IWAD palette, and renders a clean 8:5 library
//! banner and a square launcher icon. Missing art gets a deterministic,
//! generated fallback instead of a network request.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use image::{ImageFormat, Rgba, RgbaImage, imageops};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{BannerChoice, ModKind};
use crate::paths::AppPaths;
use crate::util::{
    FileStamp, atomic_write, atomic_write_json, ensure_dir, file_stamp, log_timing, parallel_map,
    sha256_bytes,
};
use crate::wad::{
    decode_picture, list_wad_lump_names, read_lump_limited, read_pk7_entries_matching,
    read_pk7_entry_matching, read_pk7_palette, read_wad_palette, read_zip_entries_matching,
    read_zip_entry_matching, read_zip_palette,
};

pub const BANNER_W: u32 = 1280;
pub const BANNER_H: u32 = 800;
pub const BACKGROUND_W: u32 = 1600;
pub const BACKGROUND_H: u32 = 900;
const ICON_SIZE: u32 = 512;
/// Bump when rendered banner/icon/background output changes so existing
/// profiles are refreshed once on the next app start.
pub const ARTWORK_VERSION: u32 = 10;
/// Dedicated wide profile hero artwork dimensions (matches the ~3.72:1
/// hero viewport at the default window width).
pub const HERO_W: u32 = 1440;
pub const HERO_H: u32 = 387;
const MAX_BANNER_CHOICES: usize = 24;
const MAX_CHOICES_PER_SOURCE: usize = 12;
const MAX_MOD_BANNER_CHOICES: usize = 18;
const MAX_ART_ENTRY_BYTES: usize = 32 * 1024 * 1024;
/// Bump when extracted candidate metadata or cache file layout changes.
const ARTWORK_CANDIDATES_CACHE_VERSION: u32 = 1;
const MAX_CACHED_CANDIDATES_MANIFEST: u64 = 4 * 1024 * 1024;

// UZDoom brand palette for generated artwork (matches the app accent).
const ACCENT: Rgba<u8> = Rgba([46, 237, 252, 255]);
const HIGHLIGHT: Rgba<u8> = Rgba([168, 248, 255, 255]);

#[derive(Debug, Clone)]
pub struct ArtworkPaths {
    pub banner: PathBuf,
    pub icon: PathBuf,
}

/// Deterministic path of a profile's dedicated wide hero artwork.
pub fn profile_hero_path(paths: &AppPaths, id: &str) -> PathBuf {
    paths.artwork_dir.join(format!("profile-{id}-hero.png"))
}

/// Deterministic path of the extracted transparent WAD/mod logo kept for
/// background-driven hero re-renders (so updating a background keeps the same
/// WAD-generated emblem instead of falling back to the square profile icon).
pub fn profile_logo_path(paths: &AppPaths, id: &str) -> PathBuf {
    paths
        .artwork_dir
        .join(format!("profile-{id}-logo-auto.png"))
}

/// Deterministic path of an uploaded custom icon's transparent logo artifact
/// used by the profile header/hero. The regular custom icon keeps its square
/// generated background for quick-launch and desktop shortcuts.
pub fn profile_custom_logo_path(paths: &AppPaths, id: &str) -> PathBuf {
    paths
        .artwork_dir
        .join(format!("profile-{id}-logo-custom.png"))
}

/// Deterministic path of the transparent square icon variant (safe padded
/// logo on a 512×512 transparent canvas) used when a context opts out of the
/// generated icon background.
pub fn profile_clear_icon_path(paths: &AppPaths, id: &str) -> PathBuf {
    paths
        .artwork_dir
        .join(format!("profile-{id}-icon-clear.png"))
}

/// Lazily create the transparent square icon variant for profiles created
/// before `icon-clear` existed. Returns `None` when the source logo is missing
/// or unreadable so callers can fall back to the normal icon.
pub fn ensure_profile_clear_icon(
    paths: &AppPaths,
    id: &str,
    source_logo: &Path,
) -> Option<PathBuf> {
    let clear = profile_clear_icon_path(paths, id);
    if clear.is_file() {
        return Some(clear);
    }
    let image = load_image(source_logo).ok()?;
    let rendered = render_clear_icon(&image);
    write_png(&clear, &rendered).ok()?;
    Some(clear)
}

fn profile_hero_palette_path(paths: &AppPaths, id: &str) -> PathBuf {
    paths.artwork_dir.join(format!("profile-{id}-hero.json"))
}

#[derive(Serialize, Deserialize)]
struct HeroPaletteFile {
    strip: Vec<[u8; 3]>,
}

fn write_profile_hero_palette(paths: &AppPaths, id: &str, strip: &[[u8; 3]; 5]) -> Result<()> {
    crate::util::atomic_write_json(
        &profile_hero_palette_path(paths, id),
        &HeroPaletteFile {
            strip: strip.to_vec(),
        },
    )
}

/// Read the five palette-strip colours generated alongside a profile hero.
/// Used by the app to draw the strip as an overlay anchored to the hero's
/// bottom-right corner so cover-cropping at wide window sizes never hides it.
pub fn profile_hero_palette(paths: &AppPaths, id: &str) -> Option<[[u8; 3]; 5]> {
    let bytes = std::fs::read(profile_hero_palette_path(paths, id)).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let file = serde_json::from_slice::<HeroPaletteFile>(&bytes).ok()?;
    let strip: [[u8; 3]; 5] = file.strip.try_into().ok()?;
    Some(strip)
}

pub fn auto_art_for_iwad(paths: &AppPaths, id: &str, iwad_path: &Path) -> Result<ArtworkPaths> {
    let title = extract_titlepic(iwad_path, iwad_path);
    let logo = extract_logo(iwad_path, iwad_path);

    let banner = match &title {
        Some(image) => render_banner(image),
        None => match &logo {
            Some(image) => render_logo_banner(image),
            None => placeholder_banner(iwad_path.to_string_lossy().as_ref()),
        },
    };
    let icon = match &logo {
        Some(image) => render_icon(image),
        None => match &title {
            Some(image) => render_icon(image),
            None => placeholder_icon(iwad_path.to_string_lossy().as_ref()),
        },
    };

    let banner_path = paths.artwork_dir.join(format!("iwad-{id}-banner.png"));
    let icon_path = paths.artwork_dir.join(format!("iwad-{id}-icon.png"));
    write_png(&banner_path, &banner)?;
    write_png(&icon_path, &icon)?;
    Ok(ArtworkPaths {
        banner: banner_path,
        icon: icon_path,
    })
}

/// One WAD/mod source contributing banner candidates and icon artwork.
#[derive(Debug, Clone)]
pub struct ArtSource {
    pub name: String,
    pub path: PathBuf,
}

/// Auto artwork for a profile plus all extracted banner and background choices.
#[derive(Debug, Clone)]
pub struct ProfileArtwork {
    pub banner: PathBuf,
    pub icon: PathBuf,
    pub background: PathBuf,
    pub choices: Vec<BannerChoice>,
    pub selected_banner: Option<String>,
    pub background_choices: Vec<BannerChoice>,
    pub selected_background: Option<String>,
}

/// Artwork options extracted for the Artwork tab without regenerating or
/// replacing the profile's currently active banner, background, icon or hero.
#[derive(Debug, Clone)]
pub struct ProfileArtworkChoices {
    pub banner_choices: Vec<BannerChoice>,
    pub background_choices: Vec<BannerChoice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum BannerCategory {
    Title,
    Logo,
    Extra,
}

struct BannerAssetDef {
    prefix: &'static str,
    label: &'static str,
    rank: u32,
    category: BannerCategory,
}

/// Recognised WAD lump / archive basename prefixes that make good banners.
/// Ordered by priority within a source: title screens, logos, then other
/// full-screen backdrops.
const BANNER_ASSETS: &[BannerAssetDef] = &[
    BannerAssetDef {
        prefix: "TITLEPIC",
        label: "Title screen",
        rank: 0,
        category: BannerCategory::Title,
    },
    BannerAssetDef {
        prefix: "TITLE",
        label: "Title screen",
        rank: 10,
        category: BannerCategory::Title,
    },
    BannerAssetDef {
        prefix: "INTERPIC",
        label: "Intermission screen",
        rank: 20,
        category: BannerCategory::Title,
    },
    BannerAssetDef {
        prefix: "M_DOOM",
        label: "Logo",
        rank: 30,
        category: BannerCategory::Logo,
    },
    BannerAssetDef {
        prefix: "M_HTIC",
        label: "Logo",
        rank: 31,
        category: BannerCategory::Logo,
    },
    BannerAssetDef {
        prefix: "M_HEXEN",
        label: "Logo",
        rank: 32,
        category: BannerCategory::Logo,
    },
    BannerAssetDef {
        prefix: "M_STRIFE",
        label: "Logo",
        rank: 33,
        category: BannerCategory::Logo,
    },
    BannerAssetDef {
        prefix: "M_CHEX",
        label: "Logo",
        rank: 34,
        category: BannerCategory::Logo,
    },
    BannerAssetDef {
        prefix: "BOSSBACK",
        label: "Boss backdrop",
        rank: 50,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "CREDIT",
        label: "Credits screen",
        rank: 60,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "HELP",
        label: "Help screen",
        rank: 70,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "VICTORY2",
        label: "Victory screen",
        rank: 80,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "ENDPIC",
        label: "Ending screen",
        rank: 90,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "PFUB1",
        label: "Ending screen",
        rank: 95,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "PFUB2",
        label: "Ending screen",
        rank: 96,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "WIMAP",
        label: "Intermission map",
        rank: 100,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "DMENUPIC",
        label: "Menu background",
        rank: 110,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "STARTUP",
        label: "Startup screen",
        rank: 120,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "LOADSCREEN",
        label: "Loading screen",
        rank: 130,
        category: BannerCategory::Extra,
    },
    BannerAssetDef {
        prefix: "MENUBG",
        label: "Menu background",
        rank: 140,
        category: BannerCategory::Extra,
    },
];

fn banner_asset_for_stem(stem: &str) -> Option<&'static BannerAssetDef> {
    let upper = stem.to_ascii_uppercase();
    for asset in BANNER_ASSETS {
        let Some(suffix) = upper.strip_prefix(asset.prefix) else {
            continue;
        };
        // Logos commonly carry mod suffixes (M_DOOMPB); other asset families
        // allow numbers/separators (HELP2, STARTUP_10th) but not unrelated
        // words.
        if asset.prefix.starts_with("M_")
            || suffix.is_empty()
            || !suffix.as_bytes()[0].is_ascii_alphabetic()
        {
            return Some(asset);
        }
    }
    None
}

fn excluded_archive_asset_path(lower_name: &str) -> bool {
    lower_name.split('/').any(|part| {
        matches!(
            part,
            "sprites" | "brightmaps" | "filter" | "models" | "voxels" | "sounds" | "music"
        )
    })
}

fn banner_archive_score(lower_name: &str) -> Option<u32> {
    if excluded_archive_asset_path(lower_name) {
        return None;
    }
    let (stem, ext) = art_file_parts(lower_name);
    let ext_rank = art_extension_rank(ext)?;
    let asset = banner_asset_for_stem(stem)?;
    Some(asset.rank * 100 + ext_rank * 10)
}

#[derive(Clone)]
struct CandidateImage {
    id: String,
    label: String,
    asset: String,
    source: String,
    category: BannerCategory,
    image: Arc<RgbaImage>,
}

fn candidate_id(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(&digest[..8])
}

fn decode_art_bytes_with_palette(
    bytes: &[u8],
    palette: Option<&[[u8; 3]; 256]>,
) -> Option<RgbaImage> {
    if looks_like_image(bytes) {
        return image::load_from_memory(bytes).ok().map(|i| i.to_rgba8());
    }
    let palette = palette?;
    decode_picture(bytes, palette).ok()
}

fn candidate_from_bytes(
    raw_name: &str,
    bytes: &[u8],
    source: &ArtSource,
    asset_def: &BannerAssetDef,
    palette: Option<&[[u8; 3]; 256]>,
) -> Option<CandidateImage> {
    let image = decode_art_bytes_with_palette(bytes, palette)?;
    let asset = raw_name
        .rsplit('/')
        .next()
        .unwrap_or(raw_name)
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or_else(|| raw_name.rsplit('/').next().unwrap_or(raw_name))
        .to_ascii_uppercase();
    Some(CandidateImage {
        id: candidate_id(bytes),
        label: asset_def.label.to_string(),
        asset,
        source: source.name.clone(),
        category: asset_def.category,
        image: Arc::new(image),
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedCandidateEntry {
    id: String,
    label: String,
    asset: String,
    category: BannerCategory,
    image_file: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedCandidatesManifest {
    version: u32,
    path: PathBuf,
    len: u64,
    modified: Option<u64>,
    changed: Option<u64>,
    palette_path: PathBuf,
    palette_len: Option<u64>,
    palette_modified: Option<u64>,
    palette_changed: Option<u64>,
    candidates: Vec<CachedCandidateEntry>,
}

fn art_candidates_cache_dir(cache_dir: &Path, path: &Path, palette_path: &Path) -> PathBuf {
    let key = format!(
        "{}\n{}\nv{ARTWORK_CANDIDATES_CACHE_VERSION}",
        path.display(),
        palette_path.display()
    );
    cache_dir
        .join("artwork-candidates")
        .join(sha256_bytes(key.as_bytes()))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CandidateMemoryKey {
    path: PathBuf,
    stamp: FileStamp,
    palette_path: PathBuf,
    palette_stamp: Option<FileStamp>,
    source_name: String,
}

struct CandidateMemoryEntry {
    key: CandidateMemoryKey,
    candidates: Arc<Vec<CandidateImage>>,
    bytes: usize,
}

const MAX_MEMORY_CANDIDATE_ENTRIES: usize = 24;
const MAX_MEMORY_CANDIDATE_BYTES: usize = 96 * 1024 * 1024;

fn candidate_memory_cache() -> &'static Mutex<Vec<CandidateMemoryEntry>> {
    static CACHE: OnceLock<Mutex<Vec<CandidateMemoryEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn load_memory_candidates(key: &CandidateMemoryKey) -> Option<Arc<Vec<CandidateImage>>> {
    let mut cache = candidate_memory_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let index = cache.iter().position(|entry| &entry.key == key)?;
    let entry = cache.remove(index);
    let candidates = Arc::clone(&entry.candidates);
    cache.push(entry);
    Some(candidates)
}

fn remember_memory_candidates(key: CandidateMemoryKey, candidates: &[CandidateImage]) {
    let bytes: usize = candidates
        .iter()
        .map(|candidate| candidate.image.as_raw().len())
        .sum();
    if bytes > MAX_MEMORY_CANDIDATE_BYTES {
        return;
    }
    let new_entry = CandidateMemoryEntry {
        key,
        candidates: Arc::new(candidates.to_vec()),
        bytes,
    };
    let mut cache = candidate_memory_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if let Some(index) = cache.iter().position(|entry| entry.key == new_entry.key) {
        cache.remove(index);
    }
    cache.push(new_entry);
    let mut total: usize = cache.iter().map(|entry| entry.bytes).sum();
    while cache.len() > MAX_MEMORY_CANDIDATE_ENTRIES || total > MAX_MEMORY_CANDIDATE_BYTES {
        let removed = cache.remove(0);
        total = total.saturating_sub(removed.bytes);
    }
}

#[cfg(test)]
fn clear_memory_candidates() {
    candidate_memory_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clear();
}

fn load_cached_candidates(
    cache_dir: &Path,
    source: &ArtSource,
    palette_path: &Path,
    source_stamp: FileStamp,
    palette_stamp: Option<FileStamp>,
) -> Option<Vec<CandidateImage>> {
    let dir = art_candidates_cache_dir(cache_dir, &source.path, palette_path);
    let manifest_path = dir.join("manifest.json");
    let meta = fs::metadata(&manifest_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CACHED_CANDIDATES_MANIFEST {
        return None;
    }
    let bytes = fs::read(&manifest_path).ok()?;
    let cached: CachedCandidatesManifest = serde_json::from_slice(&bytes).ok()?;
    let palette_matches = match palette_stamp {
        Some(stamp) => {
            cached.palette_len == Some(stamp.len)
                && cached.palette_modified == stamp.modified
                && cached.palette_changed == stamp.changed
        }
        None => {
            cached.palette_len.is_none()
                && cached.palette_modified.is_none()
                && cached.palette_changed.is_none()
        }
    };
    if cached.version != ARTWORK_CANDIDATES_CACHE_VERSION
        || cached.path != source.path
        || cached.len != source_stamp.len
        || cached.modified != source_stamp.modified
        || cached.changed != source_stamp.changed
        || cached.palette_path != palette_path
        || !palette_matches
    {
        return None;
    }
    let mut candidates = Vec::with_capacity(cached.candidates.len());
    for entry in cached.candidates {
        let image_bytes = fs::read(dir.join(&entry.image_file)).ok()?;
        let image = image::load_from_memory(&image_bytes).ok()?.to_rgba8();
        candidates.push(CandidateImage {
            id: entry.id,
            label: entry.label,
            asset: entry.asset,
            source: source.name.clone(),
            category: entry.category,
            image: Arc::new(image),
        });
    }
    Some(candidates)
}

#[allow(clippy::too_many_arguments)]
fn store_cached_candidates(
    cache_dir: &Path,
    path: &Path,
    palette_path: &Path,
    source_stamp: FileStamp,
    palette_stamp: Option<FileStamp>,
    candidates: &[CandidateImage],
) {
    let dir = art_candidates_cache_dir(cache_dir, path, palette_path);
    if ensure_dir(&dir).is_err() {
        return;
    }
    let mut entries = Vec::with_capacity(candidates.len());
    for (index, candidate) in candidates.iter().enumerate() {
        let image_file = format!("{index}.png");
        if write_png(&dir.join(&image_file), &candidate.image).is_err() {
            return;
        }
        entries.push(CachedCandidateEntry {
            id: candidate.id.clone(),
            label: candidate.label.clone(),
            asset: candidate.asset.clone(),
            category: candidate.category,
            image_file,
        });
    }
    let cached = CachedCandidatesManifest {
        version: ARTWORK_CANDIDATES_CACHE_VERSION,
        path: path.to_path_buf(),
        len: source_stamp.len,
        modified: source_stamp.modified,
        changed: source_stamp.changed,
        palette_path: palette_path.to_path_buf(),
        palette_len: palette_stamp.map(|stamp| stamp.len),
        palette_modified: palette_stamp.and_then(|stamp| stamp.modified),
        palette_changed: palette_stamp.and_then(|stamp| stamp.changed),
        candidates: entries,
    };
    if atomic_write_json(&dir.join("manifest.json"), &cached).is_ok()
        && let Ok(existing) = fs::read_dir(&dir)
    {
        let kept: HashSet<&str> = cached
            .candidates
            .iter()
            .map(|entry| entry.image_file.as_str())
            .collect();
        for entry in existing.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("png")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !kept.contains(name))
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn candidates_from_source(
    paths: &AppPaths,
    source: &ArtSource,
    palette_path: &Path,
) -> Vec<CandidateImage> {
    let Some(source_stamp) = file_stamp(&source.path) else {
        return extract_candidates_from_source(source, palette_path);
    };
    let palette_stamp = file_stamp(palette_path);
    let memory_key = CandidateMemoryKey {
        path: source.path.clone(),
        stamp: source_stamp,
        palette_path: palette_path.to_path_buf(),
        palette_stamp,
        source_name: source.name.clone(),
    };
    if let Some(cached) = load_memory_candidates(&memory_key) {
        return cached.as_ref().clone();
    }
    let candidates = if let Some(cached) = load_cached_candidates(
        &paths.cache_dir,
        source,
        palette_path,
        source_stamp,
        palette_stamp,
    ) {
        cached
    } else {
        let extracted = extract_candidates_from_source(source, palette_path);
        store_cached_candidates(
            &paths.cache_dir,
            &source.path,
            palette_path,
            source_stamp,
            palette_stamp,
            &extracted,
        );
        extracted
    };
    remember_memory_candidates(memory_key, &candidates);
    candidates
}

fn extract_candidates_from_source(source: &ArtSource, palette_path: &Path) -> Vec<CandidateImage> {
    let kind = crate::wad::source_kind(&source.path);
    let palette = palette_for(palette_path);
    let mut candidates = Vec::new();
    match kind {
        ModKind::Wad => {
            let names = list_wad_lump_names(&source.path).unwrap_or_default();
            let mut matches: Vec<(u32, String, &'static BannerAssetDef)> = names
                .into_iter()
                .filter_map(|name| {
                    banner_asset_for_stem(&name).map(|asset| (asset.rank, name, asset))
                })
                .collect();
            matches.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            matches.truncate(MAX_CHOICES_PER_SOURCE);
            for (_, name, asset_def) in matches {
                let Ok(Some(bytes)) = read_lump_limited(&source.path, &name, MAX_ART_ENTRY_BYTES)
                else {
                    continue;
                };
                if let Some(candidate) =
                    candidate_from_bytes(&name, &bytes, source, asset_def, palette.as_ref())
                {
                    candidates.push(candidate);
                }
            }
        }
        ModKind::Archive | ModKind::Pk7 => {
            let entries = if kind == ModKind::Pk7 {
                read_pk7_entries_matching(
                    &source.path,
                    MAX_ART_ENTRY_BYTES,
                    MAX_CHOICES_PER_SOURCE,
                    banner_archive_score,
                )
            } else {
                read_zip_entries_matching(
                    &source.path,
                    MAX_ART_ENTRY_BYTES,
                    MAX_CHOICES_PER_SOURCE,
                    banner_archive_score,
                )
            }
            .unwrap_or_default();
            for (raw_name, bytes) in entries {
                let lower = raw_name.replace('\\', "/").to_ascii_lowercase();
                let (stem, _) = art_file_parts(&lower);
                let Some(asset_def) = banner_asset_for_stem(stem) else {
                    continue;
                };
                if let Some(candidate) =
                    candidate_from_bytes(&raw_name, &bytes, source, asset_def, palette.as_ref())
                {
                    candidates.push(candidate);
                }
            }
        }
        _ => {}
    }
    candidates
}

fn render_candidate_banner(candidate: &CandidateImage) -> RgbaImage {
    match candidate.category {
        BannerCategory::Logo => render_logo_banner(&candidate.image),
        BannerCategory::Title | BannerCategory::Extra => render_banner(&candidate.image),
    }
}

/// Render (or reuse) a content-addressed set of choice PNGs for one profile.
fn render_choice_set(
    choice_dir: &Path,
    candidates: &[&CandidateImage],
    render: impl Fn(&CandidateImage) -> RgbaImage + Sync,
) -> Result<Vec<BannerChoice>> {
    ensure_dir(choice_dir)?;
    let version_marker = choice_dir.join(".artwork-version");
    let version_text = format!("{ARTWORK_VERSION}\n");
    let marker_ok = fs::read_to_string(&version_marker)
        .map(|text| text == version_text)
        .unwrap_or(false);
    if !marker_ok {
        if let Ok(entries) = fs::read_dir(choice_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("png") {
                    let _ = fs::remove_file(path);
                }
            }
        }
        let _ = fs::write(&version_marker, &version_text);
    }
    let mut choices_by_index: Vec<Option<BannerChoice>> =
        (0..candidates.len()).map(|_| None).collect();
    let mut render_jobs: Vec<(usize, &CandidateImage)> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let path = choice_dir.join(format!("{}.png", candidate.id));
        let reusable = marker_ok
            && fs::metadata(&path)
                .map(|meta| meta.is_file() && meta.len() > 0)
                .unwrap_or(false);
        if reusable {
            choices_by_index[index] = Some(BannerChoice {
                id: candidate.id.clone(),
                label: candidate.label.clone(),
                asset: candidate.asset.clone(),
                source: candidate.source.clone(),
                path,
            });
        } else {
            render_jobs.push((index, candidate));
        }
    }
    let rendered_choices = parallel_map(&render_jobs, |job| -> Result<(usize, BannerChoice)> {
        let (index, candidate) = *job;
        let rendered = render(candidate);
        let path = choice_dir.join(format!("{}.png", candidate.id));
        write_png(&path, &rendered)?;
        Ok((
            index,
            BannerChoice {
                id: candidate.id.clone(),
                label: candidate.label.clone(),
                asset: candidate.asset.clone(),
                source: candidate.source.clone(),
                path,
            },
        ))
    });
    for rendered in rendered_choices {
        let (index, choice) = rendered?;
        choices_by_index[index] = Some(choice);
    }
    let mut choices = Vec::with_capacity(choices_by_index.len());
    let mut kept_ids = HashSet::new();
    for choice in choices_by_index.into_iter().flatten() {
        kept_ids.insert(choice.id.clone());
        choices.push(choice);
    }
    // Remove stale rendered choices from earlier loadouts.
    if let Ok(entries) = fs::read_dir(choice_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("png")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| !kept_ids.contains(stem))
            {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(choices)
}

/// Generate art for a profile and enumerate all banner-like artwork from the
/// enabled mods (reverse load order) and IWAD. `preferred_banner` is the id of
/// a previously chosen extracted banner, if any.
pub fn auto_art_for_profile(
    paths: &AppPaths,
    id: &str,
    iwad: Option<&ArtSource>,
    mods: &[ArtSource],
    preferred_banner: Option<&str>,
) -> Result<ProfileArtwork> {
    auto_art_for_profile_with_background(
        paths,
        id,
        iwad,
        mods,
        preferred_banner,
        None,
        None,
        None,
        false,
    )
}

/// Like [`auto_art_for_profile`] with a separate preferred background option,
/// an optional custom-background override, and an optional custom-icon
/// override used to keep custom header art consistent while automatic
/// banner/background artwork refreshes.
#[allow(clippy::too_many_arguments)]
pub fn auto_art_for_profile_with_background(
    paths: &AppPaths,
    id: &str,
    iwad: Option<&ArtSource>,
    mods: &[ArtSource],
    preferred_banner: Option<&str>,
    preferred_background: Option<&str>,
    background_override: Option<&Path>,
    icon_override: Option<&Path>,
    header_uses_icon_background: bool,
) -> Result<ProfileArtwork> {
    let timing_start = std::time::Instant::now();
    let result = auto_art_for_profile_inner(
        paths,
        id,
        iwad,
        mods,
        preferred_banner,
        preferred_background,
        background_override,
        icon_override,
        header_uses_icon_background,
    );
    if result.is_ok() {
        log_timing(&format!("artwork profile {id}"), timing_start);
    }
    result
}

fn collect_profile_candidates(
    paths: &AppPaths,
    iwad: Option<&ArtSource>,
    mods: &[ArtSource],
) -> (Vec<CandidateImage>, Vec<CandidateImage>) {
    let mut seen = HashSet::new();
    let mut mod_candidates: Vec<CandidateImage> = Vec::new();
    let mods_rev: Vec<&ArtSource> = mods.iter().rev().collect();
    let extracted_mods = parallel_map(&mods_rev, |source| {
        let palette_path = iwad.map(|w| w.path.as_path()).unwrap_or(&source.path);
        candidates_from_source(paths, source, palette_path)
    });
    for candidates in extracted_mods {
        for candidate in candidates {
            if mod_candidates.len() >= MAX_MOD_BANNER_CHOICES {
                break;
            }
            if seen.insert(candidate.id.clone()) {
                mod_candidates.push(candidate);
            }
        }
        if mod_candidates.len() >= MAX_MOD_BANNER_CHOICES {
            break;
        }
    }
    let mut iwad_candidates: Vec<CandidateImage> = Vec::new();
    if let Some(iwad) = iwad {
        for candidate in candidates_from_source(paths, iwad, &iwad.path) {
            if mod_candidates.len() + iwad_candidates.len() >= MAX_BANNER_CHOICES {
                break;
            }
            if seen.insert(candidate.id.clone()) {
                iwad_candidates.push(candidate);
            }
        }
    }
    (mod_candidates, iwad_candidates)
}

fn render_profile_choice_sets(
    paths: &AppPaths,
    id: &str,
    mod_candidates: &[CandidateImage],
    iwad_candidates: &[CandidateImage],
) -> Result<(Vec<BannerChoice>, Vec<BannerChoice>)> {
    let all_candidates: Vec<&CandidateImage> = mod_candidates
        .iter()
        .chain(iwad_candidates.iter())
        .collect();
    let choices = render_choice_set(
        &paths.artwork_dir.join(format!("profile-{id}-banners")),
        &all_candidates,
        render_candidate_banner,
    )?;
    let background_candidates: Vec<&CandidateImage> = all_candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.category != BannerCategory::Logo)
        .collect();
    let background_choices = render_choice_set(
        &paths.artwork_dir.join(format!("profile-{id}-backgrounds")),
        &background_candidates,
        |candidate| render_background(&candidate.image),
    )?;
    Ok((choices, background_choices))
}

/// Scan enabled mods and the game IWAD and refresh only the extracted banner
/// and background option galleries. Existing active artwork files (banner,
/// background, icon, logo and hero PNGs) stay untouched.
pub fn scan_profile_art_choices(
    paths: &AppPaths,
    id: &str,
    iwad: Option<&ArtSource>,
    mods: &[ArtSource],
) -> Result<ProfileArtworkChoices> {
    let timing_start = std::time::Instant::now();
    let (mod_candidates, iwad_candidates) = collect_profile_candidates(paths, iwad, mods);
    let (banner_choices, background_choices) =
        render_profile_choice_sets(paths, id, &mod_candidates, &iwad_candidates)?;
    log_timing(&format!("artwork choices {id}"), timing_start);
    Ok(ProfileArtworkChoices {
        banner_choices,
        background_choices,
    })
}

#[allow(clippy::too_many_arguments)]
fn auto_art_for_profile_inner(
    paths: &AppPaths,
    id: &str,
    iwad: Option<&ArtSource>,
    mods: &[ArtSource],
    preferred_banner: Option<&str>,
    preferred_background: Option<&str>,
    background_override: Option<&Path>,
    icon_override: Option<&Path>,
    header_uses_icon_background: bool,
) -> Result<ProfileArtwork> {
    let (mod_candidates, iwad_candidates) = collect_profile_candidates(paths, iwad, mods);
    let mod_title = mod_candidates
        .iter()
        .find(|c| c.category == BannerCategory::Title);
    let mod_logo = mod_candidates
        .iter()
        .find(|c| c.category == BannerCategory::Logo);
    let iwad_title = iwad_candidates
        .iter()
        .find(|c| c.category == BannerCategory::Title);
    let iwad_logo = iwad_candidates
        .iter()
        .find(|c| c.category == BannerCategory::Logo);

    let default_candidate = mod_title
        .or(mod_logo)
        .or(iwad_title)
        .or(iwad_logo)
        .or_else(|| mod_candidates.first())
        .or_else(|| iwad_candidates.first());
    let icon_candidate = if mod_title.is_some() || mod_logo.is_some() {
        mod_logo.or(mod_title)
    } else {
        iwad_logo.or(iwad_title)
    };

    let all_candidates: Vec<&CandidateImage> = mod_candidates
        .iter()
        .chain(iwad_candidates.iter())
        .collect();
    let background_candidates: Vec<&CandidateImage> = all_candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.category != BannerCategory::Logo)
        .collect();
    let (choices, background_choices) =
        render_profile_choice_sets(paths, id, &mod_candidates, &iwad_candidates)?;

    let selected_banner = preferred_banner
        .filter(|wanted| choices.iter().any(|choice| choice.id == *wanted))
        .map(str::to_string);
    let chosen = preferred_banner
        .and_then(|wanted| choices.iter().find(|choice| choice.id == wanted))
        .or_else(|| {
            default_candidate
                .and_then(|default| choices.iter().find(|choice| choice.id == default.id))
        });

    let seed_name = mods
        .last()
        .and_then(|s| s.path.file_name())
        .and_then(|n| n.to_str())
        .or_else(|| {
            iwad.and_then(|w| w.path.file_name())
                .and_then(|n| n.to_str())
        })
        .unwrap_or("WADlock");
    let seed = format!("{id}:{seed_name}");
    let selected_background = preferred_background
        .filter(|wanted| background_choices.iter().any(|choice| choice.id == *wanted))
        .map(str::to_string);
    let default_background = background_candidates
        .iter()
        .copied()
        .find(|candidate| candidate.category == BannerCategory::Title)
        .or_else(|| background_candidates.first().copied())
        .and_then(|default| {
            background_choices
                .iter()
                .find(|choice| choice.id == default.id)
        });
    let chosen_background = preferred_background
        .and_then(|wanted| background_choices.iter().find(|choice| choice.id == wanted))
        .or(default_background);

    let banner_path = match chosen {
        Some(choice) => choice.path.clone(),
        None => {
            let path = paths
                .artwork_dir
                .join(format!("profile-{id}-banner-auto.png"));
            write_png(&path, &placeholder_banner(&seed))?;
            path
        }
    };
    let background_path = match chosen_background {
        Some(choice) => choice.path.clone(),
        None => {
            let path = paths
                .artwork_dir
                .join(format!("profile-{id}-background-auto.png"));
            write_png(&path, &placeholder_background(&seed))?;
            path
        }
    };
    let icon_image = match icon_candidate {
        Some(candidate) => render_icon(&candidate.image),
        None => placeholder_icon(&seed),
    };
    let icon_path = paths
        .artwork_dir
        .join(format!("profile-{id}-icon-auto.png"));
    write_png(&icon_path, &icon_image)?;
    let clear_icon_path = profile_clear_icon_path(paths, id);
    if let Some(candidate) = icon_candidate {
        let clear_icon = render_clear_icon(&candidate.image);
        write_png(&clear_icon_path, &clear_icon)?;
    } else {
        let _ = fs::remove_file(&clear_icon_path);
    }

    // Dedicated hero composite: dominant-colour spectrum background, the
    // extracted mod/game logo on a palette-lit left panel, and the chosen
    // background artwork as a panorama on the right. The banner artwork is
    // deliberately independent of the hero/background.
    let logo_candidate = mod_candidates
        .iter()
        .find(|c| c.category == BannerCategory::Logo)
        .or_else(|| {
            iwad_candidates
                .iter()
                .find(|c| c.category == BannerCategory::Logo)
        });
    let logo_path = profile_logo_path(paths, id);
    if let Some(candidate) = logo_candidate {
        write_png(&logo_path, &candidate.image)?;
    } else {
        let _ = fs::remove_file(&logo_path);
    }
    let hero_background_path = background_override
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| background_path.clone());
    let hero_background = load_image(&hero_background_path).with_context(|| {
        format!(
            "Couldn't read profile background {}",
            hero_background_path.display()
        )
    })?;
    // By default a custom profile icon is treated like an extracted WAD logo
    // on the hero: fitted cleanly with its own transparency, without an added
    // tile background, rings or rounded mask. If the profile opts into a
    // header icon background, the generated-background icon is used as the
    // rounded icon fallback instead.
    let overridden_icon = icon_override.and_then(|path| load_image(path).ok());
    let custom_logo_image = if header_uses_icon_background {
        None
    } else {
        overridden_icon.as_ref().map(trim_transparent)
    };
    let extracted_logo_image = if header_uses_icon_background {
        None
    } else {
        logo_candidate.map(|c| trim_transparent(c.image.as_ref()))
    };
    let (hero_logo, hero_icon): (Option<&RgbaImage>, &RgbaImage) = if header_uses_icon_background {
        (None, overridden_icon.as_ref().unwrap_or(&icon_image))
    } else {
        (
            custom_logo_image.as_ref().or(extracted_logo_image.as_ref()),
            &icon_image,
        )
    };
    let (hero, hero_strip) =
        render_hero_composite(&hero_background, hero_logo, hero_icon, &hero_background);
    write_png(&profile_hero_path(paths, id), &hero)?;
    write_profile_hero_palette(paths, id, &hero_strip)?;

    Ok(ProfileArtwork {
        banner: banner_path,
        icon: icon_path,
        background: background_path,
        choices,
        selected_banner,
        background_choices,
        selected_background,
    })
}

pub fn save_custom_banner(paths: &AppPaths, id: &str, source: &Path) -> Result<PathBuf> {
    let image = load_image(source)?;
    let rendered = render_banner(&image);
    let path = paths
        .artwork_dir
        .join(format!("profile-{id}-banner-custom.png"));
    write_png(&path, &rendered)?;
    Ok(path)
}

pub fn save_custom_icon(paths: &AppPaths, id: &str, source: &Path) -> Result<PathBuf> {
    let image = load_image(source)?;
    let rendered = render_icon(&image);
    let path = paths
        .artwork_dir
        .join(format!("profile-{id}-icon-custom.png"));
    write_png(&path, &rendered)?;
    let logo = render_custom_logo(&image);
    write_png(&profile_custom_logo_path(paths, id), &logo)?;
    write_png(&profile_clear_icon_path(paths, id), &logo)?;
    Ok(path)
}

pub fn save_custom_background(paths: &AppPaths, id: &str, source: &Path) -> Result<PathBuf> {
    let image = load_image(source)?;
    let rendered = render_background(&image);
    let path = paths
        .artwork_dir
        .join(format!("profile-{id}-background-custom.png"));
    write_png(&path, &rendered)?;
    Ok(path)
}

pub fn load_image(path: &Path) -> Result<RgbaImage> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("Couldn't read image {}", path.display()))?;
    if meta.len() > 64 * 1024 * 1024 {
        bail!("Image is larger than 64 MB");
    }
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("Couldn't open image {}", path.display()))?
        .with_guessed_format()
        .context("Couldn't detect image format")?;
    let image = reader
        .decode()
        .with_context(|| format!("Couldn't decode image {}", path.display()))?;
    if image.width() > 16_384 || image.height() > 16_384 {
        bail!("Image dimensions are too large");
    }
    Ok(image.to_rgba8())
}

fn write_png(path: &Path, image: &RgbaImage) -> Result<()> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .context("Couldn't encode PNG")?;
    // Reordering mods often regenerates identical auto artwork; leave the file
    // untouched so image caches do not unnecessarily invalidate and re-decode.
    if std::fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    atomic_write(path, &bytes)
}

/// Re-render a profile's dedicated hero from a background artwork file: the
/// background becomes the panorama and palette source. `logo` (the extracted
/// WAD/mod logo) keeps the original transparent emblem for automatic artwork;
/// otherwise `icon` (custom or auto profile icon) is the left-panel fallback.
pub fn refresh_profile_hero(
    paths: &AppPaths,
    profile_id: &str,
    background: &Path,
    icon: Option<&Path>,
    logo: Option<&Path>,
) -> Result<()> {
    let panorama = load_image(background)
        .with_context(|| format!("Couldn't read profile background {}", background.display()))?;
    let icon_image = icon
        .and_then(|path| load_image(path).ok())
        .unwrap_or_else(|| placeholder_icon(&format!("{profile_id}:hero")));
    // Transparent logo artifacts include safe padding for square icons; trim
    // it on the hero so custom logos are fitted by their visible artwork and
    // stay at least as large as extracted WAD logos.
    let logo_image = logo
        .and_then(|path| load_image(path).ok())
        .map(|image| trim_transparent(&image));
    let (hero, hero_strip) =
        render_hero_composite(&panorama, logo_image.as_ref(), &icon_image, &panorama);
    write_png(&profile_hero_path(paths, profile_id), &hero)?;
    write_profile_hero_palette(paths, profile_id, &hero_strip)
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

fn scale_rgb(color: [u8; 3], factor: f32) -> [u8; 3] {
    [
        (color[0] as f32 * factor).round().clamp(0.0, 255.0) as u8,
        (color[1] as f32 * factor).round().clamp(0.0, 255.0) as u8,
        (color[2] as f32 * factor).round().clamp(0.0, 255.0) as u8,
    ]
}

fn rgb_luminance(color: [u8; 3]) -> f32 {
    0.2126 * color[0] as f32 + 0.7152 * color[1] as f32 + 0.0722 * color[2] as f32
}

fn rgb_warmth(color: [u8; 3]) -> f32 {
    (color[0] as f32 - color[2] as f32) + 0.35 * (color[0] as f32 - color[1] as f32)
}

fn blend_rgb_over(dst: &mut Rgba<u8>, color: [u8; 3], alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    for (channel, source) in dst.0.iter_mut().take(3).zip(color) {
        *channel = (*channel as f32 * (1.0 - alpha) + source as f32 * alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Extract up to five visually distinct dominant colours from an artwork
/// image (weighted greedy selection over a coarse RGB histogram).
fn extract_dominant_palette(image: &RgbaImage) -> Vec<[u8; 3]> {
    let small = imageops::resize(image, 96, 54, imageops::FilterType::Triangle);
    let total_pixels = (small.width() * small.height()).max(1) as u64;
    let mut buckets: BTreeMap<u32, (u64, u64, u64, u64)> = BTreeMap::new();
    for pixel in small.pixels() {
        let [r, g, b, a] = pixel.0;
        if a < 32 {
            continue;
        }
        let key = ((r >> 4) as u32) << 8 | ((g >> 4) as u32) << 4 | (b >> 4) as u32;
        let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
        entry.0 += u64::from(r);
        entry.1 += u64::from(g);
        entry.2 += u64::from(b);
        entry.3 += 1;
    }
    let mut candidates: Vec<(u64, [u8; 3])> = buckets
        .values()
        .filter(|(_, _, _, count)| *count >= 4 && count * 500 >= total_pixels)
        .map(|(sr, sg, sb, count)| {
            (
                *count,
                [
                    (*sr as f32 / *count as f32).round() as u8,
                    (*sg as f32 / *count as f32).round() as u8,
                    (*sb as f32 / *count as f32).round() as u8,
                ],
            )
        })
        .collect();
    if candidates.is_empty() {
        let fallback =
            buckets
                .values()
                .max_by_key(|(_, _, _, count)| *count)
                .map(|(sr, sg, sb, count)| {
                    [
                        (*sr as f32 / *count as f32).round() as u8,
                        (*sg as f32 / *count as f32).round() as u8,
                        (*sb as f32 / *count as f32).round() as u8,
                    ]
                });
        return fallback.into_iter().collect();
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut chosen = vec![candidates.remove(0)];
    while chosen.len() < 5 && !candidates.is_empty() {
        let mut best_index = 0usize;
        let mut best_score = -1.0f32;
        for (index, (count, rgb)) in candidates.iter().enumerate() {
            let min_dist = chosen
                .iter()
                .map(|(_, other)| {
                    let dr = rgb[0] as f32 - other[0] as f32;
                    let dg = rgb[1] as f32 - other[1] as f32;
                    let db = rgb[2] as f32 - other[2] as f32;
                    dr * dr + dg * dg + db * db
                })
                .fold(f32::INFINITY, f32::min);
            let score = *count as f32 * min_dist.max(1.0).powf(0.65);
            if score > best_score {
                best_score = score;
                best_index = index;
            }
        }
        chosen.push(candidates.remove(best_index));
    }
    chosen.into_iter().map(|(_, rgb)| rgb).collect()
}

#[derive(Clone, Copy)]
struct HeroPalette {
    dark: [u8; 3],
    deep: [u8; 3],
    warm: [u8; 3],
    mid: [u8; 3],
    light: [u8; 3],
}

fn hero_palette(image: &RgbaImage) -> HeroPalette {
    let mut colors = extract_dominant_palette(image);
    if colors.is_empty() {
        colors.push([150, 105, 65]);
    }
    colors.sort_by(|a, b| {
        rgb_luminance(*a)
            .partial_cmp(&rgb_luminance(*b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let raw_dark = colors[0];
    let light = *colors.last().unwrap_or(&[168, 248, 255]);
    let deep = [6, 27, 36];
    let dark = mix_rgb(raw_dark, deep, 0.62);
    let warm = colors
        .iter()
        .copied()
        .filter(|color| rgb_luminance(*color) > 35.0)
        .max_by(|a, b| {
            rgb_warmth(*a)
                .partial_cmp(&rgb_warmth(*b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or_else(|| mix_rgb(raw_dark, [196, 116, 64], 0.65));
    let mid = colors.get(colors.len() / 2).copied().unwrap_or(warm);
    HeroPalette {
        dark,
        deep,
        warm,
        mid,
        light,
    }
}

fn gradient_at(stops: &[(f32, [u8; 3])], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let mut previous = stops[0];
    if t <= previous.0 {
        return previous.1;
    }
    for &(pos, color) in &stops[1..] {
        if t <= pos {
            let span = (pos - previous.0).max(1e-5);
            return mix_rgb(previous.1, color, (t - previous.0) / span);
        }
        previous = (pos, color);
    }
    stops.last().map(|stop| stop.1).unwrap_or([0, 0, 0])
}

fn flatten_panorama(image: &RgbaImage) -> RgbaImage {
    if !has_alpha(image) {
        return image.clone();
    }
    let mut canvas = RgbaImage::from_pixel(image.width(), image.height(), Rgba([6, 11, 15, 255]));
    imageops::overlay(&mut canvas, image, 0, 0);
    canvas
}

fn apply_rounded_mask(image: &mut RgbaImage, radius: u32) {
    let w = image.width() as i32;
    let h = image.height() as i32;
    let r = radius as i32;
    if r <= 0 || w <= 0 || h <= 0 {
        return;
    }
    for y in 0..h {
        for x in 0..w {
            let dx = if x < r {
                r - x
            } else if x >= w - r {
                x - (w - r - 1)
            } else {
                0
            };
            let dy = if y < r {
                r - y
            } else if y >= h - r {
                y - (h - r - 1)
            } else {
                0
            };
            if dx * dx + dy * dy > r * r {
                image.get_pixel_mut(x as u32, y as u32).0[3] = 0;
            }
        }
    }
}

/// Calm the hero backdrop: slightly darker and mixed toward deep teal while
/// leaving the logo foreground untouched.
fn faint_hero_background(color: [u8; 3]) -> [u8; 3] {
    let dimmed = scale_rgb(color, 0.76);
    mix_rgb(dimmed, [6, 15, 20], 0.12)
}

fn hero_strip_colors(pal: &HeroPalette) -> [[u8; 3]; 5] {
    [
        pal.light,
        pal.warm,
        pal.mid,
        mix_rgb(pal.dark, pal.warm, 0.45),
        [46, 237, 252],
    ]
}

/// Compose the dedicated profile hero: dominant-colour spectrum base, the
/// logo/icon on a palette-lit left panel fading into a darkened panorama, plus
/// a compact palette strip in the lower-right corner. Also returns the strip
/// colours so the app can keep the strip visible when cover-cropping at wide
/// window sizes.
fn render_hero_composite(
    panorama: &RgbaImage,
    logo: Option<&RgbaImage>,
    icon_fallback: &RgbaImage,
    palette_source: &RgbaImage,
) -> (RgbaImage, [[u8; 3]; 5]) {
    let pal = hero_palette(palette_source);
    let w = HERO_W;
    let h = HERO_H;
    let flattened = flatten_panorama(panorama);
    let pano = cover_crop(&flattened, w, h);
    let mut canvas = RgbaImage::new(w, h);

    // Dominant-colour spectrum gradient (echoes the spectrum-band concept),
    // blended with the darkened panorama on the right.
    let stops = [
        (0.0f32, mix_rgb(pal.dark, pal.warm, 0.35)),
        (0.32, mix_rgb(pal.warm, pal.mid, 0.20)),
        (0.62, mix_rgb(pal.deep, pal.mid, 0.38)),
        (1.0, mix_rgb(pal.dark, pal.deep, 0.80)),
    ];
    let shade_color = mix_rgb([7, 18, 22], pal.dark, 0.35);
    for y in 0..h {
        let fy = y as f32 / (h - 1).max(1) as f32;
        let bottom = {
            let t = ((fy - 0.56) / 0.44).clamp(0.0, 1.0);
            t * t * 0.56
        };
        let top = {
            let t = ((0.16 - fy) / 0.16).clamp(0.0, 1.0);
            t * t * 0.22
        };
        for x in 0..w {
            let fx = x as f32 / (w - 1).max(1) as f32;
            let base = gradient_at(&stops, fx);
            let pixel = pano.get_pixel(x, y).0;
            let pano_dark = [
                pixel[0] as f32 * 0.62,
                pixel[1] as f32 * 0.62,
                pixel[2] as f32 * 0.62,
            ];
            let visibility = smoothstep(0.24, 0.42, fx) * 0.90;
            let mut color = [
                (base[0] as f32 + (pano_dark[0] - base[0] as f32) * visibility)
                    .round()
                    .clamp(0.0, 255.0) as u8,
                (base[1] as f32 + (pano_dark[1] - base[1] as f32) * visibility)
                    .round()
                    .clamp(0.0, 255.0) as u8,
                (base[2] as f32 + (pano_dark[2] - base[2] as f32) * visibility)
                    .round()
                    .clamp(0.0, 255.0) as u8,
            ];
            let wash = 0.10 + 0.06 * (1.0 - fy);
            color = mix_rgb(color, base, wash);
            let shade = if fx <= 0.27 {
                0.92
            } else if fx <= 0.65 {
                let t = (fx - 0.27) / 0.38;
                0.92 + (0.28 - 0.92) * t
            } else {
                0.28 + (0.38 - 0.28) * ((fx - 0.65) / 0.35)
            };
            color = mix_rgb(color, shade_color, shade);
            // Subtle teal radial glow in the lower-right corner echoes the
            // palette spectrum concept and frames the palette strip.
            let teal_x = (fx - 0.90) / 0.55;
            let teal_y = (fy - 0.82) / 0.75;
            let teal_d = (teal_x * teal_x + teal_y * teal_y).sqrt().clamp(0.0, 1.0);
            let teal_glow = (1.0 - teal_d).powi(2) * 0.30;
            color = mix_rgb(color, mix_rgb(pal.deep, [10, 95, 118], 0.30), teal_glow);
            let factor = (1.0 - bottom - top).clamp(0.0, 1.0);
            color = scale_rgb(color, factor);
            if y % 4 == 0 {
                color = scale_rgb(color, 0.985);
            }
            color = faint_hero_background(color);
            canvas.put_pixel(x, y, Rgba([color[0], color[1], color[2], 255]));
        }
    }

    // Left logo panel with palette radial glow and a soft fade into the pano.
    let panel_w = (w as f32 * 0.365) as u32;
    let fade_start = (w as f32 * 0.260) as u32;
    let fade_end = (w as f32 * 0.372) as u32;
    let mut panel = RgbaImage::new(fade_end.max(1), h);
    let cx = panel_w as f32 * 0.50;
    let cy = h as f32 * 0.52;
    let outer = mix_rgb(pal.dark, pal.deep, 0.58);
    let inner = mix_rgb(pal.warm, pal.light, 0.38);
    for y in 0..h {
        let fy = y as f32 / h.max(1) as f32;
        for x in 0..fade_end {
            let fx = x as f32 / panel_w.max(1) as f32;
            let dx = (x as f32 - cx) / (panel_w as f32 * 0.55);
            let dy = (y as f32 - cy) / (h as f32 * 0.72);
            let d = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.4);
            let glow = (1.0 - d).max(0.0).powf(2.0);
            let mut color = mix_rgb(outer, inner, glow * 0.68);
            let wash = (1.0 - fx).max(0.0) * (1.0 - fy).max(0.0) * 0.20;
            color = mix_rgb(color, pal.warm, wash);
            if y % 4 == 0 {
                color = scale_rgb(color, 0.985);
            }
            color = faint_hero_background(color);
            panel.put_pixel(x, y, Rgba([color[0], color[1], color[2], 255]));
        }
    }
    let ring_a = mix_rgb(pal.light, [168, 248, 255], 0.45);
    draw_circle_outline(
        &mut panel,
        cx as i32,
        cy as i32,
        (h as f32 * 0.44) as i32,
        3,
        Rgba([ring_a[0], ring_a[1], ring_a[2], 18]),
    );
    draw_circle_outline(
        &mut panel,
        cx as i32,
        cy as i32,
        (h as f32 * 0.34) as i32,
        2,
        Rgba([ring_a[0], ring_a[1], ring_a[2], 10]),
    );
    let logo_fg = match logo {
        Some(image) => fit_into(
            image,
            (panel_w as f32 * 0.64) as u32,
            (h as f32 * 0.68) as u32,
            2.8,
        ),
        None => {
            let box_side = (h as f32 * 0.66) as u32;
            let mut icon = fit_into(icon_fallback, box_side, box_side, 1.0);
            let radius = (icon.width() as f32 * 0.14) as u32;
            apply_rounded_mask(&mut icon, radius);
            icon
        }
    };
    let logo_x = cx - logo_fg.width() as f32 / 2.0;
    let logo_y = cy - logo_fg.height() as f32 / 2.0;
    imageops::overlay(
        &mut panel,
        &logo_fg,
        logo_x.round() as i64,
        logo_y.round() as i64,
    );
    for y in 0..h {
        for x in 0..fade_end.min(w) {
            let pixel = *panel.get_pixel(x, y);
            let mut alpha = pixel.0[3] as f32 / 255.0;
            if x >= fade_start && x < fade_end {
                alpha *= (fade_end - 1 - x) as f32 / (fade_end - fade_start) as f32;
            }
            if alpha > 0.0 {
                blend_rgb_over(
                    canvas.get_pixel_mut(x, y),
                    [pixel.0[0], pixel.0[1], pixel.0[2]],
                    alpha,
                );
            }
        }
    }

    // The palette strip is rendered live by the app overlay so it stays
    // anchored to the visible hero corner (and never appears baked mid-header
    // when an ultrawide card extends the hero panorama).
    let strip = hero_strip_colors(&pal);

    (canvas, strip)
}

fn extract_titlepic(source: &Path, palette_path: &Path) -> Option<RgbaImage> {
    let kind = crate::wad::source_kind(source);
    let names = ["TITLEPIC", "TITLE", "INTERPIC"];
    extract_from_source(source, palette_path, kind, &names)
}

fn extract_logo(source: &Path, palette_path: &Path) -> Option<RgbaImage> {
    let kind = crate::wad::source_kind(source);
    let names = ["M_DOOM", "M_HTIC", "M_HEXEN", "M_STRIFE", "M_CHEX"];
    extract_from_source(source, palette_path, kind, &names)
}

fn extract_from_source(
    source: &Path,
    palette_path: &Path,
    kind: ModKind,
    names: &[&str],
) -> Option<RgbaImage> {
    match kind {
        ModKind::Wad => {
            for name in names {
                if let Ok(Some(bytes)) = read_lump_limited(source, name, 32 * 1024 * 1024)
                    && let Some(image) = decode_art_bytes(&bytes, palette_path)
                {
                    return Some(image);
                }
            }
            None
        }
        ModKind::Archive | ModKind::Pk7 => {
            let bytes = if kind == ModKind::Pk7 {
                read_pk7_entry_matching(source, 32 * 1024 * 1024, |lower| {
                    archive_art_score(lower, names)
                })
            } else {
                read_zip_entry_matching(source, 32 * 1024 * 1024, |lower| {
                    archive_art_score(lower, names)
                })
            }
            .ok()
            .flatten()?;
            decode_art_bytes(&bytes, palette_path)
        }
        _ => None,
    }
}

fn decode_art_bytes(bytes: &[u8], palette_path: &Path) -> Option<RgbaImage> {
    let palette = palette_for(palette_path);
    decode_art_bytes_with_palette(bytes, palette.as_ref())
}

fn palette_for(path: &Path) -> Option<[[u8; 3]; 256]> {
    match crate::wad::source_kind(path) {
        ModKind::Wad => read_wad_palette(path).ok().flatten(),
        ModKind::Archive => read_zip_palette(path).ok().flatten(),
        ModKind::Pk7 => read_pk7_palette(path).ok().flatten(),
        _ => None,
    }
}

fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || (bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
}

fn art_file_parts(name: &str) -> (&str, Option<&str>) {
    let file = name.rsplit('/').next().unwrap_or(name);
    match file.rsplit_once('.') {
        Some((stem, ext)) if matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "bmp" | "lmp") => {
            (stem, Some(ext))
        }
        _ => (file, None),
    }
}

fn art_extension_rank(ext: Option<&str>) -> Option<u32> {
    match ext {
        Some("png") => Some(0),
        Some("jpg" | "jpeg" | "webp" | "bmp") => Some(1),
        Some("lmp") | None => Some(2),
        _ => None,
    }
}

/// Score zip entries by basename so nested staging folders, `graphics/` or
/// `HIRES/` paths and mod-suffixed logos (for example `M_DOOMPB.png`) are
/// found without trusting entry paths for filesystem access.
fn archive_art_score(lower_name: &str, names: &[&str]) -> Option<u32> {
    let (stem, ext) = art_file_parts(lower_name);
    let ext_rank = art_extension_rank(ext)?;
    if let Some(index) = names
        .iter()
        .position(|name| stem.eq_ignore_ascii_case(name))
    {
        return Some(index as u32 * 100 + ext_rank * 10);
    }
    let is_logo = names
        .first()
        .is_some_and(|name| name.len() >= 2 && name.as_bytes()[..2].eq_ignore_ascii_case(b"m_"));
    if is_logo {
        for (index, name) in names.iter().enumerate() {
            if stem.len() > name.len()
                && stem.as_bytes()[..name.len()].eq_ignore_ascii_case(name.as_bytes())
            {
                return Some(500 + index as u32 * 100 + ext_rank * 10);
            }
        }
    }
    None
}

/// Compose an 8:5 banner from a transparent mod/game logo when no TITLEPIC exists.
fn render_logo_banner(source: &RgbaImage) -> RgbaImage {
    let mut canvas = RgbaImage::new(BANNER_W, BANNER_H);
    for y in 0..BANNER_H {
        for x in 0..BANNER_W {
            let fx = x as f32 / BANNER_W as f32;
            let fy = y as f32 / BANNER_H as f32;
            let dx = (fx - 0.5) * 1.25;
            let dy = (fy - 0.47) * 1.4;
            let d = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.0);
            let glow = (1.0 - d).powf(2.1);
            let r = (6.0 + glow * 12.0) as u8;
            let g = (11.0 + glow * 44.0) as u8;
            let b = (15.0 + glow * 58.0) as u8;
            canvas.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let center_x = (BANNER_W / 2) as i32;
    let center_y = (BANNER_H / 2) as i32;
    draw_circle_outline(
        &mut canvas,
        center_x,
        center_y,
        286,
        2,
        Rgba([46, 237, 252, 42]),
    );
    draw_circle_outline(
        &mut canvas,
        center_x,
        center_y,
        228,
        1,
        Rgba([168, 248, 255, 34]),
    );
    let fg = fit_into(source, 1040, 600, 4.0);
    let x = (BANNER_W as i32 - fg.width() as i32) / 2;
    let y = (BANNER_H as i32 - fg.height() as i32) / 2 - 6;
    imageops::overlay(&mut canvas, &fg, x.max(0) as i64, y.max(0) as i64);
    canvas
}

/// Render a clean full-screen artwork image from a WAD/mod source. The source
/// is centre-cropped only if its aspect differs from the target, then scaled
/// to the requested size; small pixel-art sources use nearest-neighbour
/// upscaling so classic 320×200 title pictures stay crisp edge to edge.
fn render_fullscreen_art(source: &RgbaImage, target_w: u32, target_h: u32) -> RgbaImage {
    let sw = source.width().max(1);
    let sh = source.height().max(1);
    let target_ratio = target_w as f32 / target_h as f32;
    let source_ratio = sw as f32 / sh as f32;
    let (crop_w, crop_h) = if source_ratio > target_ratio {
        (((sh as f32 * target_ratio).round() as u32).max(1), sh)
    } else {
        (sw, ((sw as f32 / target_ratio).round() as u32).max(1))
    };
    let crop_w = crop_w.min(sw);
    let crop_h = crop_h.min(sh);
    let crop_x = (sw - crop_w) / 2;
    let crop_y = (sh - crop_h) / 2;
    let cropped = imageops::crop_imm(source, crop_x, crop_y, crop_w, crop_h).to_image();
    let scale = target_w as f32 / crop_w as f32;
    let filter = if scale >= 2.0 && sw <= 640 {
        imageops::FilterType::Nearest
    } else {
        imageops::FilterType::Lanczos3
    };
    let rendered = imageops::resize(&cropped, target_w, target_h, filter);
    if has_alpha(source) {
        let mut canvas = RgbaImage::from_pixel(target_w, target_h, Rgba([6, 11, 15, 255]));
        imageops::overlay(&mut canvas, &rendered, 0, 0);
        canvas
    } else {
        rendered
    }
}

/// Render a clean 8:5 banner (1280×800) from a full-screen source image.
fn render_banner(source: &RgbaImage) -> RgbaImage {
    render_fullscreen_art(source, BANNER_W, BANNER_H)
}

/// Render a clean 16:9 background (1600×900) from a full-screen source image.
fn render_background(source: &RgbaImage) -> RgbaImage {
    render_fullscreen_art(source, BACKGROUND_W, BACKGROUND_H)
}

pub fn placeholder_background(seed: &str) -> RgbaImage {
    cover_crop(&placeholder_banner(seed), BACKGROUND_W, BACKGROUND_H)
}

fn render_icon(source: &RgbaImage) -> RgbaImage {
    let mut canvas = icon_background();
    if has_alpha(source) {
        let fg = fit_into(source, 390, 390, 4.0);
        let x = (ICON_SIZE as i32 - fg.width() as i32) / 2;
        let y = (ICON_SIZE as i32 - fg.height() as i32) / 2;
        imageops::overlay(&mut canvas, &fg, x.max(0) as i64, y.max(0) as i64);
    } else {
        let mut cover = cover_crop(source, ICON_SIZE, ICON_SIZE);
        vignette(&mut cover, 0.55);
        imageops::overlay(&mut canvas, &cover, 0, 0);
    }
    canvas
}

/// Render a transparent square icon variant: alpha artwork is fitted into the
/// same safe content area as the generated-background icon (360 px inside a
/// 512 px transparent canvas, scale capped like `render_icon`) so the logo
/// never looks oversized or gets clipped by rounded icon frames. Opaque
/// artwork is centre-cropped without adding a background or vignette.
fn render_clear_icon(source: &RgbaImage) -> RgbaImage {
    if has_alpha(source) {
        let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
        let fg = fit_into(source, 360, 360, 4.0);
        let x = (ICON_SIZE as i32 - fg.width() as i32) / 2;
        let y = (ICON_SIZE as i32 - fg.height() as i32) / 2;
        imageops::overlay(&mut canvas, &fg, x.max(0) as i64, y.max(0) as i64);
        canvas
    } else {
        cover_crop(source, ICON_SIZE, ICON_SIZE)
    }
}

/// Transparent logo artifact for an uploaded custom icon, used by the profile
/// header/hero and transparent icon contexts.
fn render_custom_logo(source: &RgbaImage) -> RgbaImage {
    render_clear_icon(source)
}

/// Crop fully transparent padding around an image so custom logos are sized on
/// the hero by their visible emblem, matching extracted WAD logos.
fn trim_transparent(source: &RgbaImage) -> RgbaImage {
    let mut min_x = source.width();
    let mut min_y = source.height();
    let mut max_x = 0;
    let mut max_y = 0;
    let mut found = false;
    for (x, y, pixel) in source.enumerate_pixels() {
        if pixel.0[3] > 0 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            found = true;
        }
    }
    if !found {
        return source.clone();
    }
    imageops::crop_imm(source, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1).to_image()
}

fn icon_background() -> RgbaImage {
    let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
    let center = ICON_SIZE as f32 / 2.0;
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = (x as f32 - center) / center;
            let dy = (y as f32 - center) / center;
            let d = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.4);
            let glow = (1.0 - d).max(0.0).powf(2.2);
            let r = (6.0 + glow * 16.0 + dy.max(0.0) * 10.0) as u8;
            let g = (11.0 + glow * 48.0) as u8;
            let b = (15.0 + glow * 58.0) as u8;
            canvas.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    // A faint hazard ring gives generated icons a recognizable silhouette.
    draw_circle_outline(
        &mut canvas,
        center as i32,
        center as i32,
        226,
        3,
        Rgba([46, 237, 252, 90]),
    );
    draw_circle_outline(
        &mut canvas,
        center as i32,
        center as i32,
        214,
        1,
        Rgba([168, 248, 255, 55]),
    );
    canvas
}

pub fn placeholder_banner(seed: &str) -> RgbaImage {
    let mut canvas = RgbaImage::from_pixel(BANNER_W, BANNER_H, Rgba([6, 11, 15, 255]));
    let hash = fnv1a(seed);
    let accent = [
        Rgba([46, 237, 252, 255]),
        Rgba([30, 175, 196, 255]),
        Rgba([168, 248, 255, 255]),
        Rgba([35, 120, 135, 255]),
    ][(hash as usize) % 4];

    for y in 0..BANNER_H {
        for x in 0..BANNER_W {
            let fx = x as f32 / BANNER_W as f32;
            let fy = y as f32 / BANNER_H as f32;
            let glow = (1.0 - ((fx - 0.7).powi(2) + (fy - 0.4).powi(2)).sqrt()).max(0.0);
            let base = 6.0 + glow * 24.0;
            let r = (base + accent.0[0] as f32 * glow * 0.22) as u8;
            let g = (base + accent.0[1] as f32 * glow * 0.12) as u8;
            let b = (base + accent.0[2] as f32 * glow * 0.10) as u8;
            canvas.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }

    // Hazard stripes in the lower right.
    for i in 0..26 {
        let x0 = 780 + i * 24;
        draw_line(
            &mut canvas,
            x0,
            BANNER_H as i32,
            x0 + 260,
            BANNER_H as i32 - 260,
            12,
            Rgba([accent.0[0], accent.0[1], accent.0[2], 18]),
        );
    }
    draw_circle_outline(
        &mut canvas,
        930,
        380,
        230,
        2,
        Rgba([accent.0[0], accent.0[1], accent.0[2], 60]),
    );
    draw_circle_outline(&mut canvas, 930, 380, 160, 1, Rgba([168, 248, 255, 45]));

    for y in BANNER_H - 3..BANNER_H {
        for x in 0..BANNER_W {
            canvas.put_pixel(x, y, Rgba([accent.0[0], accent.0[1], accent.0[2], 190]));
        }
    }
    canvas
}

pub fn placeholder_icon(seed: &str) -> RgbaImage {
    let hash = fnv1a(seed);
    let accent = if hash.is_multiple_of(3) {
        HIGHLIGHT
    } else if hash.is_multiple_of(5) {
        Rgba([35, 120, 135, 255])
    } else {
        ACCENT
    };
    let mut canvas = icon_background();
    let center = ICON_SIZE as i32 / 2;

    // Stylized lock: shackle + body + play glyph in the UZDoom palette.
    draw_arc(
        &mut canvas,
        center,
        center - 52,
        86,
        8,
        180.0,
        360.0,
        Rgba([accent.0[0], accent.0[1], accent.0[2], 235]),
    );
    fill_rounded_rect(
        &mut canvas,
        center - 120,
        center - 18,
        240,
        184,
        34,
        Rgba([7, 17, 24, 255]),
        Rgba([accent.0[0], accent.0[1], accent.0[2], 230]),
        5,
    );
    fill_triangle(
        &mut canvas,
        center + 58,
        center + 58,
        center + 58,
        center + 132,
        center + 128,
        center + 95,
        Rgba([243, 244, 244, 235]),
    );
    draw_circle_outline(
        &mut canvas,
        center,
        center,
        226,
        2,
        Rgba([accent.0[0], accent.0[1], accent.0[2], 80]),
    );
    canvas
}

fn cover_crop(source: &RgbaImage, target_w: u32, target_h: u32) -> RgbaImage {
    let sw = source.width().max(1);
    let sh = source.height().max(1);
    let target_ratio = target_w as f32 / target_h as f32;
    let source_ratio = sw as f32 / sh as f32;
    let (crop_w, crop_h) = if source_ratio > target_ratio {
        ((sh as f32 * target_ratio) as u32, sh)
    } else {
        (sw, (sw as f32 / target_ratio) as u32)
    };
    let x = (sw - crop_w) / 2;
    let y = (sh - crop_h) / 2;
    let cropped = imageops::crop_imm(source, x, y, crop_w.max(1), crop_h.max(1)).to_image();
    imageops::resize(&cropped, target_w, target_h, imageops::FilterType::Lanczos3)
}

fn fit_into(source: &RgbaImage, max_w: u32, max_h: u32, max_scale: f32) -> RgbaImage {
    let sw = source.width().max(1) as f32;
    let sh = source.height().max(1) as f32;
    let scale = (max_w as f32 / sw)
        .min(max_h as f32 / sh)
        .min(max_scale)
        .max(0.01);
    let w = (sw * scale).round().max(1.0) as u32;
    let h = (sh * scale).round().max(1.0) as u32;
    let filter = if scale >= 2.0 && source.width() <= 640 {
        imageops::FilterType::Nearest
    } else {
        imageops::FilterType::Lanczos3
    };
    imageops::resize(source, w, h, filter)
}

fn vignette(image: &mut RgbaImage, strength: f32) {
    let w = image.width() as f32;
    let h = image.height() as f32;
    let cx = w / 2.0;
    let cy = h / 2.0;
    let max_d = (cx * cx + cy * cy).sqrt();
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let d =
            (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() / max_d).clamp(0.0, 1.0);
        let f = 1.0 - d * d * strength;
        pixel.0[0] = (pixel.0[0] as f32 * f) as u8;
        pixel.0[1] = (pixel.0[1] as f32 * f) as u8;
        pixel.0[2] = (pixel.0[2] as f32 * f) as u8;
    }
}

fn has_alpha(image: &RgbaImage) -> bool {
    image.pixels().any(|p| p.0[3] < 250)
}

fn blend(dst: &mut Rgba<u8>, src: &Rgba<u8>) {
    let sa = src.0[3] as f32 / 255.0;
    let da = dst.0[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        *dst = Rgba([0, 0, 0, 0]);
        return;
    }
    for i in 0..3 {
        let out = (src.0[i] as f32 * sa + dst.0[i] as f32 * da * (1.0 - sa)) / out_a;
        dst.0[i] = out.clamp(0.0, 255.0) as u8;
    }
    dst.0[3] = (out_a * 255.0) as u8;
}

fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn draw_line(
    image: &mut RgbaImage,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: Rgba<u8>,
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        draw_brush(image, x0, y0, thickness, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn draw_brush(image: &mut RgbaImage, x: i32, y: i32, thickness: i32, color: Rgba<u8>) {
    let r = thickness / 2;
    for yy in y - r..=y + r {
        for xx in x - r..=x + r {
            if xx >= 0 && yy >= 0 && (xx as u32) < image.width() && (yy as u32) < image.height() {
                let dst = image.get_pixel_mut(xx as u32, yy as u32);
                blend(dst, &color);
            }
        }
    }
}

fn draw_circle_outline(
    image: &mut RgbaImage,
    cx: i32,
    cy: i32,
    radius: i32,
    thickness: i32,
    color: Rgba<u8>,
) {
    let steps = 720;
    let mut prev = (cx + radius, cy);
    for i in 1..=steps {
        let angle = i as f32 / steps as f32 * std::f32::consts::TAU;
        let point = (
            cx + (radius as f32 * angle.cos()).round() as i32,
            cy + (radius as f32 * angle.sin()).round() as i32,
        );
        draw_line(image, prev.0, prev.1, point.0, point.1, thickness, color);
        prev = point;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arc(
    image: &mut RgbaImage,
    cx: i32,
    cy: i32,
    radius: i32,
    thickness: i32,
    start_deg: f32,
    end_deg: f32,
    color: Rgba<u8>,
) {
    let steps = 180;
    let mut prev: Option<(i32, i32)> = None;
    for i in 0..=steps {
        let angle = (start_deg + (end_deg - start_deg) * i as f32 / steps as f32).to_radians();
        let point = (
            cx + (radius as f32 * angle.cos()).round() as i32,
            cy + (radius as f32 * angle.sin()).round() as i32,
        );
        if let Some(prev) = prev {
            draw_line(image, prev.0, prev.1, point.0, point.1, thickness, color);
        }
        prev = Some(point);
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect(
    image: &mut RgbaImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    fill: Rgba<u8>,
    stroke: Rgba<u8>,
    stroke_width: i32,
) {
    for yy in y..y + h {
        for xx in x..x + w {
            let dx = if xx < x + radius {
                x + radius - xx
            } else if xx >= x + w - radius {
                xx - (x + w - radius - 1)
            } else {
                0
            };
            let dy = if yy < y + radius {
                y + radius - yy
            } else if yy >= y + h - radius {
                yy - (y + h - radius - 1)
            } else {
                0
            };
            let inside = dx * dx + dy * dy <= radius * radius;
            if !inside || xx < 0 || yy < 0 {
                continue;
            }
            let edge = dx * dx + dy * dy >= (radius - stroke_width).max(0).pow(2);
            let color = if edge { stroke } else { fill };
            if (xx as u32) < image.width() && (yy as u32) < image.height() {
                let dst = image.get_pixel_mut(xx as u32, yy as u32);
                blend(dst, &color);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_triangle(
    image: &mut RgbaImage,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    color: Rgba<u8>,
) {
    let min_x = x0.min(x1).min(x2);
    let max_x = x0.max(x1).max(x2);
    let min_y = y0.min(y1).min(y2);
    let max_y = y0.max(y1).max(y2);
    let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
    if area == 0 {
        return;
    }
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let w0 = (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0);
            let w1 = (x2 - x1) * (y - y1) - (x - x1) * (y2 - y1);
            let w2 = (x0 - x2) * (y - y2) - (x - x2) * (y0 - y2);
            let inside = if area > 0 {
                w0 >= 0 && w1 >= 0 && w2 >= 0
            } else {
                w0 <= 0 && w1 <= 0 && w2 <= 0
            };
            if inside
                && x >= 0
                && y >= 0
                && (x as u32) < image.width()
                && (y as u32) < image.height()
            {
                let dst = image.get_pixel_mut(x as u32, y as u32);
                blend(dst, &color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_art_has_expected_sizes() {
        let banner = placeholder_banner("test");
        assert_eq!((banner.width(), banner.height()), (BANNER_W, BANNER_H));
        let icon = placeholder_icon("test");
        assert_eq!((icon.width(), icon.height()), (ICON_SIZE, ICON_SIZE));
        let background = placeholder_background("test");
        assert_eq!(
            (background.width(), background.height()),
            (BACKGROUND_W, BACKGROUND_H)
        );
    }

    #[test]
    fn nested_mod_logo_variants_generate_banner_and_icon() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("project-brutality.zip");
        let logo = RgbaImage::from_fn(48, 32, |x, y| {
            if x > 6 && x < 42 && y > 5 && y < 27 {
                Rgba([255, 80, 40, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(logo.clone())
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file("Project_Brutality-PB_Staging/HIRES/M_DOOMPB.png", options)
            .unwrap();
        writer.write_all(png.get_ref()).unwrap();
        writer.finish().unwrap();

        let extracted = extract_logo(&zip_path, &zip_path).expect("nested HIRES logo");
        assert_eq!(extracted.dimensions(), logo.dimensions());

        let data_root = dir.path().join("data");
        let paths = AppPaths::with_root(&data_root);
        paths.ensure().unwrap();
        let art = auto_art_for_profile(
            &paths,
            "pb",
            None,
            &[ArtSource {
                name: "Project Brutality".into(),
                path: zip_path,
            }],
            None,
        )
        .unwrap();
        assert!(art.banner.is_file());
        assert!(art.icon.is_file());
        let banner = image::open(&art.banner).unwrap();
        let icon = image::open(&art.icon).unwrap();
        assert_eq!((banner.width(), banner.height()), (BANNER_W, BANNER_H));
        assert_eq!((icon.width(), icon.height()), (ICON_SIZE, ICON_SIZE));
        assert_eq!(art.choices.len(), 1);
        assert_eq!(art.choices[0].label, "Logo");
        assert_eq!(art.choices[0].source, "Project Brutality");
        assert_eq!(art.banner, art.choices[0].path);
    }

    #[test]
    fn candidate_cache_reuses_matching_stamp_and_invalidates_changed_archive() {
        use std::io::Write;

        fn write_art_zip(path: &Path, color: [u8; 4], width: u32, height: u32) {
            let image = RgbaImage::from_pixel(width, height, Rgba(color));
            let mut png = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image)
                .write_to(&mut png, ImageFormat::Png)
                .unwrap();
            let file = std::fs::File::create(path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("Graphics/TITLEPIC.png", options).unwrap();
            writer.write_all(png.get_ref()).unwrap();
            writer.finish().unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(&dir.path().join("data"));
        paths.ensure().unwrap();
        let archive = dir.path().join("cached-art.pk3");
        write_art_zip(&archive, [180, 40, 40, 255], 32, 20);
        let source = ArtSource {
            name: "Cached Art Mod".into(),
            path: archive.clone(),
        };

        let first = candidates_from_source(&paths, &source, &archive);
        assert_eq!(first.len(), 1);
        let original_id = first[0].id.clone();
        let cache_dir = art_candidates_cache_dir(&paths.cache_dir, &archive, &archive);
        let manifest_path = cache_dir.join("manifest.json");
        assert!(manifest_path.is_file());
        assert!(cache_dir.join("0.png").is_file());

        // The first repeat hits the in-memory cache, even after the disk
        // manifest changes; clearing memory then loads the disk entry, proving
        // both cache layers work without re-reading the archive.
        let mut manifest: CachedCandidatesManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.candidates[0].id = "cached-id".into();
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let memory_hit = candidates_from_source(&paths, &source, &archive);
        assert_eq!(memory_hit[0].id, original_id);
        clear_memory_candidates();
        let cached = candidates_from_source(&paths, &source, &archive);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].id, "cached-id");
        assert_eq!(cached[0].source, "Cached Art Mod");
        assert_eq!(cached[0].image.dimensions(), (32, 20));

        // Replacing the archive changes its stamp and re-extracts new art.
        write_art_zip(&archive, [40, 180, 80, 255], 48, 30);
        let refreshed = candidates_from_source(&paths, &source, &archive);
        assert_eq!(refreshed.len(), 1);
        assert_ne!(refreshed[0].id, "cached-id");
        assert_ne!(refreshed[0].id, original_id);
        assert_eq!(refreshed[0].image.dimensions(), (48, 30));
        let manifest: CachedCandidatesManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(manifest.candidates[0].id, refreshed[0].id);
    }

    #[test]
    fn extracts_multiple_banner_choices_and_switches_selection() {
        use std::io::Write;

        fn png_bytes(image: &RgbaImage) -> Vec<u8> {
            let mut png = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image.clone())
                .write_to(&mut png, ImageFormat::Png)
                .unwrap();
            png.into_inner()
        }

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("art-mod.pk3");
        let title = RgbaImage::from_pixel(160, 100, Rgba([180, 40, 40, 255]));
        let inter = RgbaImage::from_pixel(160, 100, Rgba([40, 90, 200, 255]));
        let credit = RgbaImage::from_pixel(160, 100, Rgba([40, 180, 80, 255]));
        let logo = RgbaImage::from_fn(64, 48, |x, y| {
            if x > 8 && x < 56 && y > 6 && y < 42 {
                Rgba([255, 240, 200, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, image) in [
            ("Graphics/TITLEPIC.png", &title),
            ("Graphics/INTERPIC.png", &inter),
            ("Graphics/CREDIT.png", &credit),
            ("Graphics/CREDIT2.png", &credit),
            ("Graphics/M_DOOM.png", &logo),
            ("filter/chex/Graphics/WIMAP0.png", &inter),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(&png_bytes(image)).unwrap();
        }
        writer.finish().unwrap();

        let data_root = dir.path().join("data");
        let paths = AppPaths::with_root(&data_root);
        paths.ensure().unwrap();
        let mods = [ArtSource {
            name: "Art Mod".into(),
            path: zip_path.clone(),
        }];
        let inter_id = candidate_id(&png_bytes(&inter));
        let art = auto_art_for_profile(&paths, "multi", None, &mods, Some(&inter_id)).unwrap();
        // Duplicate CREDIT bytes and filtered WIMAP entries are not repeated.
        assert_eq!(art.choices.len(), 4);
        let labels: Vec<&str> = art.choices.iter().map(|c| c.label.as_str()).collect();
        assert!(labels.contains(&"Title screen"));
        assert!(labels.contains(&"Intermission screen"));
        assert!(labels.contains(&"Credits screen"));
        assert!(labels.contains(&"Logo"));
        assert_eq!(art.choices[0].asset, "TITLEPIC");
        assert_eq!(art.selected_banner.as_deref(), Some(inter_id.as_str()));
        let selected = art
            .choices
            .iter()
            .find(|choice| choice.id == inter_id)
            .unwrap();
        assert_eq!(art.banner, selected.path);
        assert!(art.choices.iter().all(|choice| {
            if !choice.path.is_file() {
                return false;
            }
            let img = image::open(&choice.path).unwrap();
            (img.width(), img.height()) == (BANNER_W, BANNER_H)
        }));
        // Background choices exclude logos and render at 16:9, independently
        // from the selected banner.
        assert_eq!(art.background_choices.len(), 3);
        assert!(
            art.background_choices
                .iter()
                .all(|choice| choice.label != "Logo")
        );
        assert_eq!(art.background_choices[0].asset, "TITLEPIC");
        assert_eq!(art.background, art.background_choices[0].path);
        assert!(art.background.is_file());
        assert!(art.background_choices.iter().all(|choice| {
            let img = image::open(&choice.path).unwrap();
            (img.width(), img.height()) == (BACKGROUND_W, BACKGROUND_H)
        }));
        // The 160×100 (8:5) solid TITLEPIC renders clean edge to edge with no
        // blurred background halo.
        let title_img = image::open(&art.choices[0].path).unwrap().to_rgba8();
        assert_eq!(title_img.get_pixel(0, 0).0, [180, 40, 40, 255]);
        assert_eq!(
            title_img.get_pixel(BANNER_W - 1, BANNER_H - 1).0,
            [180, 40, 40, 255]
        );
        // Existing content-addressed choice renders are reused within the same
        // artwork version, and a missing version marker invalidates them.
        let marker = art.choices[0]
            .path
            .parent()
            .unwrap()
            .join(".artwork-version");
        assert!(marker.is_file());
        let sentinel = b"reuse-check";
        fs::write(&art.choices[0].path, sentinel).unwrap();
        let reused = auto_art_for_profile(&paths, "multi", None, &mods, Some(&inter_id)).unwrap();
        assert_eq!(fs::read(&reused.choices[0].path).unwrap(), sentinel);
        fs::remove_file(&marker).unwrap();
        let regenerated =
            auto_art_for_profile(&paths, "multi", None, &mods, Some(&inter_id)).unwrap();
        let restored = image::open(&regenerated.choices[0].path).unwrap();
        assert_eq!((restored.width(), restored.height()), (BANNER_W, BANNER_H));
    }

    #[test]
    fn extracts_banner_choices_and_palette_from_pk7() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("artpk7");
        fs::create_dir_all(src.join("graphics")).unwrap();
        // 768-byte PLAYPAL; index 1 is a distinctive red and index 2 a green.
        let mut pal = vec![0u8; 768];
        pal[3..6].copy_from_slice(&[200, 10, 20]);
        pal[6..9].copy_from_slice(&[10, 180, 30]);
        fs::write(src.join("PLAYPAL"), &pal).unwrap();
        // Tiny 8×8 Doom picture (column post filled with one palette index).
        let picture = |color_index: u8| {
            let mut picture = Vec::new();
            picture.extend_from_slice(&8u16.to_le_bytes()); // width
            picture.extend_from_slice(&8u16.to_le_bytes()); // height
            picture.extend_from_slice(&0u16.to_le_bytes()); // left
            picture.extend_from_slice(&0u16.to_le_bytes()); // top
            for column in 0..8u32 {
                let offset = 8 + 8 * 4 + column * (1 + 1 + 1 + 8 + 1 + 1);
                picture.extend_from_slice(&offset.to_le_bytes());
            }
            for _ in 0..8 {
                picture.extend_from_slice(&[0, 8, 0]);
                picture.extend_from_slice(&[color_index; 8]);
                picture.push(0);
                picture.push(0xFF);
            }
            picture
        };
        fs::write(src.join("graphics/TITLEPIC"), picture(1)).unwrap();
        fs::write(src.join("graphics/M_DOOM"), picture(2)).unwrap();
        let archive = dir.path().join("art.pk7");
        sevenz_rust2::compress_to_path(&src, &archive).unwrap();

        let data_root = dir.path().join("data");
        let paths = AppPaths::with_root(&data_root);
        paths.ensure().unwrap();
        let mods = [ArtSource {
            name: "PK7 Art Mod".into(),
            path: archive,
        }];
        let art = auto_art_for_profile(&paths, "pk7art", None, &mods, None).unwrap();
        assert_eq!(art.choices.len(), 2);
        assert_eq!(art.choices[0].asset, "TITLEPIC");
        assert_eq!(art.choices[0].source, "PK7 Art Mod");
        assert_eq!(art.choices[0].label, "Title screen");
        assert!(art.choices.iter().any(|choice| choice.label == "Logo"));
        assert!(art.banner.is_file());
        assert!(art.icon.is_file());
        assert_eq!(art.background_choices.len(), 1);
        assert!(art.background.is_file());
        let title = art
            .choices
            .iter()
            .find(|choice| choice.asset == "TITLEPIC")
            .unwrap();
        let rendered = image::open(&title.path).unwrap().to_rgba8();
        // Palette decoding came from the PK7 PLAYPAL entry.
        assert_eq!(
            rendered.get_pixel(BANNER_W / 2, BANNER_H / 2).0,
            [200, 10, 20, 255]
        );
    }

    #[test]
    fn hero_palette_extracts_distinct_dominant_colours() {
        let image = RgbaImage::from_fn(120, 80, |_x, y| {
            if y < 27 {
                Rgba([220, 80, 30, 255]) // warm orange
            } else if y < 54 {
                Rgba([20, 80, 120, 255]) // blue/teal
            } else {
                Rgba([12, 10, 10, 255]) // dark
            }
        });
        let palette = extract_dominant_palette(&image);
        assert!(palette.len() >= 3, "palette: {palette:?}");
        assert!(palette.iter().any(|c| c[0] > 170 && c[1] < 130));
        assert!(palette.iter().any(|c| c[2] > 80));
        let hero_palette = hero_palette(&image);
        assert!(hero_palette.warm[0] > hero_palette.warm[2]);
        // Luminance roles stay ordered.
        assert!(rgb_luminance(hero_palette.dark) <= rgb_luminance(hero_palette.mid));
        assert!(rgb_luminance(hero_palette.mid) <= rgb_luminance(hero_palette.light));
    }

    #[test]
    fn auto_art_generates_dedicated_palette_hero_with_logo_and_panorama() {
        use std::io::Write;

        fn png_bytes(image: &RgbaImage) -> Vec<u8> {
            let mut png = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image.clone())
                .write_to(&mut png, ImageFormat::Png)
                .unwrap();
            png.into_inner()
        }

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("hero-mod.pk3");
        let title = RgbaImage::from_pixel(160, 100, Rgba([190, 70, 30, 255]));
        let inter = RgbaImage::from_pixel(160, 100, Rgba([40, 100, 180, 255]));
        let logo = RgbaImage::from_fn(64, 48, |x, y| {
            if x > 8 && x < 56 && y > 8 && y < 40 {
                Rgba([255, 240, 200, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, image) in [
            ("Graphics/TITLEPIC.png", &title),
            ("Graphics/INTERPIC.png", &inter),
            ("Graphics/M_DOOM.png", &logo),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(&png_bytes(image)).unwrap();
        }
        writer.finish().unwrap();

        let data_root = dir.path().join("data");
        let paths = AppPaths::with_root(&data_root);
        paths.ensure().unwrap();
        let mods = [ArtSource {
            name: "Hero Mod".into(),
            path: zip_path.clone(),
        }];
        // Select the intermission banner: the hero panorama still uses the
        // title art, while the palette is sampled from the selected inter art.
        let inter_id = candidate_id(&png_bytes(&inter));
        let art = auto_art_for_profile(&paths, "hero", None, &mods, Some(&inter_id)).unwrap();
        assert_eq!(art.selected_banner.as_deref(), Some(inter_id.as_str()));
        assert!(art.banner.is_file());
        assert!(art.icon.is_file());
        let hero_path = profile_hero_path(&paths, "hero");
        assert!(hero_path.is_file(), "hero PNG should be generated");
        let hero = image::open(&hero_path).unwrap().to_rgba8();
        assert_eq!((hero.width(), hero.height()), (HERO_W, HERO_H));
        // The image isn't a flat placeholder: the left logo panel and right
        // panorama differ materially, and a palette strip sits lower-right.
        let left = hero.get_pixel(40, HERO_H / 2).0;
        let right = hero.get_pixel(HERO_W - 80, HERO_H / 2).0;
        assert_ne!((left[0], left[1], left[2]), (right[0], right[1], right[2]));
        let swatch = hero.get_pixel(HERO_W - 24 - 8, HERO_H - 24 - 4).0;
        assert!(swatch[3] == 255);
        let strip = profile_hero_palette(&paths, "hero").expect("hero palette sidecar");
        assert_eq!(strip.len(), 5);
        assert_eq!(strip[4], [46, 237, 252]);
    }

    #[test]
    fn auto_art_hero_falls_back_to_icon_when_no_logo_exists() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("title-only.pk3");
        let title = RgbaImage::from_pixel(160, 100, Rgba([80, 140, 60, 255]));
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(title.clone())
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file(
                "TITLEPIC.png",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        std::io::Write::write_all(&mut writer, png.get_ref()).unwrap();
        writer.finish().unwrap();
        let paths = AppPaths::with_root(&dir.path().join("data"));
        paths.ensure().unwrap();
        let art = auto_art_for_profile(
            &paths,
            "nologo",
            None,
            &[ArtSource {
                name: "Title Only".into(),
                path: zip_path,
            }],
            None,
        )
        .unwrap();
        assert!(art.icon.is_file());
        let hero_path = profile_hero_path(&paths, "nologo");
        let hero = image::open(&hero_path).unwrap();
        assert_eq!((hero.width(), hero.height()), (HERO_W, HERO_H));
    }

    #[test]
    fn refresh_profile_hero_uses_background_artwork() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(&dir.path().join("data"));
        paths.ensure().unwrap();
        let background_path = paths
            .artwork_dir
            .join("profile-custom-background-custom.png");
        let background = RgbaImage::from_fn(160, 90, |x, _| {
            if x < 80 {
                Rgba([220, 120, 40, 255])
            } else {
                Rgba([30, 80, 130, 255])
            }
        });
        write_png(&background_path, &background).unwrap();
        refresh_profile_hero(&paths, "custom", &background_path, None, None).unwrap();
        let hero_path = profile_hero_path(&paths, "custom");
        let hero = image::open(&hero_path).unwrap();
        assert_eq!((hero.width(), hero.height()), (HERO_W, HERO_H));
        let strip = profile_hero_palette(&paths, "custom").expect("custom hero palette sidecar");
        assert_eq!(strip.len(), 5);
        assert_eq!(strip[4], [46, 237, 252]);
    }

    #[test]
    fn write_png_skips_identical_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.png");
        let image = RgbaImage::from_pixel(8, 8, Rgba([12, 34, 56, 255]));
        write_png(&path, &image).unwrap();
        let first = std::fs::metadata(&path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_png(&path, &image).unwrap();
        let second = std::fs::metadata(&path).unwrap();
        assert_eq!(first.len(), second.len());
        assert_eq!(first.modified().unwrap(), second.modified().unwrap());
    }

    #[test]
    fn cover_crop_is_exact() {
        let source = RgbaImage::from_pixel(320, 200, Rgba([255, 0, 0, 255]));
        let out = cover_crop(&source, 1280, 800);
        assert_eq!((out.width(), out.height()), (1280, 800));
    }
}
