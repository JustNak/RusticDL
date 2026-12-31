use percent_encoding::percent_decode_str;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

use super::job::Job;
use super::resume::{resume_oracle, ResumeOracle};

pub fn preallocate_margin(total_bytes: u64) -> u64 {
    (total_bytes / 100).max(64 * 1024 * 1024)
}

pub fn free_space_allows_write(free: u64, remaining: u64) -> bool {
    free > remaining
}

pub fn free_space_allows_preallocate(free: u64, remaining: u64, total_bytes: u64) -> bool {
    free > remaining.saturating_add(preallocate_margin(total_bytes))
}

pub async fn free_space_bytes(path: &Path) -> Option<u64> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || free_space_bytes_sync(&path))
        .await
        .ok()
        .flatten()
}

#[cfg(windows)]
fn is_unc_share_root(path: &Path) -> bool {
    let raw = path.as_os_str().to_string_lossy().replace('/', "\\");
    let trimmed = raw.trim_end_matches('\\');
    let Some(rest) = trimmed.strip_prefix("\\\\") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('\\').filter(|p| !p.is_empty()).collect();
    parts.len() == 2
}

#[cfg(windows)]
fn disk_free_query_path(path: &Path) -> PathBuf {
    let mut query = path.to_path_buf();
    while !query.exists() {
        if is_unc_share_root(&query) {
            break;
        }
        match query.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != query.as_path() => {
                query = parent.to_path_buf();
            }
            _ => break,
        }
    }
    if query.is_file() {
        if let Some(parent) = query.parent().filter(|p| !p.as_os_str().is_empty()) {
            query = parent.to_path_buf();
        }
    }
    let raw = query.as_os_str().to_string_lossy();
    if (raw.starts_with("\\\\") || raw.starts_with("//"))
        && !raw.ends_with('\\')
        && !raw.ends_with('/')
    {
        let mut owned = query.into_os_string();
        owned.push("\\");
        PathBuf::from(owned)
    } else {
        query
    }
}

#[cfg(windows)]
fn free_space_bytes_sync(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let query = disk_free_query_path(path);

    let wide: Vec<u16> = query
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut free_available: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;

    let result = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_available as *mut u64),
            Some(&mut total_bytes as *mut u64),
            Some(&mut total_free as *mut u64),
        )
    };

    match result {
        Ok(()) => Some(free_available),
        Err(_) => None,
    }
}

#[cfg(unix)]
fn free_space_bytes_sync(path: &Path) -> Option<u64> {
    statvfs_free(path).or_else(|| path.parent().and_then(statvfs_free))
}

#[cfg(unix)]
fn statvfs_free(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut vfs = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), vfs.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let vfs = unsafe { vfs.assume_init() };
    Some((vfs.f_bavail as u64).saturating_mul(vfs.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
fn free_space_bytes_sync(_path: &Path) -> Option<u64> {
    None
}

pub async fn ensure_parent_directory(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Download path has no parent directory.".to_string())?;

    fs::create_dir_all(parent)
        .await
        .map_err(|error| format!("Could not create download directory: {error}"))
}

pub async fn metadata_len(path: &Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(io_path(path)).await.ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    Some(metadata.len())
}

/// Open a partial download without following a symlink or other reparse point
/// at the final path component. `O_CREAT` on a dangling symlink must not create
/// the link target outside the save folder.
pub fn open_download_file(
    path: &Path,
    read: bool,
    write: bool,
    create: bool,
    truncate: bool,
) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options
        .read(read)
        .write(write)
        .create(create)
        .truncate(truncate);
    apply_nofollow(&mut options);
    let file = options.open(io_path(path))?;
    reject_reparse_point(&file)?;
    Ok(file)
}

fn apply_nofollow(options: &mut OpenOptions) {
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    #[cfg(windows)]
    {
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = options;
    }
}

fn reject_reparse_point(file: &std::fs::File) -> io::Result<()> {
    #[cfg(windows)]
    {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "refusing to open a reparse point",
            ));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = file;
    }
    Ok(())
}

/// Filesystem path used for open, preallocate, and rename.
///
/// On Windows this is a `\\?\` absolute path (or `\\?\UNC\`) so paths longer
/// than `MAX_PATH` can be opened. The job still stores the normal path.
pub fn io_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(extended_windows_path_str(&path.to_string_lossy()))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

pub fn path_exists(path: &Path) -> bool {
    // `metadata` follows links and treats a dangling symlink as absent.
    // `symlink_metadata` sees the node itself, so allocation will not reuse it.
    std::fs::symlink_metadata(io_path(path)).is_ok()
}

pub(crate) fn extended_windows_path_str(path: &str) -> String {
    if path.starts_with(r"\\?\") {
        return path.to_string();
    }
    if let Some(rest) = path.strip_prefix(r"\\") {
        if !rest.is_empty() {
            return format!(r"\\?\UNC\{}", rest.trim_start_matches('\\'));
        }
    }
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if drive {
        format!(r"\\?\{path}")
    } else {
        path.to_string()
    }
}

pub(crate) fn ordinal_upcase_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(mapped), None) => mapped,
        _ => c,
    }
}

pub(crate) fn ordinal_casefold_key(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(ordinal_upcase_char)
        .collect()
}

pub(crate) fn paths_equal_for_volume(left: &Path, right: &Path, case_insensitive: bool) -> bool {
    left == right || (case_insensitive && ordinal_casefold_key(left) == ordinal_casefold_key(right))
}

pub(crate) fn same_occupied_path(left: &Path, right: &Path) -> bool {
    paths_equal_for_volume(left, right, cfg!(any(windows, target_os = "macos")))
}

pub(crate) fn path_occupied(path: &Path, occupied: &[PathBuf]) -> bool {
    path_occupied_with(path, occupied, cfg!(any(windows, target_os = "macos")))
}

pub(crate) fn path_occupied_with(
    path: &Path,
    occupied: &[PathBuf],
    case_insensitive: bool,
) -> bool {
    occupied
        .iter()
        .any(|other| paths_equal_for_volume(other, path, case_insensitive))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileResult {
    pub downloaded_bytes: u64,
    pub on_disk: u64,
    pub changed: bool,
    pub used_metadata_len: bool,
    pub version_gated: bool,
    pub used_map_sum: bool,
    pub map_consistent: bool,
    /// v1 + missing map, or present map that is inconsistent — do not invent Range.
    pub resume_required: bool,
}

pub(crate) fn apply_progress_from_sum(job: &mut Job, sum: u64) {
    job.downloaded_bytes = sum;
    if job.total_bytes > 0 {
        job.progress = ((sum as f64 / job.total_bytes as f64) * 100.0).clamp(0.0, 100.0);
    } else {
        job.progress = 0.0;
    }
}

pub fn looks_like_preallocate_hole(downloaded: u64, on_disk: u64, total: u64) -> bool {
    downloaded == 0 && on_disk > 0 && (total == 0 || on_disk >= total)
}

pub fn is_untracked_preallocate_hole(job: &Job, on_disk: u64) -> bool {
    job.downloaded_bytes == 0
        && job.transfer_format_version == 0
        && job.segment_map.is_none()
        && looks_like_preallocate_hole(0, on_disk, job.total_bytes)
}

pub fn apply_partial_progress_from_disk(job: &mut Job, on_disk: u64) -> ReconcileResult {
    let mut changed = job.downloaded_bytes != on_disk;
    if changed {
        job.downloaded_bytes = on_disk;
    }
    if job.total_bytes > 0 {
        let expected = ((on_disk as f64 / job.total_bytes as f64) * 100.0).clamp(0.0, 100.0);
        if (job.progress - expected).abs() > 1e-9 {
            job.progress = expected;
            changed = true;
        }
    }
    ReconcileResult {
        downloaded_bytes: job.downloaded_bytes,
        on_disk,
        changed,
        used_metadata_len: true,
        version_gated: false,
        used_map_sum: false,
        map_consistent: false,
        resume_required: false,
    }
}

pub fn reconcile_from_oracle(job: &mut Job, on_disk: Option<u64>) -> ReconcileResult {
    let version_gated = job.transfer_format_version >= 1;
    // Rejected bytes are not progress. Do not copy the file length or a
    // segment sum that was counted from that file back into the job.
    if job.rejected_partial {
        let before = job.downloaded_bytes;
        job.downloaded_bytes = 0;
        job.progress = 0.0;
        return ReconcileResult {
            downloaded_bytes: 0,
            on_disk: on_disk.unwrap_or(0),
            changed: before != 0,
            used_metadata_len: false,
            version_gated,
            used_map_sum: false,
            map_consistent: job
                .segment_map
                .as_ref()
                .is_some_and(|map| map.is_consistent()),
            resume_required: false,
        };
    }
    match resume_oracle(job) {
        ResumeOracle::Multi { map } => {
            let sum = map.written_sum();
            let before = job.downloaded_bytes;
            apply_progress_from_sum(job, sum);
            ReconcileResult {
                downloaded_bytes: sum,
                on_disk: sum,
                changed: before != sum,
                used_metadata_len: false,
                version_gated,
                used_map_sum: true,
                map_consistent: true,
                resume_required: false,
            }
        }
        ResumeOracle::RestartRequired => ReconcileResult {
            downloaded_bytes: job.downloaded_bytes,
            on_disk: job.downloaded_bytes,
            changed: false,
            used_metadata_len: false,
            version_gated,
            used_map_sum: false,
            map_consistent: false,
            resume_required: true,
        },
        ResumeOracle::FreshSingle | ResumeOracle::LegacySingle => {
            let disk = on_disk.expect("FreshSingle/LegacySingle require Some(on_disk)");
            if is_untracked_preallocate_hole(job, disk) {
                ReconcileResult {
                    downloaded_bytes: job.downloaded_bytes,
                    on_disk: disk,
                    changed: false,
                    used_metadata_len: false,
                    version_gated: false,
                    used_map_sum: false,
                    map_consistent: false,
                    resume_required: false,
                }
            } else {
                apply_partial_progress_from_disk(job, disk)
            }
        }
    }
}

pub async fn reconcile_partial_progress(job: &mut Job) -> ReconcileResult {
    let need_disk = matches!(
        resume_oracle(job),
        ResumeOracle::FreshSingle | ResumeOracle::LegacySingle
    );
    let on_disk = if need_disk {
        Some(metadata_len(&job.temp_path).await.unwrap_or(0))
    } else {
        None
    };
    reconcile_from_oracle(job, on_disk)
}

pub async fn move_to_final_path(
    temp_path: &Path,
    target_path: &Path,
    replace: bool,
) -> Result<PathBuf, String> {
    let final_path = if replace {
        replace_final_path(temp_path, target_path).await?;
        return Ok(target_path.to_path_buf());
    } else {
        allocate_final_path(target_path).await?
    };

    fs::rename(io_path(temp_path), io_path(&final_path))
        .await
        .map_err(|error| format!("Could not finalize downloaded file: {error}"))?;

    Ok(final_path)
}

async fn replace_final_path(temp_path: &Path, target_path: &Path) -> Result<(), String> {
    if !path_exists(target_path) {
        fs::rename(io_path(temp_path), io_path(target_path))
            .await
            .map_err(|error| format!("Could not finalize downloaded file: {error}"))?;
        return Ok(());
    }

    let mut sidecar = target_path.as_os_str().to_os_string();
    sidecar.push(".replaced");
    let sidecar = PathBuf::from(sidecar);
    if path_exists(&sidecar) {
        fs::remove_file(io_path(&sidecar))
            .await
            .map_err(|error| format!("Could not clear leftover replacement backup: {error}"))?;
    }

    fs::rename(io_path(target_path), io_path(&sidecar))
        .await
        .map_err(|error| format!("Could not move existing download aside: {error}"))?;

    if let Err(error) = fs::rename(io_path(temp_path), io_path(target_path)).await {
        let _ = fs::rename(io_path(&sidecar), io_path(target_path)).await;
        return Err(format!(
            "Could not finalize downloaded file: {error}. The original file was kept."
        ));
    }

    let _ = fs::remove_file(io_path(&sidecar)).await;
    Ok(())
}

pub async fn allocate_final_path(target_path: &Path) -> Result<PathBuf, String> {
    if !path_exists(target_path) {
        return Ok(target_path.to_path_buf());
    }

    let stem = target_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let extension = target_path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    let parent = target_path
        .parent()
        .ok_or_else(|| "Download path has no parent directory.".to_string())?;

    for index in 1..10_000 {
        let candidate = parent.join(format!("{stem} ({index}){extension}"));
        if !path_exists(&candidate) {
            return Ok(candidate);
        }
    }

    Err("Could not allocate a unique final download path.".into())
}

pub async fn remove_partial(path: &Path) {
    let _ = fs::remove_file(io_path(path)).await;
}

/// What happened to a `.part` whose bytes were rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RejectedPartialClear {
    /// Unlink removed it, or it was already gone. Nothing left to resume.
    Gone,
    /// Delete failed and `set_len(0)` succeeded. The next offset is 0.
    Truncated,
    /// Delete and truncate both failed. The rejected bytes are still the file.
    Unchanged,
}

/// Drop a rejected `.part`. Delete is enough when it works. A locked file
/// (Windows antivirus is the usual case) stays on disk, so the bytes are
/// truncated in place. When both fail, the caller must persist
/// [`Job::rejected_partial`](super::job::Job::rejected_partial): the on-disk
/// length is not a resume offset.
/// A finished download is not passed here: truncating that would destroy it.
///
/// On Windows the read-only attribute does not stop this delete: it opens
/// the file for `DELETE` and sets the disposition flag. A handle opened
/// without `FILE_SHARE_DELETE` and without `FILE_SHARE_WRITE` does stop
/// both this delete and the truncate.
pub async fn clear_rejected_partial(path: &Path) -> RejectedPartialClear {
    // Tests lock the file here, after the writer has closed it. A
    // FILE_SHARE_NONE handle cannot be opened while that writer is still open.
    #[cfg(test)]
    rejected_clear_hook::run(path);
    match fs::remove_file(io_path(path)).await {
        Ok(()) => return RejectedPartialClear::Gone,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return RejectedPartialClear::Gone;
        }
        Err(_) => {}
    }
    let path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || truncate_rejected_partial(&path)).await {
        Ok(Ok(())) => RejectedPartialClear::Truncated,
        _ => RejectedPartialClear::Unchanged,
    }
}

fn truncate_rejected_partial(path: &Path) -> io::Result<()> {
    let file = open_download_file(path, false, true, false, true)?;
    file.set_len(0)?;
    Ok(())
}

/// Path-keyed lock installed by tests. Production builds have no hook.
#[cfg(test)]
mod rejected_clear_hook {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    type Hook = Arc<dyn Fn() + Send + Sync>;

    static HOOKS: Mutex<Vec<(PathBuf, Hook)>> = Mutex::new(Vec::new());

    pub(crate) fn install(path: &Path, hook: Hook) {
        let mut guard = HOOKS.lock().unwrap_or_else(|error| error.into_inner());
        guard.retain(|(existing, _)| existing != path);
        guard.push((path.to_path_buf(), hook));
    }

    pub(crate) fn remove(path: &Path) {
        let mut guard = HOOKS.lock().unwrap_or_else(|error| error.into_inner());
        guard.retain(|(existing, _)| existing != path);
    }

    pub(crate) fn run(path: &Path) {
        let hook = {
            let guard = HOOKS.lock().unwrap_or_else(|error| error.into_inner());
            guard
                .iter()
                .find(|(existing, _)| existing == path)
                .map(|(_, hook)| Arc::clone(hook))
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(test)]
pub(crate) use rejected_clear_hook::{
    install as install_rejected_clear_hook, remove as remove_rejected_clear_hook,
};

pub fn parse_content_disposition_filename(header_value: &str) -> Option<String> {
    if let Some(encoded) = header_value
        .split(';')
        .find_map(|segment| segment.trim().strip_prefix("filename*="))
    {
        let sanitized = decode_content_disposition_filename(encoded);
        if !sanitized.is_empty() {
            return Some(sanitized);
        }
    }

    header_value
        .split(';')
        .find_map(|segment| segment.trim().strip_prefix("filename="))
        .map(decode_content_disposition_filename)
        .filter(|value| !value.is_empty())
}

pub fn decode_content_disposition_filename(value: &str) -> String {
    let value = value.trim().trim_matches('"').trim();
    let encoded = value.split("''").nth(1).unwrap_or(value);
    let decoded = percent_decode_str(encoded).decode_utf8_lossy();
    sanitize_filename(decoded.trim())
}

pub fn derive_filename_from_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    let candidate = parsed
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())?;
    let decoded = percent_decode_str(candidate).decode_utf8_lossy();
    let sanitized = sanitize_filename(&decoded);
    if sanitized.is_empty() || sanitized == "download.bin" {
        None
    } else {
        Some(sanitized)
    }
}

/// Unicode format / bidi controls (Cf) that are not `char::is_control` but can
/// spoof a filename's visible extension (U+202E RIGHT-TO-LEFT OVERRIDE, etc.).
fn is_filename_format_char(character: char) -> bool {
    matches!(
        character,
        '\u{200B}'..='\u{200F}' // ZWSP..RLM
            | '\u{202A}'..='\u{202E}' // LRE..RLO
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}' // BOM / ZWNBSP
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

pub fn sanitize_filename(input: &str) -> String {
    let sanitized: String = input
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            character if character.is_control() || is_filename_format_char(character) => '_',
            _ => character,
        })
        .collect();

    let mut sanitized = sanitized.trim().trim_matches('.').trim().to_string();
    if is_windows_reserved_filename(&sanitized) {
        sanitized.push('_');
    }
    if sanitized.is_empty() {
        sanitized = "download.bin".into();
    }
    sanitized
}

pub fn is_windows_reserved_filename(filename: &str) -> bool {
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(filename)
        .to_ascii_uppercase();

    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn temp_path_for(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_os_string();
    path.push(".part");
    PathBuf::from(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilenameConflictPolicy {
    #[default]
    Uniquify,
    Overwrite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilenameCollision {
    pub filename: String,
    pub target_path: PathBuf,
    pub temp_path: PathBuf,
    pub blocks_overwrite: bool,
    pub suggested_unique_name: String,
}

pub fn preferred_download_paths(
    directory: &Path,
    preferred_name: &str,
) -> (String, PathBuf, PathBuf) {
    let preferred = sanitize_filename(preferred_name);
    let preferred = if preferred.is_empty() {
        "download.bin".into()
    } else {
        preferred
    };
    let target = directory.join(&preferred);
    let temp = temp_path_for(&target);
    (preferred, target, temp)
}

fn occupied_union_hits(
    path: &Path,
    occupied_targets: &[PathBuf],
    occupied_temps: &[PathBuf],
) -> bool {
    path_occupied(path, occupied_targets) || path_occupied(path, occupied_temps)
}

fn paths_are_taken(
    target: &Path,
    temp: &Path,
    occupied_targets: &[PathBuf],
    occupied_temps: &[PathBuf],
) -> bool {
    occupied_union_hits(target, occupied_targets, occupied_temps)
        || occupied_union_hits(temp, occupied_targets, occupied_temps)
        || path_exists(target)
        || path_exists(temp)
}

fn job_owns_paths(job: &Job, target: &Path, temp: &Path) -> bool {
    same_occupied_path(&job.target_path, target) || same_occupied_path(&job.temp_path, temp)
}

fn job_blocks_overwrite(target: &Path, temp: &Path, jobs: &[Job]) -> bool {
    jobs.iter().any(|job| {
        job.state != super::job::JobState::Completed && job_owns_paths(job, target, temp)
    })
}

fn pending_temp_blocks_overwrite(
    temp: &Path,
    occupied_temps: &[PathBuf],
    jobs: &[Job],
    extra_jobs: &[Job],
) -> bool {
    if !occupied_temps
        .iter()
        .any(|path| same_occupied_path(path, temp))
    {
        return false;
    }
    !jobs
        .iter()
        .chain(extra_jobs.iter())
        .any(|job| same_occupied_path(&job.temp_path, temp))
}

pub fn find_filename_collision(
    directory: &Path,
    preferred_name: &str,
    jobs: &[Job],
) -> Option<FilenameCollision> {
    let occupied_targets: Vec<PathBuf> = jobs.iter().map(|job| job.target_path.clone()).collect();
    let occupied_temps: Vec<PathBuf> = jobs.iter().map(|job| job.temp_path.clone()).collect();
    find_filename_collision_occupied(
        directory,
        preferred_name,
        &occupied_targets,
        &occupied_temps,
        jobs,
    )
}

fn find_filename_collision_occupied(
    directory: &Path,
    preferred_name: &str,
    occupied_targets: &[PathBuf],
    occupied_temps: &[PathBuf],
    jobs: &[Job],
) -> Option<FilenameCollision> {
    let (filename, target, temp) = preferred_download_paths(directory, preferred_name);
    if !paths_are_taken(&target, &temp, occupied_targets, occupied_temps) {
        return None;
    }
    let (suggested_unique_name, _, _) =
        allocate_unique_download_paths(directory, &filename, occupied_targets, occupied_temps);
    Some(FilenameCollision {
        blocks_overwrite: job_blocks_overwrite(&target, &temp, jobs),
        filename,
        target_path: target,
        temp_path: temp,
        suggested_unique_name,
    })
}

pub fn allocate_download_paths(
    directory: &Path,
    preferred_name: &str,
    occupied_targets: &[PathBuf],
    occupied_temps: &[PathBuf],
    jobs: &[Job],
    extra_jobs: &[Job],
    policy: FilenameConflictPolicy,
) -> (String, PathBuf, PathBuf, bool) {
    if policy == FilenameConflictPolicy::Overwrite {
        let (name, target, temp) = preferred_download_paths(directory, preferred_name);
        let blocked = job_blocks_overwrite(&target, &temp, jobs)
            || job_blocks_overwrite(&target, &temp, extra_jobs)
            || pending_temp_blocks_overwrite(&temp, occupied_temps, jobs, extra_jobs)
            || occupied_temps
                .iter()
                .any(|path| same_occupied_path(path, &target))
            || occupied_targets
                .iter()
                .any(|path| same_occupied_path(path, &temp));
        if !blocked {
            return (name, target, temp, true);
        }
    }
    let (name, target, temp) =
        allocate_unique_download_paths(directory, preferred_name, occupied_targets, occupied_temps);
    (name, target, temp, false)
}

pub fn allocate_unique_download_paths(
    directory: &Path,
    preferred_name: &str,
    occupied_targets: &[PathBuf],
    occupied_temps: &[PathBuf],
) -> (String, PathBuf, PathBuf) {
    let (preferred, _, _) = preferred_download_paths(directory, preferred_name);

    let stem = Path::new(&preferred)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download")
        .to_string();
    let extension = Path::new(&preferred)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();

    for index in 0..10_000 {
        let name = if index == 0 {
            preferred.clone()
        } else {
            format!("{stem} ({index}){extension}")
        };
        let target = directory.join(&name);
        let temp = temp_path_for(&target);
        if !paths_are_taken(&target, &temp, occupied_targets, occupied_temps) {
            return (name, target, temp);
        }
    }

    let name = format!("{stem}-{}.part-fallback{extension}", uuid::Uuid::new_v4());
    let target = directory.join(&name);
    let temp = temp_path_for(&target);
    (name, target, temp)
}

pub fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let value = value.trim();
    // RFC 9110: range unit is case-insensitive.
    let (unit, rest) = value.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let range_and_total = rest.trim();
    let (range, total) = range_and_total.split_once('/')?;
    // 416 unsatisfied-range form: `bytes */TOTAL` — no start/end to resume from.
    if range.trim() == "*" {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim().parse().ok()?;
    let total = total.trim();
    let total = if total == "*" {
        None
    } else {
        Some(total.parse().ok()?)
    };
    Some((start, end, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::segment::{Segment, SegmentMap, SegmentState};

    #[cfg(windows)]
    use std::io::{Read, Seek, SeekFrom};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn sanitizes_unsafe_names() {
        assert_eq!(sanitize_filename("a/b\\c:d?.zip"), "a_b_c_d_.zip");
    }

    #[test]
    fn sanitizes_bidi_and_format_chars_in_filenames() {
        // U+202E RLO can make `photo.jpg\u{202E}exe` look like `exe.jpg`.
        assert_eq!(
            sanitize_filename("photo.jpg\u{202E}exe"),
            "photo.jpg_exe"
        );
        assert_eq!(
            sanitize_filename("report\u{202A}pdf\u{202C}.zip"),
            "report_pdf_.zip"
        );
        assert!(!sanitize_filename("a\u{200B}b.zip").contains('\u{200B}'));
        assert!(!sanitize_filename("a\u{FEFF}b.zip").contains('\u{FEFF}'));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clear_rejected_partial_truncates_when_directory_is_not_writable() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reject-trunc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.bin.part");
        std::fs::write(&file, b"rejected-prefix").unwrap();
        let mut perms = std::fs::metadata(&dir).unwrap().permissions();
        perms.set_mode(0o555);
        std::fs::set_permissions(&dir, perms).unwrap();

        clear_rejected_partial(&file).await;
        let len = metadata_len(&file).await;

        let mut perms = std::fs::metadata(&dir).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&dir, perms).unwrap();
        assert_eq!(
            len,
            Some(0),
            "a failed delete must drop the rejected bytes in place"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clear_rejected_partial_is_unchanged_when_truncate_also_fails() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reject-both-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.bin.part");
        let body = b"rejected-prefix";
        std::fs::write(&file, body).unwrap();
        let mut file_perms = std::fs::metadata(&file).unwrap().permissions();
        file_perms.set_mode(0o444);
        std::fs::set_permissions(&file, file_perms).unwrap();
        let mut dir_perms = std::fs::metadata(&dir).unwrap().permissions();
        dir_perms.set_mode(0o555);
        std::fs::set_permissions(&dir, dir_perms).unwrap();

        let clear = clear_rejected_partial(&file).await;
        let bytes = std::fs::read(&file).ok();

        let mut file_perms = std::fs::metadata(&file).unwrap().permissions();
        file_perms.set_mode(0o644);
        std::fs::set_permissions(&file, file_perms).unwrap();
        let mut dir_perms = std::fs::metadata(&dir).unwrap().permissions();
        dir_perms.set_mode(0o755);
        std::fs::set_permissions(&dir, dir_perms).unwrap();

        assert_eq!(clear, RejectedPartialClear::Unchanged);
        assert_eq!(bytes.as_deref(), Some(body.as_slice()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn clear_rejected_partial_truncates_when_delete_is_sharing_violation() {
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reject-share-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.bin.part");
        std::fs::write(&file, b"rejected-prefix").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&file)
            .unwrap();

        clear_rejected_partial(&file).await;
        let len = metadata_len(&file).await;
        drop(held);

        assert_eq!(
            len,
            Some(0),
            "a sharing violation on delete must still drop the rejected bytes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn clear_rejected_partial_is_unchanged_when_write_is_also_denied() {
        const FILE_SHARE_NONE: u32 = 0;
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reject-share-none-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.bin.part");
        let body = b"rejected-prefix";
        std::fs::write(&file, body).unwrap();
        // share_mode(0) denies every later open, including the read this
        // assertion would otherwise use. The bytes are read through the holder.
        let mut held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_NONE)
            .open(&file)
            .unwrap();

        let clear = clear_rejected_partial(&file).await;
        held.seek(SeekFrom::Start(0)).unwrap();
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes).unwrap();
        drop(held);

        assert_eq!(clear, RejectedPartialClear::Unchanged);
        assert_eq!(bytes, body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn disk_free_query_path_adds_unc_trailing_sep() {
        let q = disk_free_query_path(Path::new(r"\\server\share\file.part"));
        let s = q.to_string_lossy();
        assert!(s.ends_with('\\'), "UNC query must end with \\, got {s}");
        assert!(
            is_unc_share_root(Path::new(s.trim_end_matches('\\'))),
            "should stop at share root, got {s}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn disk_free_query_path_walks_to_existing_ancestor() {
        let dir = std::env::temp_dir();
        let missing = dir
            .join("no-such-dir-rusticdl-free-space")
            .join("file.part");
        let q = disk_free_query_path(&missing);
        assert!(q.exists(), "query path should exist: {}", q.display());
    }

    #[tokio::test]
    async fn reconcile_version_gate_skips_metadata_len() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-v1-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 10_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 1;
        job.downloaded_bytes = 42; // map-authoritative placeholder
        job.total_bytes = 10_000;

        let result = reconcile_partial_progress(&mut job).await;
        assert!(result.version_gated);
        assert!(!result.used_metadata_len);
        assert!(result.resume_required);
        assert!(!result.map_consistent);
        assert_eq!(result.downloaded_bytes, 42);
        assert_eq!(job.downloaded_bytes, 42); // unchanged — no metadata_len

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preallocate_hole_includes_unknown_total() {
        assert!(looks_like_preallocate_hole(0, 10_000, 0));
        assert!(looks_like_preallocate_hole(0, 10_000, 10_000));
        assert!(!looks_like_preallocate_hole(0, 50, 10_000));
        assert!(!looks_like_preallocate_hole(1, 10_000, 0));
        assert!(!looks_like_preallocate_hole(0, 0, 0));
    }

    #[tokio::test]
    async fn reconcile_skips_metadata_len_for_unknown_total_hole() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-hole-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 8_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 0;
        job.downloaded_bytes = 0;
        job.total_bytes = 0;

        let result = reconcile_partial_progress(&mut job).await;
        assert!(!result.used_metadata_len);
        assert!(!result.changed);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(result.on_disk, 8_000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_rejected_partial_ignores_file_length_and_segment_sum() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reconcile-rejected-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0xFFu8; 4_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.downloaded_bytes = 4_000;
        job.total_bytes = 4_000;
        job.progress = 100.0;
        job.rejected_partial = true;
        job.transfer_format_version = 1;
        job.segment_map = Some(SegmentMap {
            total_bytes: 4_000,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 3_999,
                written: 4_000,
                state: SegmentState::Completed,
            }],
            preallocated: true,
        });

        let result = reconcile_partial_progress(&mut job).await;
        assert!(!result.used_metadata_len);
        assert!(!result.used_map_sum);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.progress, 0.0);
        assert!(job.rejected_partial);
        assert!(
            job.segment_map.is_some(),
            "the map stays until a truncate-open"
        );
        assert_eq!(std::fs::metadata(&job.temp_path).unwrap().len(), 4_000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_v0_uses_metadata_len() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-v0-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![1u8; 1234]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 0;
        job.downloaded_bytes = 0;
        job.total_bytes = 5000;

        let result = reconcile_partial_progress(&mut job).await;
        assert!(!result.version_gated);
        assert!(result.used_metadata_len);
        assert!(!result.used_map_sum);
        assert!(!result.resume_required);
        assert_eq!(result.downloaded_bytes, 1234);
        assert_eq!(job.downloaded_bytes, 1234);
        assert!((job.progress - 24.68).abs() < 0.1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_map_sum_ignores_preallocated_file_len() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-map-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 10_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 1;
        job.downloaded_bytes = 0;
        job.total_bytes = 10_000;
        let map = crate::download::segment::SegmentMap {
            total_bytes: 10_000,
            segment_count: 2,
            segments: vec![
                crate::download::segment::Segment {
                    index: 0,
                    start: 0,
                    end: 4_999,
                    written: 100,
                    state: crate::download::segment::SegmentState::Active,
                },
                crate::download::segment::Segment {
                    index: 1,
                    start: 5_000,
                    end: 9_999,
                    written: 50,
                    state: crate::download::segment::SegmentState::Pending,
                },
            ],
            preallocated: true,
        };
        job.segment_map = Some(map);

        let result = reconcile_partial_progress(&mut job).await;
        assert!(result.used_map_sum);
        assert!(!result.used_metadata_len);
        assert!(result.version_gated);
        assert!(result.map_consistent);
        assert!(!result.resume_required);
        assert_eq!(result.downloaded_bytes, 150);
        assert_eq!(job.downloaded_bytes, 150);
        assert!((job.progress - 1.5).abs() < 0.01);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_map_present_without_version_still_uses_sum() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reconcile-map-v0-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 8_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 0;
        job.downloaded_bytes = 999;
        job.total_bytes = 8_000;
        let map = crate::download::segment::SegmentMap {
            total_bytes: 8_000,
            segment_count: 2,
            segments: vec![
                crate::download::segment::Segment {
                    index: 0,
                    start: 0,
                    end: 3_999,
                    written: 40,
                    state: crate::download::segment::SegmentState::Active,
                },
                crate::download::segment::Segment {
                    index: 1,
                    start: 4_000,
                    end: 7_999,
                    written: 10,
                    state: crate::download::segment::SegmentState::Pending,
                },
            ],
            preallocated: false,
        };
        job.segment_map = Some(map);

        let result = reconcile_partial_progress(&mut job).await;
        assert!(result.used_map_sum);
        assert!(!result.used_metadata_len);
        assert!(!result.version_gated);
        assert!(result.map_consistent);
        assert!(!result.resume_required);
        assert_eq!(job.downloaded_bytes, 50);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_inconsistent_map_fails_resume_skips_metadata_len() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reconcile-bad-map-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 8_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 1;
        job.downloaded_bytes = 77;
        job.total_bytes = 8_000;
        job.segment_map = Some(crate::download::segment::SegmentMap {
            total_bytes: 8_000,
            segment_count: 2,
            segments: vec![
                crate::download::segment::Segment {
                    index: 0,
                    start: 0,
                    end: 3_999,
                    written: 40,
                    state: crate::download::segment::SegmentState::Active,
                },
                crate::download::segment::Segment {
                    index: 1,
                    start: 0, // overlap — inconsistent
                    end: 7_999,
                    written: 10,
                    state: crate::download::segment::SegmentState::Pending,
                },
            ],
            preallocated: true,
        });

        let result = reconcile_partial_progress(&mut job).await;
        assert!(result.resume_required);
        assert!(!result.map_consistent);
        assert!(!result.used_metadata_len);
        assert!(!result.used_map_sum);
        assert_eq!(job.downloaded_bytes, 77); // unchanged — do not invent

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_content_disposition() {
        let name =
            parse_content_disposition_filename("attachment; filename=\"report (final).pdf\"")
                .unwrap();
        assert_eq!(name, "report (final).pdf");
    }

    #[test]
    fn derives_filename_from_url() {
        let name = derive_filename_from_url("https://cdn.example.com/files/hello%20world.iso?x=1")
            .unwrap();
        assert_eq!(name, "hello world.iso");
    }

    #[test]
    fn parses_content_range_header() {
        let (start, end, total) = parse_content_range("bytes 100-199/1000").unwrap();
        assert_eq!((start, end, total), (100, 199, Some(1000)));
    }

    #[test]
    fn parses_content_range_unit_case_insensitive() {
        let (start, end, total) = parse_content_range("Bytes 100-199/1000").unwrap();
        assert_eq!((start, end, total), (100, 199, Some(1000)));
        let (start, end, total) = parse_content_range("BYTES 0-0/*").unwrap();
        assert_eq!((start, end, total), (0, 0, None));
    }

    #[test]
    fn parses_content_range_star_total() {
        let (start, end, total) = parse_content_range("bytes 0-0/*").unwrap();
        assert_eq!((start, end, total), (0, 0, None));

        let (start, end, total) = parse_content_range("bytes 500-999/*").unwrap();
        assert_eq!((start, end, total), (500, 999, None));
    }

    #[test]
    fn parse_content_range_rejects_unsatisfied_and_garbage() {
        assert!(parse_content_range("bytes */1000").is_none());
        assert!(parse_content_range("bytes */*").is_none());
        assert!(parse_content_range("items 0-1/2").is_none());
        assert!(parse_content_range("bytes abc-def/10").is_none());
        assert!(parse_content_range("bytes 0-1/nope").is_none());
        assert!(parse_content_range("").is_none());
    }

    #[test]
    fn allocates_unique_download_paths() {
        let dir = std::env::temp_dir().join(format!("rusticdl-path-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (n1, t1, p1) = allocate_unique_download_paths(&dir, "file.zip", &[], &[]);
        assert_eq!(n1, "file.zip");
        let (n2, t2, p2) =
            allocate_unique_download_paths(&dir, "file.zip", &[t1.clone()], &[p1.clone()]);
        assert_eq!(n2, "file (1).zip");
        assert_ne!(t1, t2);
        assert_ne!(p1, p2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn collision_job(dir: &std::path::Path, name: &str, state: super::super::job::JobState) -> Job {
        let target = dir.join(name);
        let temp = temp_path_for(&target);
        let mut job = Job::new("https://example.com/file".into(), name.into(), target, temp);
        job.state = state;
        job
    }

    #[test]
    fn finds_collision_for_on_disk_file() {
        let dir = std::env::temp_dir().join(format!("rusticdl-col-disk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("report.pdf"), b"old").unwrap();
        let found = find_filename_collision(&dir, "report.pdf", &[]).expect("collision");
        assert_eq!(found.filename, "report.pdf");
        assert!(!found.blocks_overwrite);
        assert_eq!(found.suggested_unique_name, "report (1).pdf");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_collision_for_leftover_part() {
        let dir = std::env::temp_dir().join(format!("rusticdl-col-part-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clip.bin.part"), b"partial").unwrap();
        let found = find_filename_collision(&dir, "clip.bin", &[]).expect("collision");
        assert_eq!(found.filename, "clip.bin");
        assert_eq!(found.suggested_unique_name, "clip (1).bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_collision_for_occupied_job_target() {
        let dir = std::env::temp_dir().join(format!("rusticdl-col-job-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "taken.zip", super::super::job::JobState::Completed);
        let found = find_filename_collision(&dir, "taken.zip", &[job]).expect("collision");
        assert!(!found.blocks_overwrite);
        assert_eq!(found.suggested_unique_name, "taken (1).zip");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collision_marks_active_job_owner() {
        let dir = std::env::temp_dir().join(format!("rusticdl-col-act-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "busy.iso", super::super::job::JobState::Downloading);
        let found = find_filename_collision(&dir, "busy.iso", &[job]).expect("collision");
        assert!(found.blocks_overwrite);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collision_failed_job_blocks_overwrite() {
        let dir = std::env::temp_dir().join(format!("rusticdl-col-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "retry.bin", super::super::job::JobState::Failed);
        let found = find_filename_collision(&dir, "retry.bin", &[job]).expect("collision");
        assert!(found.blocks_overwrite);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_allocate_keeps_original_name() {
        let dir = std::env::temp_dir().join(format!("rusticdl-ow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file.zip"), b"old").unwrap();
        let (name, target, _, replace) = allocate_download_paths(
            &dir,
            "file.zip",
            &[],
            &[],
            &[],
            &[],
            FilenameConflictPolicy::Overwrite,
        );
        assert_eq!(name, "file.zip");
        assert_eq!(target, dir.join("file.zip"));
        assert!(replace);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_allocate_keeps_name_when_completed_job_owns_path() {
        let dir = std::env::temp_dir().join(format!("rusticdl-ow-done-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "file.zip", super::super::job::JobState::Completed);
        let occupied = vec![job.target_path.clone()];
        let occupied_temps = vec![job.temp_path.clone()];
        let (name, _, _, replace) = allocate_download_paths(
            &dir,
            "file.zip",
            &occupied,
            &occupied_temps,
            &[job],
            &[],
            FilenameConflictPolicy::Overwrite,
        );
        assert_eq!(name, "file.zip");
        assert!(replace);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_allocate_falls_back_when_active_job_owns_path() {
        let dir = std::env::temp_dir().join(format!("rusticdl-ow-act-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "file.zip", super::super::job::JobState::Paused);
        let occupied = vec![job.target_path.clone()];
        let occupied_temps = vec![job.temp_path.clone()];
        let (name, _, _, replace) = allocate_download_paths(
            &dir,
            "file.zip",
            &occupied,
            &occupied_temps,
            &[job],
            &[],
            FilenameConflictPolicy::Overwrite,
        );
        assert_eq!(name, "file (1).zip");
        assert!(!replace);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_allocate_falls_back_when_failed_job_owns_path() {
        let dir = std::env::temp_dir().join(format!("rusticdl-ow-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = collision_job(&dir, "file.zip", super::super::job::JobState::Failed);
        let occupied = vec![job.target_path.clone()];
        let occupied_temps = vec![job.temp_path.clone()];
        let (name, _, _, replace) = allocate_download_paths(
            &dir,
            "file.zip",
            &occupied,
            &occupied_temps,
            &[job],
            &[],
            FilenameConflictPolicy::Overwrite,
        );
        assert_eq!(name, "file (1).zip");
        assert!(!replace);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn move_to_final_path_replaces_when_requested() {
        let dir = std::env::temp_dir().join(format!("rusticdl-final-rep-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("keep-name.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&target, b"old-bytes").unwrap();
        std::fs::write(&temp, b"new-bytes").unwrap();
        let final_path = move_to_final_path(&temp, &target, true).await.unwrap();
        assert_eq!(final_path, target);
        assert_eq!(std::fs::read(&target).unwrap(), b"new-bytes");
        assert!(!temp.exists());
        let sidecar = {
            let mut p = target.as_os_str().to_os_string();
            p.push(".replaced");
            std::path::PathBuf::from(p)
        };
        assert!(!sidecar.exists(), "replacement backup must be removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn move_to_final_path_uniquifies_when_not_replacing() {
        let dir = std::env::temp_dir().join(format!("rusticdl-final-uni-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("keep-name.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&target, b"old-bytes").unwrap();
        std::fs::write(&temp, b"new-bytes").unwrap();
        let final_path = move_to_final_path(&temp, &target, false).await.unwrap();
        assert_eq!(final_path, dir.join("keep-name (1).bin"));
        assert_eq!(std::fs::read(&target).unwrap(), b"old-bytes");
        assert_eq!(std::fs::read(&final_path).unwrap(), b"new-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconciles_downloaded_bytes_from_temp_file_length() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("payload.bin");
        let temp = temp_path_for(&target);
        let on_disk_len = 1234u64;
        std::fs::write(&temp, vec![0u8; on_disk_len as usize]).unwrap();

        let mut job = Job::new(
            "https://example.com/payload.bin".into(),
            "payload.bin".into(),
            target,
            temp.clone(),
        );
        job.downloaded_bytes = 100;
        job.total_bytes = 5000;
        job.progress = 2.0;

        let result = reconcile_partial_progress(&mut job).await;
        assert_eq!(result.on_disk, on_disk_len);
        assert!(result.changed);
        assert_eq!(job.downloaded_bytes, on_disk_len);
        let expected_progress = (on_disk_len as f64 / 5000.0) * 100.0;
        assert!((job.progress - expected_progress).abs() < 1e-9);

        let again = reconcile_partial_progress(&mut job).await;
        assert_eq!(again.on_disk, on_disk_len);
        assert!(!again.changed);

        std::fs::remove_file(&temp).unwrap();
        let missing = reconcile_partial_progress(&mut job).await;
        assert_eq!(missing.on_disk, 0);
        assert!(missing.changed);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.progress, 0.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_without_total_leaves_progress_unchanged() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reconcile-nototal-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("unknown.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![1u8; 50]).unwrap();

        let mut job = Job::new(
            "https://example.com/unknown.bin".into(),
            "unknown.bin".into(),
            target,
            temp,
        );
        job.downloaded_bytes = 0;
        job.total_bytes = 0;
        job.progress = 12.5;

        let result = reconcile_partial_progress(&mut job).await;
        assert!(!result.used_metadata_len);
        assert!(!result.changed);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.progress, 12.5);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconciles_downward_when_counters_ahead_of_disk() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconcile-down-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("payload.bin");
        let temp = temp_path_for(&target);
        std::fs::write(&temp, vec![0u8; 50]).unwrap();

        let mut job = Job::new(
            "https://example.com/payload.bin".into(),
            "payload.bin".into(),
            target,
            temp,
        );
        job.downloaded_bytes = 900;
        job.total_bytes = 1000;
        job.progress = 90.0;

        let result = reconcile_partial_progress(&mut job).await;
        assert_eq!(result.on_disk, 50);
        assert!(result.changed);
        assert_eq!(job.downloaded_bytes, 50);
        assert!((job.progress - 5.0).abs() < 1e-9);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repairs_progress_when_bytes_match_but_percent_stale() {
        let mut job = Job::new(
            "https://example.com/x.bin".into(),
            "x.bin".into(),
            PathBuf::from("x.bin"),
            PathBuf::from("x.bin.part"),
        );
        job.downloaded_bytes = 250;
        job.total_bytes = 1000;
        job.progress = 99.0; // corrupt relative to bytes

        let result = apply_partial_progress_from_disk(&mut job, 250);
        assert!(result.changed);
        assert_eq!(job.downloaded_bytes, 250);
        assert!((job.progress - 25.0).abs() < 1e-9);
    }

    #[test]
    fn preallocate_margin_is_max_of_64mib_and_one_percent() {
        assert_eq!(preallocate_margin(0), 64 * 1024 * 1024);
        assert_eq!(preallocate_margin(100), 64 * 1024 * 1024);
        let big = 20 * 1024 * 1024 * 1024u64; // 20 GiB → 1% = 200 MiB
        assert_eq!(preallocate_margin(big), big / 100);
    }

    #[test]
    fn free_space_gate_helpers() {
        let total = 1000u64;
        let remaining = 100u64;
        let margin = preallocate_margin(total);
        assert!(!free_space_allows_write(remaining, remaining));
        assert!(free_space_allows_write(remaining + 1, remaining));
        assert!(!free_space_allows_preallocate(
            remaining + margin,
            remaining,
            total
        ));
        assert!(free_space_allows_preallocate(
            remaining + margin + 1,
            remaining,
            total
        ));
    }

    #[tokio::test]
    async fn free_space_bytes_on_temp() {
        let dir = std::env::temp_dir();
        let free = free_space_bytes(&dir).await;
        #[cfg(windows)]
        {
            let free = free.expect("GetDiskFreeSpaceExW should work on temp dir");
            assert!(free > 0, "expected positive free space on temp volume");
        }
        #[cfg(unix)]
        {
            let free = free.expect("statvfs should work on temp dir");
            assert!(free > 0, "expected positive free space on temp volume");
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = free;
        }
    }

    #[test]
    fn ordinal_casefold_collides_names_that_differ_only_by_case() {
        let upper = Path::new(r"C:\dl\Report.pdf");
        let lower = Path::new(r"C:\dl\report.pdf");
        assert_ne!(upper, lower);
        assert!(paths_equal_for_volume(upper, lower, true));
        assert!(!paths_equal_for_volume(upper, lower, false));
        assert!(paths_equal_for_volume(
            Path::new("Résumé.bin"),
            Path::new("résumé.bin"),
            true
        ));
    }

    #[test]
    fn extended_windows_path_prefixes_absolute_and_unc() {
        assert_eq!(
            extended_windows_path_str(r"C:\dl\file.bin"),
            r"\\?\C:\dl\file.bin"
        );
        assert_eq!(
            extended_windows_path_str(r"\\server\share\file.bin"),
            r"\\?\UNC\server\share\file.bin"
        );
        assert_eq!(
            extended_windows_path_str(r"\\?\C:\already"),
            r"\\?\C:\already"
        );
        assert_eq!(extended_windows_path_str("file.bin"), "file.bin");
    }

    #[test]
    fn case_variant_is_taken_before_the_part_file_exists() {
        let dir = Path::new(r"C:\dl");
        let jobs = Vec::new();
        let occupied_targets = vec![dir.join("Report.pdf")];
        let occupied_temps = vec![dir.join("Report.pdf.part")];
        let (_name, target, temp, _) = allocate_download_paths(
            dir,
            "report.pdf",
            &occupied_targets,
            &occupied_temps,
            &jobs,
            &[],
            FilenameConflictPolicy::Uniquify,
        );
        if cfg!(any(windows, target_os = "macos")) {
            assert!(
                !paths_equal_for_volume(&target, &occupied_targets[0], true),
                "case-insensitive volume must not share one .part across case variants, got {}",
                target.display()
            );
            assert!(!paths_equal_for_volume(&temp, &occupied_temps[0], true));
        } else {
            assert_eq!(target, dir.join("report.pdf"));
        }
    }

    #[test]
    fn final_path_that_matches_another_temp_is_taken() {
        let dir = Path::new(r"C:\dl");
        let occupied_targets = vec![dir.join("Notes.txt")];
        let occupied_temps = vec![dir.join("Notes.txt.part")];
        let (_name, target, temp, _) = allocate_download_paths(
            dir,
            "Notes.txt.part",
            &occupied_targets,
            &occupied_temps,
            &[],
            &[],
            FilenameConflictPolicy::Uniquify,
        );
        assert!(
            !same_occupied_path(&target, &occupied_temps[0]),
            "a new final path must not reuse another job's temp, got {}",
            target.display()
        );
        assert!(!same_occupied_path(&temp, &occupied_temps[0]));
    }

    #[test]
    fn overwrite_falls_back_when_final_name_is_another_temp() {
        let dir = Path::new(r"C:\dl");
        let occupied_targets = vec![dir.join("Notes.txt")];
        let occupied_temps = vec![dir.join("Notes.txt.part")];
        let (_name, target, _, replace) = allocate_download_paths(
            dir,
            "Notes.txt.part",
            &occupied_targets,
            &occupied_temps,
            &[],
            &[],
            FilenameConflictPolicy::Overwrite,
        );
        assert!(!replace);
        assert!(
            !same_occupied_path(&target, &occupied_temps[0]),
            "overwrite must not land on another job's temp, got {}",
            target.display()
        );
    }

    #[test]
    fn case_variant_of_another_temp_is_taken_on_windows() {
        let dir = Path::new(r"C:\dl");
        let occupied_targets = vec![dir.join("Notes.txt")];
        let occupied_temps = vec![dir.join("Notes.txt.part")];
        let (_name, target, _, _) = allocate_download_paths(
            dir,
            "notes.txt.part",
            &occupied_targets,
            &occupied_temps,
            &[],
            &[],
            FilenameConflictPolicy::Uniquify,
        );
        if cfg!(any(windows, target_os = "macos")) {
            assert!(
                !paths_equal_for_volume(&target, &occupied_temps[0], true),
                "case-insensitive volume must fold a new final path against another temp, got {}",
                target.display()
            );
        } else {
            assert_eq!(target, dir.join("notes.txt.part"));
        }
    }
}
