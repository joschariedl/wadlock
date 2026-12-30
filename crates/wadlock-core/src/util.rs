//! Small, dependency-light helpers shared across WADlock.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

struct ParallelLimiter {
    free: Mutex<usize>,
    ready: Condvar,
}

impl ParallelLimiter {
    fn new() -> Self {
        Self {
            free: Mutex::new(parallel_worker_limit()),
            ready: Condvar::new(),
        }
    }

    fn acquire(&self) -> ParallelPermit<'_> {
        let mut free = self.free.lock().unwrap_or_else(|err| err.into_inner());
        while *free == 0 {
            free = self.ready.wait(free).unwrap_or_else(|err| err.into_inner());
        }
        *free -= 1;
        ParallelPermit(self)
    }
}

struct ParallelPermit<'a>(&'a ParallelLimiter);

impl Drop for ParallelPermit<'_> {
    fn drop(&mut self) {
        let mut free = self.0.free.lock().unwrap_or_else(|err| err.into_inner());
        *free += 1;
        self.0.ready.notify_one();
    }
}

fn parallel_worker_limit() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
}

fn parallel_limiter() -> &'static ParallelLimiter {
    static LIMITER: std::sync::OnceLock<ParallelLimiter> = std::sync::OnceLock::new();
    LIMITER.get_or_init(ParallelLimiter::new)
}

/// Map `items` in order using a small bounded scoped thread pool when there
/// are multiple items. Chunks run in parallel and results are reassembled in
/// original order; if a worker panics the map is retried serially. A process-
/// wide permit pool bounds the total number of active chunks, so overlapping
/// scans and artwork jobs cannot oversubscribe the CPU.
pub fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let n = items.len();
    if n <= 1 {
        return items.iter().map(f).collect();
    }
    let threads = parallel_worker_limit().min(n);
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let chunk = n.div_ceil(threads);
    let limiter = parallel_limiter();
    let parallel = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (chunk_index, chunk_items) in items.chunks(chunk).enumerate() {
            let f = &f;
            handles.push(scope.spawn(move || {
                let _permit = limiter.acquire();
                let base = chunk_index * chunk;
                chunk_items
                    .iter()
                    .enumerate()
                    .map(|(offset, item)| (base + offset, f(item)))
                    .collect::<Vec<_>>()
            }));
        }
        let mut results = Vec::with_capacity(n);
        let mut ok = true;
        for handle in handles {
            match handle.join() {
                Ok(part) => results.extend(part),
                Err(_) => ok = false,
            }
        }
        if !ok {
            return None;
        }
        results.sort_by_key(|(index, _)| *index);
        Some(results.into_iter().map(|(_, result)| result).collect())
    });
    parallel.unwrap_or_else(|| items.iter().map(f).collect())
}

/// Whether opt-in `WADLOCK_TIMING` diagnostics are enabled.
pub fn timing_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("WADLOCK_TIMING").is_some_and(|value| !value.is_empty() && value != "0")
    })
}

/// Print one timing line when `WADLOCK_TIMING` is enabled. Intended for
/// measuring startup, profile scans, archive parsing and artwork refreshes
/// without adding any overhead or output in normal runs.
pub fn log_timing(label: &str, started: std::time::Instant) {
    if timing_enabled() {
        eprintln!(
            "[wadlock-timing] {label}: {:.1} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Unix timestamp with nanosecond precision (for last-writer-wins settings
/// comparisons against file modification times).
pub fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Modification time of a file in Unix nanoseconds, if it exists.
pub fn file_mtime_nanos(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
}

/// Filesystem change stamp for a readable file. `modified` and, on Unix,
/// `changed` (ctime) are nanoseconds since the Unix epoch; `len` is bytes.
/// Used to detect external edits and refresh stored mod hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<u64>,
    pub changed: Option<u64>,
}

pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64);
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        let secs = meta.ctime();
        let nsec = meta.ctime_nsec();
        if secs >= 0 && nsec >= 0 {
            Some(
                (secs as u64)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(nsec as u64),
            )
        } else {
            None
        }
    };
    #[cfg(not(unix))]
    let changed = None;
    Some(FileStamp {
        len: meta.len(),
        modified,
        changed,
    })
}

/// Lowercase ASCII slug used for file names and desktop entries.
/// Never returns an empty string and never contains path separators.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(48));
    let mut last_dash = true;

    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && out.len() < 48 {
            out.push('-');
            last_dash = true;
        }
    }

    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("profile");
    }
    out.truncate(48);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Turn a profile title into a Windows shortcut file stem while keeping it
/// 1:1 for normal titles ("Project Brutality" stays "Project Brutality").
/// Preserves case, spaces and valid Unicode; replaces Windows-forbidden
/// characters/control characters with `-`, trims trailing dots/spaces, avoids
/// reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9) and caps the
/// stem at 120 characters. Never returns an empty string or path separators.
pub fn windows_file_stem(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(120));
    for ch in input.trim().chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    let mut stem: String = out.chars().take(120).collect();
    while stem.ends_with(' ') || stem.ends_with('.') {
        stem.pop();
    }
    if stem.is_empty() {
        stem.push_str("profile");
    }
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && matches!(upper.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        stem.insert(0, '_');
    }
    stem
}

/// Turn a file name into a passable initial title. Users can always edit it.
pub fn title_from_path(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled");
    let replaced = stem.replace(['_', '-'], " ");
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "Untitled".to_string()
    } else {
        collapsed
    }
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .with_context(|| format!("Couldn't open {} for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("Couldn't create {}", path.display()))
}

/// Write bytes to a temporary sibling and rename into place, so a crash or
/// full disk cannot leave a half-written config behind.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Refusing to write to a path without a parent"))?;
    ensure_dir(parent)?;

    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{file_name}.tmp-{}-{nonce}", std::process::id()));

    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("Couldn't create temporary file {}", tmp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        #[cfg(windows)]
        if path.exists() {
            fs::remove_file(path)
                .with_context(|| format!("Couldn't replace {}", path.display()))?;
        }

        fs::rename(&tmp, path)
            .with_context(|| format!("Couldn't move temporary file into {}", path.display()))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)
}

pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).is_ok_and(|meta| meta.is_file())
    }
}

/// True for file types that are already compressed and gain nothing from
/// deflating again in backup/snapshot ZIPs.
pub fn prefers_stored_zip(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "zip"
            | "pk3"
            | "ipk3"
            | "pke"
            | "7z"
            | "pk7"
            | "gz"
            | "tgz"
            | "xz"
            | "zst"
            | "zds"
            | "mp3"
            | "ogg"
            | "flac"
            | "rar"
    )
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub fn relative_time(unix: Option<u64>) -> String {
    let Some(t) = unix else {
        return "Never".to_string();
    };
    let now = now_unix();
    if t >= now {
        return "just now".to_string();
    }
    let diff = now - t;
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{}d ago", diff / 86_400)
    } else {
        format!("{}mo ago", diff / (86_400 * 30))
    }
}

/// Compact human-readable play time, e.g. "42s", "5m", "1h 23m", "2d 4h".
pub fn format_playtime(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let minutes = secs / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    let mins = minutes % 60;
    if hours < 24 {
        return if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        };
    }
    let days = hours / 24;
    let rem_h = hours % 24;
    if rem_h == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {rem_h}h")
    }
}

pub fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Reduce arbitrary user-supplied text to a single clean line.
pub fn single_line(input: &str, max_chars: usize) -> String {
    let line = input
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    truncate_chars(line.trim(), max_chars)
}

/// IDs become directory names, so keep them to a conservative charset. The
/// UUIDs WADlock generates always satisfy this.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Validate a map lump name such as MAP01, E1M1 or a custom name. This is not
/// a shell boundary, but keeping map names strict avoids accidental console
/// command injection through "+map".
pub fn valid_map_name(map: &str) -> bool {
    let map = map.trim();
    !map.is_empty()
        && map.len() <= 16
        && map
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Open a file or folder with the desktop's default handler. Never uses a shell.
pub fn open_path(path: &Path) -> Result<()> {
    crate::platform::util::open_external(
        path.as_os_str(),
        &format!("Couldn't open {}", path.display()),
    )
}

/// Open a plain HTTPS address in the desktop's default browser. Refuses other
/// schemes and whitespace/control characters before invoking the handler.
pub fn open_url(url: &str) -> Result<()> {
    if !url.starts_with("https://") || url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        anyhow::bail!("Refusing to open a non-HTTPS address");
    }
    crate::platform::util::open_external(OsStr::new(url), &format!("Couldn't open {url}"))
}

/// Best-effort desktop notification for failures that happen outside the GUI
/// (for example when a shortcut launches WADlock in headless mode).
pub fn notify_failure(summary: &str, body: &str) {
    crate::platform::util::notify_failure(summary, body);
}

/// Whether `pid` is still running on this machine. PID 0 is never a process.
pub fn process_is_alive(pid: u32) -> bool {
    crate::platform::util::process_is_alive(pid)
}

/// Return a free sibling path like `foo.1`, `foo.2` for backups.
pub fn backup_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("backup");
    for i in 1..10_000 {
        let candidate = parent.join(format!("{name}.{i}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{name}.{}", now_unix()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_is_safe() {
        assert_eq!(slugify("Freedoom: Phase 1"), "freedoom-phase-1");
        assert_eq!(slugify("../../etc/passwd"), "etc-passwd");
        assert_eq!(slugify("!!!"), "profile");
        assert_eq!(slugify("Brutal DOOM v21!"), "brutal-doom-v21");
        assert!(!slugify(&"a".repeat(200)).contains('/'));
    }

    #[test]
    fn windows_shortcut_stem_keeps_profile_title() {
        assert_eq!(windows_file_stem("Project Brutality"), "Project Brutality");
        assert_eq!(windows_file_stem("FreeDoom"), "FreeDoom");
        assert_eq!(
            windows_file_stem("Freedoom: Phase 1 & \"Friends\" 100%"),
            "Freedoom- Phase 1 & -Friends- 100%"
        );
        assert_eq!(windows_file_stem("../../etc/passwd"), "..-..-etc-passwd");
        assert_eq!(windows_file_stem("!!!"), "!!!");
        assert_eq!(windows_file_stem("   "), "profile");
        assert_eq!(windows_file_stem("CON"), "_CON");
        assert_eq!(windows_file_stem("com1"), "_com1");
        assert_eq!(windows_file_stem("Name. "), "Name");
        assert_eq!(windows_file_stem(&"A".repeat(200)).chars().count(), 120);
        assert!(!windows_file_stem("a/b\\c").contains(['/', '\\']));
    }

    #[test]
    fn map_names_are_strict() {
        assert!(valid_map_name("MAP01"));
        assert!(valid_map_name("E1M1"));
        assert!(valid_map_name("My_Map-2"));
        assert!(!valid_map_name("MAP01; quit"));
        assert!(!valid_map_name(""));
        assert!(!valid_map_name("MAP 01"));
    }

    #[test]
    fn external_urls_must_be_plain_https() {
        assert!(open_url("http://github.com/joschariedl/wadlock").is_err());
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("https://github.com/joschariedl/wadlock\n").is_err());
        assert!(open_url("https://github.com/joschariedl/wadlock --flag").is_err());
    }

    #[test]
    fn bytes_are_human_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1024), "1.00 KB");
        assert_eq!(human_size(40_454_648), "38.6 MB");
    }

    #[test]
    fn playtime_formatting() {
        assert_eq!(format_playtime(0), "0s");
        assert_eq!(format_playtime(59), "59s");
        assert_eq!(format_playtime(60), "1m");
        assert_eq!(format_playtime(3599), "59m");
        assert_eq!(format_playtime(3600), "1h");
        assert_eq!(format_playtime(5000), "1h 23m");
        assert_eq!(format_playtime(86_400), "1d");
        assert_eq!(format_playtime(90_000), "1d 1h");
    }

    #[test]
    fn file_stamp_tracks_len_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.bin");
        fs::write(&path, b"abc").unwrap();
        let first = file_stamp(&path).unwrap();
        assert_eq!(first.len, 3);
        assert!(first.modified.is_some());
        fs::write(&path, b"abcdef").unwrap();
        let second = file_stamp(&path).unwrap();
        assert_eq!(second.len, 6);
        assert_ne!(first, second);
        assert!(file_stamp(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn parallel_map_preserves_order_and_matches_serial() {
        let items: Vec<u32> = (0..37).collect();
        let out = parallel_map(&items, |value| value * value + 1);
        let expected: Vec<u32> = items.iter().map(|value| value * value + 1).collect();
        assert_eq!(out, expected);
        assert!(parallel_map::<u32, u32, _>(&[], |value| *value).is_empty());
    }
}
