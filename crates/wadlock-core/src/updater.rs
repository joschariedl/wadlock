//! Safe in-app WADlock updates.
//!
//! Update packages are downloaded from the exact GitHub release asset URL,
//! verified against GitHub's published SHA-256 digest, and only then applied:
//!
//! - **Linux AppImage:** atomically replaces the single AppImage file after
//!   checking it is a regular file containing an ELF executable.
//! - **Linux tarball install:** extracts only the whitelisted package files
//!   from the verified archive, checks the new `wadlock` binary, and atomically
//!   replaces the installed binary.
//! - **Windows zip install:** extracts only whitelisted package files into a
//!   staging folder, then a copied helper waits for WADlock to exit, safely
//!   swaps the installed files, updates the install manifest and relaunches.
//! - **Windows MSI install:** verifies the MSI, then a copied helper waits for
//!   WADlock to exit, runs `msiexec /i` on the verified file and relaunches the
//!   installed `wadlock.exe`.
//!
//! Library data (profiles, saves, artwork, configs, mods, IWADs and engines)
//! is never touched by any update path.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

use crate::download::{self, ReleaseAsset};
use crate::model::WadlockUpdateInfo;
use crate::paths::AppPaths;
use crate::updates::{self, UpdatePackage};
use crate::util;

pub const INSTALL_MANIFEST_NAME: &str = "wadlock-install.json";
pub const INSTALL_KIND_LINUX_TARBALL: &str = "linux_tarball";
pub const INSTALL_KIND_LINUX_SOURCE: &str = "linux_source";
pub const INSTALL_KIND_WINDOWS_ZIP: &str = "windows_zip";
pub const INSTALL_KIND_WINDOWS_MSI: &str = "windows_msi";
pub const INSTALL_KIND_WINDOWS_SOURCE: &str = "windows_source";

const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_UPDATE_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_UPDATE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_UPDATE_ARCHIVE_ENTRIES: usize = 128;
const HELPER_WAIT_TIMEOUT: Duration = Duration::from_secs(90);

const ALLOWED_LINUX_TAR_FILES: &[&str] = &[
    "wadlock",
    "install.sh",
    "README.md",
    "LICENSE",
    "assets/wadlock.svg",
    "assets/wadlock.png",
    "assets/wadlock.ico",
    "assets/BRANDING-NOTICE.md",
];

const ALLOWED_WINDOWS_ZIP_FILES: &[&str] = &[
    "wadlock.exe",
    "install.ps1",
    "README.md",
    "LICENSE",
    "assets/wadlock.svg",
    "assets/wadlock.png",
    "assets/wadlock.ico",
    "assets/BRANDING-NOTICE.md",
];

/// The `wadlock-install.json` marker written next to the installed binary by
/// `install.sh`, `install.ps1` and the MSI package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallManifest {
    #[serde(default = "default_manifest_schema")]
    pub schema: u32,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub version: String,
}

fn default_manifest_schema() -> u32 {
    1
}

/// How the currently running WADlock was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedInstall {
    AppImage { path: PathBuf },
    LinuxTarball { binary: PathBuf },
    WindowsZip { binary: PathBuf },
    WindowsMsi { binary: PathBuf },
    Source { detail: String },
    Unknown,
}

impl DetectedInstall {
    /// Short human-readable install-kind label for the Updates card.
    pub fn label(&self) -> &'static str {
        match self {
            Self::AppImage { .. } => "Linux AppImage",
            Self::LinuxTarball { .. } => "Linux tarball install",
            Self::WindowsZip { .. } => "Windows zip install",
            Self::WindowsMsi { .. } => "Windows MSI install",
            Self::Source { .. } => "Source checkout",
            Self::Unknown => "Unrecognized install",
        }
    }

    pub fn explanation(&self) -> &'static str {
        match self {
            Self::AppImage { .. } => {
                "WADlock can verify and replace its own AppImage file, close automatically and restart into the new version."
            }
            Self::LinuxTarball { .. } => {
                "WADlock can verify the release tarball, replace its installed binary, close automatically and restart into the new version."
            }
            Self::WindowsZip { .. } => {
                "WADlock can verify the release zip; it closes, swaps the installed files and restarts automatically."
            }
            Self::WindowsMsi { .. } => {
                "WADlock can verify the release MSI, close, run Windows Installer and restart automatically."
            }
            Self::Source { detail } if detail.ends_with("_source") => {
                "This WADlock was built from source, so updates open the release page instead of replacing your build."
            }
            Self::Source { .. } => {
                "This WADlock install is managed outside the updater, so updates open the release page."
            }
            Self::Unknown => {
                "WADlock doesn't recognize this install location, so updates open the release page."
            }
        }
    }

    pub fn package(&self) -> Option<UpdatePackage> {
        match self {
            Self::AppImage { .. } => Some(UpdatePackage::AppImage),
            Self::LinuxTarball { .. } => Some(UpdatePackage::LinuxTarGz),
            Self::WindowsZip { .. } => Some(UpdatePackage::WindowsZip),
            Self::WindowsMsi { .. } => Some(UpdatePackage::WindowsMsi),
            Self::Source { .. } | Self::Unknown => None,
        }
    }
}

/// Result of a successful update install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// AppImage/Linux tarball: installed in place, but the automatic restart
    /// helper couldn't be started; ask the user to reopen WADlock manually.
    RestartRequired {
        version: String,
        package: UpdatePackage,
    },
    /// The update is ready: WADlock should close now and the update helper
    /// will finish and/or relaunch the updated app.
    Restarting {
        version: String,
        package: UpdatePackage,
    },
}

pub fn read_install_manifest(dir: &Path) -> Option<InstallManifest> {
    let bytes = fs::read(dir.join(INSTALL_MANIFEST_NAME)).ok()?;
    let manifest: InstallManifest = serde_json::from_slice(&bytes).ok()?;
    if manifest.schema == 1 && !manifest.kind.trim().is_empty() {
        Some(manifest)
    } else {
        None
    }
}

pub fn write_install_manifest(dir: &Path, kind: &str, version: &str) -> Result<()> {
    let manifest = InstallManifest {
        schema: 1,
        kind: kind.to_string(),
        version: version.to_string(),
    };
    util::atomic_write_json(&dir.join(INSTALL_MANIFEST_NAME), &manifest)
}

fn install_from_manifest(exe: &Path, manifest: InstallManifest) -> DetectedInstall {
    match manifest.kind.trim() {
        INSTALL_KIND_LINUX_TARBALL if cfg!(target_os = "linux") => DetectedInstall::LinuxTarball {
            binary: exe.to_path_buf(),
        },
        INSTALL_KIND_WINDOWS_ZIP if cfg!(windows) => DetectedInstall::WindowsZip {
            binary: exe.to_path_buf(),
        },
        INSTALL_KIND_WINDOWS_MSI if cfg!(windows) => DetectedInstall::WindowsMsi {
            binary: exe.to_path_buf(),
        },
        INSTALL_KIND_LINUX_SOURCE | INSTALL_KIND_WINDOWS_SOURCE => DetectedInstall::Source {
            detail: manifest.kind,
        },
        _ => DetectedInstall::Unknown,
    }
}

/// Detect the install kind from the AppImage environment / install manifest.
/// The arguments make the detection deterministic for tests.
pub fn detect_install(
    appimage_env: Option<PathBuf>,
    current_exe: Option<&Path>,
) -> DetectedInstall {
    #[cfg(target_os = "linux")]
    if let Some(path) = appimage_env.filter(|path| path.is_absolute())
        && !path.as_os_str().is_empty()
    {
        return DetectedInstall::AppImage { path };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = appimage_env;

    let Some(exe) = current_exe else {
        return DetectedInstall::Unknown;
    };
    let exe = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let Some(dir) = exe.parent() else {
        return DetectedInstall::Unknown;
    };
    let Some(manifest) = read_install_manifest(dir) else {
        return DetectedInstall::Unknown;
    };
    install_from_manifest(&exe, manifest)
}

pub fn detect_current_install() -> DetectedInstall {
    detect_install(
        std::env::var_os("APPIMAGE").map(PathBuf::from),
        std::env::current_exe().ok().as_deref(),
    )
}

fn validate_version_component(version: &str) -> Result<()> {
    if version.is_empty()
        || version.len() > 64
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        bail!("The update version isn't a safe package name.");
    }
    Ok(())
}

fn max_update_download(asset: &ReleaseAsset) -> Result<u64> {
    if asset.size == 0 || asset.size > MAX_UPDATE_DOWNLOAD_BYTES {
        bail!(
            "The update package reports an unexpected size ({} bytes).",
            asset.size
        );
    }
    Ok(asset
        .size
        .saturating_add(1024 * 1024)
        .min(MAX_UPDATE_DOWNLOAD_BYTES))
}

fn check_writable_dir(dir: &Path, what: &str) -> Result<()> {
    let probe = dir.join(format!(
        ".wadlock-write-test-{}-{}",
        std::process::id(),
        util::now_unix_nanos()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .with_context(|| format!("{what} ({}) isn't writable.", dir.display()))?;
    drop(file);
    let _ = fs::remove_file(&probe);
    Ok(())
}

fn sibling_temp(dest: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = dest
        .parent()
        .with_context(|| format!("{} has no parent folder", dest.display()))?;
    let name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .context("The update target has an invalid file name.")?;
    Ok(parent.join(format!(
        ".{name}.update-{}-{}{suffix}",
        std::process::id(),
        util::now_unix_nanos()
    )))
}

fn has_magic(path: &Path, magic: &[u8]) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = vec![0u8; magic.len()];
    file.read_exact(&mut head).is_ok() && head == magic
}

fn looks_like_elf(path: &Path) -> bool {
    has_magic(path, b"\x7fELF")
}

fn looks_like_pe(path: &Path) -> bool {
    has_magic(path, b"MZ")
}

fn reject_symlink_regular(path: &Path, what: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("Couldn't access {what} {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!(
            "Refusing to update {what} {} because it is a symbolic link. Replace or update it manually.",
            path.display()
        );
    }
    if !meta.is_file() {
        bail!("{what} {} isn't a regular file.", path.display());
    }
    Ok(())
}

fn validate_appimage_target(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!(
            "The WADlock AppImage path isn't absolute: {}",
            path.display()
        );
    }
    reject_symlink_regular(path, "the WADlock AppImage")?;
    let parent = path
        .parent()
        .with_context(|| format!("The WADlock AppImage {} has no folder", path.display()))?;
    check_writable_dir(parent, "The WADlock AppImage folder")?;
    Ok(())
}

fn validate_linux_tarball_target(binary: &Path) -> Result<()> {
    if !binary.is_absolute() {
        bail!("The installed WADlock binary path isn't absolute.");
    }
    reject_symlink_regular(binary, "the installed WADlock binary")?;
    if binary
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| name != "wadlock")
    {
        bail!(
            "Refusing to update {}: expected the installed wadlock binary.",
            binary.display()
        );
    }
    let parent = binary
        .parent()
        .with_context(|| format!("{} has no parent folder", binary.display()))?;
    check_writable_dir(parent, "The WADlock install folder")?;
    Ok(())
}

fn validate_windows_zip_target(binary: &Path) -> Result<()> {
    if !binary.is_absolute() {
        bail!("The installed WADlock binary path isn't absolute.");
    }
    reject_symlink_regular(binary, "the installed WADlock binary")?;
    if binary
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| !name.eq_ignore_ascii_case("wadlock.exe"))
    {
        bail!(
            "Refusing to update {}: expected the installed wadlock.exe.",
            binary.display()
        );
    }
    let parent = binary
        .parent()
        .with_context(|| format!("{} has no parent folder", binary.display()))?;
    check_writable_dir(parent, "The WADlock install folder")?;
    Ok(())
}

fn validate_windows_msi_target(binary: &Path) -> Result<()> {
    if !binary.is_absolute() {
        bail!("The installed WADlock binary path isn't absolute.");
    }
    reject_symlink_regular(binary, "the installed WADlock binary")?;
    if binary
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| !name.eq_ignore_ascii_case("wadlock.exe"))
    {
        bail!(
            "Refusing to update {}: expected the installed wadlock.exe.",
            binary.display()
        );
    }
    Ok(())
}

/// Validate and atomically install a downloaded AppImage over `target`.
pub(crate) fn finalize_appimage_update(downloaded: &Path, target: &Path) -> Result<()> {
    validate_appimage_target(target)?;
    if !looks_like_elf(downloaded) {
        bail!("The downloaded WADlock AppImage isn't an ELF executable.");
    }
    download::set_executable(downloaded)?;
    if let Ok(file) = File::open(downloaded) {
        let _ = file.sync_all();
    }
    fs::rename(downloaded, target)
        .with_context(|| format!("Couldn't replace the WADlock AppImage {}", target.display()))?;
    Ok(())
}

fn clean_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.contains('\\')
        && !component.contains(':')
        && !component.chars().any(char::is_control)
}

/// Split an archive path into relative components, rejecting traversal,
/// absolute paths, backslashes, drive prefixes and control characters.
fn safe_archive_components(name: &str, allow_trailing_slash: bool) -> Option<Vec<String>> {
    let name = if allow_trailing_slash {
        name.trim_end_matches('/')
    } else {
        name
    };
    if name.is_empty() || name.starts_with('/') || name.contains('\0') {
        return None;
    }
    let parts: Vec<String> = name.split('/').map(str::to_string).collect();
    if parts.iter().any(|part| !clean_component(part)) {
        return None;
    }
    Some(parts)
}

/// Extract the whitelisted files from a verified Linux tarball into `staging`
/// (without the top-level package folder). Returns the staged `wadlock` path.
pub(crate) fn extract_linux_tar_update(
    archive_path: &Path,
    version: &str,
    staging: &Path,
) -> Result<PathBuf> {
    validate_version_component(version)?;
    let root = format!("wadlock-{version}-linux-x86_64");
    let file = File::open(archive_path)
        .with_context(|| format!("Couldn't open {}", archive_path.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);

    util::ensure_dir(staging)?;
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut entries = 0usize;
    let mut total_written = 0u64;
    let mut found_wadlock = false;

    for entry in archive
        .entries()
        .with_context(|| format!("Couldn't read {}", archive_path.display()))?
    {
        let mut entry = entry.context("The update tarball has a malformed entry.")?;
        entries += 1;
        if entries > MAX_UPDATE_ARCHIVE_ENTRIES {
            bail!("The update tarball contains too many entries.");
        }
        let raw_path = entry
            .path()
            .context("The update tarball contains an invalid path.")?
            .into_owned();
        let raw_name = raw_path
            .to_str()
            .context("The update tarball contains a non-UTF-8 path.")?;
        let components = safe_archive_components(raw_name, true)
            .context("The update tarball contains an unsafe path.")?;
        if components.first().map(String::as_str) != Some(root.as_str()) {
            bail!("The update tarball contains an unexpected top-level entry: {raw_name}");
        }
        let relative = components[1..].join("/");
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        if !is_dir
            && !matches!(
                entry_type,
                tar::EntryType::Regular | tar::EntryType::Continuous
            )
        {
            bail!(
                "The update tarball contains a non-regular entry ({entry_type:?}) which WADlock refuses to extract."
            );
        }
        if is_dir {
            if !relative.is_empty() && relative != "assets" {
                bail!("The update tarball contains an unexpected folder: {raw_name}");
            }
            continue;
        }
        if !ALLOWED_LINUX_TAR_FILES.contains(&relative.as_str()) {
            bail!("The update tarball contains an unexpected file: {raw_name}");
        }
        if !seen.insert(relative.clone()) {
            bail!("The update tarball contains a duplicate entry: {raw_name}");
        }
        let declared = entry.header().size().unwrap_or(0);
        if declared > MAX_UPDATE_ENTRY_BYTES {
            bail!("An entry in the update tarball is too large: {raw_name}");
        }
        let dest = staging.join(&relative);
        if let Some(parent) = dest.parent() {
            util::ensure_dir(parent)?;
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .with_context(|| format!("Couldn't extract {}", dest.display()))?;
        let remaining = MAX_UPDATE_EXTRACTED_BYTES.saturating_sub(total_written);
        let cap = remaining.min(MAX_UPDATE_ENTRY_BYTES);
        let copied = std::io::copy(&mut (&mut entry).take(cap + 1), &mut out)
            .with_context(|| format!("Couldn't extract {}", raw_name))?;
        if copied > cap {
            bail!("The update tarball expands beyond the extraction size limit.");
        }
        total_written = total_written.saturating_add(copied);
        if total_written > MAX_UPDATE_EXTRACTED_BYTES {
            bail!("The update tarball expands beyond the extraction size limit.");
        }
        if relative == "wadlock" {
            if !looks_like_elf(&dest) {
                bail!("The update tarball's wadlock binary isn't an ELF executable.");
            }
            found_wadlock = true;
        }
    }
    if !found_wadlock {
        bail!("The update tarball didn't contain a wadlock binary.");
    }
    Ok(staging.join("wadlock"))
}

fn copy_file_sync(source: &Path, destination: &Path) -> Result<()> {
    let mut input =
        File::open(source).with_context(|| format!("Couldn't open {}", source.display()))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .with_context(|| format!("Couldn't create {}", destination.display()))?;
    std::io::copy(&mut input, &mut output).with_context(|| {
        format!(
            "Couldn't copy {} to {}",
            source.display(),
            destination.display()
        )
    })?;
    output.sync_all().ok();
    Ok(())
}

/// Atomically replace the installed Linux tarball binary and update its
/// install manifest. Returns after the running process can continue safely on
/// the old inode; the next launch uses the new binary.
pub(crate) fn install_linux_tarball_from_staged(
    staged_wadlock: &Path,
    target_binary: &Path,
    version: &str,
) -> Result<()> {
    validate_linux_tarball_target(target_binary)?;
    reject_symlink_regular(staged_wadlock, "the staged wadlock binary")?;
    if !looks_like_elf(staged_wadlock) {
        bail!("The staged wadlock binary isn't an ELF executable.");
    }
    let temp = sibling_temp(target_binary, ".new")?;
    if let Err(err) = copy_file_sync(staged_wadlock, &temp) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    download::set_executable(&temp)?;
    if let Err(err) = fs::rename(&temp, target_binary) {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| {
            format!(
                "Couldn't replace the installed WADlock binary {}",
                target_binary.display()
            )
        });
    }
    let dir = target_binary
        .parent()
        .context("The installed WADlock binary has no parent folder.")?;
    write_install_manifest(dir, INSTALL_KIND_LINUX_TARBALL, version)?;
    Ok(())
}

/// Extract the whitelisted files from a verified Windows update zip into
/// `staging` (without the top-level package folder). Returns the staged
/// `wadlock.exe` path.
pub(crate) fn extract_windows_zip_update(
    archive_path: &Path,
    version: &str,
    staging: &Path,
) -> Result<PathBuf> {
    validate_version_component(version)?;
    let root = format!("wadlock-{version}-windows-x86_64");
    util::ensure_dir(staging)?;
    let file = File::open(archive_path)
        .with_context(|| format!("Couldn't open {}", archive_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("The update zip isn't readable: {}", archive_path.display()))?;
    if archive.len() > MAX_UPDATE_ARCHIVE_ENTRIES {
        bail!("The update zip contains too many entries.");
    }

    struct Planned {
        index: usize,
        relative: String,
    }
    let mut plan: Vec<Planned> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut declared_total = 0u64;
    let mut found_exe = false;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("Couldn't read an entry in {}", archive_path.display()))?;
        if entry.encrypted() {
            bail!("The update zip is encrypted and cannot be extracted.");
        }
        if entry.is_symlink() {
            bail!("The update zip contains a symbolic link entry.");
        }
        let name = entry
            .name()
            .context("The update zip contains a non-UTF-8 entry name.")?;
        let Some((relative_path, path_is_dir)) = download::safe_windows_archive_path(&name) else {
            bail!("The update zip contains an unsafe entry path: {name}");
        };
        let is_dir = path_is_dir || entry.is_dir();
        let raw_components: Vec<String> = relative_path
            .components()
            .map(|component| match component {
                Component::Normal(value) => value.to_string_lossy().to_string(),
                _ => String::new(),
            })
            .collect();
        if raw_components.is_empty()
            || raw_components.iter().any(|component| component.is_empty())
            || raw_components.first().map(String::as_str) != Some(root.as_str())
        {
            bail!("The update zip contains an unexpected top-level entry: {name}");
        }
        let relative = raw_components[1..].join("/");
        if is_dir {
            if entry.size() != 0 {
                bail!("Invalid directory entry in the update zip: {name}");
            }
            if !relative.is_empty() && relative != "assets" {
                bail!("The update zip contains an unexpected folder: {name}");
            }
            continue;
        }
        if !ALLOWED_WINDOWS_ZIP_FILES.contains(&relative.as_str()) {
            bail!("The update zip contains an unexpected file: {name}");
        }
        let key = relative.to_ascii_lowercase();
        if !seen.insert(key) {
            bail!("The update zip contains duplicate entry paths: {name}");
        }
        if entry.size() > MAX_UPDATE_ENTRY_BYTES {
            bail!("An entry in the update zip is too large: {name}");
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > MAX_UPDATE_EXTRACTED_BYTES {
            bail!("The update zip expands beyond the extraction size limit.");
        }
        if relative.eq_ignore_ascii_case("wadlock.exe") {
            found_exe = true;
        }
        plan.push(Planned { index, relative });
    }
    if !found_exe {
        bail!("The update zip didn't contain wadlock.exe.");
    }

    let mut total_written = 0u64;
    for item in &plan {
        let mut entry = archive
            .by_index(item.index)
            .with_context(|| format!("Couldn't read an entry in {}", archive_path.display()))?;
        let dest = staging.join(&item.relative);
        if let Some(parent) = dest.parent() {
            util::ensure_dir(parent)?;
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .with_context(|| format!("Couldn't extract {}", dest.display()))?;
        let remaining = MAX_UPDATE_EXTRACTED_BYTES.saturating_sub(total_written);
        let cap = remaining.min(MAX_UPDATE_ENTRY_BYTES);
        let copied = std::io::copy(&mut (&mut entry).take(cap + 1), &mut out)
            .with_context(|| format!("Couldn't extract {}", item.relative))?;
        if copied > cap {
            bail!("The update zip expanded beyond the extraction size limit.");
        }
        total_written = total_written.saturating_add(copied);
        if total_written > MAX_UPDATE_EXTRACTED_BYTES {
            bail!("The update zip expanded beyond the extraction size limit.");
        }
    }
    let staged_exe = staging.join("wadlock.exe");
    if !staged_exe.is_file() || !looks_like_pe(&staged_exe) {
        bail!("The update zip's wadlock.exe isn't a Windows executable.");
    }
    Ok(staged_exe)
}

/// Replace `destination` from `source` using a sibling temp file and backup so
/// a failed swap leaves the old file in place. Intended for stopped files on
/// Windows (and testable on any platform).
fn replace_file_atomic(source: &Path, destination: &Path) -> Result<()> {
    reject_symlink_regular(source, "the staged update file")?;
    let parent = destination
        .parent()
        .with_context(|| format!("{} has no parent folder", destination.display()))?;
    util::ensure_dir(parent)?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("The update target has an invalid file name.")?;
    let nonce = format!("{}-{}", std::process::id(), util::now_unix_nanos());
    let tmp = parent.join(format!(".{name}.update-new-{nonce}"));
    let backup = parent.join(format!(".{name}.update-old-{nonce}"));

    if let Ok(meta) = fs::symlink_metadata(destination) {
        if meta.file_type().is_symlink() {
            bail!(
                "Refusing to replace {} because it is a symbolic link.",
                destination.display()
            );
        }
        if !meta.is_file() {
            bail!("{} isn't a regular file.", destination.display());
        }
    }
    if let Err(err) = copy_file_sync(source, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    let had_destination = destination.exists();
    if had_destination {
        fs::rename(destination, &backup)
            .with_context(|| format!("Couldn't back up {}", destination.display()))?;
    }
    match fs::rename(&tmp, destination) {
        Ok(()) => {
            if had_destination {
                let _ = fs::remove_file(&backup);
            }
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            if had_destination {
                let _ = fs::rename(&backup, destination);
            }
            Err(err).with_context(|| format!("Couldn't replace {}", destination.display()))
        }
    }
}

/// Apply a fully staged Windows zip update to the stopped install directory.
/// Updates only the whitelisted files and the install manifest.
pub fn apply_windows_zip_update(staging: &Path, target_dir: &Path, version: &str) -> Result<()> {
    validate_version_component(version)?;
    let target_meta = fs::symlink_metadata(target_dir).with_context(|| {
        format!(
            "Couldn't access the WADlock install folder {}",
            target_dir.display()
        )
    })?;
    if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
        bail!(
            "Refusing to update {}: the install folder isn't a regular folder.",
            target_dir.display()
        );
    }
    for relative in ALLOWED_WINDOWS_ZIP_FILES {
        if *relative == "wadlock.exe" {
            continue;
        }
        let source = staging.join(relative);
        if source.exists() {
            replace_file_atomic(&source, &target_dir.join(relative))?;
        }
    }
    let staged_exe = staging.join("wadlock.exe");
    if !staged_exe.is_file() {
        bail!("The staged update is missing wadlock.exe.");
    }
    replace_file_atomic(&staged_exe, &target_dir.join("wadlock.exe"))?;
    write_install_manifest(target_dir, INSTALL_KIND_WINDOWS_ZIP, version)?;
    Ok(())
}

pub fn wait_for_process_exit(pid: u32, timeout: Duration) -> Result<()> {
    let started = Instant::now();
    while util::process_is_alive(pid) {
        if started.elapsed() >= timeout {
            bail!("Timed out waiting for WADlock (process {pid}) to close.");
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Hidden helper entry point used after a Linux AppImage or tarball update:
/// wait for the old WADlock process to exit, then relaunch the updated app.
/// The helper itself is the newly installed binary (or new AppImage), so it
/// always runs the new version.
pub fn restart_after_update_helper(parent_pid: u32) -> Result<()> {
    wait_for_process_exit(parent_pid, HELPER_WAIT_TIMEOUT)?;
    // Give the old AppImage runtime a moment to release its mount/exit.
    thread::sleep(Duration::from_millis(150));
    let target = if let Some(appimage) = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        appimage
    } else {
        std::env::current_exe().context("Couldn't locate the updated WADlock executable.")?
    };
    relaunch(&target)
}

#[cfg(target_os = "linux")]
fn spawn_linux_restart_helper(target: &Path, parent_pid: u32) -> Result<()> {
    if !target.is_file() {
        bail!("Can't restart WADlock: {} wasn't found.", target.display());
    }
    Command::new(target)
        .arg("--wait-and-relaunch")
        .arg(parent_pid.to_string())
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Couldn't start the updated WADlock at {}", target.display()))?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn spawn_linux_restart_helper(_target: &Path, _parent_pid: u32) -> Result<()> {
    bail!("Linux restart helpers are only supported on Linux.");
}

fn relaunch(exe: &Path) -> Result<()> {
    if !exe.is_file() {
        bail!("Can't restart WADlock: {} wasn't found.", exe.display());
    }
    let mut command = Command::new(exe);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    command.env_remove("APPIMAGE");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0000_0008); // DETACHED_PROCESS
    }
    command
        .spawn()
        .with_context(|| format!("Couldn't restart {}", exe.display()))?;
    Ok(())
}

fn cleanup_staged_zip(staging: &Path) {
    for relative in ALLOWED_WINDOWS_ZIP_FILES {
        let _ = fs::remove_file(staging.join(relative));
    }
    let _ = fs::remove_dir(staging.join("assets"));
    let _ = fs::remove_dir(staging);
    if let Some(work) = staging.parent() {
        let _ = fs::remove_dir(work);
    }
}

/// Helper entry point for a Windows zip update: wait for WADlock to exit,
/// apply the staged files, remove staging and relaunch WADlock.
pub fn run_zip_update_helper(
    staging: &Path,
    target_dir: &Path,
    version: &str,
    parent_pid: u32,
) -> Result<()> {
    wait_for_process_exit(parent_pid, HELPER_WAIT_TIMEOUT)?;
    apply_windows_zip_update(staging, target_dir, version)?;
    cleanup_staged_zip(staging);
    let exe = target_dir.join(if cfg!(windows) {
        "wadlock.exe"
    } else {
        "wadlock"
    });
    relaunch(&exe)
}

#[cfg(windows)]
fn run_msi_installer(msi: &Path) -> Result<()> {
    let status = Command::new("msiexec")
        .arg("/i")
        .arg(msi)
        .arg("/passive")
        .arg("/norestart")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Couldn't start Windows Installer (msiexec).")?;
    match status.code() {
        Some(0) | Some(3010) => Ok(()),
        Some(code) => bail!("Windows Installer failed with exit code {code}."),
        None => bail!("Windows Installer was terminated before finishing."),
    }
}

#[cfg(not(windows))]
fn run_msi_installer(_msi: &Path) -> Result<()> {
    bail!("MSI updates are only supported on Windows.");
}

/// Helper entry point for a Windows MSI update: wait for WADlock to exit, run
/// Windows Installer on the verified MSI, clean up and relaunch WADlock.
pub fn run_msi_update_helper(msi: &Path, target_dir: &Path, parent_pid: u32) -> Result<()> {
    if !msi.is_file() {
        bail!("The downloaded MSI update {} wasn't found.", msi.display());
    }
    wait_for_process_exit(parent_pid, HELPER_WAIT_TIMEOUT)?;
    run_msi_installer(msi)?;
    let _ = fs::remove_file(msi);
    if let Some(work) = msi.parent() {
        let _ = fs::remove_dir(work);
    }
    let exe = target_dir.join(if cfg!(windows) {
        "wadlock.exe"
    } else {
        "wadlock"
    });
    relaunch(&exe)
}

fn helper_path(paths: &AppPaths) -> PathBuf {
    paths.cache_dir.join("updater").join(if cfg!(windows) {
        "wadlock-update-helper.exe"
    } else {
        "wadlock-update-helper"
    })
}

fn spawn_update_helper(paths: &AppPaths, args: Vec<OsString>) -> Result<()> {
    let current =
        std::env::current_exe().context("Couldn't locate the running WADlock executable.")?;
    let helper = helper_path(paths);
    if let Some(parent) = helper.parent() {
        util::ensure_dir(parent)?;
    }
    if helper.exists() {
        fs::remove_file(&helper).with_context(|| {
            format!(
                "Couldn't replace the previous update helper {}. Close any leftover WADlock update helper and try again.",
                helper.display()
            )
        })?;
    }
    fs::copy(&current, &helper).with_context(|| {
        format!(
            "Couldn't copy WADlock for the update helper to {}",
            helper.display()
        )
    })?;
    #[cfg(unix)]
    download::set_executable(&helper)?;
    let mut command = Command::new(&helper);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0000_0008); // DETACHED_PROCESS
    }
    command
        .spawn()
        .context("Couldn't start the WADlock update helper.")?;
    Ok(())
}

fn clean_old_update_work(paths: &AppPaths) {
    let updates_dir = paths.cache_dir.join("updates");
    let Ok(entries) = fs::read_dir(&updates_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("work-") {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

fn helper_args_zip(
    staging: &Path,
    target_dir: &Path,
    version: &str,
    parent_pid: u32,
) -> Vec<OsString> {
    vec![
        OsString::from("--apply-update-zip"),
        staging.as_os_str().to_owned(),
        target_dir.as_os_str().to_owned(),
        OsString::from(version),
        OsString::from(parent_pid.to_string()),
    ]
}

fn helper_args_msi(msi: &Path, target_dir: &Path, parent_pid: u32) -> Vec<OsString> {
    vec![
        OsString::from("--apply-update-msi"),
        msi.as_os_str().to_owned(),
        target_dir.as_os_str().to_owned(),
        OsString::from(parent_pid.to_string()),
    ]
}

/// Download, verify and install the selected WADlock update for `install`.
/// The caller runs this on a background job; progress reports download bytes.
pub fn install_update(
    paths: &AppPaths,
    install: &DetectedInstall,
    update: &WadlockUpdateInfo,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &dyn Fn() -> bool,
) -> Result<InstallOutcome> {
    let package = install.package().context(
        "This WADlock install can't update itself. Open the release page to download a package.",
    )?;
    let asset = updates::select_update_asset(update, package)?;
    let expected_sha = asset
        .sha256()
        .context("GitHub didn't publish a SHA-256 digest for this update package.")?;
    let max_bytes = max_update_download(asset)?;
    let version = update.version.clone();
    validate_version_component(&version)?;

    // Fail fast on an unwritable or unsupported install target before downloading.
    match install {
        DetectedInstall::AppImage { path } => validate_appimage_target(path)?,
        DetectedInstall::LinuxTarball { binary } => validate_linux_tarball_target(binary)?,
        DetectedInstall::WindowsZip { binary } => validate_windows_zip_target(binary)?,
        DetectedInstall::WindowsMsi { binary } => validate_windows_msi_target(binary)?,
        DetectedInstall::Source { .. } | DetectedInstall::Unknown => unreachable!(),
    }

    let updates_dir = paths.cache_dir.join("updates");
    util::ensure_dir(&updates_dir)?;
    clean_old_update_work(paths);
    let work = updates_dir.join(format!(
        "work-{}-{}",
        std::process::id(),
        util::now_unix_nanos()
    ));
    util::ensure_dir(&work)?;

    let result = (|| -> Result<InstallOutcome> {
        match package {
            UpdatePackage::AppImage => {
                let DetectedInstall::AppImage { path } = install else {
                    unreachable!()
                };
                let temp = sibling_temp(path, ".part")?;
                if let Err(err) = download::download_verified(
                    &asset.browser_download_url,
                    &expected_sha,
                    &temp,
                    max_bytes,
                    "the WADlock AppImage",
                    progress,
                    cancel,
                ) {
                    let _ = fs::remove_file(&temp);
                    return Err(err).context("Couldn't download the WADlock update");
                }
                if cancel() {
                    let _ = fs::remove_file(&temp);
                    bail!("Download cancelled.");
                }
                if let Err(err) = finalize_appimage_update(&temp, path) {
                    let _ = fs::remove_file(&temp);
                    return Err(err);
                }
                match spawn_linux_restart_helper(path, std::process::id()) {
                    Ok(()) => Ok(InstallOutcome::Restarting { version, package }),
                    Err(err) => {
                        eprintln!("WADlock: couldn't start automatic restart: {err:#}");
                        Ok(InstallOutcome::RestartRequired { version, package })
                    }
                }
            }
            UpdatePackage::LinuxTarGz => {
                let DetectedInstall::LinuxTarball { binary } = install else {
                    unreachable!()
                };
                let archive = work.join(&asset.name);
                download::download_verified(
                    &asset.browser_download_url,
                    &expected_sha,
                    &archive,
                    max_bytes,
                    "the WADlock Linux package",
                    progress,
                    cancel,
                )
                .context("Couldn't download the WADlock update")?;
                if cancel() {
                    bail!("Download cancelled.");
                }
                let staging = work.join("staging");
                let staged = extract_linux_tar_update(&archive, &version, &staging)?;
                install_linux_tarball_from_staged(&staged, binary, &version)?;
                match spawn_linux_restart_helper(binary, std::process::id()) {
                    Ok(()) => Ok(InstallOutcome::Restarting { version, package }),
                    Err(err) => {
                        eprintln!("WADlock: couldn't start automatic restart: {err:#}");
                        Ok(InstallOutcome::RestartRequired { version, package })
                    }
                }
            }
            UpdatePackage::WindowsZip => {
                let DetectedInstall::WindowsZip { binary } = install else {
                    unreachable!()
                };
                let archive = work.join(&asset.name);
                download::download_verified(
                    &asset.browser_download_url,
                    &expected_sha,
                    &archive,
                    max_bytes,
                    "the WADlock Windows zip",
                    progress,
                    cancel,
                )
                .context("Couldn't download the WADlock update")?;
                if cancel() {
                    bail!("Download cancelled.");
                }
                let staging = work.join("staging");
                extract_windows_zip_update(&archive, &version, &staging)?;
                let _ = fs::remove_file(&archive);
                let target_dir = binary
                    .parent()
                    .context("The installed WADlock binary has no parent folder.")?;
                let args = helper_args_zip(&staging, target_dir, &version, std::process::id());
                spawn_update_helper(paths, args)?;
                Ok(InstallOutcome::Restarting { version, package })
            }
            UpdatePackage::WindowsMsi => {
                let DetectedInstall::WindowsMsi { binary } = install else {
                    unreachable!()
                };
                let msi = work.join(&asset.name);
                download::download_verified(
                    &asset.browser_download_url,
                    &expected_sha,
                    &msi,
                    max_bytes,
                    "the WADlock Windows MSI",
                    progress,
                    cancel,
                )
                .context("Couldn't download the WADlock update")?;
                if cancel() {
                    bail!("Download cancelled.");
                }
                let target_dir = binary
                    .parent()
                    .context("The installed WADlock binary has no parent folder.")?;
                let args = helper_args_msi(&msi, target_dir, std::process::id());
                spawn_update_helper(paths, args)?;
                Ok(InstallOutcome::Restarting { version, package })
            }
        }
    })();

    match &result {
        Ok(InstallOutcome::RestartRequired { .. }) | Err(_) => {
            let _ = fs::remove_dir_all(&work);
        }
        Ok(InstallOutcome::Restarting { .. }) => {
            // The helper needs the staged zip/MSI after WADlock exits.
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn tiny_elf() -> &'static [u8] {
        b"\x7fELFfake-wadlock-binary"
    }

    fn write_tar_gz(path: &Path, root: &str, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (relative, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("{root}/{relative}"),
                    Cursor::new(bytes),
                )
                .unwrap();
        }
        builder.finish().unwrap();
        drop(builder);
    }

    fn write_zip(path: &Path, root: &str, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (relative, bytes) in files {
            writer
                .start_file(format!("{root}/{relative}"), options)
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn install_manifest_roundtrip_and_detection() {
        let dir = tempfile::tempdir().unwrap();
        write_install_manifest(dir.path(), INSTALL_KIND_LINUX_TARBALL, "0.2.0").unwrap();
        let manifest = read_install_manifest(dir.path()).unwrap();
        assert_eq!(manifest.schema, 1);
        assert_eq!(manifest.kind, INSTALL_KIND_LINUX_TARBALL);
        assert_eq!(manifest.version, "0.2.0");

        let exe = dir.path().join("wadlock");
        fs::write(&exe, b"fake").unwrap();
        let detected = detect_install(None, Some(&exe));
        if cfg!(target_os = "linux") {
            assert_eq!(
                detected,
                DetectedInstall::LinuxTarball {
                    binary: fs::canonicalize(&exe).unwrap()
                }
            );
            assert_eq!(detected.package(), Some(UpdatePackage::LinuxTarGz));
        } else {
            assert_eq!(detected, DetectedInstall::Unknown);
        }

        // AppImage environment wins and must be an absolute path.
        let appimage = dir.path().join("WADlock.AppImage");
        let detected = detect_install(Some(appimage.clone()), Some(&exe));
        if cfg!(target_os = "linux") {
            assert_eq!(detected, DetectedInstall::AppImage { path: appimage });
        }
        assert_eq!(
            detect_install(Some(PathBuf::from("relative.AppImage")), Some(&exe)),
            detect_install(None, Some(&exe))
        );

        // Source manifests never self-install.
        write_install_manifest(dir.path(), INSTALL_KIND_LINUX_SOURCE, "0.2.0").unwrap();
        let source = detect_install(None, Some(&exe));
        assert_eq!(source.package(), None);
        assert!(matches!(source, DetectedInstall::Source { .. }));
    }

    #[test]
    fn manifest_rejects_wrong_schema_or_garbage() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(INSTALL_MANIFEST_NAME),
            r#"{"schema":2,"kind":"linux_tarball","version":"1"}"#,
        )
        .unwrap();
        assert!(read_install_manifest(dir.path()).is_none());
        fs::write(dir.path().join(INSTALL_MANIFEST_NAME), "not json").unwrap();
        assert!(read_install_manifest(dir.path()).is_none());
    }

    #[test]
    fn appimage_finalize_requires_elf_and_regular_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("WADlock.AppImage");
        fs::write(&target, b"old").unwrap();
        let downloaded = dir.path().join("new.part");
        fs::write(&downloaded, b"not an elf").unwrap();
        assert!(finalize_appimage_update(&downloaded, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");

        fs::write(&downloaded, tiny_elf()).unwrap();
        finalize_appimage_update(&downloaded, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), tiny_elf());
        assert!(!downloaded.exists());

        #[cfg(unix)]
        {
            let link = dir.path().join("Link.AppImage");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            fs::write(&downloaded, tiny_elf()).unwrap();
            assert!(validate_appimage_target(&link).is_err());
            assert!(finalize_appimage_update(&downloaded, &link).is_err());
        }
    }

    #[test]
    fn linux_tar_update_extracts_whitelist_and_replaces_binary() {
        let dir = tempfile::tempdir().unwrap();
        let version = "0.2.0";
        let archive = dir.path().join("update.tar.gz");
        write_tar_gz(
            &archive,
            &format!("wadlock-{version}-linux-x86_64"),
            &[
                ("wadlock", tiny_elf()),
                ("install.sh", b"#!/bin/sh\n"),
                ("assets/wadlock.png", b"png"),
            ],
        );
        let staging = dir.path().join("staging");
        let staged = extract_linux_tar_update(&archive, version, &staging).unwrap();
        assert_eq!(fs::read(&staged).unwrap(), tiny_elf());

        let bindir = dir.path().join("bin");
        fs::create_dir_all(&bindir).unwrap();
        let installed = bindir.join("wadlock");
        fs::write(&installed, b"old binary").unwrap();
        download::set_executable(&installed).unwrap();
        install_linux_tarball_from_staged(&staged, &installed, version).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), tiny_elf());
        let manifest = read_install_manifest(&bindir).unwrap();
        assert_eq!(manifest.kind, INSTALL_KIND_LINUX_TARBALL);
        assert_eq!(manifest.version, version);
    }

    #[test]
    fn tar_update_rejects_traversal_extra_files_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let version = "0.2.0";
        let root = format!("wadlock-{version}-linux-x86_64");
        let archive = dir.path().join("extra.tar.gz");
        write_tar_gz(
            &archive,
            &root,
            &[("wadlock", tiny_elf()), ("evil.sh", b"x")],
        );
        assert!(extract_linux_tar_update(&archive, version, &dir.path().join("s1")).is_err());

        assert!(safe_archive_components("../wadlock", true).is_none());
        assert!(safe_archive_components("/wadlock", true).is_none());
        assert!(safe_archive_components("assets\\wadlock", true).is_none());
        assert!(safe_archive_components("C:wadlock", true).is_none());

        // A tar without the binary fails.
        let archive = dir.path().join("missing.tar.gz");
        write_tar_gz(&archive, &root, &[("README.md", b"hi")]);
        assert!(extract_linux_tar_update(&archive, version, &dir.path().join("s3")).is_err());

        // Non-ELF wadlock is rejected.
        let archive = dir.path().join("badelf.tar.gz");
        write_tar_gz(&archive, &root, &[("wadlock", b"not elf")]);
        assert!(extract_linux_tar_update(&archive, version, &dir.path().join("s4")).is_err());

        // Symlink entries are refused.
        let archive = dir.path().join("symlink.tar.gz");
        let file = File::create(&archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name("/etc/passwd").unwrap();
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                format!("{root}/wadlock"),
                Cursor::new(Vec::<u8>::new()),
            )
            .unwrap();
        builder.finish().unwrap();
        assert!(extract_linux_tar_update(&archive, version, &dir.path().join("s5")).is_err());
    }

    #[test]
    fn zip_update_extracts_whitelist_and_applies_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let version = "0.2.0";
        let archive = dir.path().join("update.zip");
        write_zip(
            &archive,
            &format!("wadlock-{version}-windows-x86_64"),
            &[
                ("wadlock.exe", b"MZnew-exe"),
                ("assets/wadlock.png", b"new-png"),
                ("README.md", b"new readme"),
            ],
        );
        let staging = dir.path().join("staging");
        let staged_exe = extract_windows_zip_update(&archive, version, &staging).unwrap();
        assert_eq!(fs::read(&staged_exe).unwrap(), b"MZnew-exe");

        let target = dir.path().join("installed");
        fs::create_dir_all(target.join("assets")).unwrap();
        fs::write(target.join("wadlock.exe"), b"MZold").unwrap();
        fs::write(target.join("assets/wadlock.png"), b"old-png").unwrap();
        fs::write(
            target.join("wadlock-install.json"),
            r#"{"schema":1,"kind":"windows_zip","version":"0.1.0"}"#,
        )
        .unwrap();
        apply_windows_zip_update(&staging, &target, version).unwrap();
        assert_eq!(fs::read(target.join("wadlock.exe")).unwrap(), b"MZnew-exe");
        assert_eq!(
            fs::read(target.join("assets/wadlock.png")).unwrap(),
            b"new-png"
        );
        assert_eq!(fs::read(target.join("README.md")).unwrap(), b"new readme");
        let manifest = read_install_manifest(&target).unwrap();
        assert_eq!(manifest.kind, INSTALL_KIND_WINDOWS_ZIP);
        assert_eq!(manifest.version, version);
        // No temp/backup files left behind.
        let names: Vec<String> = fs::read_dir(&target)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().all(|name| !name.contains(".update-")));
    }

    #[test]
    fn zip_update_rejects_extra_files_traversal_encryption_and_bad_exe() {
        let dir = tempfile::tempdir().unwrap();
        let version = "0.2.0";
        let root = format!("wadlock-{version}-windows-x86_64");
        let archive = dir.path().join("extra.zip");
        write_zip(
            &archive,
            &root,
            &[("wadlock.exe", b"MZ"), ("evil.bat", b"x")],
        );
        assert!(extract_windows_zip_update(&archive, version, &dir.path().join("s1")).is_err());

        let archive = dir.path().join("traversal.zip");
        write_zip(&archive, &root, &[("../../wadlock.exe", b"MZ")]);
        assert!(extract_windows_zip_update(&archive, version, &dir.path().join("s2")).is_err());

        let archive = dir.path().join("missing.zip");
        write_zip(&archive, &root, &[("README.md", b"hi")]);
        assert!(extract_windows_zip_update(&archive, version, &dir.path().join("s3")).is_err());

        let archive = dir.path().join("badpe.zip");
        write_zip(&archive, &root, &[("wadlock.exe", b"not-pe")]);
        assert!(extract_windows_zip_update(&archive, version, &dir.path().join("s4")).is_err());
    }

    #[test]
    fn zip_apply_requires_target_exe_and_does_not_follow_symlink_target() {
        let dir = tempfile::tempdir().unwrap();
        let version = "0.2.0";
        let staging = dir.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("wadlock.exe"), b"MZnew").unwrap();
        let target = dir.path().join("installed");
        fs::create_dir_all(&target).unwrap();
        // Target folder without old exe still works (fresh replacement).
        apply_windows_zip_update(&staging, &target, version).unwrap();
        assert_eq!(fs::read(target.join("wadlock.exe")).unwrap(), b"MZnew");

        // A missing staged exe refuses before touching the target.
        fs::remove_file(staging.join("wadlock.exe")).unwrap();
        fs::write(target.join("wadlock.exe"), b"MZold").unwrap();
        assert!(apply_windows_zip_update(&staging, &target, version).is_err());
        assert_eq!(fs::read(target.join("wadlock.exe")).unwrap(), b"MZold");
    }

    #[test]
    fn helper_args_are_passed_as_separate_arguments() {
        let args = helper_args_zip(
            Path::new("/tmp/staging dir"),
            Path::new("/tmp/install dir"),
            "0.2.0",
            4242,
        );
        assert_eq!(args[0], "--apply-update-zip");
        assert_eq!(args[1], "/tmp/staging dir");
        assert_eq!(args[2], "/tmp/install dir");
        assert_eq!(args[3], "0.2.0");
        assert_eq!(args[4], "4242");
        let args = helper_args_msi(Path::new("/tmp/a.msi"), Path::new("/tmp/install"), 7);
        assert_eq!(args[0], "--apply-update-msi");
        assert_eq!(args[1], "/tmp/a.msi");
        assert_eq!(args[3], "7");
    }
}
