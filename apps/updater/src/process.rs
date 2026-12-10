use std::path::Path;
use std::time::{Duration, Instant};

use crate::ui::ProgressSink;

#[cfg(windows)]
const MUTEX_NAME: &str = "Local\\RusticDL.Updater";
#[cfg(windows)]
const APP_MUTEX_NAME: &str = "Local\\RusticDL.App";

pub fn try_acquire_single_instance() -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{
            CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, WIN32_ERROR,
        };
        use windows::Win32::System::Threading::CreateMutexW;

        let wide: Vec<u16> = MUTEX_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe { SetLastError(WIN32_ERROR(0)) };
        let result = unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) };
        match result {
            Ok(handle) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_ALREADY_EXISTS {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    false
                } else {
                    // Intentionally keep handle open for process lifetime.
                    true
                }
            }
            Err(_) => true, // if mutex APIs fail, don't block updates
        }
    }
    #[cfg(unix)]
    {
        use crate::work::{ensure_private_dir, open_file_no_follow, private_updater_dir};
        use std::os::unix::io::AsRawFd;
        use std::sync::OnceLock;

        static LOCK: OnceLock<std::fs::File> = OnceLock::new();
        let Some(dir) = private_updater_dir() else {
            return true;
        };
        if ensure_private_dir(&dir).is_err() {
            return true;
        }
        let path = dir.join("rusticdl-updater.lock");
        let file = match open_file_no_follow(&path, false) {
            Ok(file) => file,
            Err(_) => return true,
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            let _ = LOCK.set(file);
            true
        } else {
            false
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        true
    }
}

/// Wait briefly for the main app's single-instance kernel mutex to disappear
/// before relaunching, so the relaunched app is guaranteed to claim `Primary`.
pub fn wait_for_app_mutex_clear(timeout: Duration) {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS};

        let wide: Vec<u16> = APP_MUTEX_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let deadline = Instant::now() + timeout;
        loop {
            match unsafe {
                OpenMutexW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), // SYNCHRONIZE
                    false,
                    PCWSTR(wide.as_ptr()),
                )
            } {
                Ok(handle) if !handle.is_invalid() => {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => break,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = timeout;
    }
}

pub fn wait_for_process_exit(
    pid: u32,
    app_exe: &Path,
    timeout: Duration,
    progress: &dyn ProgressSink,
) -> Result<(), WaitError> {
    progress.set_status("Waiting for RusticDL to close…".into());
    progress.set_progress_unknown();

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };

        // Guard against PID reuse: if the original RusticDL process already exited
        // during download and Windows assigned this PID to another image, don't wait.
        if !win::pid_matches_app_exe_or_unknown(pid, app_exe) {
            return Ok(());
        }

        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
        let handle = match handle {
            Ok(h) if !h.is_invalid() => h,
            _ => {
                return Ok(());
            }
        };

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(WaitError::Timeout);
            }
            let ms = remaining.as_millis().min(u32::MAX as u128) as u32;
            let slice = ms.min(250);
            let wait = unsafe { WaitForSingleObject(handle, slice) };
            if wait == WAIT_OBJECT_0 {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                std::thread::sleep(Duration::from_millis(250));
                return Ok(());
            }
            if wait == WAIT_TIMEOUT {
                continue;
            }
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(());
        }
    }

    #[cfg(unix)]
    {
        let _ = app_exe;
        wait_for_unix_pid(pid, timeout)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (pid, app_exe, timeout, progress);
        Err(WaitError::Timeout)
    }
}

#[cfg(unix)]
fn unix_pid_alive(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
fn wait_for_unix_pid(pid: u32, timeout: Duration) -> Result<(), WaitError> {
    let deadline = Instant::now() + timeout;
    loop {
        if !unix_pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(300));
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(WaitError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// How long to wait gracefully for `wait_pid` to exit on its own before escalating.
///
/// On Unix, RusticDL has no `SIGTERM` handler (so `SIGTERM` terminates immediately
/// without draining downloads or flushing `state.json`); honor the full configured
/// `--wait-timeout-secs` before escalating. On Windows, reserve a short tail for
/// `WM_CLOSE` / `TerminateProcess` while still granting almost the full timeout.
pub(crate) fn graceful_wait_budget(timeout: Duration) -> Duration {
    #[cfg(unix)]
    {
        timeout
    }
    #[cfg(not(unix))]
    {
        if timeout > Duration::from_secs(10) {
            timeout.saturating_sub(Duration::from_secs(8))
        } else {
            timeout.max(Duration::from_secs(2))
        }
    }
}

/// Close rusticdl (and sibling native-host helper) before NSIS overwrites files.
///
/// Asks matching processes to quit, then terminates leftovers, and verifies that
/// install files are unlocked before returning. Runs immediately before replace
/// so a respawn during download cannot be relaunched mid-install.
pub fn close_app_for_replace(
    wait_pid: Option<u32>,
    app_exe: &Path,
    timeout: Duration,
    progress: &dyn ProgressSink,
) -> Result<(), WaitError> {
    progress.set_status("Closing RusticDL…".into());
    progress.set_detail(String::new());
    progress.set_progress_unknown();

    let timeout = timeout.max(Duration::from_secs(5));
    let deadline = Instant::now() + timeout;

    if let Some(pid) = wait_pid {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let graceful = remaining.min(graceful_wait_budget(timeout));
        if !graceful.is_zero() {
            let _ = wait_for_process_exit(pid, app_exe, graceful, progress);
        }
    }

    #[cfg(windows)]
    {
        progress.set_status("Closing RusticDL…".into());
        // Multi-pass sweep in case a second instance or native-host spawned mid-close.
        for _ in 0..2 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !win::close_matching_app_processes(app_exe, remaining.min(Duration::from_secs(10))) {
                return Err(WaitError::Timeout);
            }
            // Terminate any browser-launched `rusticdl-native-host.exe` in the same
            // install folder so NSIS never hits a sharing violation overwriting it.
            if let Some(install_dir) = app_exe.parent() {
                let native_host = install_dir.join("rusticdl-native-host.exe");
                let _ = win::terminate_matching_processes(&native_host, Duration::from_secs(3));
            }
            if win::matching_app_pids(app_exe).is_empty() {
                break;
            }
        }

        // Actively wait until OS/AV releases file locks on the main executable
        // (up to 4s) instead of relying solely on a fixed sleep.
        win::wait_for_file_unlocked(app_exe, Duration::from_secs(4));
        if let Some(install_dir) = app_exe.parent() {
            let native_host = install_dir.join("rusticdl-native-host.exe");
            if native_host.is_file() {
                win::wait_for_file_unlocked(&native_host, Duration::from_secs(2));
            }
        }
        wait_for_app_mutex_clear(Duration::from_secs(3));
        Ok(())
    }

    #[cfg(unix)]
    {
        let _ = app_exe;
        if let Some(pid) = wait_pid {
            if unix_pid_alive(pid) {
                unsafe {
                    let _ = libc::kill(pid as i32, libc::SIGTERM);
                }
                if wait_for_unix_pid(pid, Duration::from_secs(3)).is_err() {
                    unsafe {
                        let _ = libc::kill(pid as i32, libc::SIGKILL);
                    }
                    let _ = wait_for_unix_pid(pid, Duration::from_secs(2));
                    if unix_pid_alive(pid) {
                        return Err(WaitError::Timeout);
                    }
                }
            }
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = app_exe;
        Ok(())
    }
}

/// True when `process_name` is the target executable image, never any updater helper.
pub fn is_target_app_exe_name(process_name: &str, app_exe_name: &str) -> bool {
    let process_name = file_name_only(process_name);
    let app_exe_name = file_name_only(app_exe_name);
    if process_name.is_empty() || app_exe_name.is_empty() {
        return false;
    }
    let lower = process_name.to_ascii_lowercase();
    if lower == "rusticdl-updater"
        || lower == "rusticdl-updater.exe"
        || lower.starts_with("rusticdl-updater-")
    {
        return false;
    }
    process_name.eq_ignore_ascii_case(app_exe_name)
}

fn file_name_only(name: &str) -> &str {
    name.rsplit(['\\', '/']).next().unwrap_or(name).trim()
}

#[derive(Debug)]
pub enum WaitError {
    Timeout,
}

#[cfg(windows)]
mod win {
    use super::is_target_app_exe_name;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use windows::core::{BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WAIT_TIMEOUT, WPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };

    /// Returns `false` only if we can definitively confirm `pid` belongs to a
    /// different executable image than `app_exe` (PID reuse guard).
    pub fn pid_matches_app_exe_or_unknown(pid: u32, app_exe: &Path) -> bool {
        let Some(image) = process_image_path(pid) else {
            return true;
        };
        paths_equal_ignore_case(Path::new(&image), app_exe)
    }

    pub fn close_matching_app_processes(app_exe: &Path, timeout: Duration) -> bool {
        let mut pids = matching_app_pids(app_exe);
        if pids.is_empty() {
            return true;
        }

        request_quit(&pids);

        let graceful_timeout = timeout
            .min(Duration::from_secs(5))
            .max(Duration::from_secs(2));
        let deadline = Instant::now() + graceful_timeout;
        loop {
            pids.retain(|pid| is_pid_running(*pid));
            if pids.is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }

        for pid in &pids {
            let _ = terminate_pid(*pid);
        }

        let kill_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            pids.retain(|pid| is_pid_running(*pid));
            if pids.is_empty() {
                return true;
            }
            if Instant::now() >= kill_deadline {
                return matching_app_pids(app_exe).is_empty();
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// Directly terminate headless helper processes (like `rusticdl-native-host.exe`)
    /// matching `exe_path`.
    pub fn terminate_matching_processes(exe_path: &Path, timeout: Duration) -> bool {
        let mut pids = matching_app_pids(exe_path);
        if pids.is_empty() {
            return true;
        }
        for pid in &pids {
            let _ = terminate_pid(*pid);
        }
        let deadline = Instant::now() + timeout;
        loop {
            pids.retain(|pid| is_pid_running(*pid));
            if pids.is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return matching_app_pids(exe_path).is_empty();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Wait until `path` is not locked by another process or AV scanner.
    /// Returns immediately on `PermissionDenied` (e.g., Program Files needing elevation)
    /// or `NotFound`.
    pub fn wait_for_file_unlocked(path: &Path, timeout: Duration) {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;

        if !path.is_file() {
            return;
        }

        let deadline = Instant::now() + timeout;
        loop {
            // Try opening with write access and exclusive share mode (0) to confirm
            // no process has the image or file handle mapped.
            match OpenOptions::new().write(true).share_mode(0).open(path) {
                Ok(_) => return,
                Err(e) => {
                    let raw = e.raw_os_error();
                    let is_lock =
                        raw == Some(ERROR_SHARING_VIOLATION) || raw == Some(ERROR_LOCK_VIOLATION);
                    if !is_lock || Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
    }

    pub fn matching_app_pids(app_exe: &Path) -> Vec<u32> {
        let Some(app_name) = app_exe.file_name().and_then(|n| n.to_str()) else {
            return Vec::new();
        };
        let self_pid = unsafe { GetCurrentProcessId() };
        let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
            Ok(h) if !h.is_invalid() => h,
            _ => return Vec::new(),
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut pids = Vec::new();
        let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
        while ok {
            let name = wchar_file_name(&entry.szExeFile);
            if entry.th32ProcessID != self_pid
                && is_target_app_exe_name(&name, app_name)
                && image_path_matches(entry.th32ProcessID, app_exe)
            {
                pids.push(entry.th32ProcessID);
            }
            ok = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
        }
        unsafe {
            let _ = CloseHandle(snapshot);
        }
        pids
    }

    fn image_path_matches(pid: u32, app_exe: &Path) -> bool {
        let Some(image) = process_image_path(pid) else {
            return true;
        };
        paths_equal_ignore_case(Path::new(&image), app_exe)
    }

    fn process_image_path(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
        if handle.is_invalid() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        if ok.is_err() || size == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..size as usize]))
    }

    fn paths_equal_ignore_case(a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        let a_raw = a.to_string_lossy();
        let b_raw = b.to_string_lossy();
        let a_s = strip_verbatim(a_raw.as_ref());
        let b_s = strip_verbatim(b_raw.as_ref());
        if a_s.eq_ignore_ascii_case(b_s) {
            return true;
        }
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => {
                a == b
                    || a.to_string_lossy()
                        .eq_ignore_ascii_case(&b.to_string_lossy())
            }
            _ => false,
        }
    }

    fn strip_verbatim(s: &str) -> &str {
        s.strip_prefix(r"\\?\").unwrap_or(s)
    }

    fn wchar_file_name(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    fn request_quit(pids: &[u32]) {
        if pids.is_empty() {
            return;
        }
        let boxed = Box::new(pids.to_vec());
        let raw = Box::into_raw(boxed);
        unsafe {
            let _ = EnumWindows(Some(enum_close_proc), LPARAM(raw as isize));
            drop(Box::from_raw(raw));
        }
    }

    unsafe extern "system" fn enum_close_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if lparam.0 == 0 {
            return BOOL(1);
        }
        let pids = &*(lparam.0 as *const Vec<u32>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pids.contains(&pid) {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        BOOL(1)
    }

    fn terminate_pid(pid: u32) -> bool {
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) };
        let handle = match handle {
            Ok(h) if !h.is_invalid() => h,
            _ => return false,
        };
        let ok = unsafe { TerminateProcess(handle, 1) }.is_ok();
        if ok {
            let _ = unsafe { WaitForSingleObject(handle, 2_000) };
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        ok
    }

    fn is_pid_running(pid: u32) -> bool {
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
        let handle = match handle {
            Ok(h) if !h.is_invalid() => h,
            _ => return false,
        };
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        wait == WAIT_TIMEOUT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_name_is_main_app_not_updater() {
        assert!(is_target_app_exe_name("rusticdl", "rusticdl"));
        assert!(is_target_app_exe_name("rusticdl.exe", "rusticdl.exe"));
        assert!(is_target_app_exe_name("RusticDL.exe", "rusticdl.exe"));
        assert!(is_target_app_exe_name(
            r"C:\Apps\RusticDL\rusticdl.exe",
            "rusticdl.exe"
        ));
        assert!(is_target_app_exe_name(
            "rusticdl-native-host.exe",
            "rusticdl-native-host.exe"
        ));
        assert!(!is_target_app_exe_name(
            "rusticdl-updater.exe",
            "rusticdl.exe"
        ));
        assert!(!is_target_app_exe_name(
            "rusticdl-updater-1234-5678.exe",
            "rusticdl.exe"
        ));
        assert!(!is_target_app_exe_name(
            "rusticdl-updater.exe",
            "rusticdl-updater.exe"
        ));
        assert!(!is_target_app_exe_name("notepad.exe", "rusticdl.exe"));
        assert!(!is_target_app_exe_name("", "rusticdl.exe"));
    }

    #[test]
    fn graceful_wait_respects_configured_timeout() {
        let budget = graceful_wait_budget(Duration::from_secs(90));
        #[cfg(unix)]
        assert_eq!(
            budget,
            Duration::from_secs(90),
            "Unix must wait the full --wait-timeout-secs before force-killing"
        );
        #[cfg(not(unix))]
        assert!(
            budget >= Duration::from_secs(80),
            "Windows must give almost the full timeout for graceful drain, got {budget:?}"
        );
    }
}
