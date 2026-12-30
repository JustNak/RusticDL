use crate::protocol::{AppRequestEnvelope, AppResponseEnvelope};
use serde::Serialize;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
pub const DEFAULT_PIPE_PATH: &str = r"\\.\pipe\rusticdl.v1";
#[cfg(not(windows))]
pub const DEFAULT_PIPE_PATH: &str = "rusticdl.v1.sock";
#[cfg(unix)]
const UNIX_SOCKET_MAX_PATH_BYTES: usize = 100;

#[cfg(windows)]
const DEFAULT_APP_EXECUTABLE: &str = "rusticdl.exe";
#[cfg(not(windows))]
const DEFAULT_APP_EXECUTABLE: &str = "rusticdl";
const CONNECT_ATTEMPTS: usize = 10;
const CONNECT_DELAY: Duration = Duration::from_millis(300);
const APP_FORWARD_TIMEOUT: Duration = Duration::from_secs(15);
const APP_PROMPT_FORWARD_TIMEOUT: Duration = Duration::from_secs(5 * 60 + 30);
const MAX_APP_RESPONSE_BYTES: usize = 256 * 1024;
const PIPE_OPEN_RETRIES: usize = 20;
const PIPE_OPEN_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum ForwarderError {
    AppNotInstalled,
    AppUnreachable,
    Serialization(String),
    Transport(String),
}

pub struct AppForwarder {
    pipe_path: String,
    desktop_path: PathBuf,
}

impl AppForwarder {
    pub fn from_environment() -> Self {
        let pipe_path = default_transport_path();
        let desktop_path = resolve_desktop_path();

        Self {
            pipe_path,
            desktop_path,
        }
    }

    pub fn launch_app(&self) -> Result<(), ForwarderError> {
        if !self.desktop_path.exists() {
            return Err(ForwarderError::AppNotInstalled);
        }

        Command::new(&self.desktop_path)
            .spawn()
            .map(|_| ())
            .map_err(|error| {
                ForwarderError::Transport(format!("Could not launch RusticDL: {error}"))
            })
    }

    pub fn send<T>(
        &self,
        request: &AppRequestEnvelope<T>,
    ) -> Result<AppResponseEnvelope, ForwarderError>
    where
        T: Serialize,
    {
        let timeout = if request.message_type == "prompt_download" {
            APP_PROMPT_FORWARD_TIMEOUT
        } else {
            APP_FORWARD_TIMEOUT
        };
        let deadline = Instant::now() + timeout;
        match self.send_once_before_deadline(request, deadline) {
            Ok(response) => Ok(response),
            Err(ForwarderError::AppUnreachable) => {
                // Health pings must not spawn the desktop app. The extension's
                // 1-minute connection-health alarm would otherwise relaunch
                // RusticDL (and raise its main window) whenever the socket is
                // down — the Omarchy "app randomly pops up" report.
                if !should_launch_app_for(&request.message_type) {
                    return Err(ForwarderError::AppUnreachable);
                }
                self.launch_app()?;

                for _ in 0..CONNECT_ATTEMPTS {
                    let Some(remaining) = remaining_timeout(deadline) else {
                        return Err(ForwarderError::AppUnreachable);
                    };
                    thread::sleep(remaining.min(CONNECT_DELAY));
                    if let Ok(response) = self.send_once_before_deadline(request, deadline) {
                        return Ok(response);
                    }
                }

                Err(ForwarderError::AppUnreachable)
            }
            Err(error) => Err(error),
        }
    }

    fn send_once_before_deadline<T>(
        &self,
        request: &AppRequestEnvelope<T>,
        deadline: Instant,
    ) -> Result<AppResponseEnvelope, ForwarderError>
    where
        T: Serialize,
    {
        let request_json = serde_json::to_string(request).map_err(|error| {
            ForwarderError::Serialization(format!("Could not serialize app request: {error}"))
        })?;

        let timeout = remaining_timeout(deadline).ok_or(ForwarderError::AppUnreachable)?;
        self.send_serialized_with_timeout(request_json, timeout)
    }

    fn send_serialized_with_timeout(
        &self,
        request_json: String,
        timeout: Duration,
    ) -> Result<AppResponseEnvelope, ForwarderError> {
        let pipe_path = self.pipe_path.clone();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(send_serialized_once(&pipe_path, &request_json));
        });

        receiver
            .recv_timeout(timeout)
            .map_err(|_| ForwarderError::AppUnreachable)?
    }
}

fn send_serialized_once(
    pipe_path: &str,
    request_json: &str,
) -> Result<AppResponseEnvelope, ForwarderError> {
    #[cfg(windows)]
    {
        let stream = open_pipe_with_retry(pipe_path)?;
        write_request_read_response(stream, request_json)
    }
    #[cfg(unix)]
    {
        let stream = open_unix_socket_with_retry(pipe_path)?;
        write_request_read_response(stream, request_json)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (pipe_path, request_json);
        Err(ForwarderError::Transport(
            "App transport is not available on this platform.".into(),
        ))
    }
}

fn write_request_read_response<S: std::io::Read + Write>(
    mut stream: S,
    request_json: &str,
) -> Result<AppResponseEnvelope, ForwarderError> {
    stream
        .write_all(request_json.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|error| {
            ForwarderError::Transport(format!("Could not send app request: {error}"))
        })?;

    let mut reader = BufReader::new(stream);
    let response_line = read_limited_response_line(&mut reader)?;

    if response_line.trim().is_empty() {
        return Err(ForwarderError::AppUnreachable);
    }

    serde_json::from_str::<AppResponseEnvelope>(&response_line).map_err(|error| {
        ForwarderError::Serialization(format!("Could not parse app response: {error}"))
    })
}

#[cfg(windows)]
fn is_retryable_open_error(error: &std::io::Error) -> bool {
    let kind = error.kind();
    kind == std::io::ErrorKind::NotFound
        || kind == std::io::ErrorKind::WouldBlock
        || kind == std::io::ErrorKind::TimedOut
        || kind == std::io::ErrorKind::PermissionDenied
        || kind == std::io::ErrorKind::ConnectionRefused
        || error.raw_os_error() == Some(231) // ERROR_PIPE_BUSY
        || error.raw_os_error() == Some(5) // ERROR_ACCESS_DENIED (re-arm race)
}

#[cfg(windows)]
fn retry_open<T, F>(mut open: F) -> Result<T, ForwarderError>
where
    F: FnMut() -> std::io::Result<T>,
{
    let mut last_error = None;
    for attempt in 0..PIPE_OPEN_RETRIES {
        match open() {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                let retryable = is_retryable_open_error(&error);
                last_error = Some(error);
                if !retryable || attempt + 1 == PIPE_OPEN_RETRIES {
                    break;
                }
                thread::sleep(PIPE_OPEN_RETRY_DELAY);
            }
        }
    }
    Err(map_open_error(last_error.unwrap_or_else(|| {
        std::io::Error::other("transport open failed")
    })))
}

#[cfg(windows)]
fn open_pipe_with_retry(pipe_path: &str) -> Result<std::fs::File, ForwarderError> {
    retry_open(|| open_pipe(pipe_path))
}

#[cfg(unix)]
enum UnixConnectError {
    Io(std::io::Error),
    Security(String),
}

#[cfg(unix)]
fn is_retryable_unix_open_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::ConnectionRefused
    )
}

#[cfg(unix)]
fn open_unix_socket_with_retry(
    socket_path: &str,
) -> Result<std::os::unix::net::UnixStream, ForwarderError> {
    let mut last_error = None;
    for attempt in 0..PIPE_OPEN_RETRIES {
        match connect_verified_unix_socket(socket_path) {
            Ok(stream) => return Ok(stream),
            Err(UnixConnectError::Security(reason)) => {
                return Err(ForwarderError::Transport(reason));
            }
            Err(UnixConnectError::Io(error)) => {
                let retryable = is_retryable_unix_open_error(&error);
                last_error = Some(error);
                if !retryable || attempt + 1 == PIPE_OPEN_RETRIES {
                    break;
                }
                thread::sleep(PIPE_OPEN_RETRY_DELAY);
            }
        }
    }
    Err(map_open_error(last_error.unwrap_or_else(|| {
        std::io::Error::other("transport open failed")
    })))
}

#[cfg(unix)]
fn connect_verified_unix_socket(
    socket_path: &str,
) -> Result<std::os::unix::net::UnixStream, UnixConnectError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;

    let path = Path::new(socket_path);
    let my_uid = unix_uid();
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            UnixConnectError::Security(format!(
                "Refusing IPC socket path {} without a parent directory.",
                path.display()
            ))
        })?;

    let parent_meta = std::fs::symlink_metadata(parent).map_err(UnixConnectError::Io)?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect through symlink or non-directory IPC folder {}.",
            parent.display()
        )));
    }
    if parent_meta.uid() != my_uid {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect through IPC folder {} owned by uid {} (expected {}).",
            parent.display(),
            parent_meta.uid(),
            my_uid
        )));
    }
    if (parent_meta.mode() & 0o077) != 0 {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect through group/world-accessible IPC folder {} (mode {:04o}).",
            parent.display(),
            parent_meta.mode() & 0o777
        )));
    }

    let socket_meta = std::fs::symlink_metadata(path).map_err(UnixConnectError::Io)?;
    if socket_meta.file_type().is_symlink() || !socket_meta.file_type().is_socket() {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect to symlink or non-socket IPC path {}.",
            path.display()
        )));
    }
    if socket_meta.uid() != my_uid {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect to IPC socket {} owned by uid {} (expected {}).",
            path.display(),
            socket_meta.uid(),
            my_uid
        )));
    }
    if (socket_meta.mode() & 0o077) != 0 {
        return Err(UnixConnectError::Security(format!(
            "Refusing to connect to group/world-accessible IPC socket {} (mode {:04o}).",
            path.display(),
            socket_meta.mode() & 0o777
        )));
    }

    let stream = UnixStream::connect(path).map_err(UnixConnectError::Io)?;
    verify_unix_peer_uid(&stream, my_uid).map_err(UnixConnectError::Security)?;
    Ok(stream)
}

#[cfg(unix)]
fn verify_unix_peer_uid(
    stream: &std::os::unix::net::UnixStream,
    expected_uid: u32,
) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;

    let fd = stream.as_raw_fd();

    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        let mut euid: libc::uid_t = u32::MAX;
        let mut egid: libc::gid_t = u32::MAX;
        let rc = unsafe { libc::getpeereid(fd, &mut euid, &mut egid) };
        if rc != 0 {
            return Err(format!(
                "Could not verify IPC socket peer UID: {}",
                std::io::Error::last_os_error()
            ));
        }
        if euid != expected_uid {
            return Err(format!(
                "Refusing IPC socket peer owned by uid {euid} (expected {expected_uid})."
            ));
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: u32::MAX,
            gid: u32::MAX,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast::<libc::c_void>(),
                &mut len,
            )
        };
        if rc != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
            return Err(format!(
                "Could not verify IPC socket peer UID: {}",
                std::io::Error::last_os_error()
            ));
        }
        if cred.uid != expected_uid {
            return Err(format!(
                "Refusing IPC socket peer owned by uid {} (expected {expected_uid}).",
                cred.uid
            ));
        }
        Ok(())
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let _ = (fd, expected_uid);
        Err("Peer UID verification is unsupported on this platform.".into())
    }
}

#[cfg(windows)]
fn open_pipe(pipe_path: &str) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_OVERLAPPED matches the Tokio server pipe mode.
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

    wait_named_pipe(pipe_path, 1_000);

    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(pipe_path)
}

#[cfg(windows)]
fn wait_named_pipe(pipe_path: &str, timeout_ms: u32) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitNamedPipeW(lpNamedPipeName: *const u16, nTimeOut: u32) -> i32;
    }

    let wide: Vec<u16> = OsStr::new(pipe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = WaitNamedPipeW(wide.as_ptr(), timeout_ms);
    }
}

fn read_limited_response_line<R: BufRead>(reader: &mut R) -> Result<String, ForwarderError> {
    let mut response = Vec::new();

    loop {
        let available = reader.fill_buf().map_err(|error| {
            ForwarderError::Transport(format!("Could not read app response: {error}"))
        })?;

        if available.is_empty() {
            break;
        }

        let newline_index = available.iter().position(|byte| *byte == b'\n');
        let read_len = newline_index
            .map(|index| index.saturating_add(1))
            .unwrap_or(available.len());

        if response.len().saturating_add(read_len) > MAX_APP_RESPONSE_BYTES {
            return Err(ForwarderError::Transport(format!(
                "App response exceeds {MAX_APP_RESPONSE_BYTES} bytes."
            )));
        }

        response.extend_from_slice(&available[..read_len]);
        reader.consume(read_len);

        if newline_index.is_some() {
            break;
        }
    }

    String::from_utf8(response).map_err(|error| {
        ForwarderError::Serialization(format!("Could not decode app response: {error}"))
    })
}

fn default_transport_path() -> String {
    if let Ok(path) = std::env::var("RUSTICDL_PIPE_PATH") {
        if !path.trim().is_empty() {
            return path;
        }
    }
    #[cfg(windows)]
    {
        DEFAULT_PIPE_PATH.to_string()
    }
    #[cfg(unix)]
    {
        default_unix_socket_path()
    }
    #[cfg(not(any(windows, unix)))]
    {
        DEFAULT_PIPE_PATH.to_string()
    }
}

#[cfg(unix)]
fn default_unix_socket_path() -> String {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(DEFAULT_PIPE_PATH)
                .to_string_lossy()
                .into_owned();
        }
    }
    if let Some(home) = user_home_dir() {
        #[cfg(target_os = "macos")]
        let preferred = home.join("Library").join("Caches").join("RusticDL");
        #[cfg(not(target_os = "macos"))]
        let preferred = home.join(".cache").join("rusticdl");

        let candidate = preferred.join(DEFAULT_PIPE_PATH);
        if candidate.as_os_str().len() <= UNIX_SOCKET_MAX_PATH_BYTES {
            return candidate.to_string_lossy().into_owned();
        }
        return home
            .join(".rusticdl")
            .join(DEFAULT_PIPE_PATH)
            .to_string_lossy()
            .into_owned();
    }
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        let tmp_str = tmpdir.to_string_lossy();
        let trimmed = tmp_str.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(format!("rusticdl-{}", unix_uid()))
                .join(DEFAULT_PIPE_PATH)
                .to_string_lossy()
                .into_owned();
        }
    }
    format!(".rusticdl-{}/{DEFAULT_PIPE_PATH}", unix_uid())
}

#[cfg(unix)]
fn user_home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let trimmed = home.to_string_lossy();
        if !trimmed.trim().is_empty() {
            return Some(PathBuf::from(trimmed.trim()));
        }
    }
    passwd_home_dir()
}

#[cfg(unix)]
fn passwd_home_dir() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let uid = unix_uid();
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    let pwd = unsafe { pwd.assume_init() };
    if pwd.pw_dir.is_null() {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(unix)]
fn unix_uid() -> u32 {
    unsafe { libc::getuid() }
}

fn map_open_error(error: std::io::Error) -> ForwarderError {
    if error.kind() == std::io::ErrorKind::NotFound
        || error.kind() == std::io::ErrorKind::ConnectionRefused
    {
        return ForwarderError::AppUnreachable;
    }

    if error.raw_os_error() == Some(5) || error.kind() == std::io::ErrorKind::PermissionDenied {
        #[cfg(windows)]
        let message = "Could not connect to the RusticDL app transport (access denied). \
Start RusticDL without elevation (not as Administrator), \
then reload the extension and try again.";
        #[cfg(not(windows))]
        let message = "Could not connect to the RusticDL app transport (permission denied). \
Make sure RusticDL is running under the same user account, \
then reload the extension and try again.";
        return ForwarderError::Transport(message.into());
    }

    ForwarderError::Transport(format!("Could not connect to app transport: {error}"))
}

fn resolve_desktop_path() -> PathBuf {
    if let Ok(path) = std::env::var("RUSTICDL_DESKTOP_PATH") {
        return PathBuf::from(path);
    }

    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .map(|parent| parent.join(DEFAULT_APP_EXECUTABLE))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_APP_EXECUTABLE))
}

fn remaining_timeout(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        None
    } else {
        Some(remaining)
    }
}

/// Whether an unreachable desktop socket should spawn `rusticdl`.
///
/// Status probes (`get_status`, used for extension `ping`) stay fail-closed.
/// User-facing handoffs still auto-start the app when it is not running.
fn should_launch_app_for(message_type: &str) -> bool {
    match message_type {
        "get_status" => false,
        "show_window" | "enqueue_download" | "prompt_download" | "save_extension_settings" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[test]
    fn status_probes_do_not_launch_the_desktop_app() {
        assert!(!should_launch_app_for("get_status"));
        assert!(should_launch_app_for("show_window"));
        assert!(should_launch_app_for("enqueue_download"));
        assert!(should_launch_app_for("prompt_download"));
        assert!(should_launch_app_for("save_extension_settings"));
        assert!(!should_launch_app_for("unknown"));
    }

    #[cfg(unix)]
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(unix)]
    #[test]
    fn default_unix_socket_uses_xdg_runtime_dir() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("XDG_RUNTIME_DIR");
        let pipe_prev = std::env::var_os("RUSTICDL_PIPE_PATH");
        std::env::remove_var("RUSTICDL_PIPE_PATH");
        std::env::set_var("XDG_RUNTIME_DIR", "/run/user/1000");
        let path = default_transport_path();
        match prev {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        match pipe_prev {
            Some(value) => std::env::set_var("RUSTICDL_PIPE_PATH", value),
            None => std::env::remove_var("RUSTICDL_PIPE_PATH"),
        }
        assert_eq!(path, "/run/user/1000/rusticdl.v1.sock");
    }

    #[cfg(unix)]
    #[test]
    fn default_unix_socket_without_xdg_runtime_dir_avoids_shared_tmp() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_xdg = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_pipe = std::env::var_os("RUSTICDL_PIPE_PATH");
        let prev_home = std::env::var_os("HOME");
        std::env::remove_var("RUSTICDL_PIPE_PATH");
        std::env::remove_var("XDG_RUNTIME_DIR");
        std::env::set_var("HOME", "/Users/alice");
        let path = default_transport_path();
        match prev_xdg {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        match prev_pipe {
            Some(value) => std::env::set_var("RUSTICDL_PIPE_PATH", value),
            None => std::env::remove_var("RUSTICDL_PIPE_PATH"),
        }
        match prev_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        assert!(
            !path.starts_with("/tmp/"),
            "default native-host Unix socket must not live under shared /tmp: {path}"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            path,
            "/Users/alice/Library/Caches/RusticDL/rusticdl.v1.sock"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(path, "/Users/alice/.cache/rusticdl/rusticdl.v1.sock");
    }

    #[cfg(unix)]
    #[test]
    fn unix_forwarder_refuses_insecure_dir_socket_and_symlink_without_sending_cookies() {
        use std::io::Read;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::os::unix::net::UnixListener;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let root = std::env::temp_dir().join(format!("rdl-nh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("d");
        std::fs::create_dir_all(&dir).expect("create dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind fake listener");
        listener.set_nonblocking(true).expect("nonblocking");
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");

        let secret_payload = r#"{"protocolVersion":1,"requestId":"req-1","type":"enqueue_download","payload":{"url":"https://example.com/file","headers":{"Cookie":"session=SECRET-DEMO"}}}"#;
        let received_bytes = Arc::new(AtomicUsize::new(0));
        let received_clone = Arc::clone(&received_bytes);

        let drain_listener = |listener: &UnixListener| {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                if let Ok(n) = stream.read(&mut buf) {
                    received_clone.fetch_add(n, Ordering::SeqCst);
                }
            }
        };

        // 1. World/group-accessible parent directory (e.g. 0755) must be rejected.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod dir 0755");
        let err = send_serialized_once(&sock.to_string_lossy(), secret_payload)
            .expect_err("insecure parent dir must be rejected");
        assert!(matches!(err, ForwarderError::Transport(_)));
        drain_listener(&listener);
        assert_eq!(received_bytes.load(Ordering::SeqCst), 0);

        // 2. Group/world-accessible socket file (0644) must be rejected.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("restore dir 0700");
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o644))
            .expect("chmod sock 0644");
        let err = send_serialized_once(&sock.to_string_lossy(), secret_payload)
            .expect_err("insecure socket file must be rejected");
        assert!(matches!(err, ForwarderError::Transport(_)));
        drain_listener(&listener);
        assert_eq!(received_bytes.load(Ordering::SeqCst), 0);

        // 3. Symlinked socket path must be rejected.
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))
            .expect("restore sock 0600");
        let link = dir.join("a.sock");
        symlink(&sock, &link).expect("symlink socket");
        let err = send_serialized_once(&link.to_string_lossy(), secret_payload)
            .expect_err("symlinked socket must be rejected");
        assert!(matches!(err, ForwarderError::Transport(_)));
        drain_listener(&listener);
        assert_eq!(received_bytes.load(Ordering::SeqCst), 0);

        // 4. Private 0700 dir + 0600 same-user socket succeeds.
        listener.set_nonblocking(false).expect("blocking");
        let server_thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            assert!(line.contains("SECRET-DEMO"));
            let resp =
                r#"{"ok":true,"requestId":"req-1","type":"enqueued","message":"ok","payload":{}}"#;
            stream.write_all(resp.as_bytes()).expect("write resp");
            stream.write_all(b"\n").expect("write nl");
            stream.flush().expect("flush");
        });
        let resp = send_serialized_once(&sock.to_string_lossy(), secret_payload)
            .expect("private same-user socket should succeed");
        assert!(resp.ok);
        server_thread.join().expect("server thread");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn app_response_reader_rejects_oversized_lines() {
        let raw = vec![b'x'; MAX_APP_RESPONSE_BYTES + 1];
        let mut reader = BufReader::new(Cursor::new(raw));

        let error = read_limited_response_line(&mut reader)
            .expect_err("oversized app response should reject");

        assert!(matches!(error, ForwarderError::Transport(_)));
    }
}
