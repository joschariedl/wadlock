//! WADlock release update checks and package selection.
//!
//! Uses the GitHub Releases API as the single source of truth. Releases are
//! compared with semver rules so prerelease numbers order naturally
//! (`0.1.0-beta.10` is newer than `0.1.0-beta.9`). The Stable channel accepts
//! only final releases; Beta also accepts beta and release-candidate builds.
//! Package selection validates the exact asset name, repository download URL
//! and GitHub-published SHA-256 digest before `updater` installs anything.

use std::cmp::Ordering;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::download::{ReleaseAsset, fetch_text};
use crate::model::{UpdateChannel, WadlockUpdateInfo};

pub const WADLOCK_RELEASES_URL: &str =
    "https://api.github.com/repos/joschariedl/wadlock/releases?per_page=100";
const RELEASE_URL_PREFIX: &str = "https://github.com/joschariedl/wadlock/releases/";
const DOWNLOAD_URL_PREFIX: &str = "https://github.com/joschariedl/wadlock/releases/download/";
const MAX_NOTES_CHARS: usize = 8000;

/// WADlock packages that the updater can install for a matching install kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePackage {
    AppImage,
    LinuxTarGz,
    WindowsZip,
    WindowsMsi,
}

impl UpdatePackage {
    pub fn asset_name(self, version: &str) -> String {
        match self {
            Self::AppImage => format!("wadlock-{version}-linux-x86_64.AppImage"),
            Self::LinuxTarGz => format!("wadlock-{version}-linux-x86_64.tar.gz"),
            Self::WindowsZip => format!("wadlock-{version}-windows-x86_64.zip"),
            Self::WindowsMsi => format!("wadlock-{version}-windows-x86_64.msi"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AppImage => "Linux AppImage",
            Self::LinuxTarGz => "Linux tarball",
            Self::WindowsZip => "Windows zip",
            Self::WindowsMsi => "Windows MSI installer",
        }
    }

    pub fn install_action_label(self) -> &'static str {
        match self {
            Self::AppImage | Self::LinuxTarGz => "Install update",
            Self::WindowsZip | Self::WindowsMsi => "Install update & restart",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct WadlockRelease {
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
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    Text(String),
}

impl Version {
    fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().trim_start_matches(['v', 'V']);
        let (core_and_pre, _build) = match raw.split_once('+') {
            Some((left, right)) => (left, Some(right)),
            None => (raw, None),
        };
        let (core, pre) = match core_and_pre.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (core_and_pre, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let mut pre_ids = Vec::new();
        if let Some(pre) = pre {
            if pre.is_empty() {
                return None;
            }
            for part in pre.split('.') {
                if part.is_empty() {
                    return None;
                }
                if let Ok(number) = part.parse::<u64>() {
                    pre_ids.push(PreId::Numeric(number));
                } else if part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    pre_ids.push(PreId::Text(part.to_ascii_lowercase()));
                } else {
                    return None;
                }
            }
        }
        Some(Self {
            major,
            minor,
            patch,
            pre: pre_ids,
        })
    }

    fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_prerelease(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(left: &[PreId], right: &[PreId]) -> Ordering {
    for (a, b) in left.iter().zip(right.iter()) {
        let ordering = match (a, b) {
            (PreId::Numeric(a), PreId::Numeric(b)) => a.cmp(b),
            (PreId::Numeric(_), PreId::Text(_)) => Ordering::Less,
            (PreId::Text(_), PreId::Numeric(_)) => Ordering::Greater,
            (PreId::Text(a), PreId::Text(b)) => a.cmp(b),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

/// Release pages are only ever opened on the repository's own GitHub releases
/// path, including when the cached update info came from an imported backup.
pub fn is_trusted_release_url(url: &str) -> bool {
    url.starts_with(RELEASE_URL_PREFIX)
}

/// True when cached update metadata has a valid semver version, a matching
/// tag and a repository release URL. Re-checked before every install action.
pub fn is_trusted_update_info(update: &WadlockUpdateInfo) -> bool {
    let Some(version) = Version::parse(&update.version) else {
        return false;
    };
    if version.is_prerelease() != update.prerelease {
        return false;
    }
    let tag = update.tag.trim();
    if tag.trim_start_matches(['v', 'V']) != update.version {
        return false;
    }
    if !tag
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        return false;
    }
    is_trusted_release_url(&update.html_url)
}

/// Pick the exact package asset for `package` from a cached update. The asset
/// name, repository download URL and published SHA-256 digest are all
/// validated; anything unexpected is rejected rather than guessed.
pub fn select_update_asset(
    update: &WadlockUpdateInfo,
    package: UpdatePackage,
) -> Result<&ReleaseAsset> {
    if !is_trusted_update_info(update) {
        bail!(
            "The cached WADlock update details are incomplete or invalid. Click Check now to refresh them."
        );
    }
    let name = package.asset_name(&update.version);
    let Some(asset) = update.assets.iter().find(|asset| asset.name == name) else {
        bail!(
            "WADlock {} doesn't include the {} package ({}). Try Check now or download it from the release page.",
            update.version,
            package.label(),
            name
        );
    };
    let expected_url = format!("{DOWNLOAD_URL_PREFIX}{}/{name}", update.tag.trim());
    if asset.browser_download_url != expected_url {
        bail!(
            "The {} download URL isn't the expected GitHub release asset URL.",
            package.label()
        );
    }
    if asset.sha256().is_none() {
        bail!(
            "GitHub didn't publish a SHA-256 digest for {}; WADlock will not install it.",
            name
        );
    }
    if asset.size == 0 {
        bail!(
            "The {} release asset reports an empty size.",
            package.label()
        );
    }
    Ok(asset)
}

/// True when `candidate` is a valid version newer than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

impl WadlockRelease {
    pub fn version(&self) -> String {
        self.tag_name
            .trim()
            .trim_start_matches(['v', 'V'])
            .to_string()
    }

    fn valid_for_updates(&self) -> bool {
        if self.draft {
            return false;
        }
        if Version::parse(&self.tag_name).is_none() {
            return false;
        }
        if !is_trusted_release_url(&self.html_url) {
            return false;
        }
        true
    }

    fn is_prerelease(&self) -> bool {
        self.prerelease
            || Version::parse(&self.tag_name).is_some_and(|version| version.is_prerelease())
    }

    fn info(&self) -> WadlockUpdateInfo {
        let notes = self
            .body
            .as_deref()
            .unwrap_or("")
            .trim()
            .chars()
            .take(MAX_NOTES_CHARS)
            .collect();
        let version = self.version();
        let asset_prefix = format!("wadlock-{version}-");
        let assets = self
            .assets
            .iter()
            .filter(|asset| asset.name.starts_with(&asset_prefix))
            .cloned()
            .collect();
        WadlockUpdateInfo {
            version,
            tag: self.tag_name.trim().to_string(),
            html_url: self.html_url.trim().to_string(),
            notes,
            published_at: self.published_at.clone(),
            prerelease: self.is_prerelease(),
            assets,
        }
    }
}

/// Fetch published WADlock releases from GitHub (newest first as returned by
/// the API). Drafts and malformed entries are ignored by `select_update`.
pub fn fetch_wadlock_releases() -> Result<Vec<WadlockRelease>> {
    let text = fetch_text(WADLOCK_RELEASES_URL, Some("application/vnd.github+json"))
        .context("Couldn't check GitHub for the latest WADlock release")?;
    let releases: Vec<WadlockRelease> = serde_json::from_str(&text)
        .context("GitHub returned an unexpected WADlock release description")?;
    if releases.is_empty() {
        bail!("No WADlock releases were published yet.");
    }
    Ok(releases)
}

/// Pick the newest eligible release newer than `current` for `channel`.
pub fn select_update(
    current: &str,
    releases: &[WadlockRelease],
    channel: UpdateChannel,
) -> Option<WadlockUpdateInfo> {
    let current_version = Version::parse(current)?;
    let mut best: Option<(Version, &WadlockRelease)> = None;
    for release in releases {
        if !release.valid_for_updates() {
            continue;
        }
        let Some(version) = Version::parse(&release.tag_name) else {
            continue;
        };
        if channel == UpdateChannel::Stable && release.is_prerelease() {
            continue;
        }
        if version <= current_version {
            continue;
        }
        let is_better = best
            .as_ref()
            .is_none_or(|(best_version, _)| version > *best_version);
        if is_better {
            best = Some((version, release));
        }
    }
    best.map(|(_, release)| release.info())
}

/// Plain-text preview of GitHub release notes for the compact in-app card.
///
/// GitHub returns Markdown; headings, bullet markers, links, emphasis, code
/// ticks and image/badge lines are simplified to clean text so the preview
/// does not show raw Markdown punctuation.
pub fn notes_excerpt(notes: &str, max_lines: usize, max_chars: usize) -> String {
    if max_lines == 0 || max_chars == 0 {
        return String::new();
    }
    let lines: Vec<String> = notes.lines().filter_map(markdown_preview_line).collect();
    let mut out = String::new();
    let mut used_lines = 0usize;
    for line in lines {
        if used_lines >= max_lines {
            append_ellipsis(&mut out, max_chars);
            break;
        }
        let sep = usize::from(!out.is_empty());
        let current = out.chars().count();
        let line_len = line.chars().count();
        if current + sep + line_len <= max_chars {
            if sep == 1 {
                out.push('\n');
            }
            out.push_str(&line);
            used_lines += 1;
        } else {
            let budget = max_chars.saturating_sub(current + sep);
            if out.is_empty() {
                out.extend(line.chars().take(max_chars.saturating_sub(1)));
                out.push('…');
            } else if budget >= 2 {
                out.push('\n');
                out.extend(line.chars().take(budget - 1));
                out.push('…');
            } else {
                append_ellipsis(&mut out, max_chars);
            }
            break;
        }
    }
    out
}

fn append_ellipsis(out: &mut String, max_chars: usize) {
    if out.is_empty() || out.ends_with('…') {
        return;
    }
    if out.chars().count() < max_chars {
        out.push('…');
    } else {
        let mut chars: Vec<char> = out.chars().collect();
        if let Some(last) = chars.last_mut() {
            *last = '…';
        }
        *out = chars.into_iter().collect();
    }
}

fn markdown_preview_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("<!--") {
        return None;
    }
    // Image-only and badge lines (for example `[![Build](...)](...)`).
    if trimmed.starts_with("![") || trimmed.starts_with("[![") {
        return None;
    }
    // Horizontal rules and Markdown table separators.
    if trimmed.chars().all(|c| matches!(c, '-' | '*' | '_' | ' '))
        || (trimmed.starts_with('|') && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')))
    {
        return None;
    }
    let mut line = trimmed;
    while let Some(rest) = line.strip_prefix('>') {
        line = rest.trim_start();
    }
    line = line.trim_start_matches('#').trim_start();
    let mut bullet = false;
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            bullet = true;
            line = rest.trim_start();
            break;
        }
    }
    if bullet {
        for checkbox in ["[ ] ", "[x] ", "[X] "] {
            if let Some(rest) = line.strip_prefix(checkbox) {
                line = rest;
                break;
            }
        }
    }
    let without_tags = strip_known_html_tags(line);
    let stripped = strip_inline_markdown(&without_tags);
    let cleaned = stripped
        .replace("**", "")
        .replace('*', "")
        .replace("__", "")
        .replace('`', "")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(if bullet {
        format!("• {collapsed}")
    } else {
        collapsed
    })
}

fn strip_known_html_tags(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<'
            && let Some(rel) = chars[i + 1..].iter().position(|&c| c == '>')
        {
            let end = i + 1 + rel;
            let inner: String = chars[i + 1..end].iter().collect();
            let name = inner
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('/')
                .to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "details" | "summary" | "br" | "p" | "div" | "sub" | "sup" | "img"
            ) {
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn strip_inline_markdown(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        // Images are dropped entirely; links keep only their label text.
        if chars[i] == '!'
            && chars.get(i + 1) == Some(&'[')
            && let Some((_, next)) = parse_markdown_link(&chars, i + 1)
        {
            i = next;
            continue;
        }
        if chars[i] == '['
            && let Some((label, next)) = parse_markdown_link(&chars, i)
        {
            out.push_str(&strip_inline_markdown(&label));
            i = next;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Parse `[label](target)` or `[label][ref]` starting at the opening `[`.
/// Returns the label text and the index just past the closing delimiter.
fn parse_markdown_link(chars: &[char], start: usize) -> Option<(String, usize)> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut label_end = None;
    for (index, &ch) in chars.iter().enumerate().skip(start) {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    label_end = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let label_end = label_end?;
    let delimiter = *chars.get(label_end + 1)?;
    let close = match delimiter {
        '(' => ')',
        '[' => ']',
        _ => return None,
    };
    let mut nested = 0usize;
    let mut end = None;
    for (index, &ch) in chars
        .iter()
        .enumerate()
        .skip(label_end + 1 + 1)
        .take(chars.len())
    {
        if ch == close {
            if nested == 0 {
                end = Some(index);
                break;
            }
            nested -= 1;
        } else if close == ')' && ch == '(' {
            nested += 1;
        }
    }
    let end = end?;
    let label: String = chars[start + 1..label_end].iter().collect();
    Some((label, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, draft: bool, body: &str) -> WadlockRelease {
        WadlockRelease {
            tag_name: tag.to_string(),
            html_url: format!("https://github.com/joschariedl/wadlock/releases/tag/{tag}"),
            name: Some(tag.to_string()),
            body: Some(body.to_string()),
            published_at: Some("2027-01-01T00:00:00Z".to_string()),
            prerelease,
            draft,
            assets: Vec::new(),
        }
    }

    #[test]
    fn semver_orders_beta_rc_and_stable_numerically() {
        assert!(is_newer_version("0.1.0-beta.10", "0.1.0-beta.9"));
        assert!(is_newer_version("0.1.0-beta.11", "0.1.0-beta.10"));
        assert!(is_newer_version("0.1.0-rc.1", "0.1.0-beta.99"));
        assert!(is_newer_version("0.1.0", "0.1.0-rc.9"));
        assert!(is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0-beta.9", "0.1.0-beta.10"));
        assert!(!is_newer_version("0.1.0-beta.10", "0.1.0-beta.10"));
        assert!(!is_newer_version("v0.1.0+build.1", "0.1.0"));
        assert!(!is_newer_version("not-a-version", "0.1.0"));
        assert!(is_trusted_release_url(
            "https://github.com/joschariedl/wadlock/releases/tag/v0.1.0"
        ));
        assert!(!is_trusted_release_url(
            "https://evil.example/releases/v0.1.0"
        ));
    }

    #[test]
    fn select_update_respects_channels_and_drafts() {
        let releases = vec![
            release("v0.1.0", true, false, "rc/stale channel flag"),
            release("v0.2.0-beta.2", true, false, "newest beta"),
            release("v0.2.0-beta.3", true, true, "draft ignored"),
            release("v0.1.0", false, false, "stable"),
        ];
        // A stable final 0.2.0 is not in the list here; Beta gets beta.2.
        let beta =
            select_update("0.1.0-beta.10", &releases, UpdateChannel::Beta).expect("beta update");
        assert_eq!(beta.version, "0.2.0-beta.2");
        assert!(beta.prerelease);
        assert_eq!(beta.notes, "newest beta");

        // Stable ignores prereleases and picks final 0.1.0 (newer than the
        // 0.1.0-beta.10 prerelease), never beta.2.
        let stable = select_update("0.1.0-beta.10", &releases, UpdateChannel::Stable)
            .expect("stable update");
        assert_eq!(stable.version, "0.1.0");
        assert!(!stable.prerelease);
        let stable = select_update(
            "0.1.0",
            &[release("v0.2.0", false, false, "stable")],
            UpdateChannel::Stable,
        )
        .expect("stable 0.2.0 update");
        assert_eq!(stable.version, "0.2.0");
        assert!(select_update("0.1.0", &releases, UpdateChannel::Stable).is_none());
        assert!(select_update("0.2.0", &releases, UpdateChannel::Beta).is_none());
    }

    #[test]
    fn malformed_or_untrusted_releases_are_ignored() {
        let mut bad_url = release("v0.2.0", false, false, "bad");
        bad_url.html_url = "https://evil.example/release".to_string();
        let mut bad_tag = release("v0.2.0", false, false, "bad");
        bad_tag.tag_name = "release-next".to_string();
        let releases = vec![
            bad_url,
            bad_tag,
            release("v0.1.0-beta.10", false, false, "ok"),
        ];
        assert!(select_update("0.1.0-beta.9", &releases, UpdateChannel::Beta).is_some());
        assert!(select_update("0.1.0-beta.10", &releases, UpdateChannel::Beta).is_none());
    }

    #[test]
    fn notes_excerpt_cleans_markdown_for_the_preview() {
        let notes = "# What's Changed\n\n[![Build](https://img.shields.io/badge/x)](https://example.com)\n* **Fixed** `foo` in [PR #12](https://github.com/x/y/pull/12)\n- [x] Plain _item_ and *italic* &amp;\n<details>\n<summary>More</summary>\n\n**Full Changelog**: https://github.com/x/y/compare/a...b";
        assert_eq!(
            notes_excerpt(notes, 10, 500),
            "What's Changed\n• Fixed foo in PR #12\n• Plain _item_ and italic &\nMore\nFull Changelog: https://github.com/x/y/compare/a...b"
        );
    }

    #[test]
    fn notes_excerpt_limits_lines_and_chars() {
        let notes = "line 1\nline 2\nline 3\nline 4";
        assert_eq!(notes_excerpt(notes, 2, 100), "line 1\nline 2…");
        assert_eq!(notes_excerpt(notes, 10, 10), "line 1\nli…");
        assert_eq!(notes_excerpt(notes, 1, 1), "…");
        assert_eq!(notes_excerpt("only one line", 5, 100), "only one line");
        assert_eq!(notes_excerpt("", 5, 100), "");
    }

    #[test]
    fn markdown_links_keep_labels_and_nested_brackets() {
        assert_eq!(
            strip_inline_markdown("see [the **notes**](https://example.com/a_(b)) now"),
            "see the **notes** now"
        );
        assert_eq!(
            strip_inline_markdown("before ![alt](img.png) after"),
            "before  after"
        );
        assert_eq!(strip_inline_markdown("[label][ref]"), "label");
    }

    fn update_with_asset(name: &str, url: &str, digest: Option<&str>) -> WadlockUpdateInfo {
        WadlockUpdateInfo {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            html_url: "https://github.com/joschariedl/wadlock/releases/tag/v0.2.0".into(),
            notes: String::new(),
            published_at: None,
            prerelease: false,
            assets: vec![ReleaseAsset {
                name: name.into(),
                browser_download_url: url.into(),
                size: 123,
                digest: digest.map(str::to_string),
            }],
        }
    }

    #[test]
    fn update_asset_selection_requires_exact_name_url_and_digest() {
        let name = "wadlock-0.2.0-linux-x86_64.AppImage";
        let url = format!("https://github.com/joschariedl/wadlock/releases/download/v0.2.0/{name}");
        let digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let good = update_with_asset(name, &url, Some(digest));
        assert!(is_trusted_update_info(&good));
        let asset = select_update_asset(&good, UpdatePackage::AppImage).expect("valid asset");
        assert_eq!(asset.name, name);
        let expected_hex = "a".repeat(64);
        assert_eq!(asset.sha256().as_deref(), Some(expected_hex.as_str()));

        // Wrong package name, wrong host/path, missing or malformed digest.
        assert!(select_update_asset(&good, UpdatePackage::WindowsZip).is_err());
        let wrong_url =
            update_with_asset(name, "https://evil.example/wadlock.AppImage", Some(digest));
        assert!(select_update_asset(&wrong_url, UpdatePackage::AppImage).is_err());
        let no_digest = update_with_asset(name, &url, None);
        assert!(select_update_asset(&no_digest, UpdatePackage::AppImage).is_err());
        let bad_digest = update_with_asset(name, &url, Some("sha256:nothex"));
        assert!(select_update_asset(&bad_digest, UpdatePackage::AppImage).is_err());
        let no_size = {
            let mut update = update_with_asset(name, &url, Some(digest));
            update.assets[0].size = 0;
            update
        };
        assert!(select_update_asset(&no_size, UpdatePackage::AppImage).is_err());

        // Cached metadata with a mismatched tag/prerelease flag is rejected.
        let bad_tag = {
            let mut update = update_with_asset(name, &url, Some(digest));
            update.tag = "v0.3.0".into();
            update
        };
        assert!(select_update_asset(&bad_tag, UpdatePackage::AppImage).is_err());
        let bad_pre = {
            let mut update = update_with_asset(name, &url, Some(digest));
            update.prerelease = true;
            update
        };
        assert!(select_update_asset(&bad_pre, UpdatePackage::AppImage).is_err());
    }

    #[test]
    fn release_info_keeps_only_matching_wadlock_assets() {
        let mut release = release("v0.2.0", false, false, "notes");
        release.assets = vec![
            ReleaseAsset {
                name: "wadlock-0.2.0-windows-x86_64.zip".into(),
                browser_download_url: "https://github.com/joschariedl/wadlock/releases/download/v0.2.0/wadlock-0.2.0-windows-x86_64.zip".into(),
                size: 10,
                digest: Some("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into()),
            },
            ReleaseAsset {
                name: "other-file.txt".into(),
                browser_download_url: "https://example.com/other-file.txt".into(),
                size: 1,
                digest: None,
            },
        ];
        let info = release.info();
        assert_eq!(info.assets.len(), 1);
        assert_eq!(info.assets[0].name, "wadlock-0.2.0-windows-x86_64.zip");
    }
}
