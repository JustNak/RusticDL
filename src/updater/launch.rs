use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
    pub theme: Option<String>,
    pub accent: Option<String>,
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

/// Copy the install-dir updater to a unique per-run private path before spawn.
///
/// NSIS overwrites `$INSTDIR\rusticdl-updater.exe` during silent update. Running
/// from a private staging folder avoids locking the install copy, a unique per-run
/// filename prevents sharing violations against AV/previous runs, and avoiding
/// shared `/tmp` on Unix prevents cross-account symlink attacks.
fn stage_updater_exe(installed: &Path) -> Result<PathBuf, String> {
    let temp_dir = private_staging_dir()?;
    stage_updater_exe_in(installed, &temp_dir)
}

fn private_staging_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(local)
                .join("RusticDL")
                .join("updater")
                .join("staged"));
        }
        Ok(std::env::temp_dir().join("rusticdl-update"))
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
        candidate("XDG_RUNTIME_DIR", &["rusticdl", "updater", "staged"])
            .or_else(|| candidate("XDG_CACHE_HOME", &["rusticdl", "updater", "staged"]))
            .or_else(|| {
                candidate(
                    "HOME",
                    &[".local", "state", "rusticdl", "updater", "staged"],
                )
            })
            .ok_or_else(|| "Could not resolve private user directory to stage updater.".to_string())
    }
    #[cfg(not(any(windows, unix)))]
    {
        Ok(std::env::temp_dir().join("rusticdl-update"))
    }
}

fn stage_updater_exe_in(installed: &Path, temp_dir: &Path) -> Result<PathBuf, String> {
    if let Ok(meta) = std::fs::symlink_metadata(temp_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Refusing to stage updater in a symlink or non-directory.".into());
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(temp_dir)
            .map_err(|e| format!("Could not create updater staging folder: {e}"))?;
        let meta = std::fs::symlink_metadata(temp_dir)
            .map_err(|e| format!("Could not stat updater staging folder: {e}"))?;
        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err("Updater staging folder failed ownership/symlink verification.".into());
        }
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(temp_dir)
            .map_err(|e| format!("Could not create updater temp folder: {e}"))?;
    }

    // Best-effort cleanup of stale staged updater copies from previous runs.
    if let Ok(entries) = std::fs::read_dir(temp_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("rusticdl-updater") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let staged_name = staged_updater_filename(pid, stamp);
    let staged = temp_dir.join(staged_name);

    // Create destination exclusively (no symlink following) and stream bytes across.
    let mut src = std::fs::File::open(installed).map_err(|e| {
        format!(
            "Could not read {UPDATER_NAME} for staging:\n{}\n{e}",
            installed.display()
        )
    })?;
    let mut dst_opts = std::fs::OpenOptions::new();
    dst_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        dst_opts.mode(0o700).custom_flags(libc::O_NOFOLLOW);
    }
    let mut dst = dst_opts.open(&staged).map_err(|e| {
        format!(
            "Could not create staged {UPDATER_NAME}:\n{}\n{e}",
            staged.display()
        )
    })?;
    if let Err(e) = std::io::copy(&mut src, &mut dst) {
        drop(dst);
        let _ = std::fs::remove_file(&staged);
        return Err(format!(
            "Could not stage {UPDATER_NAME} for update:\n{}\n→ {}\n{e}",
            installed.display(),
            staged.display()
        ));
    }

    Ok(staged)
}

fn staged_updater_filename(pid: u32, stamp_ms: u128) -> String {
    if cfg!(windows) {
        format!("rusticdl-updater-{pid}-{stamp_ms}.exe")
    } else {
        format!("rusticdl-updater-{pid}-{stamp_ms}")
    }
}

/// CLI args passed to the staged helper (download URL, required SHA-256, theme, …).
fn updater_handoff_args(
    opts: &LaunchUpdaterOpts,
    app_exe: &Path,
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
    if let Some(theme) = opts
        .theme
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        args.push("--theme".into());
        args.push(theme.to_string());
    }
    if let Some(accent) = opts
        .accent
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        args.push("--accent".into());
        args.push(accent.to_string());
    }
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
    let updater = stage_updater_exe(&installed)?;

    #[cfg(windows)]
    {
        spawn_detached_windows(&updater, &args)
            .map_err(|e| format!("Could not start {UPDATER_NAME}: {e}"))
    }
    #[cfg(not(windows))]
    {
        let mut cmd = std::process::Command::new(&updater);
        cmd.args(&args);
        cmd.spawn()
            .map_err(|e| format!("Could not start {UPDATER_NAME}: {e}"))?;
        Ok(())
    }
}

/// Quote a single argument per Win32 `CommandLineToArgvW` rules.
#[cfg(any(windows, test))]
fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Detached spawn that survives app quit, with UAC-safe fallback.
///
/// `CreateProcess` cannot elevate. If the target still needs elevation (missing
/// asInvoker manifest, AppCompat "Run as administrator", etc.), Windows returns
/// ERROR_ELEVATION_REQUIRED (740). Retry via `ShellExecuteEx`, which can show UAC.
#[cfg(windows)]
fn spawn_detached_windows(exe: &Path, args: &[String]) -> Result<(), String> {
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
fn shell_execute_detached(exe: &Path, args: &[String]) -> Result<(), String> {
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
    let joined = args
        .iter()
        .map(|arg| quote_windows_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let params = wide(std::ffi::OsStr::new(&joined));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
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
            theme: Some("dark".into()),
            accent: Some("#60a5fa".into()),
        }
    }

    #[test]
    fn handoff_passes_expected_sha256_when_setup_line_present() {
        let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let args = updater_handoff_args(&opts(Some(hash.into())), Path::new("rusticdl.exe"), 7)
            .expect("hash present");
        let flag = args.iter().position(|a| a == "--expected-sha256");
        assert_eq!(flag.map(|i| args[i + 1].as_str()), Some(hash));
        let theme_flag = args.iter().position(|a| a == "--theme");
        assert_eq!(theme_flag.map(|i| args[i + 1].as_str()), Some("dark"));
        let accent_flag = args.iter().position(|a| a == "--accent");
        assert_eq!(accent_flag.map(|i| args[i + 1].as_str()), Some("#60a5fa"));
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

    #[test]
    fn quote_windows_arg_handles_empty_spaces_and_trailing_backslash() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\RusticDL\"),
            r#""C:\Program Files\RusticDL\\""#
        );
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
    }

    #[test]
    fn stage_updater_creates_unique_copy() {
        let dir = std::env::temp_dir().join(format!("rusticdl-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("source-updater.exe");
        let temp = dir.join("staged");
        std::fs::write(&src, b"updater-binary").unwrap();
        let staged = stage_updater_exe_in(&src, &temp).unwrap();
        assert!(staged.is_file());
        assert_eq!(std::fs::read(&staged).unwrap(), b"updater-binary");
        assert!(staged
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("rusticdl-updater-"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
