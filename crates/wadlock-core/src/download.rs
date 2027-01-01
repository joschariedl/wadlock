//! Network catalogues and verified downloads.
//!
//! Downloaded archives are never executed or extracted wholesale. UZDoom
//! AppImages are checked against the SHA-256 digest published by the GitHub
//! release API before being moved into the engine folder. Freedoom zips are
//! read entry-by-entry and only the requested IWAD is written, after its
//! SHA-256 matches the hash published by the Freedoom project.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::AppPaths;
use crate::util::{atomic_write, ensure_dir};

pub const GITHUB_LATEST_URL: &str = "https://api.github.com/repos/UZDoom/UZDoom/releases/latest";
pub const FREEDOOM_CATALOG_URL: &str = "https://freedoom.github.io/download.json";
const USER_AGENT: &str = concat!(
    "WADlock/",
    env!("CARGO_PKG_VERSION"),
    " (native Doom launcher)"
);
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_IWAD_BYTES: u64 = 256 * 1024 * 1024;
const MAX_APPIMAGE_BYTES: u64 = 512 * 1024 * 1024;

const FREEDOOM_ZIP_0_13: &str =
    "https://github.com/freedoom/freedoom/releases/download/v0.13.0/freedoom-0.13.0.zip";
const FREEDM_ZIP_0_13: &str =
    "https://github.com/freedoom/freedoom/releases/download/v0.13.0/freedm-0.13.0.zip";

/// User-Agent and timeouts shared by every request.
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .timeout_connect(Some(Duration::from_secs(20)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

pub(crate) fn fetch_text(url: &str, accept: Option<&str>) -> Result<String> {
    // Metadata requests must fail fast; only file downloads get the long timeout.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .timeout_connect(Some(Duration::from_secs(12)))
        .user_agent(USER_AGENT)
        .build()
        .into();
    let mut request = agent.get(url);
    if let Some(accept) = accept {
        request = request.header("Accept", accept);
    }
    // Only use a token for the GitHub API; never send it anywhere else.
    if url.starts_with("https://api.github.com/")
        && let Ok(token) = std::env::var("GITHUB_TOKEN")
        && !token.trim().is_empty()
    {
        request = request.header("Authorization", &format!("Bearer {}", token.trim()));
    }
    let mut response = request
        .call()
        .map_err(|err| describe_http_error(url, err))
        .with_context(|| format!("Request failed: {url}"))?;
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BYTES as u64)
        .read_to_string()
        .with_context(|| format!("Response from {url} was unreadable or too large"))?;
    Ok(body)
}

fn describe_http_error(url: &str, err: ureq::Error) -> anyhow::Error {
    match &err {
        ureq::Error::StatusCode(code) => {
            let hint = if *code == 403 || *code == 429 {
                " (GitHub API rate limit? Set GITHUB_TOKEN or try again later)"
            } else {
                ""
            };
            anyhow!("Server answered HTTP {code} for {url}{hint}")
        }
        ureq::Error::Timeout(_) => anyhow!("The request timed out: {url}"),
        _ => anyhow!("{err}"),
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UzdoomRelease {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// GitHub publishes `sha256:<hex>` here for release assets.
    #[serde(default)]
    pub digest: Option<String>,
}

impl ReleaseAsset {
    pub fn sha256(&self) -> Option<String> {
        let digest = self.digest.as_deref()?.trim();
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(hex.to_ascii_lowercase())
        } else {
            None
        }
    }
}

impl UzdoomRelease {
    pub fn version(&self) -> String {
        self.tag_name
            .trim()
            .trim_start_matches('v')
            .trim_start_matches('V')
            .to_string()
    }

    pub fn notes_excerpt(&self) -> String {
        self.body
            .as_deref()
            .unwrap_or("")
            .lines()
            .take(18)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Fetch the latest UZDoom release metadata from GitHub.
pub fn fetch_latest_uzdoom() -> Result<UzdoomRelease> {
    let text = fetch_text(GITHUB_LATEST_URL, Some("application/vnd.github+json"))
        .context("Couldn't check GitHub for the latest UZDoom release")?;
    let release: UzdoomRelease =
        serde_json::from_str(&text).context("GitHub returned an unexpected release description")?;
    if release.tag_name.trim().is_empty() || release.assets.is_empty() {
        bail!("The latest UZDoom release has no downloadable assets.");
    }
    Ok(release)
}

fn pick_asset<'a>(
    release: &'a UzdoomRelease,
    name: &str,
    fallback: impl Fn(&ReleaseAsset) -> bool,
) -> Option<&'a ReleaseAsset> {
    release
        .assets
        .iter()
        .find(|a| a.name == name)
        .or_else(|| release.assets.iter().find(|a| fallback(a)))
}

pub fn linux_appimage_asset(release: &UzdoomRelease) -> Option<&ReleaseAsset> {
    pick_asset(release, "Linux-UZDoom-Release-x86_64.AppImage", |a| {
        let lower = a.name.to_ascii_lowercase();
        lower.contains("linux") && lower.ends_with(".appimage")
    })
}

pub fn windows_zip_asset(release: &UzdoomRelease) -> Option<&ReleaseAsset> {
    pick_asset(release, "Windows-UZDoom-Release-x86_64.zip", |a| {
        let lower = a.name.to_ascii_lowercase();
        lower.contains("windows") && lower.ends_with(".zip") && !lower.contains("pdb")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreedoomWad {
    /// Name inside the zip and on disk, e.g. `freedoom1.wad`.
    pub filename: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

impl FreedoomWad {
    pub fn size_hint(&self) -> &'static str {
        match self.filename.as_str() {
            "freedoom1.wad" => "~29 MB",
            "freedoom2.wad" => "~30 MB",
            "freedm.wad" => "~29 MB",
            _ => "",
        }
    }

    pub fn game(&self) -> &'static str {
        match self.filename.as_str() {
            "freedoom1.wad" => "Doom 1 / Ultimate Doom compatible",
            "freedoom2.wad" => "Doom II compatible",
            "freedm.wad" => "Doom II compatible · deathmatch",
            _ => "Doom compatible",
        }
    }
}

/// Bundled catalogue of the current known-good Freedoom release. Used for the
/// first paint and as an offline fallback when the live catalogue is down.
pub fn bundled_freedoom_catalog() -> Vec<FreedoomWad> {
    vec![
        FreedoomWad {
            filename: "freedoom2.wad".into(),
            name: "Freedoom: Phase 2".into(),
            description: "Free Doom II-compatible IWAD with two full episodes plus deathmatch maps. The usual pick for most mods.".into(),
            version: "0.13.0".into(),
            url: FREEDOOM_ZIP_0_13.into(),
            sha256: "a8772e088847032510d97ba2312406a6998f21cbab44d4ff10696faa9c0ecd4b".into(),
        },
        FreedoomWad {
            filename: "freedoom1.wad".into(),
            name: "Freedoom: Phase 1".into(),
            description: "Free Doom 1 / Ultimate Doom-compatible IWAD (four episodes). Use it for episode-style mods and Doom 1 content.".into(),
            version: "0.13.0".into(),
            url: FREEDOOM_ZIP_0_13.into(),
            sha256: "7323bcc168c5a45ff10749b339960e98314740a734c30d4b9f3337001f9e703d".into(),
        },
        FreedoomWad {
            filename: "freedm.wad".into(),
            name: "FreeDM".into(),
            description: "Free Doom II-compatible deathmatch IWAD: no monsters, pure arena maps for multiplayer and bot matches.".into(),
            version: "0.13.0".into(),
            url: FREEDM_ZIP_0_13.into(),
            sha256: "d9adc4d792627e7fc47b09067b15486da724010c71dd12831e1cf8e0755b68ad".into(),
        },
    ]
}

#[derive(Debug, Deserialize)]
struct FreedoomCatalogEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    sha256: String,
}

/// Fetch the live Freedoom catalogue (`download.json`) published by the
/// Freedoom project. Entries without a SHA-256 are skipped.
pub fn fetch_freedoom_catalog() -> Result<Vec<FreedoomWad>> {
    let text = fetch_text(FREEDOOM_CATALOG_URL, None)
        .context("Couldn't refresh the Freedoom catalogue")?;
    let raw: BTreeMap<String, FreedoomCatalogEntry> =
        serde_json::from_str(&text).context("The Freedoom catalogue was malformed")?;
    let mut out = Vec::new();
    for (filename, entry) in raw {
        let filename = filename.to_ascii_lowercase();
        if !filename.ends_with(".wad")
            || !filename
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        {
            continue;
        }
        let sha256 = entry.sha256.trim().to_ascii_lowercase();
        let url = entry.url.trim().to_string();
        if sha256.len() != 64
            || !sha256.chars().all(|c| c.is_ascii_hexdigit())
            || !(url.starts_with("https://github.com/freedoom/")
                || url.starts_with("https://freedoom.github.io/"))
            || entry.version.trim().is_empty()
        {
            continue;
        }
        // The catalog URL points at the zip containing the WAD.
        out.push(FreedoomWad {
            filename,
            name: if entry.name.trim().is_empty() {
                "Freedoom".into()
            } else {
                entry.name.trim().to_string()
            },
            description: entry.description.trim().to_string(),
            version: entry.version.trim().to_string(),
            url,
            sha256,
        });
    }
    // Show Doom 2 first, then Doom 1, then the rest.
    out.sort_by_key(|w| match w.filename.as_str() {
        "freedoom2.wad" => 0,
        "freedoom1.wad" => 1,
        "freedm.wad" => 2,
        _ => 3,
    });
    if out.is_empty() {
        bail!("The Freedoom catalogue contained no usable IWADs.");
    }
    Ok(out)
}

fn progress_total(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Download `url` into `part`, hashing as it goes. Returns the SHA-256 and
/// size. The caller decides where the verified file goes.
fn stream_download(
    url: &str,
    part: &Path,
    max_bytes: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<(String, u64)> {
    ensure_dir(part.parent().context("Download path has no parent")?)?;
    let mut response = agent()
        .get(url)
        .call()
        .map_err(|err| describe_http_error(url, err))
        .with_context(|| format!("Couldn't start downloading {url}"))?;
    let total = progress_total(&response).filter(|t| *t > 0 && *t <= max_bytes);

    let _ = fs::remove_file(part);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part)
        .with_context(|| format!("Couldn't create download file {}", part.display()))?;

    let result = (|| -> Result<(String, u64)> {
        let mut reader = response.body_mut().as_reader();
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 128 * 1024];
        let mut done: u64 = 0;
        progress(0, total);
        loop {
            if cancel() {
                bail!("Download cancelled.");
            }
            let n = reader
                .read(&mut buf)
                .with_context(|| format!("Download interrupted while receiving {url}"))?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > max_bytes {
                bail!(
                    "Download exceeded the expected size limit ({} bytes).",
                    max_bytes
                );
            }
            if let Some(total) = total
                && done > total
            {
                bail!("Server sent more data than it announced.");
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .with_context(|| format!("Couldn't write download to {}", part.display()))?;
            progress(done, total);
        }
        file.sync_all().ok();
        if let Some(total) = total
            && done != total
        {
            bail!("Download was incomplete ({done} of {total} bytes).");
        }
        if done == 0 {
            bail!("The server returned an empty file.");
        }
        Ok((hex::encode(hasher.finalize()), done))
    })();

    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(part);
    }
    result
}

pub(crate) fn download_verified(
    url: &str,
    expected_sha256: &str,
    part: &Path,
    max_bytes: u64,
    what: &str,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<u64> {
    let (sha256, size) = stream_download(url, part, max_bytes, progress, cancel)?;
    if let Err(err) = verify_sha256(&sha256, expected_sha256, what) {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    Ok(size)
}

fn verify_sha256(actual: &str, expected: &str, what: &str) -> Result<()> {
    if actual.eq_ignore_ascii_case(expected.trim()) {
        return Ok(());
    }
    bail!(
        "Checksum mismatch for {what}. Expected {expected}, got {actual}. The download was discarded."
    );
}

fn finalize_verified(part: &Path, dest: &Path) -> Result<()> {
    ensure_dir(dest.parent().context("Destination has no parent")?)?;
    #[cfg(windows)]
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(part, dest)
        .with_context(|| format!("Couldn't move verified download into {}", dest.display()))?;
    Ok(())
}

pub(crate) fn set_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Couldn't mark {} executable", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Download and verify the UZDoom AppImage for a release. Returns the path of
/// the executable AppImage inside WADlock's engine folder.
pub fn install_uzdoom_appimage(
    paths: &AppPaths,
    release: &UzdoomRelease,
    asset: &ReleaseAsset,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    let expected = asset.sha256().context(
        "GitHub didn't publish a SHA-256 digest for this AppImage, so WADlock will not run it.",
    )?;
    let version = release.version();
    if version.is_empty() {
        bail!("Release has no version tag.");
    }
    if !asset
        .browser_download_url
        .starts_with("https://github.com/UZDoom/")
    {
        bail!(
            "Unexpected download host for UZDoom: {}",
            asset.browser_download_url
        );
    }
    let limit = if asset.size > 0 {
        asset.size + 1024 * 1024
    } else {
        MAX_APPIMAGE_BYTES
    };
    let part = paths
        .downloads_dir
        .join(format!("UZDoom-{version}.AppImage.part"));
    let (sha256, _size) = stream_download(
        &asset.browser_download_url,
        &part,
        limit.min(MAX_APPIMAGE_BYTES),
        progress,
        cancel,
    )?;
    if let Err(err) = verify_sha256(&sha256, &expected, "the UZDoom AppImage") {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    let dest = paths
        .engines_dir
        .join(format!("UZDoom-{version}-x86_64.AppImage"));
    finalize_verified(&part, &dest)?;
    set_executable(&dest)?;
    Ok(dest)
}

/// Remove an AppImage WADlock downloaded into its own engines folder.
/// Refuses directories, symlinks, files outside `paths.engines_dir`, and names
/// that do not follow WADlock's `UZDoom-*.AppImage` pattern. Profiles, saves,
/// configs and unrelated files are never touched.
pub fn uninstall_uzdoom_appimage(paths: &AppPaths, path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("Couldn't access {}", path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "Refusing to uninstall {}: not a regular file.",
            path.display()
        );
    }
    let engines = fs::canonicalize(&paths.engines_dir)
        .with_context(|| format!("Couldn't access {}", paths.engines_dir.display()))?;
    let canonical =
        fs::canonicalize(path).with_context(|| format!("Couldn't access {}", path.display()))?;
    if canonical.parent() != Some(engines.as_path()) {
        bail!("Refusing to delete a file outside WADlock's engines folder.");
    }
    let name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !name.starts_with("UZDoom-") || !name.ends_with(".AppImage") {
        bail!(
            "Refusing to delete {} because it isn't a WADlock-managed UZDoom AppImage.",
            canonical.display()
        );
    }
    fs::remove_file(&canonical)
        .with_context(|| format!("Couldn't delete {}", canonical.display()))?;
    Ok(())
}

/// Maximum compressed download size for the official Windows build.
const MAX_WINDOWS_ZIP_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum total bytes a Windows engine archive may expand to.
const MAX_WINDOWS_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum size of a single extracted file.
const MAX_WINDOWS_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of entries accepted in the Windows engine archive.
const MAX_WINDOWS_ZIP_ENTRIES: usize = 4096;

fn valid_windows_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn is_safe_windows_component(part: &str) -> bool {
    if part.is_empty()
        || part == "."
        || part == ".."
        || part.ends_with('.')
        || part.ends_with(' ')
        || part.chars().any(|c| {
            matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') || c.is_control()
        })
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate and normalise a ZIP entry name for extraction on Windows (and
/// identically in tests on other platforms). Returns the relative path and
/// whether the entry is a directory. Rejects drive/UNC paths, traversal,
/// absolute paths, colons, Windows-reserved device names and trailing
/// dots/spaces.
pub(crate) fn safe_windows_archive_path(name: &str) -> Option<(PathBuf, bool)> {
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.chars().any(|c| c.is_control() || c == '\0')
    {
        return None;
    }
    let normalized = name.replace('\\', "/");
    let is_dir = normalized.ends_with('/');
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in trimmed.split('/') {
        if !is_safe_windows_component(part) {
            return None;
        }
        out.push(part);
    }
    Some((out, is_dir))
}

fn extract_windows_engine_zip(paths: &AppPaths, zip_path: &Path, version: &str) -> Result<PathBuf> {
    if !valid_windows_version(version) {
        bail!("UZDoom release version isn't safe for an engine folder name.");
    }
    ensure_dir(&paths.engines_dir)?;
    let staging = paths.engines_dir.join(format!(
        ".UZDoom-{version}-windows-x86_64.part-{}-{}",
        std::process::id(),
        crate::util::now_unix_nanos()
    ));
    fs::create_dir(&staging)
        .with_context(|| format!("Couldn't create staging folder {}", staging.display()))?;

    struct PlannedEntry {
        index: usize,
        relative: PathBuf,
        is_dir: bool,
    }

    let prepared = (|| -> Result<(PathBuf, PathBuf)> {
        let file = File::open(zip_path)
            .with_context(|| format!("Couldn't open {}", zip_path.display()))?;
        let mut archive = zip::ZipArchive::new(file).with_context(|| {
            format!(
                "The downloaded UZDoom archive isn't a readable zip: {}",
                zip_path.display()
            )
        })?;
        if archive.len() > MAX_WINDOWS_ZIP_ENTRIES {
            bail!(
                "The UZDoom archive contains too many entries ({}).",
                archive.len()
            );
        }

        // First pass: validate every entry and locate uzdoom.exe before
        // writing anything to disk.
        let mut plan: Vec<PlannedEntry> = Vec::with_capacity(archive.len());
        let mut seen_files: BTreeSet<String> = BTreeSet::new();
        let mut declared_total = 0u64;
        let mut exe_entry: Option<PathBuf> = None;
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .with_context(|| format!("Couldn't read an entry in {}", zip_path.display()))?;
            if entry.encrypted() {
                bail!("The UZDoom archive is encrypted and cannot be extracted.");
            }
            let name = entry
                .name()
                .context("UZDoom archive entry name isn't valid UTF-8")?;
            let Some((relative, is_dir)) = safe_windows_archive_path(&name) else {
                bail!("The UZDoom archive contains an unsafe entry path: {name}");
            };
            let is_dir = is_dir || entry.is_dir();
            if entry.is_symlink() {
                bail!("The UZDoom archive contains a symbolic link entry: {name}");
            }
            if is_dir {
                if entry.size() != 0 {
                    bail!("Invalid directory entry in the UZDoom archive: {name}");
                }
            } else {
                if entry.size() > MAX_WINDOWS_ENTRY_BYTES {
                    bail!("An entry in the UZDoom archive is too large: {name}");
                }
                declared_total = declared_total.saturating_add(entry.size());
                if declared_total > MAX_WINDOWS_EXTRACTED_BYTES {
                    bail!("The UZDoom archive expands beyond the extraction size limit.");
                }
                let key = relative.to_string_lossy().to_ascii_lowercase();
                if !seen_files.insert(key) {
                    bail!("The UZDoom archive contains duplicate entry paths: {name}");
                }
                if relative
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("uzdoom.exe"))
                    && exe_entry.as_ref().is_none_or(|best| {
                        best.components().count() > relative.components().count()
                    })
                {
                    exe_entry = Some(relative.clone());
                }
            }
            plan.push(PlannedEntry {
                index,
                relative,
                is_dir,
            });
        }
        let relative_exe =
            exe_entry.context("The UZDoom Windows archive didn't contain uzdoom.exe.")?;

        // Second pass: extract with a hard total-size budget.
        let mut total_written = 0u64;
        for item in &plan {
            let mut entry = archive
                .by_index(item.index)
                .with_context(|| format!("Couldn't read an entry in {}", zip_path.display()))?;
            let dest = staging.join(&item.relative);
            if item.is_dir {
                fs::create_dir_all(&dest).with_context(|| {
                    format!(
                        "Couldn't create folder in the UZDoom archive: {}",
                        item.relative.display()
                    )
                })?;
                continue;
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).with_context(|| {
                    format!(
                        "Couldn't create folder in the UZDoom archive: {}",
                        parent.display()
                    )
                })?;
            }
            let mut out = File::create(&dest).with_context(|| {
                format!(
                    "Couldn't write extracted UZDoom file {}",
                    item.relative.display()
                )
            })?;
            let remaining = MAX_WINDOWS_EXTRACTED_BYTES.saturating_sub(total_written);
            let copied = std::io::copy(&mut (&mut entry).take(remaining + 1), &mut out)
                .with_context(|| {
                    format!("Couldn't extract UZDoom file {}", item.relative.display())
                })?;
            total_written = total_written.saturating_add(copied);
            if total_written > MAX_WINDOWS_EXTRACTED_BYTES {
                bail!("The UZDoom archive expanded beyond the extraction size limit.");
            }
        }
        if !staging.join(&relative_exe).is_file() {
            bail!("The UZDoom Windows archive didn't yield uzdoom.exe.");
        }
        Ok((staging.join(&relative_exe), relative_exe))
    })();

    let (_staged_exe, relative_exe) = match prepared {
        Ok(value) => value,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let dest = paths
        .engines_dir
        .join(format!("UZDoom-{version}-windows-x86_64"));
    if dest.exists()
        && let Err(err) = fs::remove_dir_all(&dest)
    {
        let _ = fs::remove_dir_all(&staging);
        return Err(err).with_context(|| {
            format!(
                "Couldn't replace the old UZDoom Windows build at {}",
                dest.display()
            )
        });
    }
    if let Err(err) = fs::rename(&staging, &dest) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err).with_context(|| {
            format!(
                "Couldn't move the extracted UZDoom build into {}",
                dest.display()
            )
        });
    }
    Ok(dest.join(relative_exe))
}

/// Download, verify and safely extract the official UZDoom Windows x86_64 zip
/// into WADlock's engines folder. Returns the path to the extracted
/// `uzdoom.exe` executable.
pub fn install_uzdoom_windows_zip(
    paths: &AppPaths,
    release: &UzdoomRelease,
    asset: &ReleaseAsset,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    let expected = asset.sha256().context(
        "GitHub didn't publish a SHA-256 digest for this Windows build, so WADlock will not extract or run it.",
    )?;
    let version = release.version();
    if version.is_empty() {
        bail!("Release has no version tag.");
    }
    if !valid_windows_version(&version) {
        bail!("UZDoom release version isn't safe for an engine folder name.");
    }
    if !asset
        .browser_download_url
        .starts_with("https://github.com/UZDoom/")
    {
        bail!(
            "Unexpected download host for UZDoom: {}",
            asset.browser_download_url
        );
    }
    let limit = if asset.size > 0 {
        asset.size + 1024 * 1024
    } else {
        MAX_WINDOWS_ZIP_BYTES
    };
    let part = paths
        .downloads_dir
        .join(format!("UZDoom-{version}-windows-x86_64.zip.part"));
    let (sha256, _size) = stream_download(
        &asset.browser_download_url,
        &part,
        limit.min(MAX_WINDOWS_ZIP_BYTES),
        progress,
        cancel,
    )?;
    if let Err(err) = verify_sha256(&sha256, &expected, "the UZDoom Windows build") {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    let result = extract_windows_engine_zip(paths, &part, &version);
    let _ = fs::remove_file(&part);
    result
}

/// Remove a WADlock-managed official Windows UZDoom build. Refuses anything
/// outside `paths.engines_dir`, folders not named like WADlock's extracted
/// builds and non-regular executables; profiles, saves, settings and other
/// files are never touched.
pub fn uninstall_uzdoom_windows(paths: &AppPaths, exe_path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(exe_path)
        .with_context(|| format!("Couldn't access {}", exe_path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "Refusing to uninstall {}: not a regular file.",
            exe_path.display()
        );
    }
    let engines = fs::canonicalize(&paths.engines_dir)
        .with_context(|| format!("Couldn't access {}", paths.engines_dir.display()))?;
    let exe = fs::canonicalize(exe_path)
        .with_context(|| format!("Couldn't access {}", exe_path.display()))?;
    let mut current = exe.parent();
    let mut install_dir: Option<PathBuf> = None;
    while let Some(dir) = current {
        if dir.parent() == Some(engines.as_path()) {
            install_dir = Some(dir.to_path_buf());
            break;
        }
        if dir == engines.as_path() {
            break;
        }
        current = dir.parent();
    }
    let Some(install_dir) = install_dir else {
        bail!(
            "Refusing to delete a UZDoom Windows build outside WADlock's engines folder: {}",
            exe_path.display()
        );
    };
    let dir_meta = fs::symlink_metadata(&install_dir)
        .with_context(|| format!("Couldn't access {}", install_dir.display()))?;
    if !dir_meta.file_type().is_dir() || dir_meta.file_type().is_symlink() {
        bail!(
            "Refusing to delete {} because it isn't a regular managed build folder.",
            install_dir.display()
        );
    }
    let name = install_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !name.starts_with("UZDoom-") || !name.ends_with("-windows-x86_64") {
        bail!(
            "Refusing to delete {} because it isn't a WADlock-managed UZDoom Windows build.",
            install_dir.display()
        );
    }
    fs::remove_dir_all(&install_dir)
        .with_context(|| format!("Couldn't delete {}", install_dir.display()))?;
    Ok(())
}

/// Download Freedoom, extract only the requested IWAD from the zip, verify the
/// IWAD's SHA-256, and store it in WADlock's WAD folder.
pub fn install_freedoom(
    paths: &AppPaths,
    wad: &FreedoomWad,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    if !wad.filename.ends_with(".wad")
        || !wad
            .filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
    {
        bail!("Unsafe Freedoom file name.");
    }
    if wad.sha256.len() != 64 || !wad.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("Freedoom entry has no valid SHA-256.");
    }
    if !(wad.url.starts_with("https://github.com/freedoom/")
        || wad.url.starts_with("https://freedoom.github.io/"))
    {
        bail!("Unexpected Freedoom download host.");
    }

    let part = paths
        .downloads_dir
        .join(format!("{}.zip.part", wad.filename));
    let (zip_sha, _) = stream_download(&wad.url, &part, MAX_IWAD_BYTES, progress, cancel)?;
    let _ = zip_sha;

    // Extract the single entry we need. Offsets are managed by the zip crate;
    // we never write entry names to the filesystem.
    let extract = (|| -> Result<PathBuf> {
        let file =
            File::open(&part).with_context(|| format!("Couldn't open {}", part.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| format!("Downloaded archive isn't a readable zip: {}", wad.url))?;
        let mut found = None;
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let entry_name = entry.name()?.replace('\\', "/");
            let base = entry_name.rsplit('/').next().unwrap_or(&entry_name);
            if base.eq_ignore_ascii_case(&wad.filename) {
                found = Some(i);
                break;
            }
        }
        let index = found.with_context(|| {
            format!(
                "The Freedoom archive didn't contain {}. The catalogue may be out of date.",
                wad.filename
            )
        })?;
        let entry = archive.by_index(index)?;
        if entry.size() > MAX_IWAD_BYTES {
            bail!("{} inside the archive is implausibly large.", wad.filename);
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry
            .take(MAX_IWAD_BYTES + 1)
            .read_to_end(&mut data)
            .context("Couldn't read the IWAD from the Freedoom archive")?;
        if data.len() as u64 > MAX_IWAD_BYTES {
            bail!("IWAD inside the archive exceeded the size limit.");
        }
        // Check the WAD signature before claiming success.
        if data.len() < 12 || (&data[0..4] != b"IWAD" && &data[0..4] != b"PWAD") {
            bail!("The extracted file isn't a WAD.");
        }
        let actual = hex::encode(Sha256::digest(&data));
        verify_sha256(&actual, &wad.sha256, &wad.filename)?;
        let dest = paths.wads_dir.join(&wad.filename);
        atomic_write(&dest, &data)?;
        Ok(dest)
    })();

    let _ = fs::remove_file(&part);
    extract
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_parsing() {
        let asset = ReleaseAsset {
            name: "x".into(),
            browser_download_url: "https://github.com/UZDoom/UZDoom/releases/download/v/1".into(),
            size: 1,
            digest: Some("sha256:ABCDEF".into()),
        };
        assert_eq!(asset.sha256(), None);
        let good = ReleaseAsset {
            digest: Some(format!("sha256:{}", "A".repeat(64))),
            ..asset
        };
        assert_eq!(good.sha256(), Some("a".repeat(64)));
        assert_eq!(good.sha256().unwrap().len(), 64);
    }

    #[test]
    fn bundled_catalog_hashes_are_well_formed() {
        let catalog = bundled_freedoom_catalog();
        assert_eq!(catalog.len(), 3);
        for wad in &catalog {
            assert_eq!(wad.sha256.len(), 64);
            assert!(wad.filename.ends_with(".wad"));
        }
    }

    #[test]
    fn asset_pickers() {
        let release = UzdoomRelease {
            tag_name: "v5.0.4".into(),
            html_url: "https://github.com/UZDoom/UZDoom/releases/tag/5.0.4".into(),
            name: None,
            body: None,
            published_at: None,
            assets: vec![
                ReleaseAsset {
                    name: "Windows-UZDoom-Release-x86_64.zip".into(),
                    browser_download_url: "https://github.com/UZDoom/UZDoom/releases/download/5.0.4/Windows-UZDoom-Release-x86_64.zip".into(),
                    size: 1,
                    digest: None,
                },
                ReleaseAsset {
                    name: "Linux-UZDoom-Release-x86_64.AppImage".into(),
                    browser_download_url: "https://github.com/UZDoom/UZDoom/releases/download/5.0.4/Linux-UZDoom-Release-x86_64.AppImage".into(),
                    size: 1,
                    digest: None,
                },
            ],
        };
        assert_eq!(release.version(), "5.0.4");
        assert_eq!(
            linux_appimage_asset(&release).unwrap().name,
            "Linux-UZDoom-Release-x86_64.AppImage"
        );
        assert_eq!(
            windows_zip_asset(&release).unwrap().name,
            "Windows-UZDoom-Release-x86_64.zip"
        );
    }

    #[test]
    fn checksum_mismatch_is_explained() {
        let err = verify_sha256("aa", "bb", "thing").unwrap_err().to_string();
        assert!(err.contains("Checksum mismatch"));
        assert!(err.contains("discarded"));
    }

    #[test]
    fn appimage_uninstall_only_removes_managed_engines_folder_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let appimage = paths.engines_dir.join("UZDoom-5.0.4-x86_64.AppImage");
        fs::write(&appimage, b"appimage bytes").unwrap();
        uninstall_uzdoom_appimage(&paths, &appimage).unwrap();
        assert!(!appimage.exists());

        // Outside files, wrong names, directories and symlinks are refused
        // and stay on disk.
        let outside = dir.path().join("UZDoom-9.9-x86_64.AppImage");
        fs::write(&outside, b"outside bytes").unwrap();
        assert!(uninstall_uzdoom_appimage(&paths, &outside).is_err());
        assert!(outside.is_file());

        let wrong = paths.engines_dir.join("notes.txt");
        fs::write(&wrong, b"keep").unwrap();
        assert!(uninstall_uzdoom_appimage(&paths, &wrong).is_err());
        assert!(wrong.is_file());

        let folder = paths.engines_dir.join("UZDoom-dir-x86_64.AppImage");
        fs::create_dir(&folder).unwrap();
        assert!(uninstall_uzdoom_appimage(&paths, &folder).is_err());
        assert!(folder.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = paths.engines_dir.join("UZDoom-link-x86_64.AppImage");
            symlink(&outside, &link).unwrap();
            assert!(uninstall_uzdoom_appimage(&paths, &link).is_err());
            assert!(outside.is_file());
            let _ = fs::remove_file(&link);
        }
    }
    fn write_engine_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, data) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn extracts_windows_engine_zip_and_uninstall_only_removes_managed_builds() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();
        let zip_path = dir.path().join("UZDoom-5.0.4-windows-x86_64.zip");
        write_engine_test_zip(
            &zip_path,
            &[
                ("uzdoom.exe", b"fake exe"),
                ("uzdoom.pk3", b"pk3 data"),
                ("docs/readme.txt", b"readme"),
                ("dlls/", b""),
            ],
        );
        let exe = extract_windows_engine_zip(&paths, &zip_path, "5.0.4").unwrap();
        let install_dir = paths.engines_dir.join("UZDoom-5.0.4-windows-x86_64");
        assert_eq!(exe, install_dir.join("uzdoom.exe"));
        assert_eq!(fs::read(&exe).unwrap(), b"fake exe");
        assert_eq!(
            fs::read(install_dir.join("uzdoom.pk3")).unwrap(),
            b"pk3 data"
        );
        assert_eq!(
            fs::read(install_dir.join("docs/readme.txt")).unwrap(),
            b"readme"
        );
        assert!(install_dir.join("dlls").is_dir());
        // No staging directory is left behind.
        let leftovers: Vec<_> = fs::read_dir(&paths.engines_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // Reinstall replaces the managed folder.
        fs::write(&exe, b"changed").unwrap();
        let exe = extract_windows_engine_zip(&paths, &zip_path, "5.0.4").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"fake exe");

        // Uninstall refuses files/folders outside WADlock's managed layout.
        let outside = dir
            .path()
            .join("UZDoom-5.0.4-windows-x86_64")
            .join("uzdoom.exe");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, b"outside").unwrap();
        assert!(uninstall_uzdoom_windows(&paths, &outside).is_err());
        assert!(outside.is_file());

        let foreign = paths.engines_dir.join("OtherApp").join("uzdoom.exe");
        fs::create_dir_all(foreign.parent().unwrap()).unwrap();
        fs::write(&foreign, b"foreign").unwrap();
        assert!(uninstall_uzdoom_windows(&paths, &foreign).is_err());
        assert!(foreign.is_file());

        uninstall_uzdoom_windows(&paths, &exe).unwrap();
        assert!(!install_dir.exists());
        assert!(foreign.is_file());
    }

    #[test]
    fn windows_engine_zip_rejects_unsafe_entries() {
        let cases: &[&str] = &[
            "../escape.exe",
            "..\\escape.exe",
            "/abs.exe",
            "C:\\evil.exe",
            "C:/evil.exe",
            "nested/../../escape.exe",
            "nested/./file.exe",
            "COM1/evil.exe",
            "file.exe.",
            "con.txt",
        ];
        for bad in cases {
            let dir = tempfile::tempdir().unwrap();
            let paths = AppPaths::with_root(dir.path());
            paths.ensure().unwrap();
            let zip_path = dir.path().join("bad.zip");
            write_engine_test_zip(&zip_path, &[("uzdoom.exe", b"exe"), (*bad, b"bad")]);
            let err = extract_windows_engine_zip(&paths, &zip_path, "5.0.4").unwrap_err();
            assert!(
                err.to_string().contains("unsafe entry path"),
                "{bad}: {err}"
            );
            assert!(!dir.path().join("escape.exe").exists());
            assert_eq!(fs::read_dir(&paths.engines_dir).unwrap().count(), 0);
        }
    }

    #[test]
    fn windows_engine_zip_rejects_symlinks_missing_exe_duplicates_and_unsafe_version() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(dir.path());
        paths.ensure().unwrap();

        let missing = dir.path().join("missing-exe.zip");
        write_engine_test_zip(&missing, &[("readme.txt", b"hi")]);
        let err = extract_windows_engine_zip(&paths, &missing, "5.0.4").unwrap_err();
        assert!(
            err.to_string().contains("didn't contain uzdoom.exe"),
            "{err}"
        );

        let link_zip = dir.path().join("symlink.zip");
        {
            let file = File::create(&link_zip).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .add_symlink(
                    "uzdoom.exe",
                    "target.exe",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer
                .start_file("target.exe", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"real exe").unwrap();
            writer.finish().unwrap();
        }
        let err = extract_windows_engine_zip(&paths, &link_zip, "5.0.4").unwrap_err();
        assert!(err.to_string().contains("symbolic link"), "{err}");

        let dup_zip = dir.path().join("duplicate.zip");
        write_engine_test_zip(&dup_zip, &[("uzdoom.exe", b"a"), ("UZDOOM.EXE", b"b")]);
        let err = extract_windows_engine_zip(&paths, &dup_zip, "5.0.4").unwrap_err();
        assert!(err.to_string().contains("duplicate entry paths"), "{err}");

        let zip_path = dir.path().join("ok.zip");
        write_engine_test_zip(&zip_path, &[("uzdoom.exe", b"exe")]);
        let err = extract_windows_engine_zip(&paths, &zip_path, "../escaped").unwrap_err();
        assert!(
            err.to_string().contains("safe for an engine folder name"),
            "{err}"
        );
        assert_eq!(fs::read_dir(&paths.engines_dir).unwrap().count(), 0);
    }
}
