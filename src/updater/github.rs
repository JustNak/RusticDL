use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};
use serde::Deserialize;

use super::version::{is_nightly_version, normalize_version, should_offer_on_channel};
use crate::branding::{
    update_asset_name, APP_NAME, APP_VERSION, CHECKSUMS_ASSET_NAME, GITHUB_OWNER, GITHUB_REPO,
    LINUX_TARBALL_ASSET_NAME, MACOS_TARBALL_ASSET_NAME, SETUP_ASSET_NAME,
};
use crate::settings::UpdateChannel;

/// GitHub API: latest stable (non-prerelease) release for this project.
pub fn latest_release_api() -> String {
    format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest")
}

/// GitHub API: recent releases list (used to find nightly builds).
pub fn releases_list_api() -> String {
    format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases?per_page=100")
}

/// Human-facing latest stable release page.
pub fn latest_release_page() -> String {
    format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest")
}

/// Human-facing releases list (stable + nightly pre-releases).
pub fn releases_page() -> String {
    format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases")
}
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const NOTES_MAX_CHARS: usize = 4_000;

/// Result of comparing the running build to GitHub's latest release.
#[derive(Debug, Clone)]
pub enum UpdateCheck {
    /// Installed version is already the latest (or newer, e.g. dev builds).
    UpToDate {
        #[allow(dead_code)]
        current: String,
        #[allow(dead_code)]
        latest: String,
    },
    /// A newer release is available.
    Available(UpdateInfo),
}

/// Metadata for an installable update.
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    /// GitHub release title (reserved for richer update UI).
    #[allow(dead_code)]
    pub release_name: String,
    pub html_url: String,
    /// Truncated release body from GitHub (reserved for richer update UI).
    #[allow(dead_code)]
    pub notes: Option<String>,
    pub setup_download_url: String,
    pub setup_size: Option<u64>,
    /// SHA-256 of this OS's update asset from `SHA256SUMS`.
    ///
    /// Required on every platform before an update is offered. A release with
    /// no `SHA256SUMS` asset, or a listing that does not name this asset, fails
    /// the check. A listed `SHA256SUMS` that fails to download also fails.
    pub setup_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    name: Option<String>,
    html_url: String,
    body: Option<String>,
    assets: Vec<GhAsset>,
    draft: bool,
    prerelease: bool,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// Query GitHub for the latest release on `channel` and compare to this build.
pub async fn check_for_update(channel: UpdateChannel) -> Result<UpdateCheck, String> {
    let client = github_client()?;
    let release = match channel {
        UpdateChannel::Stable => fetch_stable_release(&client).await?,
        UpdateChannel::Nightly => fetch_nightly_release(&client).await?,
    };
    compare_release(&client, release, channel).await
}

async fn fetch_stable_release(client: &reqwest::Client) -> Result<GhRelease, String> {
    let response = client
        .get(latest_release_api())
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let snippet = body.chars().take(160).collect::<String>();
        return Err(format!(
            "GitHub returned {status} while checking for updates. {snippet}"
        ));
    }

    let release: GhRelease = response
        .json()
        .await
        .map_err(|e| format!("Could not parse GitHub release response: {e}"))?;

    if release.draft {
        return Err("Latest GitHub release is still a draft.".into());
    }

    Ok(release)
}

async fn fetch_nightly_release(client: &reqwest::Client) -> Result<GhRelease, String> {
    let response = client
        .get(releases_list_api())
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let snippet = body.chars().take(160).collect::<String>();
        return Err(format!(
            "GitHub returned {status} while checking for nightly updates. {snippet}"
        ));
    }

    let releases: Vec<GhRelease> = response
        .json()
        .await
        .map_err(|e| format!("Could not parse GitHub releases list: {e}"))?;

    releases
        .into_iter()
        .find(is_published_nightly)
        .ok_or_else(|| {
            format!(
                "No Nightly build with “{}” was found on GitHub.",
                update_asset_name()
            )
        })
}

fn is_published_nightly(release: &GhRelease) -> bool {
    !release.draft
        && release.prerelease
        && is_nightly_version(&release.tag_name)
        && release
            .assets
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(update_asset_name()))
}

async fn compare_release(
    client: &reqwest::Client,
    release: GhRelease,
    channel: UpdateChannel,
) -> Result<UpdateCheck, String> {
    let latest_raw = release.tag_name.trim();
    let latest = normalize_version(latest_raw);
    let current = normalize_version(APP_VERSION);

    if !should_offer_on_channel(&latest, &current, channel) {
        return Ok(UpdateCheck::UpToDate {
            current: current.clone(),
            latest,
        });
    }

    let asset_name = update_asset_name();
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(asset_name))
        .ok_or_else(|| {
            format!(
                "Release (v{latest}) has no “{asset_name}” asset. Open the release page instead."
            )
        })?;

    let setup_sha256 = fetch_setup_sha256(client, &release, asset_name).await?;

    let notes = release
        .body
        .as_ref()
        .map(|b| b.trim())
        .filter(|b| !b.is_empty())
        .map(|b| truncate_notes(b, NOTES_MAX_CHARS));

    Ok(UpdateCheck::Available(UpdateInfo {
        current_version: current,
        latest_version: latest,
        release_name: release
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("{APP_NAME} {latest_raw}")),
        html_url: release.html_url,
        notes,
        setup_download_url: asset.browser_download_url.clone(),
        setup_size: Some(asset.size),
        setup_sha256: Some(setup_sha256),
    }))
}

async fn fetch_setup_sha256(
    client: &reqwest::Client,
    release: &GhRelease,
    asset_name: &str,
) -> Result<String, String> {
    setup_sha256_from_loaded(load_sha256sums_text(client, release).await, asset_name)
}

/// Map a `SHA256SUMS` load result.
///
/// `Ok(None)` means the release listed no checksums asset. `Err` is a fetch or
/// body-read failure for a listed asset and fails the check.
fn setup_sha256_from_loaded(
    loaded: Result<Option<String>, String>,
    asset_name: &str,
) -> Result<String, String> {
    resolve_setup_sha256(loaded?.as_deref(), asset_name)
}

async fn load_sha256sums_text(
    client: &reqwest::Client,
    release: &GhRelease,
) -> Result<Option<String>, String> {
    let Some(sums) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_ASSET_NAME))
    else {
        return Ok(None);
    };

    let response = client
        .get(&sums.browser_download_url)
        .send()
        .await
        .map_err(|e| format!("Could not download SHA256SUMS: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "GitHub returned {} while downloading SHA256SUMS.",
            response.status()
        ));
    }
    let text = response
        .text()
        .await
        .map_err(|e| format!("Could not read SHA256SUMS: {e}"))?;
    Ok(Some(text))
}

/// Resolve the hash for `asset_name` from an optional `SHA256SUMS` body.
///
/// `sums_text` is `None` when the release has no checksums asset. That case and
/// a listing that does not name `asset_name` both fail closed on every platform.
/// Fetch errors are not `None`; they fail before this.
pub fn resolve_setup_sha256(sums_text: Option<&str>, asset_name: &str) -> Result<String, String> {
    let text = sums_text.ok_or_else(|| {
        "Release has no SHA256SUMS asset. Refuse to install an unverified update.".to_string()
    })?;
    parse_sha256sums(text, asset_name)?.ok_or_else(|| {
        format!(
            "SHA256SUMS has no entry for {asset_name}. Refuse to install an unverified archive."
        )
    })
}

/// Parse a GNU `sha256sum` listing and return the hash for `file_name`.
///
/// Two lines for the same basename fail closed. A fetch error never reaches here.
pub fn parse_sha256sums(text: &str, file_name: &str) -> Result<Option<String>, String> {
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let name = name.trim_start_matches('*');
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base.eq_ignore_ascii_case(file_name) {
            if found.is_some() {
                return Err(format!(
                    "SHA256SUMS lists {file_name} more than once. Refuse to install an unverified archive."
                ));
            }
            found = Some(hash.to_ascii_lowercase());
        }
    }
    Ok(found)
}

/// Open the releases list in the default browser (includes nightly pre-releases).
pub fn open_release_page() -> Result<(), String> {
    open_url(&releases_page())
}

pub fn open_url(url: &str) -> Result<(), String> {
    open::that(url).map_err(|e| format!("Could not open browser: {e}"))
}

fn github_client() -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(&format!("{APP_NAME}/{APP_VERSION}"))
            .unwrap_or_else(|_| HeaderValue::from_static("RusticDL")),
    );
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        "X-GitHub-Api-Version",
        HeaderValue::from_static("2022-11-28"),
    );

    reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| format!("Could not create HTTP client: {e}"))
}

fn truncate_notes(notes: &str, max_chars: usize) -> String {
    let trimmed = notes.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_point_at_github() {
        let api = latest_release_api();
        let page = latest_release_page();
        let list = releases_page();
        assert!(api.contains(GITHUB_OWNER));
        assert!(api.contains(GITHUB_REPO));
        assert!(api.ends_with("/releases/latest"));
        assert!(page.contains("github.com"));
        assert!(page.contains(GITHUB_REPO));
        assert!(list.ends_with("/releases"));
        assert!(releases_list_api().contains("per_page=100"));
        assert!(SETUP_ASSET_NAME.ends_with(".exe"));
        assert!(LINUX_TARBALL_ASSET_NAME.ends_with(".tar.gz"));
        assert!(MACOS_TARBALL_ASSET_NAME.ends_with(".tar.gz"));
        assert_eq!(CHECKSUMS_ASSET_NAME, "SHA256SUMS");
        assert!(!APP_VERSION.is_empty());
        assert_eq!(APP_VERSION, env!("CARGO_PKG_VERSION"));
    }

    const TARBALL_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SETUP_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn tarball_only_sums() -> String {
        format!("{TARBALL_HASH}  {LINUX_TARBALL_ASSET_NAME}\n")
    }

    fn windows_setup_sums() -> String {
        format!("{SETUP_HASH}  {SETUP_ASSET_NAME}\n")
    }

    #[test]
    fn parse_sha256sums_matches_basename() {
        let text = format!(
            "\
# comment
{TARBALL_HASH}  {LINUX_TARBALL_ASSET_NAME}
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *other.bin
"
        );
        assert_eq!(
            parse_sha256sums(&text, LINUX_TARBALL_ASSET_NAME)
                .expect("parse")
                .as_deref(),
            Some(TARBALL_HASH)
        );
        assert!(parse_sha256sums(&text, SETUP_ASSET_NAME)
            .expect("parse")
            .is_none());
    }

    #[test]
    fn parse_sha256sums_reads_appended_windows_setup_line() {
        let merged = format!("{}{}", tarball_only_sums(), windows_setup_sums());
        assert_eq!(
            parse_sha256sums(&merged, LINUX_TARBALL_ASSET_NAME)
                .expect("parse")
                .as_deref(),
            Some(TARBALL_HASH)
        );
        assert_eq!(
            parse_sha256sums(&merged, SETUP_ASSET_NAME)
                .expect("parse")
                .as_deref(),
            Some(SETUP_HASH)
        );
    }

    #[test]
    fn duplicate_sha256sums_line_is_rejected() {
        let listed_twice = format!(
            "{SETUP_HASH}  {SETUP_ASSET_NAME}\n{TARBALL_HASH}  {}\n",
            SETUP_ASSET_NAME.to_ascii_lowercase()
        );
        let expected = format!(
            "SHA256SUMS lists {SETUP_ASSET_NAME} more than once. Refuse to install an unverified archive."
        );
        let err =
            parse_sha256sums(&listed_twice, SETUP_ASSET_NAME).expect_err("two lines for one asset");
        assert_eq!(err, expected, "expected {expected}, got {err}");
        let err = match resolve_setup_sha256(Some(&listed_twice), SETUP_ASSET_NAME) {
            Ok(got) => panic!("expected {expected}, got success {got}"),
            Err(err) => err,
        };
        assert_eq!(err, expected, "expected {expected}, got {err}");
    }

    #[test]
    fn setup_exe_line_is_accepted() {
        let merged = format!("{}{}", tarball_only_sums(), windows_setup_sums());
        let hash = resolve_setup_sha256(Some(&merged), SETUP_ASSET_NAME)
            .expect("setup.exe line must verify");
        assert_eq!(hash, SETUP_HASH);
    }

    /// One HTTP response, same shape as the updater's download fixture.
    fn spawn_http_status(status: u16, reason: &str, body: &[u8]) -> u16 {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let reason = reason.to_string();
        let body = body.to_vec();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let mut got = Vec::new();
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        got.extend_from_slice(&buf[..n]);
                        if got.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        });
        port
    }

    #[tokio::test]
    async fn listed_sha256sums_fetch_error_fails() {
        let expected = "GitHub returned 502 Bad Gateway while downloading SHA256SUMS.";
        let port = spawn_http_status(502, "Bad Gateway", b"");
        let release = GhRelease {
            tag_name: "v9.9.9".into(),
            name: None,
            html_url: format!("http://127.0.0.1:{port}/release"),
            body: None,
            assets: vec![GhAsset {
                name: CHECKSUMS_ASSET_NAME.into(),
                browser_download_url: format!("http://127.0.0.1:{port}/SHA256SUMS"),
                size: 0,
            }],
            draft: false,
            prerelease: false,
        };
        let client = github_client().expect("client");
        let err = match fetch_setup_sha256(&client, &release, SETUP_ASSET_NAME).await {
            Ok(got) => panic!("expected {expected}, got success {got}"),
            Err(err) => err,
        };
        assert_eq!(err, expected, "expected {expected}, got {err}");
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    }

    #[test]
    fn missing_checksum_is_rejected_for_windows_and_linux_assets() {
        let unrelated =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other.bin\n";
        for asset in [
            SETUP_ASSET_NAME,
            LINUX_TARBALL_ASSET_NAME,
            MACOS_TARBALL_ASSET_NAME,
        ] {
            let missing = match resolve_setup_sha256(None, asset) {
                Ok(got) => panic!("expected no SHA256SUMS for {asset}, got success {got:?}"),
                Err(err) => err,
            };
            assert!(
                missing.contains("no SHA256SUMS"),
                "asset {asset}: expected no SHA256SUMS, got {missing}"
            );
            let unlisted = match resolve_setup_sha256(Some(unrelated), asset) {
                Ok(got) => panic!("expected no entry for {asset}, got success {got:?}"),
                Err(err) => err,
            };
            assert!(
                unlisted.contains("no entry for"),
                "asset {asset}: expected no entry for, got {unlisted}"
            );
            assert!(
                unlisted.contains(asset),
                "asset {asset}: error should name it, got {unlisted}"
            );
        }
    }

    #[test]
    fn linux_still_requires_tarball_line() {
        let err = resolve_setup_sha256(None, LINUX_TARBALL_ASSET_NAME)
            .expect_err("Linux must refuse a missing SHA256SUMS");
        assert!(
            err.contains("no SHA256SUMS"),
            "expected no SHA256SUMS, got {err}"
        );
        let err = resolve_setup_sha256(Some(&windows_setup_sums()), LINUX_TARBALL_ASSET_NAME)
            .expect_err("Linux must refuse a listing with no tarball line");
        assert!(
            err.contains("no entry for"),
            "expected no entry for, got {err}"
        );
        assert!(err.contains(LINUX_TARBALL_ASSET_NAME), "{err}");
        let hash = resolve_setup_sha256(Some(&tarball_only_sums()), LINUX_TARBALL_ASSET_NAME)
            .expect("Linux accepts a tarball line");
        assert_eq!(hash, TARBALL_HASH);
    }

    #[cfg(unix)]
    #[test]
    fn merge_sha256sums_script_appends_windows_without_dropping_tarball() {
        use std::process::Command;

        let script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("scripts/merge-sha256sums.sh");
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-sha256sums-merge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let dest = dir.join("SHA256SUMS");
        let extra = dir.join("SHA256SUMS.windows");
        let colliding_tarball_hash =
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let extra_text = format!(
            "{}{colliding_tarball_hash}  {LINUX_TARBALL_ASSET_NAME}\n",
            windows_setup_sums()
        );
        std::fs::write(&dest, tarball_only_sums()).expect("dest");
        std::fs::write(&extra, extra_text).expect("extra");
        let status = Command::new("bash")
            .arg(&script)
            .arg(&dest)
            .arg(&extra)
            .status()
            .expect("run merge-sha256sums.sh");
        assert!(status.success(), "merge-sha256sums.sh failed: {status}");
        let merged = std::fs::read_to_string(&dest).expect("merged");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            parse_sha256sums(&merged, LINUX_TARBALL_ASSET_NAME)
                .expect("parse")
                .as_deref(),
            Some(TARBALL_HASH),
            "existing dest tarball line must win"
        );
        assert_eq!(
            parse_sha256sums(&merged, SETUP_ASSET_NAME)
                .expect("parse")
                .as_deref(),
            Some(SETUP_HASH)
        );
        assert_eq!(
            merged
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count(),
            2
        );
    }
}
