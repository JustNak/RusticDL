//! Download and verify the update package (NSIS setup on Windows, tarball on Linux).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, RANGE, USER_AGENT};
use reqwest::StatusCode;

use crate::ui::ProgressSink;
use crate::work::{ensure_private_dir, open_file_no_follow, private_updater_dir};

#[cfg(windows)]
const SETUP_ASSET_NAME: &str = "RusticDL-windows-x64-setup.exe";
#[cfg(target_os = "linux")]
const SETUP_ASSET_NAME: &str = "RusticDL-linux-x64.tar.gz";
#[cfg(target_os = "macos")]
const SETUP_ASSET_NAME: &str = "RusticDL-macos-arm64.tar.gz";
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
const SETUP_ASSET_NAME: &str = "RusticDL-update.bin";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(600);
const TCP_KEEPALIVE: Duration = Duration::from_secs(20);
const MAX_DOWNLOAD_ATTEMPTS: usize = 3;
const UI_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Refuse a download with no SHA-256, or with a value that is not 64 hex
/// characters. A valid value is returned in lowercase. The rule is the same
/// on every OS and runs before any download or directory is created.
pub(crate) fn require_expected_sha256(expected_sha256: Option<&str>) -> Result<String, String> {
    let value = expected_sha256
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "Update is missing SHA-256. Refuse to install an unverified archive.".to_string()
        })?;
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive."
                .to_string(),
        );
    }
    Ok(value.to_ascii_lowercase())
}

/// True when an HTTP status code is transient and worth retrying.
pub(crate) fn is_retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

pub fn download_installer(
    url: &str,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    progress: &dyn ProgressSink,
) -> Result<PathBuf, String> {
    // Validate SHA-256 requirement up front before spending bandwidth.
    let expected = require_expected_sha256(expected_sha256)?;
    let expected_hash = Some(expected.as_str());

    progress.set_status("Connecting to download server…".into());
    progress.set_detail(String::new());
    progress.set_progress_unknown();

    let client = http_client()?;
    let temp_dir = private_updater_dir()
        .map(|d| d.join("downloads"))
        .ok_or_else(|| "Could not resolve private updater download directory.".to_string())?;
    ensure_private_dir(&temp_dir)
        .map_err(|e| format!("Could not create private download folder: {e}"))?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let final_path = temp_dir.join(format!("{pid}-{stamp}-{SETUP_ASSET_NAME}"));
    let part_path = temp_dir.join(format!("{pid}-{stamp}-{SETUP_ASSET_NAME}.part"));

    let mut last_error = String::new();
    for attempt in 1..=MAX_DOWNLOAD_ATTEMPTS {
        if attempt > 1 {
            let backoff = Duration::from_secs(attempt as u64);
            progress.set_status(format!(
                "Retrying download (attempt {attempt}/{MAX_DOWNLOAD_ATTEMPTS})…"
            ));
            progress.set_detail(String::new());
            std::thread::sleep(backoff);
        }

        match download_attempt(&client, url, expected_size, &part_path, progress) {
            Ok(()) => {
                last_error.clear();
                break;
            }
            Err((err, retryable)) => {
                last_error = err;
                if !retryable || attempt == MAX_DOWNLOAD_ATTEMPTS {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(last_error);
                }
            }
        }
    }

    // Verify downloaded payload before promoting `.part` → final path.
    progress.set_status("Verifying download integrity…".into());
    progress.set_detail(String::new());
    progress.set_progress_unknown();

    if let Err(err) = verify_downloaded_file(&part_path, expected_size, expected_hash) {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    let _ = std::fs::remove_file(&final_path);
    if let Err(e) = std::fs::rename(&part_path, &final_path) {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!("Could not finalize downloaded installer: {e}"));
    }

    progress.set_progress_percent(100);
    Ok(final_path)
}

fn download_attempt(
    client: &reqwest::blocking::Client,
    url: &str,
    expected_size: Option<u64>,
    part_path: &Path,
    progress: &dyn ProgressSink,
) -> Result<(), (String, bool)> {
    let existing_len = std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let can_resume = existing_len > 0 && expected_size.is_none_or(|es| existing_len < es);

    let mut req = client.get(url).header(ACCEPT, "application/octet-stream");
    if can_resume {
        req = req.header(RANGE, format!("bytes={existing_len}-"));
    }

    let mut response = req
        .send()
        .map_err(|e| (format!("Download failed: {e}"), true))?;

    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE && can_resume {
        let _ = std::fs::remove_file(part_path);
        return Err(("Download resume range rejected; restarting.".into(), true));
    }
    if !status.is_success() {
        return Err((
            format!("Download failed with HTTP {status}."),
            is_retryable_status(status),
        ));
    }

    let resumed = can_resume && status == StatusCode::PARTIAL_CONTENT;
    let content_len = response.content_length().filter(|&n| n > 0);
    let (mut file, mut downloaded, total) = if resumed {
        let mut f = open_file_no_follow(part_path, false)
            .map_err(|e| (format!("Could not reopen partial installer: {e}"), false))?;
        f.seek(SeekFrom::End(0))
            .map_err(|e| (format!("Could not seek partial installer: {e}"), false))?;
        let total = content_len
            .map(|rem| existing_len.saturating_add(rem))
            .or(expected_size.filter(|&n| n > 0));
        (f, existing_len, total)
    } else {
        let _ = std::fs::remove_file(part_path);
        let f = open_file_no_follow(part_path, true)
            .map_err(|e| (format!("Could not create installer file: {e}"), false))?;
        let total = content_len.or(expected_size.filter(|&n| n > 0));
        (f, 0_u64, total)
    };

    let start_offset = downloaded;
    let started_at = Instant::now();
    let mut last_ui_tick = Instant::now() - UI_PROGRESS_INTERVAL;
    let mut buf = [0_u8; 64 * 1024];

    progress.set_status("Downloading update…".into());
    if let Some(total) = total {
        let pct = percent_of(downloaded, total);
        progress.set_progress_percent(pct);
    }

    let mut received_this_attempt: u64 = 0;
    loop {
        let n = response
            .read(&mut buf)
            .map_err(|e| (format!("Download interrupted: {e}"), true))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| (format!("Could not write installer: {e}"), false))?;
        downloaded = downloaded.saturating_add(n as u64);
        received_this_attempt = received_this_attempt.saturating_add(n as u64);

        let now = Instant::now();
        if now.duration_since(last_ui_tick) >= UI_PROGRESS_INTERVAL {
            last_ui_tick = now;
            emit_download_progress(progress, downloaded, total, start_offset, started_at);
        }
    }

    file.flush()
        .map_err(|e| (format!("Could not flush installer: {e}"), false))?;
    let _ = file.sync_all();
    drop(file);

    emit_download_progress(progress, downloaded, total, start_offset, started_at);

    if downloaded == 0 {
        return Err(("Downloaded installer is empty (0 bytes).".into(), true));
    }
    if let Some(cl) = content_len {
        if received_this_attempt != cl {
            return Err((
                format!(
                    "Download ended early ({} of {} received).",
                    format_bytes(received_this_attempt),
                    format_bytes(cl)
                ),
                true,
            ));
        }
    }
    Ok(())
}

fn emit_download_progress(
    progress: &dyn ProgressSink,
    downloaded: u64,
    total: Option<u64>,
    start_offset: u64,
    started_at: Instant,
) {
    let elapsed = started_at.elapsed().as_secs_f64();
    let session_bytes = downloaded.saturating_sub(start_offset);
    let speed_str = if elapsed >= 0.25 && session_bytes > 0 {
        let bps = session_bytes as f64 / elapsed;
        format!(" · {}/s", format_bytes(bps as u64))
    } else {
        String::new()
    };

    if let Some(total) = total {
        progress.set_progress_percent(percent_of(downloaded, total));
        progress.set_detail(format!(
            "{} / {}{}",
            format_bytes(downloaded),
            format_bytes(total),
            speed_str
        ));
    } else {
        progress.set_detail(format!("{}{}", format_bytes(downloaded), speed_str));
    }
}

fn percent_of(downloaded: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    (((downloaded.min(total) as f64) / (total as f64)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u32
}

pub(crate) fn verify_downloaded_file(
    path: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Downloaded installer is missing or unreadable: {e}"))?;
    let actual_len = meta.len();
    if actual_len == 0 {
        return Err("Downloaded installer is empty (0 bytes).".into());
    }
    if let Some(expected) = expected_size.filter(|&n| n > 0) {
        if actual_len != expected {
            return Err(format!(
                "Downloaded size mismatch: got {} ({actual_len} bytes), expected {} ({expected} bytes).\n\
The download may have been truncated. Try again or install manually from the release page.",
                format_bytes(actual_len),
                format_bytes(expected),
            ));
        }
    }

    #[cfg(windows)]
    verify_pe_header(path)?;

    if let Some(expected) = expected_sha256 {
        verify_sha256(path, expected)?;
    }
    Ok(())
}

/// Reject obviously non-executable payloads (e.g., HTML error/captive-portal pages)
/// before attempting to execute them as a Windows installer.
#[cfg(windows)]
pub(crate) fn verify_pe_header(path: &Path) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|e| format!("Could not read downloaded installer: {e}"))?;
    let mut magic = [0_u8; 2];
    file.read_exact(&mut magic)
        .map_err(|_| "Downloaded file is too small to be a valid Windows installer.".to_string())?;
    if &magic != b"MZ" {
        return Err(
            "Downloaded file is not a valid Windows executable (missing PE header).\n\
A proxy, firewall, or server error may have intercepted the download."
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};

    let mut file =
        File::open(path).map_err(|e| format!("Could not read downloaded archive: {e}"))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|e| format!("Could not hash downloaded archive: {e}"))?;
    let digest = hasher.finalize();
    let got: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    if !got.eq_ignore_ascii_case(expected) {
        return Err(format!(
            "SHA-256 mismatch for {}.\nExpected {expected}\nGot      {got}\n\
The download may be corrupt. Install manually from the release page.",
            path.display()
        ));
    }
    Ok(())
}

pub fn resolve_local_installer(
    path: &Path,
    expected_sha256: Option<&str>,
) -> Result<PathBuf, String> {
    let expected = require_expected_sha256(expected_sha256)?;
    if !path.is_file() {
        return Err(format!("Installer not found:\n{}", path.display()));
    }
    let meta =
        std::fs::metadata(path).map_err(|e| format!("Could not read installer metadata: {e}"))?;
    if meta.len() == 0 {
        return Err(format!("Installer file is empty:\n{}", path.display()));
    }
    verify_sha256(path, &expected)?;
    Ok(path.to_path_buf())
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static(concat!("RusticDL-Updater/", env!("CARGO_PKG_VERSION"))),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("application/octet-stream"));

    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .tcp_keepalive(Some(TCP_KEEPALIVE))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| format!("Could not create HTTP client: {e}"))
}

fn format_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let n = n as f64;
    if n >= GB {
        format!("{:.2} GB", n / GB)
    } else if n >= MB {
        format!("{:.1} MB", n / MB)
    } else if n >= KB {
        format!("{:.0} KB", n / KB)
    } else {
        format!("{n:.0} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn verify_sha256_accepts_matching_digest() {
        let dir = unique_temp_dir("sha256");
        let path = dir.join("payload.bin");
        std::fs::write(&path, b"rusticdl-sha256-fixture\n").expect("payload");
        verify_sha256(
            &path,
            "2f3c6d1c0b6a0c1d8b7f4a3e5c9d2a1b0e8f7c6d5a4b3c2d1e0f9a8b7c6d5e4f",
        )
        .expect_err("wrong hash must fail");
        let expected = {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(b"rusticdl-sha256-fixture\n");
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        verify_sha256(&path, &expected).expect("matching hash");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_sha256_is_rejected_on_every_platform() {
        for (label, value) in [("absent", None), ("blank", Some("   "))] {
            match require_expected_sha256(value) {
                Ok(got) => {
                    panic!("expected missing SHA-256 for {label}, got success {got:?}")
                }
                Err(err) => assert!(
                    err.contains("missing SHA-256"),
                    "expected missing SHA-256 for {label}, got {err}"
                ),
            }
        }
    }

    #[test]
    fn expected_sha256_is_accepted_when_present() {
        let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert_eq!(require_expected_sha256(Some(hash)).unwrap(), hash);
        assert_eq!(
            require_expected_sha256(Some(&format!("  {hash}  "))).unwrap(),
            hash
        );
        assert_eq!(
            require_expected_sha256(Some(&hash.to_ascii_uppercase())).unwrap(),
            hash
        );
    }

    #[test]
    fn expected_sha256_must_be_64_hex() {
        let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let long = format!("{hash}aa");
        let non_hex = "gggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggg";
        for (label, value) in [
            ("short", "abcd"),
            ("long", long.as_str()),
            ("non-hex", non_hex),
        ] {
            let err = match require_expected_sha256(Some(value)) {
                Ok(got) => panic!("expected 64 hex for {label}, got success {got}"),
                Err(err) => err,
            };
            assert_eq!(
                err,
                "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive.",
                "expected 64 hex for {label}, got {err}"
            );
        }
    }

    #[test]
    fn verify_downloaded_file_rejects_size_mismatch_and_empty() {
        let dir = unique_temp_dir("verify-size");
        let empty = dir.join("empty.exe");
        std::fs::write(&empty, b"").expect("empty");
        assert!(verify_downloaded_file(&empty, None, None)
            .unwrap_err()
            .contains("empty"));

        let short = dir.join("short.exe");
        std::fs::write(&short, b"MZ123456").expect("short");
        let err = verify_downloaded_file(&short, Some(1024), None).unwrap_err();
        assert!(err.contains("size mismatch"));
        verify_downloaded_file(&short, Some(8), None).expect("exact MZ payload passes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn verify_pe_header_rejects_html_error_page() {
        let dir = unique_temp_dir("pe-magic");
        let html = dir.join("error.exe");
        std::fs::write(&html, b"<html>502 Bad Gateway</html>").expect("html");
        let err = verify_pe_header(&html).unwrap_err();
        assert!(err.contains("PE header"));

        let pe = dir.join("real.exe");
        std::fs::write(&pe, b"MZ\x90\x00").expect("pe");
        verify_pe_header(&pe).expect("MZ header accepted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retryable_status_classification() {
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(is_retryable_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_retryable_status(StatusCode::NOT_FOUND));
        assert!(!is_retryable_status(StatusCode::FORBIDDEN));
    }

    #[test]
    fn resolve_local_installer_requires_sha256() {
        let dir = unique_temp_dir("local-sha");
        let file = dir.join("setup.exe");
        std::fs::write(&file, b"MZ-local-test").expect("write");
        let err = resolve_local_installer(
            &file,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
        )
        .unwrap_err();
        assert!(err.contains("SHA-256 mismatch"));
        let missing = resolve_local_installer(&file, None).expect_err("without hash must refuse");
        assert!(
            missing.contains("missing SHA-256"),
            "expected missing SHA-256, got {missing}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
