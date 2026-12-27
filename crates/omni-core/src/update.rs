//! Update checks: the request the app may make, what a release response
//! means, and what is remembered between checks. No UI and no network.
//!
//! The response is untrusted: only a newer stable version with the macOS
//! arm64 build is offered, only `https://github.com/` addresses are opened,
//! and the notes are bounded plain text.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const RELEASE_URL: &str = "https://api.github.com/repos/9erson/omni-pane/releases/latest";
/// The largest release response read.
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// The least time between automatic checks.
pub const CHECK_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

/// Whether an automatic check is due. The last check is counted when it was
/// made, not when it succeeded, so an offline Mac is asked once a day too.
pub fn due(enabled: bool, last_check_ms: Option<u64>, now_ms: u64) -> bool {
    enabled && last_check_ms.is_none_or(|last| last > now_ms || now_ms - last >= CHECK_INTERVAL_MS)
}

/// How much of the release notes is shown.
pub const NOTES_CAP: usize = 4_000;

/// The arguments of the one request: user configuration off (`--disable` must
/// come first), one protocol, no redirects, bounded in time and size, and no
/// header of ours but the `User-Agent`.
pub fn curl_args(url: &str, version: &str, protocols: &str) -> Vec<String> {
    let agent = format!("OmniPane/{version} (macOS; arm64)");
    let limit = MAX_RESPONSE_BYTES.to_string();
    [
        "--disable",
        "--silent",
        "--fail",
        "--connect-timeout",
        "10",
        "--max-time",
        "15",
        "--max-filesize",
        &limit,
        "--proto",
        protocols,
        "--header",
        "Accept:",
        "--user-agent",
        &agent,
        "--",
        url,
    ]
    .map(str::to_owned)
    .to_vec()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub download: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckResult {
    UpToDate,
    Available(Release),
    /// Not found, offline or malformed.
    Failed,
}

/// The longest version or tag read.
const VERSION_CAP: usize = 32;

fn version(text: &str) -> Option<[u64; 3]> {
    if text.len() > VERSION_CAP {
        return None;
    }
    let mut parts = text.split('.').map(|part| {
        (!part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0')))
        .then(|| part.parse::<u64>().ok())
        .flatten()
    });
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// Whether `offered` is a later release than `current`.
pub fn newer(offered: &str, current: &str) -> bool {
    matches!((version(offered), version(current)), (Some(a), Some(b)) if a > b)
}

/// An address the app will open: GitHub over HTTPS and nothing else.
pub fn openable(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    }) && address.starts_with("https://github.com/")
}

fn plain(notes: &str) -> String {
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    let mut text: String = notes
        .chars()
        .filter(|&c| c == '\n' || (!c.is_control() && !hidden(c)))
        .take(NOTES_CAP + 1)
        .collect();
    if text.chars().count() > NOTES_CAP {
        text.pop();
        text.push('…');
    }
    text.trim().to_owned()
}

/// What a response from [`RELEASE_URL`] means to the running `current`.
pub fn read_release(body: &[u8], current: &str) -> CheckResult {
    #[derive(Deserialize)]
    struct Response {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        html_url: String,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        #[serde(default)]
        browser_download_url: String,
    }
    if body.len() > MAX_RESPONSE_BYTES {
        return CheckResult::Failed;
    }
    let Ok(response) = serde_json::from_slice::<Response>(body) else {
        return CheckResult::Failed;
    };
    let Some(tag) = response.tag_name.strip_prefix('v') else {
        return CheckResult::Failed;
    };
    let stable = tag.split(['-', '+']).next().unwrap_or_default();
    if tag.len() > VERSION_CAP || version(stable).is_none() {
        return CheckResult::Failed;
    }
    if response.draft || response.prerelease || stable != tag || !newer(tag, current) {
        return CheckResult::UpToDate;
    }
    let name = format!("OmniPane-{tag}-macos-arm64.zip");
    let Some(asset) = response.assets.iter().find(|asset| asset.name == name) else {
        return CheckResult::UpToDate;
    };
    let download = [&asset.browser_download_url, &response.html_url]
        .into_iter()
        .find(|address| openable(address));
    match download {
        Some(download) => CheckResult::Available(Release {
            version: tag.to_owned(),
            notes: plain(response.body.as_deref().unwrap_or_default()),
            download: download.clone(),
        }),
        None => CheckResult::Failed,
    }
}

/// What is remembered between checks. App state, not a setting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    pub last_check_ms: Option<u64>,
    pub last_result: Option<CheckResult>,
    pub last_notified: Option<String>,
}

impl UpdateState {
    /// A missing or unreadable file is a state with nothing checked. A
    /// release the running `current` already has is no longer on offer.
    pub fn load(path: &Path, current: &str) -> Self {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        let read = std::fs::File::open(path)
            .and_then(|file| file.take(MAX_RESPONSE_BYTES as u64).read_to_end(&mut bytes));
        let mut state: Self = read
            .ok()
            .and_then(|_| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Some(CheckResult::Available(release)) = &state.last_result
            && !newer(&release.version, current)
        {
            state.last_result = Some(CheckResult::UpToDate);
        }
        state
    }

    /// The version on offer that has not been announced yet, now counted as
    /// announced.
    pub fn announce(&mut self) -> Option<String> {
        let Some(CheckResult::Available(release)) = &self.last_result else {
            return None;
        };
        if self.last_notified.as_ref() == Some(&release.version) {
            return None;
        }
        self.last_notified = Some(release.version.clone());
        self.last_notified.clone()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let staged = path.with_extension("staged");
        std::fs::write(&staged, serde_json::to_vec(self)?)?;
        std::fs::rename(staged, path)
    }
}

#[cfg(test)]
#[path = "update_test.rs"]
mod tests;
