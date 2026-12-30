//! The real updater binary must reject a missing or malformed `--expected-sha256`
//! before it creates the single-instance lock, writes `updater.log`, or enters
//! the progress-window path.
//!
//! On Windows that rejection also opens a modal error dialog, which cannot
//! complete headless, so the process check runs where the lock is a file.

#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Cargo sets `CARGO_BIN_EXE_<bin name>` for integration tests of a package
/// with a `[[bin]]`. The updater binary is `rusticdl-updater`.
fn updater_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rusticdl-updater"))
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-updater-cli-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("scratch");
        Self { dir }
    }

    fn lock_path(&self) -> PathBuf {
        self.dir
            .join("rusticdl")
            .join("updater")
            .join("rusticdl-updater.lock")
    }

    fn log_path(&self) -> PathBuf {
        self.dir
            .join("rusticdl")
            .join("updater")
            .join("updater.log")
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(updater_bin())
            .args(args)
            .env("TMPDIR", &self.dir)
            .env("TMP", &self.dir)
            .env("TEMP", &self.dir)
            .env("XDG_STATE_HOME", &self.dir)
            .env("XDG_RUNTIME_DIR", &self.dir)
            .env("XDG_CACHE_HOME", &self.dir)
            .env("HOME", &self.dir)
            .output()
            .expect("run updater")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn assert_rejected_before_lock_and_log(scratch: &Scratch, args: &[&str], message: &str) {
    let output = scratch.run(args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code();
    let lock_exists = scratch.lock_path().exists();
    let log_exists = scratch.log_path().exists();
    assert!(
        code == Some(1) && !lock_exists && !log_exists,
        "expected exit 1, no lock, and no log for {args:?}; \
         got exit {code:?}, lock_exists={lock_exists}, log_exists={log_exists}, stderr {stderr:?}"
    );
    assert_eq!(
        stderr,
        format!("RusticDL Updater: {message}\n"),
        "expected exact error for {args:?}"
    );
    assert!(
        output.stdout.is_empty(),
        "stdout should stay empty, got {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn installer_path_bad_sha256_exits_before_lock_and_window() {
    let scratch = Scratch::new();
    let missing = "Update is missing SHA-256. Refuse to install an unverified archive.";
    let short =
        "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive.";
    assert_rejected_before_lock_and_log(
        &scratch,
        &["--app-exe", "rusticdl.exe", "--installer-path", "setup.bin"],
        missing,
    );
    assert_rejected_before_lock_and_log(
        &scratch,
        &[
            "--app-exe",
            "rusticdl.exe",
            "--installer-path",
            "setup.bin",
            "--expected-sha256",
            "abcd",
        ],
        short,
    );
}

#[test]
fn download_url_missing_sha256_exits_before_lock_and_log() {
    let scratch = Scratch::new();
    let missing = "Update is missing SHA-256. Refuse to install an unverified archive.";
    assert_rejected_before_lock_and_log(
        &scratch,
        &[
            "--app-exe",
            "rusticdl.exe",
            "--download-url",
            "http://127.0.0.1:9/setup.bin",
        ],
        missing,
    );
    assert_rejected_before_lock_and_log(
        &scratch,
        &[
            "--app-exe",
            "rusticdl.exe",
            "--download-url",
            "http://127.0.0.1:9/setup.bin",
            "--expected-sha256",
            "",
        ],
        missing,
    );
    assert_rejected_before_lock_and_log(
        &scratch,
        &[
            "--app-exe",
            "rusticdl.exe",
            "--download-url",
            "http://127.0.0.1:9/setup.bin",
            "--expected-sha256",
            "   ",
        ],
        missing,
    );
}
