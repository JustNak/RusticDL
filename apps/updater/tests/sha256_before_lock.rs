//! The real updater binary must reject a bad `--installer-path` hash before
//! it creates the single-instance lock or enters the progress-window path.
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

#[test]
fn installer_path_bad_sha256_exits_before_lock_and_window() {
    let bin = updater_bin();
    let scratch = std::env::temp_dir().join(format!(
        "rusticdl-updater-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&scratch).expect("scratch");
    // Master's helper lock lives under the private updater dir (XDG_STATE_HOME),
    // not a shared TMPDIR path.
    let lock_path = scratch
        .join("rusticdl")
        .join("updater")
        .join("rusticdl-updater.lock");

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(scratch.clone());

    let missing = "Update is missing SHA-256. Refuse to install an unverified archive.";
    let short =
        "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive.";
    let cases = [
        (
            vec!["--app-exe", "rusticdl.exe", "--installer-path", "setup.bin"],
            missing,
        ),
        (
            vec![
                "--app-exe",
                "rusticdl.exe",
                "--installer-path",
                "setup.bin",
                "--expected-sha256",
                "abcd",
            ],
            short,
        ),
    ];

    for (args, message) in cases {
        let output = Command::new(&bin)
            .args(&args)
            .env("TMPDIR", &scratch)
            .env("TMP", &scratch)
            .env("TEMP", &scratch)
            .env("XDG_STATE_HOME", &scratch)
            .env("XDG_RUNTIME_DIR", &scratch)
            .env("XDG_CACHE_HOME", &scratch)
            .env("HOME", &scratch)
            .output()
            .expect("run updater");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let code = output.status.code();
        let lock_exists = lock_path.exists();
        assert!(
            code == Some(1) && !lock_exists,
            "expected exit 1 and no lock file before the progress window for {args:?}; \
             got exit {code:?}, lock_exists={lock_exists}, stderr {stderr:?}"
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
}
