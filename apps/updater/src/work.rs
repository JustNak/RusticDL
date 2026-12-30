//! Update pipeline: download/resolve → close rusticdl → install → relaunch.

use crate::args::UpdaterArgs;
use crate::download::{download_installer, resolve_local_installer};
use crate::install::{apply_update_package, relaunch_app};
use crate::process::{close_app_for_replace, WaitError};
use crate::ui::ProgressSink;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub enum UpdateOutcome {
    Success,
    WaitTimeout,
    DownloadFailed(String),
    InstallFailed(String),
    RelaunchFailed(String),
}

impl UpdateOutcome {
    pub fn error_message(&self) -> Option<String> {
        match self {
            Self::Success => None,
            Self::WaitTimeout => Some(
                "RusticDL did not exit in time.\n\nClose RusticDL completely and try updating again."
                    .into(),
            ),
            Self::DownloadFailed(m)
            | Self::InstallFailed(m)
            | Self::RelaunchFailed(m) => Some(m.clone()),
        }
    }
}

/// Ordered steps of a successful in-app update.
///
/// Close always happens after the installer is ready and before replace.
/// Relaunch is only after a successful install — never before overwrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePhase {
    Download,
    ResolveLocal,
    CloseApp,
    Install,
    Relaunch,
}

/// The one legal success path: prepare installer → close rusticdl → replace → open once.
#[allow(dead_code)] // public contract verified by unit tests
pub fn update_success_phases(has_download_url: bool) -> &'static [UpdatePhase] {
    if has_download_url {
        &[
            UpdatePhase::Download,
            UpdatePhase::CloseApp,
            UpdatePhase::Install,
            UpdatePhase::Relaunch,
        ]
    } else {
        &[
            UpdatePhase::ResolveLocal,
            UpdatePhase::CloseApp,
            UpdatePhase::Install,
            UpdatePhase::Relaunch,
        ]
    }
}

/// Return a private, user-owned directory for updater logs/staging/locks.
///
/// Never falls back to shared `/tmp` on Unix, preventing cross-account symlink
/// attacks on multi-user machines.
pub(crate) fn private_updater_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("RusticDL").join("updater"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(roaming).join("RusticDL").join("updater"));
        }
        None
    }
    #[cfg(unix)]
    {
        let candidate = |var: &str, suffix: &[&str]| -> Option<PathBuf> {
            let val = std::env::var_os(var)?;
            let mut p = PathBuf::from(val);
            if !p.is_absolute() {
                return None;
            }
            for part in suffix {
                p.push(part);
            }
            Some(p)
        };
        candidate("XDG_STATE_HOME", &["rusticdl", "updater"])
            .or_else(|| candidate("XDG_RUNTIME_DIR", &["rusticdl", "updater"]))
            .or_else(|| candidate("XDG_CACHE_HOME", &["rusticdl", "updater"]))
            .or_else(|| candidate("HOME", &[".local", "state", "rusticdl", "updater"]))
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// Ensure `dir` exists as a real, user-owned directory (never a symlink) with `0o700` on Unix.
pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to use symlink or non-directory as private updater dir",
            ));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private updater dir is a symlink",
            ));
        }
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private updater dir is not owned by current user",
            ));
        }
        if (meta.mode() & 0o077) != 0 {
            let mut perms = meta.permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(dir, perms)?;
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private updater dir is a symlink",
            ));
        }
        Ok(())
    }
}

/// Open a regular file for writing without ever following symlinks or reparse points.
///
/// When `truncate` is true, truncation happens only after confirming the opened
/// handle is a regular file (never a symlink), preventing arbitrary file-wipe attacks.
pub(crate) fn open_file_no_follow(path: &Path, truncate: bool) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to open symlink or non-regular file",
            ));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        if truncate {
            opts.truncate(true);
        } else {
            opts.append(true);
        }
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to write to non-regular file",
            ));
        }
        Ok(file)
    }

    #[cfg(windows)]
    {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

        // Open without truncating first, then verify the handle is not a reparse point.
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to write to symlink or reparse point",
            ));
        }
        if truncate {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
        } else {
            file.seek(SeekFrom::End(0))?;
        }
        Ok(file)
    }

    #[cfg(not(any(windows, unix)))]
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true);
        if truncate {
            opts.truncate(true);
        } else {
            opts.append(true);
        }
        opts.open(path)
    }
}

/// Best-effort diagnostic log in the user-private updater directory.
/// Overwritten on each updater launch so it stays small and readable.
pub fn init_log(args: &UpdaterArgs) {
    let Some(path) = log_file_path() else {
        return;
    };
    if let Ok(mut f) = open_file_no_follow(&path, true) {
        let ts = unix_secs();
        let _ = writeln!(
            f,
            "[{ts}] RusticDL Updater v{} started (pid={})",
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        );
        let _ = writeln!(
            f,
            "[{ts}] from={:?} to={:?} app_exe={}",
            args.from_version,
            args.to_version,
            args.app_exe.display()
        );
    }
}

pub fn log_line(msg: &str) {
    let Some(path) = log_file_path() else {
        return;
    };
    if let Ok(mut f) = open_file_no_follow(&path, false) {
        let _ = writeln!(f, "[{}] {msg}", unix_secs());
    }
}

fn log_file_path() -> Option<PathBuf> {
    Some(private_updater_dir()?.join("updater.log"))
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

trait UpdateDriver {
    fn download(
        &mut self,
        url: &str,
        expected_size: Option<u64>,
        expected_sha256: Option<&str>,
        progress: &dyn ProgressSink,
    ) -> Result<PathBuf, String>;
    fn resolve_local(
        &mut self,
        path: &Path,
        expected_sha256: Option<&str>,
        progress: &dyn ProgressSink,
    ) -> Result<PathBuf, String>;
    fn close_app(
        &mut self,
        wait_pid: Option<u32>,
        app_exe: &Path,
        timeout: Duration,
        progress: &dyn ProgressSink,
    ) -> Result<(), WaitError>;
    fn install(
        &mut self,
        path: &Path,
        app_exe: &Path,
        progress: &dyn ProgressSink,
    ) -> Result<(), String>;
    fn relaunch(&mut self, app_exe: &Path) -> Result<(), String>;
    fn cleanup_downloaded(&mut self, path: &Path);
}

struct RealDriver;

impl UpdateDriver for RealDriver {
    fn download(
        &mut self,
        url: &str,
        expected_size: Option<u64>,
        expected_sha256: Option<&str>,
        progress: &dyn ProgressSink,
    ) -> Result<PathBuf, String> {
        log_line(&format!("phase=download url={url}"));
        let res = download_installer(url, expected_size, expected_sha256, progress);
        match &res {
            Ok(p) => log_line(&format!("download complete: {}", p.display())),
            Err(e) => log_line(&format!("download failed: {e}")),
        }
        res
    }

    fn resolve_local(
        &mut self,
        path: &Path,
        expected_sha256: Option<&str>,
        progress: &dyn ProgressSink,
    ) -> Result<PathBuf, String> {
        log_line(&format!("phase=resolve_local path={}", path.display()));
        progress.set_status("Preparing installer…".into());
        progress.set_detail(String::new());
        let res = resolve_local_installer(path, expected_sha256);
        if let Err(ref e) = res {
            log_line(&format!("resolve_local failed: {e}"));
        }
        res
    }

    fn close_app(
        &mut self,
        wait_pid: Option<u32>,
        app_exe: &Path,
        timeout: Duration,
        progress: &dyn ProgressSink,
    ) -> Result<(), WaitError> {
        log_line(&format!(
            "phase=close_app wait_pid={wait_pid:?} timeout={}s",
            timeout.as_secs()
        ));
        let res = close_app_for_replace(wait_pid, app_exe, timeout, progress);
        if res.is_err() {
            log_line("close_app timed out");
        }
        res
    }

    fn install(
        &mut self,
        path: &Path,
        app_exe: &Path,
        progress: &dyn ProgressSink,
    ) -> Result<(), String> {
        log_line(&format!("phase=install package={}", path.display()));
        let res = apply_update_package(path, app_exe, progress);
        match &res {
            Ok(()) => log_line("install succeeded"),
            Err(e) => log_line(&format!("install failed: {e}")),
        }
        res
    }

    fn relaunch(&mut self, app_exe: &Path) -> Result<(), String> {
        log_line(&format!("phase=relaunch exe={}", app_exe.display()));
        std::thread::sleep(Duration::from_millis(250));
        let res = relaunch_app(app_exe);
        match &res {
            Ok(()) => log_line("relaunch succeeded"),
            Err(e) => log_line(&format!("relaunch failed: {e}")),
        }
        res
    }

    fn cleanup_downloaded(&mut self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

pub fn run_update(args: &UpdaterArgs, progress: &dyn ProgressSink) -> UpdateOutcome {
    run_update_with(args, progress, &mut RealDriver)
}

fn run_update_with(
    args: &UpdaterArgs,
    progress: &dyn ProgressSink,
    driver: &mut dyn UpdateDriver,
) -> UpdateOutcome {
    let is_downloaded = args.download_url.is_some();
    let installer_path = if let Some(url) = &args.download_url {
        progress.set_phase(UpdatePhase::Download);
        match driver.download(
            url,
            args.expected_size,
            args.expected_sha256.as_deref(),
            progress,
        ) {
            Ok(path) => path,
            Err(e) => return UpdateOutcome::DownloadFailed(e),
        }
    } else if let Some(path) = &args.installer_path {
        progress.set_phase(UpdatePhase::ResolveLocal);
        match driver.resolve_local(path, args.expected_sha256.as_deref(), progress) {
            Ok(path) => path,
            Err(e) => return UpdateOutcome::DownloadFailed(e),
        }
    } else {
        return UpdateOutcome::DownloadFailed(
            "No download URL or installer path was provided.".into(),
        );
    };

    progress.set_phase(UpdatePhase::CloseApp);
    let timeout = Duration::from_secs(args.wait_timeout_secs.max(5));
    if let Err(WaitError::Timeout) =
        driver.close_app(args.wait_pid, &args.app_exe, timeout, progress)
    {
        if is_downloaded {
            driver.cleanup_downloaded(&installer_path);
        }
        return UpdateOutcome::WaitTimeout;
    }

    progress.set_phase(UpdatePhase::Install);
    let install_result = driver.install(&installer_path, &args.app_exe, progress);
    if is_downloaded {
        driver.cleanup_downloaded(&installer_path);
    }
    if let Err(e) = install_result {
        return UpdateOutcome::InstallFailed(e);
    }

    progress.set_phase(UpdatePhase::Relaunch);
    progress.set_status("Starting RusticDL…".into());
    progress.set_detail(String::new());
    progress.set_progress_percent(100);

    if let Err(e) = driver.relaunch(&args.app_exe) {
        return UpdateOutcome::RelaunchFailed(e);
    }

    UpdateOutcome::Success
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::UpdaterArgs;
    use crate::ui::ProgressSink;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct NoopProgress;
    impl ProgressSink for NoopProgress {
        fn set_status(&self, _text: String) {}
        fn set_detail(&self, _text: String) {}
        fn set_phase(&self, _phase: UpdatePhase) {}
        fn set_progress_percent(&self, _percent: u32) {}
        fn set_progress_unknown(&self) {}
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        Download,
        ResolveLocal,
        CloseApp { wait_pid: Option<u32> },
        Install,
        CleanupDownloaded,
        Relaunch,
    }

    struct RecordingDriver {
        calls: Arc<Mutex<Vec<Call>>>,
        fail_close: bool,
        fail_install: bool,
    }

    impl RecordingDriver {
        fn new() -> (Self, Arc<Mutex<Vec<Call>>>) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    calls: Arc::clone(&calls),
                    fail_close: false,
                    fail_install: false,
                },
                calls,
            )
        }

        fn push(&self, call: Call) {
            self.calls.lock().unwrap().push(call);
        }
    }

    impl UpdateDriver for RecordingDriver {
        fn download(
            &mut self,
            _url: &str,
            _expected_size: Option<u64>,
            _expected_sha256: Option<&str>,
            _progress: &dyn ProgressSink,
        ) -> Result<PathBuf, String> {
            self.push(Call::Download);
            Ok(PathBuf::from("setup.exe"))
        }

        fn resolve_local(
            &mut self,
            path: &Path,
            _expected_sha256: Option<&str>,
            _progress: &dyn ProgressSink,
        ) -> Result<PathBuf, String> {
            self.push(Call::ResolveLocal);
            Ok(path.to_path_buf())
        }

        fn close_app(
            &mut self,
            wait_pid: Option<u32>,
            _app_exe: &Path,
            _timeout: Duration,
            _progress: &dyn ProgressSink,
        ) -> Result<(), WaitError> {
            self.push(Call::CloseApp { wait_pid });
            if self.fail_close {
                Err(WaitError::Timeout)
            } else {
                Ok(())
            }
        }

        fn install(
            &mut self,
            _path: &Path,
            _app_exe: &Path,
            _progress: &dyn ProgressSink,
        ) -> Result<(), String> {
            self.push(Call::Install);
            if self.fail_install {
                Err("install failed".into())
            } else {
                Ok(())
            }
        }

        fn relaunch(&mut self, _app_exe: &Path) -> Result<(), String> {
            self.push(Call::Relaunch);
            Ok(())
        }

        fn cleanup_downloaded(&mut self, _path: &Path) {
            self.push(Call::CleanupDownloaded);
        }
    }

    fn download_args() -> UpdaterArgs {
        UpdaterArgs::parse([
            "--app-exe",
            r"C:\Apps\RusticDL\rusticdl.exe",
            "--download-url",
            "https://example.com/setup.exe",
            "--wait-pid",
            "4242",
            "--wait-timeout-secs",
            "5",
        ])
        .unwrap()
    }

    fn local_args() -> UpdaterArgs {
        UpdaterArgs::parse([
            "--app-exe",
            r"C:\Apps\RusticDL\rusticdl.exe",
            "--installer-path",
            r"C:\Temp\setup.exe",
        ])
        .unwrap()
    }

    #[test]
    fn success_phases_close_before_replace_relaunch_once_after() {
        for phases in [update_success_phases(true), update_success_phases(false)] {
            let close = phases.iter().position(|p| *p == UpdatePhase::CloseApp);
            let install = phases.iter().position(|p| *p == UpdatePhase::Install);
            let relaunch = phases.iter().position(|p| *p == UpdatePhase::Relaunch);
            assert!(close.is_some() && install.is_some() && relaunch.is_some());
            assert!(close < install, "rusticdl must be closed before overwrite");
            assert!(
                install < relaunch,
                "must not start rusticdl until replace is done"
            );
            assert_eq!(
                phases
                    .iter()
                    .filter(|p| **p == UpdatePhase::Relaunch)
                    .count(),
                1
            );
            assert_eq!(*phases.last().unwrap(), UpdatePhase::Relaunch);
        }
    }

    #[test]
    fn run_update_closes_then_replaces_then_relaunches_once() {
        let args = download_args();
        let (mut driver, calls) = RecordingDriver::new();
        let outcome = run_update_with(&args, &NoopProgress, &mut driver);
        assert!(matches!(outcome, UpdateOutcome::Success));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                Call::Download,
                Call::CloseApp {
                    wait_pid: Some(4242)
                },
                Call::Install,
                Call::CleanupDownloaded,
                Call::Relaunch,
            ]
        );
    }

    #[test]
    fn run_update_local_path_uses_same_order_and_preserves_user_file() {
        let args = local_args();
        let (mut driver, calls) = RecordingDriver::new();
        let outcome = run_update_with(&args, &NoopProgress, &mut driver);
        assert!(matches!(outcome, UpdateOutcome::Success));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                Call::ResolveLocal,
                Call::CloseApp { wait_pid: None },
                Call::Install,
                Call::Relaunch,
            ]
        );
    }

    #[test]
    fn run_update_does_not_install_or_relaunch_if_app_stays_open() {
        let args = download_args();
        let (mut driver, calls) = RecordingDriver::new();
        driver.fail_close = true;
        let outcome = run_update_with(&args, &NoopProgress, &mut driver);
        assert!(matches!(outcome, UpdateOutcome::WaitTimeout));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                Call::Download,
                Call::CloseApp {
                    wait_pid: Some(4242)
                },
                Call::CleanupDownloaded,
            ]
        );
    }

    #[test]
    fn run_update_does_not_relaunch_if_install_fails() {
        let args = download_args();
        let (mut driver, calls) = RecordingDriver::new();
        driver.fail_install = true;
        let outcome = run_update_with(&args, &NoopProgress, &mut driver);
        assert!(matches!(outcome, UpdateOutcome::InstallFailed(_)));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                Call::Download,
                Call::CloseApp {
                    wait_pid: Some(4242)
                },
                Call::Install,
                Call::CleanupDownloaded,
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn log_file_never_uses_shared_tmp_and_refuses_symlinks() {
        use std::os::unix::fs::symlink;

        if let Some(p) = log_file_path() {
            assert!(
                !p.starts_with("/tmp/rusticdl-update"),
                "updater log must not live in shared /tmp/rusticdl-update: {}",
                p.display()
            );
        }

        let dir = std::env::temp_dir().join(format!(
            "rusticdl-log-symlink-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"do-not-wipe").unwrap();

        let log_dir = dir.join("logs");
        ensure_private_dir(&log_dir).unwrap();
        let planted = log_dir.join("updater.log");
        symlink(&victim, &planted).unwrap();

        assert!(
            open_file_no_follow(&planted, true).is_err(),
            "truncate open must refuse symlink"
        );
        assert!(
            open_file_no_follow(&planted, false).is_err(),
            "append open must refuse symlink"
        );
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"do-not-wipe",
            "victim file must remain untouched"
        );

        // Also refuse when parent directory itself is a symlink
        let linked_dir = dir.join("linked_logs");
        symlink(&log_dir, &linked_dir).unwrap();
        assert!(
            open_file_no_follow(&linked_dir.join("updater.log"), true).is_err(),
            "must refuse symlinked parent directory"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_file_no_follow_writes_and_appends_regular_file() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-log-regular-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let log_dir = dir.join("logs");
        ensure_private_dir(&log_dir).unwrap();
        let log = log_dir.join("updater.log");

        {
            let mut f = open_file_no_follow(&log, true).unwrap();
            writeln!(f, "line1").unwrap();
        }
        {
            let mut f = open_file_no_follow(&log, false).unwrap();
            writeln!(f, "line2").unwrap();
        }
        let body = std::fs::read_to_string(&log).unwrap();
        assert!(body.contains("line1"));
        assert!(body.contains("line2"));

        {
            let mut f = open_file_no_follow(&log, true).unwrap();
            writeln!(f, "fresh").unwrap();
        }
        let fresh = std::fs::read_to_string(&log).unwrap();
        assert_eq!(fresh.trim(), "fresh");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_installer_missing_sha256_is_rejected() {
        for (label, extra) in [
            ("absent", Vec::<&str>::new()),
            ("blank", vec!["--expected-sha256", "   "]),
        ] {
            let mut argv = vec![
                "--app-exe",
                "rusticdl.exe",
                "--installer-path",
                "missing-setup.bin",
            ];
            argv.extend(extra);
            let args = UpdaterArgs::parse(argv).expect("parse");
            let outcome = super::run_update_with(&args, &NoopProgress, &mut super::RealDriver);
            let err = match outcome {
                UpdateOutcome::DownloadFailed(err) => err,
                other => panic!("expected missing SHA-256 for {label}, got {other:?}"),
            };
            assert!(
                err.contains("missing SHA-256"),
                "expected missing SHA-256 for {label}, got {err}"
            );
        }
    }

    #[test]
    fn local_installer_checksum_mismatch_is_rejected() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-local-sha-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&dir).expect("scratch");
        let path = dir.join("setup.bin");
        std::fs::write(&path, b"local-installer").unwrap();
        let args = UpdaterArgs::parse([
            "--app-exe",
            "rusticdl.exe",
            "--installer-path",
            path.to_str().unwrap(),
            "--expected-sha256",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ])
        .expect("parse");
        let outcome = run_update_with(&args, &NoopProgress, &mut RealDriver);
        let err = match outcome {
            UpdateOutcome::DownloadFailed(err) => err,
            other => panic!(
                "expected SHA-256 mismatch for {}, got {other:?}",
                path.display()
            ),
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
        assert!(
            path.is_file(),
            "local installer was removed: {}",
            path.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
