//! RusticDL Updater — dedicated process that applies an update and relaunches the app.
//! Invoked by the main app after the user clicks Update:
//! 1. Show a sleek, RusticDL-themed progress card.
//! 2. Download & verify the update package (or validate a local path).
//! 3. Close any running RusticDL + native-host processes and verify files are unlocked.
//! 4. Run the installer silently (`/S /D=<install_dir>`, no `/R` — we own relaunch).
//! 5. Relaunch RusticDL cleanly once after installation completes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod args;
mod download;
mod install;
mod process;
mod ui;
mod work;

use args::UpdaterArgs;
use ui::UiConfig;
use work::{init_log, log_line, run_update, UpdateOutcome};

const EXIT_OK: i32 = 0;
const EXIT_BAD_ARGS: i32 = 1;
const EXIT_WAIT_TIMEOUT: i32 = 2;
const EXIT_DOWNLOAD: i32 = 3;
const EXIT_INSTALL: i32 = 4;
const EXIT_RELAUNCH: i32 = 5;
const EXIT_ALREADY_RUNNING: i32 = 6;

fn main() {
    let args = match UpdaterArgs::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("RusticDL Updater: {message}");
            #[cfg(windows)]
            ui::show_error_message("RusticDL Updater", &message, None);
            std::process::exit(EXIT_BAD_ARGS);
        }
    };

    if let Err(message) = validate_sha256_args(&args) {
        eprintln!("RusticDL Updater: {message}");
        #[cfg(windows)]
        ui::show_error_message("RusticDL Updater", &message, None);
        std::process::exit(EXIT_BAD_ARGS);
    }

    if !process::try_acquire_single_instance() {
        let message = "An update is already in progress.";
        eprintln!("RusticDL Updater: {message}");
        #[cfg(windows)]
        ui::show_error_message("RusticDL Updater", message, None);
        std::process::exit(EXIT_ALREADY_RUNNING);
    }

    init_log(&args);

    let version_badge =
        format_version_badge(args.from_version.as_deref(), args.to_version.as_deref());
    let config = UiConfig {
        title: "Updating RusticDL".to_string(),
        version_badge,
        release_page: args.release_page.clone(),
        theme_hint: args.theme.clone(),
        accent_hint: args.accent.clone(),
    };

    let outcome = ui::run_with_progress_window(
        &config,
        {
            let args = args.clone();
            move |progress| run_update(&args, progress)
        },
        |outcome| outcome.error_message(),
    );

    let code = match outcome {
        UpdateOutcome::Success => EXIT_OK,
        UpdateOutcome::WaitTimeout => EXIT_WAIT_TIMEOUT,
        UpdateOutcome::DownloadFailed(_) => EXIT_DOWNLOAD,
        UpdateOutcome::InstallFailed(_) => EXIT_INSTALL,
        UpdateOutcome::RelaunchFailed(_) => EXIT_RELAUNCH,
    };

    if let Some(message) = outcome.error_message() {
        log_line(&format!("finished with error (exit={code}): {message}"));
        eprintln!("RusticDL Updater: {message}");
        // On Windows, the error was already shown in the themed updater card before
        // the window closed. Relaunch the existing app if it is still intact so the
        // user is not left without RusticDL after a cancelled/failed update.
        if matches!(
            outcome,
            UpdateOutcome::DownloadFailed(_) | UpdateOutcome::InstallFailed(_)
        ) && args.app_exe.is_file()
        {
            let _ = install::relaunch_app(&args.app_exe);
        }
    } else {
        log_line("finished successfully (exit=0)");
    }

    std::process::exit(code);
}

/// Check `--expected-sha256` before the single-instance lock, the log file, or
/// the progress window. Every mode (download URL and local installer) requires
/// a valid 64-hex hash. Missing, empty, and blank values all fail closed.
fn validate_sha256_args(args: &UpdaterArgs) -> Result<(), String> {
    download::require_expected_sha256(args.expected_sha256.as_deref()).map(|_| ())
}

fn format_version_badge(from: Option<&str>, to: Option<&str>) -> Option<String> {
    fn clean(v: &str) -> &str {
        let t = v.trim();
        let t = t
            .strip_prefix('v')
            .or_else(|| t.strip_prefix('V'))
            .unwrap_or(t);
        t.trim()
    }
    match (
        from.map(clean).filter(|s| !s.is_empty()),
        to.map(clean).filter(|s| !s.is_empty()),
    ) {
        (Some(f), Some(t)) if f != t => Some(format!("v{f}  →  v{t}")),
        (_, Some(t)) => Some(format!("v{t}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_path_without_sha256_is_rejected_before_the_lock() {
        let args =
            UpdaterArgs::parse(["--app-exe", "rusticdl.exe", "--installer-path", "setup.bin"])
                .unwrap();
        let err = validate_sha256_args(&args).expect_err("missing hash");
        assert_eq!(
            err,
            "Update is missing SHA-256. Refuse to install an unverified archive."
        );
    }

    #[test]
    fn download_url_without_sha256_is_rejected_before_the_lock() {
        let missing = "Update is missing SHA-256. Refuse to install an unverified archive.";
        for (label, extra) in [
            ("absent", Vec::<&str>::new()),
            ("empty", vec!["--expected-sha256", ""]),
            ("blank", vec!["--expected-sha256", "   "]),
        ] {
            let mut argv = vec![
                "--app-exe",
                "rusticdl.exe",
                "--download-url",
                "http://127.0.0.1:9/setup.bin",
            ];
            argv.extend(extra);
            let args = UpdaterArgs::parse(argv).expect(label);
            let err = validate_sha256_args(&args).expect_err(label);
            assert_eq!(
                err, missing,
                "expected missing SHA-256 for {label}, got {err}"
            );
        }
    }

    #[test]
    fn malformed_expected_sha256_is_rejected_before_the_lock() {
        let err = UpdaterArgs::parse([
            "--app-exe",
            "rusticdl.exe",
            "--download-url",
            "http://127.0.0.1/setup.bin",
            "--expected-sha256",
            "abcd",
        ])
        .expect_err("short hash");
        assert_eq!(
            err,
            "Update SHA-256 must be 64 hex characters. Refuse to install an unverified archive."
        );
    }

    #[test]
    fn version_badge_formats_cleanly() {
        assert_eq!(
            format_version_badge(Some("0.3.7"), Some("0.3.8")).as_deref(),
            Some("v0.3.7  →  v0.3.8")
        );
        assert_eq!(
            format_version_badge(Some("v0.3.7"), Some("v0.3.8")).as_deref(),
            Some("v0.3.7  →  v0.3.8")
        );
        assert_eq!(
            format_version_badge(None, Some("0.3.8")).as_deref(),
            Some("v0.3.8")
        );
        assert_eq!(format_version_badge(None, None), None);
    }
}
