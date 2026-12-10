//! Run the NSIS installer (or extract the Linux tarball) and relaunch the main app.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::process::wait_for_app_mutex_clear;
use crate::ui::ProgressSink;

/// NSIS flags for an in-app update. `/S` only — never `/R`.
///
/// The updater owns the single post-success relaunch. Passing `/R` would start
/// rusticdl at the end of setup, then this helper would start it again.
pub fn installer_silent_args() -> &'static [&'static str] {
    &["/S"]
}

/// Format NSIS's `/D=<install_dir>` override from `app_exe`.
///
/// NSIS requires `/D=` to be the LAST parameter on the command line and NEVER
/// wrapped in quotes (even when the path contains spaces). Passing it guarantees
/// silent upgrades overwrite the exact directory `app_exe` ran from.
#[cfg(windows)]
pub(crate) fn format_nsis_install_dir_arg(app_exe: &Path) -> Option<String> {
    let dir = app_exe.parent()?;
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_prefix = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let clean = if no_prefix.len() > 3 {
        no_prefix.trim_end_matches(['\\', '/'])
    } else {
        no_prefix
    };
    if clean.is_empty() || clean.contains('"') || clean.contains('\n') || clean.contains('\r') {
        return None;
    }
    Some(format!("/D={clean}"))
}

/// Apply a downloaded update package (NSIS on Windows, tarball on Linux/macOS).
pub fn apply_update_package(
    path: &Path,
    app_exe: &Path,
    progress: &dyn ProgressSink,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        run_silent_installer_for_app(path, Some(app_exe), progress)
    }
    #[cfg(target_os = "linux")]
    {
        extract_linux_tarball(path, app_exe, progress)
    }
    #[cfg(target_os = "macos")]
    {
        extract_macos_tarball(path, app_exe, progress)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, app_exe, progress);
        Err("In-app updates are not supported on this platform.".into())
    }
}

/// If `app_exe` lives at `<Bundle>.app/Contents/MacOS/<bin>`, return `<Bundle>.app`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_app_bundle_root(app_exe: &Path) -> Option<PathBuf> {
    let macos_dir = app_exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    let bundle_name = bundle_dir.file_name()?.to_str()?;
    bundle_name
        .ends_with(".app")
        .then(|| bundle_dir.to_path_buf())
}

#[cfg(target_os = "macos")]
fn extract_macos_tarball(
    archive: &Path,
    app_exe: &Path,
    progress: &dyn ProgressSink,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    progress.set_status("Installing update…".into());
    progress.set_progress_unknown();

    if !archive.is_file() {
        return Err(format!("Update archive missing: {}", archive.display()));
    }

    let staging = std::env::temp_dir().join(format!(
        "rusticdl-macos-stage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("Could not create staging directory: {e}"))?;

    progress.set_status("Extracting update…".into());
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&staging)
        .status()
        .map_err(|e| format!("Could not extract update (tar): {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "tar exited with code {:?}. RusticDL was not modified.",
            status.code()
        ));
    }

    let staged_bundle = staging.join("RusticDL.app");
    if let Some(target_bundle) = macos_app_bundle_root(app_exe) {
        if !staged_bundle.is_dir() {
            let _ = std::fs::remove_dir_all(&staging);
            return Err("Update archive does not contain RusticDL.app.".into());
        }
        let parent = target_bundle
            .parent()
            .ok_or_else(|| "Could not resolve Applications directory.".to_string())?;
        let backup = parent.join(format!(
            ".{}.old-{}",
            target_bundle
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("RusticDL.app"),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&backup);

        let had_existing = target_bundle.exists();
        if had_existing {
            std::fs::rename(&target_bundle, &backup).map_err(|e| {
                let _ = std::fs::remove_dir_all(&staging);
                format!(
                    "Could not move existing app bundle aside ({}): {e}",
                    target_bundle.display()
                )
            })?;
        }

        let moved = match std::fs::rename(&staged_bundle, &target_bundle) {
            Ok(()) => Ok(()),
            Err(_) => {
                // Cross-filesystem move (e.g. /var/folders -> /Applications): use ditto/cp.
                Command::new("/usr/bin/ditto")
                    .arg(&staged_bundle)
                    .arg(&target_bundle)
                    .status()
                    .map_err(|e| format!("Could not copy updated bundle: {e}"))
                    .and_then(|st| {
                        if st.success() {
                            Ok(())
                        } else {
                            Err(format!("ditto exited with code {:?}", st.code()))
                        }
                    })
            }
        };

        if let Err(err) = moved {
            let _ = std::fs::remove_dir_all(&target_bundle);
            if had_existing {
                let _ = std::fs::rename(&backup, &target_bundle);
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!(
                "Could not install updated RusticDL.app: {err}. The previous version was restored."
            ));
        }

        if had_existing {
            let _ = std::fs::remove_dir_all(&backup);
        }
        let _ = std::fs::remove_dir_all(&staging);

        let macos_dir = target_bundle.join("Contents/MacOS");
        for name in ["rusticdl", "rusticdl-native-host", "rusticdl-updater"] {
            let bin = macos_dir.join(name);
            if let Ok(meta) = std::fs::metadata(&bin) {
                let mut perms = meta.permissions();
                perms.set_mode(perms.mode() | 0o755);
                let _ = std::fs::set_permissions(&bin, perms);
            }
        }
        let _ = Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&target_bundle)
            .status();
        return Ok(());
    }

    // Flat/portable macOS install (binaries directly in `prefix`).
    let prefix = app_exe
        .parent()
        .ok_or_else(|| "Could not resolve install directory.".to_string())?;
    if !prefix.is_dir() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "Install directory is missing:\n{}",
            prefix.display()
        ));
    }
    let bin_source = if staged_bundle.join("Contents/MacOS").is_dir() {
        staged_bundle.join("Contents/MacOS")
    } else {
        staging.clone()
    };
    for name in ["rusticdl", "rusticdl-native-host", "rusticdl-updater"] {
        let src = bin_source.join(name);
        if !src.is_file() {
            continue;
        }
        let dst = prefix.join(name);
        std::fs::copy(&src, &dst).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("Could not replace {}: {e}", dst.display())
        })?;
        if let Ok(meta) = std::fs::metadata(&dst) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(&dst, perms);
        }
    }
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

#[cfg(target_os = "linux")]
fn extract_linux_tarball(
    archive: &Path,
    app_exe: &Path,
    progress: &dyn ProgressSink,
) -> Result<(), String> {
    progress.set_status("Installing update…".into());
    progress.set_detail(String::new());
    progress.set_progress_unknown();

    if !archive.is_file() {
        return Err(format!("Update archive missing: {}", archive.display()));
    }

    let prefix = app_exe
        .parent()
        .ok_or_else(|| "Could not resolve install directory.".to_string())?;
    if !prefix.is_dir() {
        return Err(format!(
            "Install directory is missing:\n{}",
            prefix.display()
        ));
    }

    // Validate archive readability and contents before touching the live install dir.
    progress.set_status("Checking update archive…".into());
    let list_out = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .output()
        .map_err(|e| format!("Could not inspect update archive (tar): {e}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "Update archive is corrupt (tar -tzf exited with {:?}).",
            list_out.status.code()
        ));
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    let has_main_bin = listing
        .lines()
        .any(|line| line.trim().trim_start_matches("./") == "rusticdl");
    if !has_main_bin {
        return Err("Update archive does not contain the rusticdl binary.".into());
    }

    // Stage extraction inside `prefix` so final renames are atomic on the same filesystem.
    let staging = prefix.join(format!(".rusticdl-update-staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("Could not create staging directory in install folder: {e}"))?;

    progress.set_status("Extracting update…".into());
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&staging)
        .status()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("Could not extract update (tar): {e}")
        })?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "tar exited with code {:?}. Your existing installation was left intact.",
            status.code()
        ));
    }

    // Set executable permissions in staging before committing so binaries are ready
    // the moment they are atomically renamed into place.
    use std::os::unix::fs::PermissionsExt;
    for name in ["rusticdl", "rusticdl-native-host", "rusticdl-updater"] {
        let bin = staging.join(name);
        if !bin.is_file() {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(&bin) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(&bin, perms);
        }
    }

    let backup = prefix.join(format!(".rusticdl-update-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&backup);

    let commit_res = commit_staged_tree(&staging, prefix, &backup);
    let _ = std::fs::remove_dir_all(&staging);
    match commit_res {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&backup);
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&backup);
            Err(err)
        }
    }
}

/// Transactional file replacement from `staging` into `dest` using a same-filesystem
/// `backup` directory. If any file swap fails mid-way, every previously swapped file
/// is restored from `backup` and newly created files/dirs are removed so the install
/// directory is never left in a mixed old/new state.
#[cfg(any(target_os = "linux", test))]
fn commit_staged_tree(staging: &Path, dest: &Path, backup: &Path) -> Result<(), String> {
    let mut rel_files = Vec::new();
    collect_relative_files(staging, Path::new(""), &mut rel_files)?;
    rel_files.sort();

    std::fs::create_dir_all(backup)
        .map_err(|e| format!("Could not create backup directory: {e}"))?;

    let mut swapped: Vec<(PathBuf, bool)> = Vec::with_capacity(rel_files.len());
    let mut created_dirs: Vec<PathBuf> = Vec::new();

    for rel in rel_files {
        let src = staging.join(&rel);
        let dst = dest.join(&rel);
        let bak = backup.join(&rel);

        if let Some(parent) = dst.parent() {
            if let Err(e) = ensure_dirs_tracking(dest, parent, &mut created_dirs) {
                rollback_swapped(dest, backup, &swapped, &created_dirs);
                return Err(format!(
                    "Could not create directory {} ({e}). Previous installation was restored.",
                    parent.display()
                ));
            }
        }

        let mut had_backup = false;
        if let Ok(dst_meta) = std::fs::symlink_metadata(&dst) {
            if dst_meta.is_dir() {
                rollback_swapped(dest, backup, &swapped, &created_dirs);
                return Err(format!(
                    "Could not replace {}: destination is a directory. Previous installation was restored.",
                    dst.display()
                ));
            }
            if let Some(bak_parent) = bak.parent() {
                if let Err(e) = std::fs::create_dir_all(bak_parent) {
                    rollback_swapped(dest, backup, &swapped, &created_dirs);
                    return Err(format!(
                        "Could not prepare backup for {} ({e}). Previous installation was restored.",
                        dst.display()
                    ));
                }
            }
            if let Err(e) = std::fs::rename(&dst, &bak) {
                rollback_swapped(dest, backup, &swapped, &created_dirs);
                return Err(format!(
                    "Could not back up {} ({e}). Previous installation was restored.",
                    dst.display()
                ));
            }
            had_backup = true;
        }

        if let Err(e) = std::fs::rename(&src, &dst) {
            if had_backup {
                let _ = std::fs::rename(&bak, &dst);
            }
            rollback_swapped(dest, backup, &swapped, &created_dirs);
            return Err(format!(
                "Could not install {} ({e}). Previous installation was restored.",
                dst.display()
            ));
        }

        swapped.push((rel, had_backup));
    }

    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn collect_relative_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let dir = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let entries = std::fs::read_dir(&dir)
        .map_err(|e| format!("Could not read staged directory {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Could not read staged entry: {e}"))?;
        let name = entry.file_name();
        let entry_rel = rel.join(&name);
        let full = entry.path();
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|e| format!("Could not stat staged entry {}: {e}", full.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to install symlink entry from update archive: {}",
                entry_rel.display()
            ));
        }
        if meta.is_dir() {
            collect_relative_files(root, &entry_rel, out)?;
        } else {
            out.push(entry_rel);
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn ensure_dirs_tracking(
    base: &Path,
    target_dir: &Path,
    created: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    if target_dir.is_dir() {
        return Ok(());
    }
    let rel = target_dir.strip_prefix(base).unwrap_or(target_dir);
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if !cur.exists() {
            std::fs::create_dir(&cur)?;
            created.push(cur.clone());
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn rollback_swapped(
    dest: &Path,
    backup: &Path,
    swapped: &[(PathBuf, bool)],
    created_dirs: &[PathBuf],
) {
    for (rel, had_backup) in swapped.iter().rev() {
        let dst = dest.join(rel);
        let bak = backup.join(rel);
        let _ = std::fs::remove_file(&dst);
        if *had_backup {
            let _ = std::fs::rename(&bak, &dst);
        }
    }
    for dir in created_dirs.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Run a downloaded NSIS setup silently. Updater owns relaunch, so no `/R`.
#[allow(dead_code)] // exercised by unit tests and direct callers
pub fn run_silent_installer(path: &Path, progress: &dyn ProgressSink) -> Result<(), String> {
    run_silent_installer_for_app(path, None, progress)
}

fn run_silent_installer_for_app(
    path: &Path,
    app_exe: Option<&Path>,
    progress: &dyn ProgressSink,
) -> Result<(), String> {
    progress.set_status("Installing update…".into());
    progress.set_detail(String::new());
    progress.set_progress_unknown();

    if !path.is_file() {
        return Err(format!("Installer missing: {}", path.display()));
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const ERROR_ELEVATION_REQUIRED: i32 = 740;

        let dir_arg = app_exe.and_then(format_nsis_install_dir_arg);

        // If the target install directory (e.g., Program Files) is not writable by
        // the current user, elevate upfront instead of letting an unelevated
        // `RequestExecutionLevel user` NSIS installer fail mid-write.
        if let Some(install_dir) = app_exe.and_then(Path::parent) {
            if install_dir.is_dir() && dir_needs_elevation(install_dir) {
                return run_installer_elevated(path, dir_arg.as_deref(), progress);
            }
        }

        let mut cmd = Command::new(path);
        cmd.args(installer_silent_args());
        if let Some(ref d_arg) = dir_arg {
            // NSIS `/D=` MUST be the last arg and MUST NOT be quoted even with spaces.
            cmd.raw_arg(d_arg);
        }

        let status = match cmd.creation_flags(CREATE_NO_WINDOW).status() {
            Ok(status) => status,
            Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
                // Per-machine setups (or Installer Detection) need elevation.
                return run_installer_elevated(path, dir_arg.as_deref(), progress);
            }
            Err(e) => return Err(format!("Could not start installer: {e}")),
        };

        if !status.success() {
            let code = status.code().unwrap_or(-1);
            return Err(format!(
                "Installer exited with code {code}. RusticDL may be partially updated."
            ));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = app_exe;
        let status = Command::new(path)
            .status()
            .map_err(|e| format!("Could not start installer: {e}"))?;
        if !status.success() {
            return Err(format!("Installer exited with code {:?}.", status.code()));
        }
        Ok(())
    }
}

/// Probe whether `dir` is writable by creating and immediately removing a tiny temp file.
#[cfg(windows)]
fn dir_needs_elevation(dir: &Path) -> bool {
    use std::io::ErrorKind;
    let probe = dir.join(format!(
        ".rusticdl-update-write-test-{}",
        std::process::id()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(e) => e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(5),
    }
}

#[cfg(windows)]
fn run_installer_elevated(
    path: &Path,
    dir_arg: Option<&str>,
    progress: &dyn ProgressSink,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_FAILED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    const ERROR_CANCELLED: i32 = 1223;

    progress.set_status("Waiting for Administrator permission…".into());
    progress.set_detail(String::new());

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let file = wide(path.as_os_str());
    let mut param_str = installer_silent_args().join(" ");
    if let Some(d_arg) = dir_arg {
        param_str.push(' ');
        param_str.push_str(d_arg);
    }
    let params = wide(std::ffi::OsStr::new(&param_str));
    let verb = wide(std::ffi::OsStr::new("runas"));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok.is_err() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_CANCELLED) {
            return Err(
                "Administrator permission was cancelled.\n\n\
Accept the Windows security prompt to update RusticDL, or install manually from the release page."
                    .into(),
            );
        }
        return Err(format!(
            "Could not start installer (elevation required): {err}\n\n\
Accept the Windows security prompt, or install the update manually from the release page."
        ));
    }

    if info.hProcess.is_invalid() {
        return Err(
            "Installer started but no process handle was returned; update status is unknown."
                .into(),
        );
    }

    progress.set_status("Installing update…".into());
    let wait = unsafe { WaitForSingleObject(info.hProcess, INFINITE) };
    let mut exit_code: u32 = 0;
    let got_exit_code = if wait == WAIT_OBJECT_0 {
        unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code).is_ok() }
    } else {
        false
    };
    unsafe {
        let _ = CloseHandle(info.hProcess);
    }

    if wait == WAIT_FAILED {
        return Err(format!(
            "Could not wait for installer: {}",
            std::io::Error::last_os_error()
        ));
    }
    if wait != WAIT_OBJECT_0 {
        return Err(format!(
            "Installer wait ended unexpectedly (status {}).",
            wait.0
        ));
    }
    if !got_exit_code {
        return Err("Installer finished but its exit code could not be read.".into());
    }
    if exit_code != 0 {
        return Err(format!(
            "Elevated installer exited with code {exit_code}. RusticDL may be partially updated."
        ));
    }
    Ok(())
}

pub fn relaunch_app(app_exe: &Path) -> Result<(), String> {
    // Poll briefly for filesystem / antivirus settle after NSIS finishes.
    for _ in 0..25 {
        if let Ok(meta) = std::fs::metadata(app_exe) {
            if meta.is_file() && meta.len() > 0 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let ok_exe = std::fs::metadata(app_exe)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    if !ok_exe {
        return Err(format!(
            "Updated app not found at:\n{}\n\nLaunch RusticDL from the Start Menu.",
            app_exe.display()
        ));
    }

    wait_for_app_mutex_clear(Duration::from_secs(3));

    let mut cmd = Command::new(app_exe);
    if let Some(parent) = app_exe.parent() {
        if parent.is_dir() {
            cmd.current_dir(parent);
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("Could not start RusticDL: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = macos_app_bundle_root(app_exe) {
            if Command::new("open").arg("-n").arg(&bundle).spawn().is_ok() {
                return Ok(());
            }
        }
        Command::new(app_exe)
            .spawn()
            .map_err(|e| format!("Could not start RusticDL: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        cmd.spawn()
            .map_err(|e| format!("Could not start RusticDL: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ProgressSink;

    struct NoopProgress;
    impl ProgressSink for NoopProgress {
        fn set_status(&self, _text: String) {}
        fn set_detail(&self, _text: String) {}
        fn set_phase(&self, _phase: crate::work::UpdatePhase) {}
        fn set_progress_percent(&self, _percent: u32) {}
        fn set_progress_unknown(&self) {}
    }

    #[test]
    fn silent_install_does_not_relaunch() {
        let args = installer_silent_args();
        assert_eq!(args, &["/S"]);
        assert!(
            args.iter().all(|a| *a != "/R" && !a.contains("/R")),
            "updater owns relaunch; NSIS must not start rusticdl"
        );
    }

    #[cfg(windows)]
    #[test]
    fn nsis_install_dir_arg_strips_verbatim_prefix_and_keeps_spaces_unquoted() {
        assert_eq!(
            format_nsis_install_dir_arg(Path::new(r"\\?\C:\Program Files\RusticDL\rusticdl.exe"))
                .as_deref(),
            Some(r"/D=C:\Program Files\RusticDL")
        );
        assert_eq!(
            format_nsis_install_dir_arg(Path::new(
                r"C:\Users\Alice\AppData\Local\RusticDL\rusticdl.exe"
            ))
            .as_deref(),
            Some(r"/D=C:\Users\Alice\AppData\Local\RusticDL")
        );
    }

    #[test]
    fn unsigned_installer_reaches_command() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-updater-unsigned-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("unsigned-setup.exe");
        std::fs::write(&path, b"not-a-signed-pe\n").expect("unsigned payload");

        let err = run_silent_installer(&path, &NoopProgress)
            .expect_err("dummy payload is not a real installer");
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            !err.contains("Authenticode") && !err.contains("WinVerifyTrust"),
            "unsigned installer must not be rejected for missing Authenticode, got {err:?}"
        );
        assert!(
            err.contains("Could not start installer") || err.contains("Installer exited"),
            "unsigned dummy must reach Command and fail as a start/exit error, got {err:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn apply_update_package_extracts_tarball_into_app_dir() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-linux-extract-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let prefix = dir.join("prefix");
        let src = dir.join("src");
        std::fs::create_dir_all(&prefix).expect("prefix");
        std::fs::create_dir_all(&src).expect("src");
        std::fs::write(src.join("rusticdl"), b"new-bin").expect("src rusticdl");
        std::fs::write(prefix.join("rusticdl"), b"old-bin").expect("old rusticdl");
        let archive = dir.join("RusticDL-linux-x64.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("rusticdl")
            .status()
            .expect("tar create");
        assert!(status.success(), "tar create failed");

        apply_update_package(&archive, &prefix.join("rusticdl"), &NoopProgress)
            .expect("extract tarball");
        assert_eq!(
            std::fs::read(prefix.join("rusticdl")).expect("read rusticdl"),
            b"new-bin"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_staged_tree_rolls_back_all_files_on_mid_swap_failure() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-rollback-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let dest = dir.join("dest");
        let staging = dir.join("staging");
        let backup = dir.join("backup");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(staging.join("assets")).unwrap();

        // Existing installation in `dest`
        std::fs::write(dest.join("a-rusticdl"), b"old-bin").unwrap();
        std::fs::write(dest.join("untouched.txt"), b"keep-me").unwrap();
        // Blocking directory at `zz-conflict` causes the final swap to fail AFTER
        // `a-rusticdl` and `assets/new-icon.svg` have already been moved in.
        std::fs::create_dir_all(dest.join("zz-conflict")).unwrap();

        // Staged new release
        std::fs::write(staging.join("a-rusticdl"), b"new-bin").unwrap();
        std::fs::write(staging.join("assets/new-icon.svg"), b"<svg/>").unwrap();
        std::fs::write(staging.join("zz-conflict"), b"new-file-hitting-dir").unwrap();

        let err = commit_staged_tree(&staging, &dest, &backup)
            .expect_err("swap hitting a directory must fail and roll back");
        assert!(err.contains("restored"), "unexpected error: {err}");

        assert_eq!(
            std::fs::read(dest.join("a-rusticdl")).unwrap(),
            b"old-bin",
            "first swapped file must be rolled back to old contents"
        );
        assert!(
            !dest.join("assets/new-icon.svg").exists(),
            "newly added file must be removed on rollback"
        );
        assert!(
            !dest.join("assets").exists(),
            "newly created empty subdir must be removed on rollback"
        );
        assert_eq!(
            std::fs::read(dest.join("untouched.txt")).unwrap(),
            b"keep-me"
        );
        assert!(dest.join("zz-conflict").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_macos_app_bundle_root() {
        let exe = Path::new("/Applications/RusticDL.app/Contents/MacOS/rusticdl");
        assert_eq!(
            macos_app_bundle_root(exe),
            Some(PathBuf::from("/Applications/RusticDL.app"))
        );
        assert_eq!(
            macos_app_bundle_root(Path::new("/usr/local/bin/rusticdl")),
            None
        );
        assert_eq!(
            macos_app_bundle_root(Path::new("/Applications/RusticDL/Contents/MacOS/rusticdl")),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_update_package_replaces_macos_app_bundle() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-macos-extract-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let target_app = dir.join("Applications/RusticDL.app");
        let target_macos = target_app.join("Contents/MacOS");
        let src_stage = dir.join("src");
        let src_macos = src_stage.join("RusticDL.app/Contents/MacOS");
        std::fs::create_dir_all(&target_macos).expect("target bundle");
        std::fs::create_dir_all(&src_macos).expect("src bundle");
        std::fs::write(target_macos.join("rusticdl"), b"old-mac-bin").expect("old bin");
        std::fs::write(src_macos.join("rusticdl"), b"new-mac-bin").expect("new bin");
        let archive = dir.join("RusticDL-macos-arm64.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src_stage)
            .arg("RusticDL.app")
            .status()
            .expect("tar create");
        assert!(status.success(), "tar create failed");

        apply_update_package(&archive, &target_macos.join("rusticdl"), &NoopProgress)
            .expect("extract macos bundle");
        assert_eq!(
            std::fs::read(target_macos.join("rusticdl")).expect("read updated bin"),
            b"new-mac-bin"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
