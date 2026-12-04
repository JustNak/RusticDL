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

/// This package has no library target, so Cargo does not set
/// `CARGO_BIN_EXE_rusticdl_updater`. The test binary lives in `target/<profile>/deps`,
/// and the updater it just built is `target/<profile>/rusticdl-updater`.
fn updater_bin() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_rusticdl_updater") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current exe");
    let bin = exe
        .parent()
        .and_then(|deps| deps.parent())
        .expect("target profile dir")
        .join("rusticdl-updater");
    assert!(
        bin.is_file(),
        "updater binary missing at {} (CARGO_BIN_EXE_rusticdl_updater was not set)",
        bin.display()
    );
    bin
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
    let lock_path = scratch.join("rusticdl-updater.lock");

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
