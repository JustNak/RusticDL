use std::path::PathBuf;

use super::private_dir::{create_new_file, RunDirGuard};
use crate::branding::{UPDATER_EXE_NAME, UPDATER_NAME};

/// Arguments for spawning the dedicated **RusticDL Updater** process.
#[derive(Debug, Clone)]
pub struct LaunchUpdaterOpts {
    pub download_url: String,
    pub from_version: String,
    pub to_version: String,
    pub release_page: String,
    pub setup_size: Option<u64>,
    pub setup_sha256: Option<String>,
}

/// Resolve `rusticdl-updater.exe` next to the running main executable.
pub fn updater_exe_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not resolve app path: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "Could not resolve install directory.".to_string())?;
    let updater = dir.join(UPDATER_EXE_NAME);
    if !updater.is_file() {
        return Err(format!(
            "{UPDATER_NAME} was not found next to the app:\n{}\n\nReinstall RusticDL or rebuild with the updater package.",
            updater.display()
        ));
    }
    Ok(updater)
}

struct StagedUpdater {
    /// Private directory. `Drop` takes this and removes the directory.
    guard: Option<RunDirGuard>,
    exe: PathBuf,
}

impl Drop for StagedUpdater {
    fn drop(&mut self) {
        drop(self.guard.take());
    }
}

/// Copy the install-dir updater into a fresh private directory before spawn.
///
/// NSIS overwrites `$INSTDIR\rusticdl-updater.exe` during silent update. If the
/// helper is still running from that path, Windows refuses the write and the
/// install fails (or leaves a stale helper). The copy lives in a per-run
/// directory so a pre-planted temp `rusticdl-update` symlink is not reused.
/// Dropping the guard removes that directory.
fn stage_updater_into(
    parent: &std::path::Path,
    installed: &std::path::Path,
) -> Result<StagedUpdater, String> {
    let guard = RunDirGuard::create(parent)?;
    let exe = guard.path().join(UPDATER_EXE_NAME);
    copy_create_new(installed, &exe)?;
    Ok(StagedUpdater {
        guard: Some(guard),
        exe,
    })
}

fn copy_create_new(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    let mut input =
        std::fs::File::open(from).map_err(|e| format!("Could not read {UPDATER_NAME}: {e}"))?;
    let mut output = create_new_file(to)?;
    std::io::copy(&mut input, &mut output).map_err(|e| {
        format!(
            "Could not stage {UPDATER_NAME} for update:\n{}\n→ {}\n{e}",
            from.display(),
            to.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `output` is the regular file just created with `O_EXCL`.
        let rc = unsafe { libc::fchmod(output.as_raw_fd(), 0o700) };
        if rc != 0 {
            return Err(format!(
                "Could not mark {UPDATER_NAME} executable: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// CLI args passed to the staged helper (download URL, optional SHA-256, …).
fn updater_handoff_args(
    opts: &LaunchUpdaterOpts,
    app_exe: &std::path::Path,
    pid: u32,
) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = vec![
        "--app-exe".into(),
        app_exe.to_string_lossy().into_owned(),
        "--download-url".into(),
        opts.download_url.clone(),
        "--wait-pid".into(),
        pid.to_string(),
        "--from-version".into(),
        opts.from_version.clone(),
        "--to-version".into(),
        opts.to_version.clone(),
        "--release-page".into(),
        opts.release_page.clone(),
    ];
    if let Some(size) = opts.setup_size {
        args.push("--expected-size".into());
        args.push(size.to_string());
    }
    let sha256 = opts
        .setup_sha256
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "Update is missing SHA-256. Refuse to launch an unverified update.".to_string()
        })?;
    args.push("--expected-sha256".into());
    args.push(sha256.to_string());
    Ok(args)
}

/// Spawn the updater, which downloads/installs the update after this process exits.
///
/// Callers must flush app state, then quit promptly so the updater can replace files.
pub fn launch_updater(opts: &LaunchUpdaterOpts) -> Result<(), String> {
    let app_exe =
        std::env::current_exe().map_err(|e| format!("Could not resolve app path: {e}"))?;
    let pid = std::process::id();
    // Missing checksum fails before the helper is staged or spawned.
    let args = updater_handoff_args(opts, &app_exe, pid)?;
    let installed = updater_exe_path()?;
    let staged = stage_updater_into(std::env::temp_dir().as_path(), &installed)?;

    let spawn_result = {
        #[cfg(windows)]
        {
            spawn_detached_windows(&staged.exe, &args)
                .map_err(|e| format!("Could not start {UPDATER_NAME}: {e}"))
        }
        #[cfg(not(windows))]
        {
            let mut cmd = std::process::Command::new(&staged.exe);
            cmd.args(&args);
            cmd.spawn()
                .map_err(|e| format!("Could not start {UPDATER_NAME}: {e}"))?;
            Ok(())
        }
    };
    // The child has the image loaded (posix_spawn / CreateProcess). Drop the
    // private dir. A Windows image lock can make this fail; the name is not reused.
    drop(staged);
    spawn_result
}

/// Detached spawn that survives app quit, with UAC-safe fallback.
///
/// `CreateProcess` cannot elevate. If the target still needs elevation (missing
/// asInvoker manifest, AppCompat "Run as administrator", etc.), Windows returns
/// ERROR_ELEVATION_REQUIRED (740). Retry via `ShellExecuteEx`, which can show UAC.
#[cfg(windows)]
fn spawn_detached_windows(exe: &std::path::Path, args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    // CREATE_BREAKAWAY_FROM_JOB: leave the parent's job so KILL_ON_JOB_CLOSE
    // does not tear the updater down when the main app exits (best-effort; the
    // job must allow breakaway).
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    match cmd
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
            // Fall back without breakaway first (some jobs disallow it), then ShellExecute.
            let mut retry = std::process::Command::new(exe);
            retry.args(args);
            match retry
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                .spawn()
            {
                Ok(_) => Ok(()),
                Err(e2) if e2.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
                    shell_execute_detached(exe, args)
                }
                Err(e2) => Err(e2.to_string()),
            }
        }
        Err(e) => {
            // Some restricted jobs reject CREATE_BREAKAWAY_FROM_JOB.
            let mut retry = std::process::Command::new(exe);
            retry.args(args);
            match retry
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                .spawn()
            {
                Ok(_) => Ok(()),
                Err(e2) if e2.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
                    shell_execute_detached(exe, args)
                }
                Err(e2) => Err(format!("{e}; retry: {e2}")),
            }
        }
    }
}

#[cfg(windows)]
fn shell_execute_detached(exe: &std::path::Path, args: &[String]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let file = wide(exe.as_os_str());
    let params = {
        let mut joined = String::new();
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                joined.push(' ');
            }
            if arg.chars().any(|c| c.is_whitespace()) {
                joined.push('"');
                joined.push_str(&arg.replace('"', "\\\""));
                joined.push('"');
            } else {
                joined.push_str(arg);
            }
        }
        wide(std::ffi::OsStr::new(&joined))
    };

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0 as i32,
        ..Default::default()
    };

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok.is_err() {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "{err}\n\nIf Windows asks for Administrator permission, accept the prompt, or reinstall RusticDL with the latest setup."
        ));
    }

    if !info.hProcess.is_invalid() {
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn opts(setup_sha256: Option<String>) -> LaunchUpdaterOpts {
        LaunchUpdaterOpts {
            download_url: "https://example.com/RusticDL-windows-x64-setup.exe".into(),
            from_version: "0.3.4".into(),
            to_version: "0.3.6".into(),
            release_page: "https://github.com/JustNak/RusticDL/releases".into(),
            setup_size: Some(12),
            setup_sha256,
        }
    }

    #[test]
    fn handoff_passes_expected_sha256_when_setup_line_present() {
        let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let args = updater_handoff_args(&opts(Some(hash.into())), Path::new("rusticdl.exe"), 7)
            .expect("hash present");
        let flag = args.iter().position(|a| a == "--expected-sha256");
        assert_eq!(flag.map(|i| args[i + 1].as_str()), Some(hash));
    }

    #[test]
    fn handoff_rejects_missing_sha256_before_launch() {
        for (label, sha) in [("absent", None), ("blank", Some("  ".into()))] {
            let err = match updater_handoff_args(&opts(sha), Path::new("rusticdl.exe"), 7) {
                Ok(args) => {
                    panic!("expected missing SHA-256 for {label}, got success args {args:?}")
                }
                Err(err) => err,
            };
            assert!(
                err.contains("missing SHA-256"),
                "expected missing SHA-256 for {label}, got {err}"
            );
            assert!(
                err.contains("Refuse to launch"),
                "expected Refuse to launch for {label}, got {err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn stage_updater_does_not_follow_legacy_symlink() {
        use std::os::unix::fs::symlink;

        let parent = std::env::temp_dir().join(format!(
            "rusticdl-stage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&parent).expect("scratch");
        let secret_dir = parent.join("secret");
        std::fs::create_dir(&secret_dir).unwrap();
        let secret_file = secret_dir.join(UPDATER_EXE_NAME);
        std::fs::write(&secret_file, b"SECRET").unwrap();
        let legacy = parent.join(super::super::private_dir::LEGACY_RUN_DIR_NAME);
        symlink(&secret_dir, &legacy).unwrap();
        let installed = parent.join("installed-updater");
        std::fs::write(&installed, b"updater-bytes").unwrap();

        let staged = stage_updater_into(&parent, &installed).expect("stage");
        let dir = staged.guard.as_ref().expect("guard").path().to_path_buf();
        assert_ne!(dir, legacy, "reused legacy path {}", legacy.display());
        let name = dir.file_name().unwrap().to_string_lossy();
        assert!(
            name.starts_with("rusticdl-update-"),
            "expected rusticdl-update- prefix, got {name} at {}",
            dir.display()
        );
        assert_eq!(
            std::fs::read(&secret_file).unwrap(),
            b"SECRET",
            "followed symlink and clobbered {}",
            secret_file.display()
        );
        assert!(
            std::fs::symlink_metadata(&legacy)
                .unwrap()
                .file_type()
                .is_symlink(),
            "legacy path is no longer a symlink: {}",
            legacy.display()
        );
        assert_eq!(std::fs::read(&staged.exe).unwrap(), b"updater-bytes");
        drop(staged);
        assert!(!dir.exists(), "staged dir cleaned up: {}", dir.display());
        let _ = std::fs::remove_dir_all(&parent);
    }
}
