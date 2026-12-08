//! Download the NSIS setup binary for apply.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};

use crate::private_dir::{self, RunDirGuard};
use crate::ui::ProgressSink;

#[cfg(windows)]
const SETUP_ASSET_NAME: &str = "RusticDL-windows-x64-setup.exe";
#[cfg(target_os = "linux")]
const SETUP_ASSET_NAME: &str = "RusticDL-linux-x64.tar.gz";
#[cfg(not(any(windows, target_os = "linux")))]
const SETUP_ASSET_NAME: &str = "RusticDL-update.bin";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(300);

/// Downloaded installer. Dropping this removes the private run directory.
pub(crate) struct InstallerFile {
    path: PathBuf,
    /// Owns the private run directory. `RunDirGuard`'s destructor removes it.
    #[allow(dead_code)]
    guard: Option<RunDirGuard>,
}

impl InstallerFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// A caller-supplied installer. Nothing is deleted on drop.
    pub(crate) fn local(path: PathBuf) -> Self {
        Self { path, guard: None }
    }
}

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

pub fn download_installer(
    url: &str,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    progress: &dyn ProgressSink,
) -> Result<InstallerFile, String> {
    let expected = require_expected_sha256(expected_sha256)?;

    progress.set_status("Downloading update…".into());
    progress.set_progress_unknown();

    let client = http_client()?;
    let mut response = client
        .get(url)
        .header(ACCEPT, "application/octet-stream")
        .send()
        .map_err(|e| format!("Download failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!("Download failed with HTTP {}.", response.status()));
    }

    let total = response
        .content_length()
        .or(expected_size)
        .filter(|&n| n > 0);

    let guard = RunDirGuard::create(&std::env::temp_dir())?;
    let installer_path = guard.path().join(SETUP_ASSET_NAME);
    let write_result = (|| -> Result<(), String> {
        let mut file = private_dir::create_new_file(&installer_path)?;

        let mut buf = [0_u8; 64 * 1024];
        let mut downloaded: u64 = 0;
        loop {
            let n = response
                .read(&mut buf)
                .map_err(|e| format!("Download interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("Could not write installer: {e}"))?;
            downloaded = downloaded.saturating_add(n as u64);
            if let Some(total) = total {
                let pct = ((downloaded.min(total) as f64 / total as f64) * 100.0).round() as u32;
                progress.set_progress_percent(pct.min(100));
                progress.set_status(format!(
                    "Downloading update… {} / {}",
                    format_bytes(downloaded),
                    format_bytes(total)
                ));
            } else {
                progress.set_status(format!("Downloading update… {}", format_bytes(downloaded)));
            }
        }
        file.flush()
            .map_err(|e| format!("Could not finalize installer: {e}"))?;
        drop(file);

        if !installer_path.is_file() {
            return Err("Download finished but installer file is missing.".into());
        }
        if let Some(total) = expected_size {
            if let Ok(meta) = std::fs::metadata(&installer_path) {
                if meta.len() != total {
                    progress.set_status(format!(
                        "Downloaded {} (expected {})",
                        format_bytes(meta.len()),
                        format_bytes(total)
                    ));
                }
            }
        }

        verify_sha256(&installer_path, &expected)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        drop(guard);
        return Err(err);
    }

    progress.set_progress_percent(100);
    Ok(InstallerFile {
        path: installer_path,
        guard: Some(guard),
    })
}

fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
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
    verify_sha256(path, &expected)?;
    Ok(path.to_path_buf())
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static("RusticDL-Updater/0.2"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/octet-stream"));

    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(READ_TIMEOUT)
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

    #[test]
    fn verify_sha256_accepts_matching_digest() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-sha256-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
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
    fn checksum_mismatch_is_rejected() {
        let scratch = std::env::temp_dir().join(format!(
            "rusticdl-mismatch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&scratch).expect("scratch");
        let guard = RunDirGuard::create(&scratch).expect("run dir");
        let dir = guard.path().to_path_buf();
        let path = dir.join("payload.bin");
        {
            let mut file = private_dir::create_new_file(&path).expect("payload");
            file.write_all(b"rusticdl-sha256-fixture\n").unwrap();
        }
        let err = match verify_sha256(
            &path,
            "0000000000000000000000000000000000000000000000000000000000000000",
        ) {
            Ok(()) => panic!(
                "expected SHA-256 mismatch for {}, got success",
                path.display()
            ),
            Err(err) => err,
        };
        assert!(
            err.contains("SHA-256 mismatch"),
            "expected SHA-256 mismatch, got {err}"
        );
        assert!(
            err.contains(&path.display().to_string()),
            "expected path {}, got {err}",
            path.display()
        );
        drop(guard);
        assert!(
            !dir.exists(),
            "run dir cleaned up after mismatch: {}",
            dir.display()
        );
        let legacy = scratch.join(private_dir::LEGACY_RUN_DIR_NAME);
        assert!(
            !legacy.exists(),
            "legacy path was created: {}",
            legacy.display()
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn downloaded_run_dir_is_cleaned_up_on_drop() {
        let scratch = std::env::temp_dir().join(format!(
            "rusticdl-drop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&scratch).expect("scratch");
        let guard = RunDirGuard::create(&scratch).expect("run dir");
        let dir = guard.path().to_path_buf();
        let path = dir.join("payload.bin");
        {
            let mut file = private_dir::create_new_file(&path).expect("payload");
            file.write_all(b"payload").unwrap();
        }
        let owned = InstallerFile {
            path,
            guard: Some(guard),
        };
        assert!(
            dir.is_dir(),
            "run dir missing before drop: {}",
            dir.display()
        );
        drop(owned);
        assert!(!dir.exists(), "run dir cleaned up: {}", dir.display());
        let _ = std::fs::remove_dir_all(&scratch);
    }

    struct NoopProgress;
    impl ProgressSink for NoopProgress {
        fn set_status(&self, _text: String) {}
        fn set_progress_percent(&self, _percent: u32) {}
        fn set_progress_unknown(&self) {}
    }

    const BODY: &[u8] = b"rusticdl-sha256-fixture\n";
    const FIXED_MISMATCH_DIR: &str = "rusticdl-update-sha256-mismatch";

    /// `download_installer` creates `rusticdl-update-*` directly in the temp dir.
    fn temp_lock() -> std::sync::MutexGuard<'static, ()> {
        static TEMP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TEMP_LOCK.lock().unwrap()
    }

    /// Serves one HTTP response. `hits` increments when a client connects.
    fn spawn_one_response(
        body: &'static [u8],
    ) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_thread = Arc::clone(&hits);
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            hits_thread.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        });
        (port, hits)
    }

    fn unblock_listener(port: u16) {
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    }

    fn temp_run_dirs() -> Vec<String> {
        let mut names = Vec::new();
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return names;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("rusticdl-update-") {
                names.push(name);
            }
        }
        names.sort();
        names
    }

    #[test]
    fn download_missing_sha256_makes_no_request_and_no_run_dir() {
        use std::sync::atomic::Ordering;

        let _lock = temp_lock();

        let (port, hits) = spawn_one_response(BODY);
        let url = format!("http://127.0.0.1:{port}/{SETUP_ASSET_NAME}");
        let before = temp_run_dirs();
        for (label, sha) in [("absent", None), ("blank", Some("   "))] {
            let err = match download_installer(&url, None, sha, &NoopProgress) {
                Ok(file) => panic!(
                    "expected missing SHA-256 for {label}, got success {}",
                    file.path().display()
                ),
                Err(err) => err,
            };
            assert!(
                err.contains("missing SHA-256"),
                "expected missing SHA-256 for {label}, got {err}"
            );
            assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "HTTP request was made to {url} for {label}"
            );
            let after = temp_run_dirs();
            assert_eq!(
                before, after,
                "rusticdl-update-* dir appeared for {label}: before {before:?} after {after:?}"
            );
        }
        unblock_listener(port);
    }

    #[test]
    fn download_checksum_mismatch_removes_run_dir() {
        let _lock = temp_lock();
        let dir = std::env::temp_dir().join(FIXED_MISMATCH_DIR);
        let _ = std::fs::remove_dir_all(&dir);
        private_dir::set_fixed_run_name(Some(FIXED_MISMATCH_DIR));
        struct ClearFixedName;
        impl Drop for ClearFixedName {
            fn drop(&mut self) {
                private_dir::set_fixed_run_name(None);
            }
        }
        let _clear = ClearFixedName;

        let (port, _hits) = spawn_one_response(BODY);
        let url = format!("http://127.0.0.1:{port}/{SETUP_ASSET_NAME}");
        let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
        let err = match download_installer(&url, None, Some(wrong), &NoopProgress) {
            Ok(file) => panic!(
                "expected SHA-256 mismatch for {}, got success",
                file.path().display()
            ),
            Err(err) => err,
        };
        let got = {
            use sha2::{Digest, Sha256};
            Sha256::digest(BODY)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let file = dir.join(SETUP_ASSET_NAME);
        let expected = format!(
            "SHA-256 mismatch for {}.\nExpected {wrong}\nGot      {got}\n\
The download may be corrupt. Install manually from the release page.",
            file.display()
        );
        assert_eq!(err, expected, "expected {expected}, got {err}");
        assert!(!dir.exists(), "run dir cleaned up: {}", dir.display());
    }

    #[test]
    fn download_rejects_sha256_that_is_not_64_hex_before_request() {
        use std::sync::atomic::Ordering;

        let _lock = temp_lock();
        let (port, hits) = spawn_one_response(BODY);
        let url = format!("http://127.0.0.1:{port}/{SETUP_ASSET_NAME}");
        let before = temp_run_dirs();
        let err = match download_installer(&url, None, Some("not-a-sha256"), &NoopProgress) {
            Ok(file) => panic!("expected 64 hex, got success {}", file.path().display()),
            Err(err) => err,
        };
        assert_eq!(
            err,
            "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive.",
            "expected 64 hex, got {err}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "HTTP request was made to {url}"
        );
        assert_eq!(
            before,
            temp_run_dirs(),
            "rusticdl-update-* dir appeared for a rejected hash"
        );
        unblock_listener(port);
    }
}
