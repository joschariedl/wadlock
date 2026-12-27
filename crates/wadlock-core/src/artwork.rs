//! Artwork pipeline.
//!
//! The best artwork for a Doom mod is usually already inside it. WADlock reads
//! TITLEPIC / M_DOOM from the selected IWAD or the last loaded mod, decodes the
//! Doom picture format with the IWAD palette, and renders a clean 8:5 library
//! banner and a square launcher icon. Missing art gets a deterministic,
//! generated fallback instead of a network request.

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use image::{ImageFormat, Rgba, RgbaImage, imageops};
use sha2::{Digest, Sha256};

use crate::model::{BannerChoice, ModKind};
use crate::paths::AppPaths;
use crate::util::{atomic_write, ensure_dir};
use crate::wad::{
    decode_picture, list_wad_lump_names, read_lump_limited, read_pk7_entries_matching,
    read_pk7_entry_matching, read_pk7_palette, read_wad_palette, read_zip_entries_matching,
    read_zip_entry_matching, read_zip_palette,
};

pub const BANNER_W: u32 = 1280;
pub const BANNER_H: u32 = 800;
const ICON_SIZE: u32 = 512;
/// Bump when rendered banner/icon output changes so existing profiles are
/// refreshed once on the next app start.
pub const ARTWORK_VERSION: u32 = 2;
const MAX_BANNER_CHOICES: usize = 24;
const MAX_CHOICES_PER_SOURCE: usize = 12;
const MAX_MOD_BANNER_CHOICES: usize = 18;
const MAX_ART_ENTRY_BYTES: usize = 32 * 1024 * 1024;

// UZDoom brand palette for generated artwork (matches the app accent).
const ACCENT: Rgba<u8> = Rgba([46, 237, 252, 255]);
const HIGHLIGHT: Rgba<u8> = Rgba([168, 248, 255, 255]);

#[derive(Debug, Clone)]
pub struct ArtworkPaths {
    pub banner: PathBuf,
    pub icon: PathBuf,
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

/// Auto artwork for a profile plus all extracted banner choices.
#[derive(Debug, Clone)]
pub struct ProfileArtwork {
    pub banner: PathBuf,
    pub icon: PathBuf,
    pub choices: Vec<BannerChoice>,
    pub selected_banner: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    image: RgbaImage,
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
        image,
    })
}

fn candidates_from_source(source: &ArtSource, palette_path: &Path) -> Vec<CandidateImage> {
    let kind = ModKind::from_path(&source.path);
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
    let mut seen = HashSet::new();
    let mut mod_candidates: Vec<CandidateImage> = Vec::new();
    for source in mods.iter().rev() {
        let palette_path = iwad.map(|w| w.path.as_path()).unwrap_or(&source.path);
        for candidate in candidates_from_source(source, palette_path) {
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
        for candidate in candidates_from_source(iwad, &iwad.path) {
            if mod_candidates.len() + iwad_candidates.len() >= MAX_BANNER_CHOICES {
                break;
            }
            if seen.insert(candidate.id.clone()) {
                iwad_candidates.push(candidate);
            }
        }
    }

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

    let choice_dir = paths.artwork_dir.join(format!("profile-{id}-banners"));
    ensure_dir(&choice_dir)?;
    let mut choices = Vec::new();
    let mut kept_ids = HashSet::new();
    for candidate in mod_candidates.iter().chain(iwad_candidates.iter()) {
        let rendered = render_candidate_banner(candidate);
        let path = choice_dir.join(format!("{}.png", candidate.id));
        write_png(&path, &rendered)?;
        kept_ids.insert(candidate.id.clone());
        choices.push(BannerChoice {
            id: candidate.id.clone(),
            label: candidate.label.clone(),
            asset: candidate.asset.clone(),
            source: candidate.source.clone(),
            path,
        });
    }
    // Remove stale rendered choices from earlier loadouts.
    if let Ok(entries) = fs::read_dir(&choice_dir) {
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
    let icon_image = match icon_candidate {
        Some(candidate) => render_icon(&candidate.image),
        None => placeholder_icon(&seed),
    };
    let icon_path = paths
        .artwork_dir
        .join(format!("profile-{id}-icon-auto.png"));
    write_png(&icon_path, &icon_image)?;

    Ok(ProfileArtwork {
        banner: banner_path,
        icon: icon_path,
        choices,
        selected_banner,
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
    Ok(path)
}

pub fn load_image(path: &Path) -> Result<RgbaImage> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("Cannot read image {}", path.display()))?;
    if meta.len() > 64 * 1024 * 1024 {
        bail!("Image is larger than 64 MB");
    }
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("Cannot open image {}", path.display()))?
        .with_guessed_format()
        .context("Cannot detect image format")?;
    let image = reader
        .decode()
        .with_context(|| format!("Cannot decode image {}", path.display()))?;
    if image.width() > 16_384 || image.height() > 16_384 {
        bail!("Image dimensions are too large");
    }
    Ok(image.to_rgba8())
}

fn write_png(path: &Path, image: &RgbaImage) -> Result<()> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .context("Cannot encode PNG")?;
    // Reordering mods often regenerates identical auto artwork; leave the file
    // untouched so image caches do not unnecessarily invalidate and re-decode.
    if std::fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    atomic_write(path, &bytes)
}

fn extract_titlepic(source: &Path, palette_path: &Path) -> Option<RgbaImage> {
    let kind = ModKind::from_path(source);
    let names = ["TITLEPIC", "TITLE", "INTERPIC"];
    extract_from_source(source, palette_path, kind, &names)
}

fn extract_logo(source: &Path, palette_path: &Path) -> Option<RgbaImage> {
    let kind = ModKind::from_path(source);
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
    match ModKind::from_path(path) {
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

/// Render a clean 8:5 banner from a full-screen source image. The source is
/// centre-cropped only if its aspect differs from 8:5, then scaled to
/// 1280×800; small pixel-art sources use nearest-neighbour upscaling so
/// classic 320×200 title pictures stay crisp edge to edge with no blur halo.
fn render_banner(source: &RgbaImage) -> RgbaImage {
    let sw = source.width().max(1);
    let sh = source.height().max(1);
    let target_ratio = BANNER_W as f32 / BANNER_H as f32;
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
    let scale = BANNER_W as f32 / crop_w as f32;
    let filter = if scale >= 2.0 && sw <= 640 {
        imageops::FilterType::Nearest
    } else {
        imageops::FilterType::Lanczos3
    };
    let rendered = imageops::resize(&cropped, BANNER_W, BANNER_H, filter);
    if has_alpha(source) {
        let mut canvas = RgbaImage::from_pixel(BANNER_W, BANNER_H, Rgba([6, 11, 15, 255]));
        imageops::overlay(&mut canvas, &rendered, 0, 0);
        canvas
    } else {
        rendered
    }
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
        // The 160×100 (8:5) solid TITLEPIC renders clean edge to edge with no
        // blurred background halo.
        let title_img = image::open(&art.choices[0].path).unwrap().to_rgba8();
        assert_eq!(title_img.get_pixel(0, 0).0, [180, 40, 40, 255]);
        assert_eq!(
            title_img.get_pixel(BANNER_W - 1, BANNER_H - 1).0,
            [180, 40, 40, 255]
        );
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
