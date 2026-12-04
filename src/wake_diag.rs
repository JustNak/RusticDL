//! Opt-in wake CSV. Off unless `RUSTICDL_DIAG=1` (trimmed, same rule as the
//! speed log) or the process was started with `--diag-log`.
#![cfg_attr(not(windows), allow(dead_code))]
//!
//! While off, a hook event is one relaxed flag load and returns. No file,
//! no clock read, no monitor enumeration. The file is
//! `%LOCALAPPDATA%\RusticDL\diag\wake-YYYYMMDD-HHMMSS-<pid>.csv`
//! (UTC stamp). Rows name messages and placement only: no paths, titles,
//! or user text.
//!
//! `wake-*.csv` and `diag-*.csv` stop at [`DIAG_LOG_MAX_BYTES`]. The next
//! write adds one `# truncated` line and further rows are dropped. A full
//! log is not a panic and does not turn the flag off.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::branding::APP_DATA_DIR_NAME;

static ENABLED: AtomicBool = AtomicBool::new(false);
static READY: Once = Once::new();
static FILE: Mutex<Option<DiagFile>> = Mutex::new(None);

#[cfg(test)]
static TEST_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Fixed cap for `wake-*.csv` and `diag-*.csv`. One truncation marker, then
/// writes stop. The process does not panic.
const DIAG_LOG_MAX_BYTES: u64 = 1_048_576;
const TRUNCATION_MARKER: &[u8] = b"# truncated\n";

struct DiagFile {
    file: File,
    bytes: u64,
    truncated: bool,
}

pub struct WakeDiagRow {
    pub t_ms: u64,
    pub msg: &'static str,
    pub wparam: usize,
    pub gap_open: bool,
    pub gap_reason: &'static str,
    pub recorded: &'static str,
    pub live_visible: u8,
    pub live_iconic: u8,
    pub live_zoomed: u8,
    pub rect: (i32, i32, i32, i32),
    pub monitor_count: u32,
    pub action: &'static str,
}

/// Latch the env var and `--diag-log`. Later calls are a load.
pub fn init() {
    READY.call_once(|| {
        let env_value = std::env::var("RUSTICDL_DIAG").ok();
        let on = diag_requested(env_value.as_deref(), std::env::args());
        ENABLED.store(on, Ordering::Relaxed);
    });
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// `RUSTICDL_DIAG` is on only when the trimmed value is exactly `1`.
pub fn diag_requested(
    env_value: Option<&str>,
    args: impl IntoIterator<Item = impl AsRef<str>>,
) -> bool {
    env_value.map(str::trim) == Some("1")
        || args.into_iter().any(|arg| arg.as_ref() == "--diag-log")
}

/// Append one hook row. Returns immediately when diag is off.
pub fn record(row: &WakeDiagRow) {
    if !enabled() {
        return;
    }
    let mut guard = FILE.lock().unwrap_or_else(|err| err.into_inner());
    if guard.is_none() {
        match open_diag_file() {
            Ok(file) => *guard = Some(file),
            Err(err) => {
                eprintln!(
                    "rusticdl: wake diagnostic log could not be opened: {}",
                    err.kind()
                );
                ENABLED.store(false, Ordering::Relaxed);
                return;
            }
        }
    }
    let Some(slot) = guard.as_mut() else {
        return;
    };
    let (wall_utc, _) = utc_text(SystemTime::now());
    let line = format!(
        "{},{},{},{:#x},{},{},{},{},{},{},{},{},{}\n",
        row.t_ms,
        wall_utc,
        row.msg,
        row.wparam,
        u8::from(row.gap_open),
        row.gap_reason,
        row.recorded,
        row.live_visible,
        row.live_iconic,
        row.live_zoomed,
        format_rect(row.rect),
        row.monitor_count,
        row.action
    );
    if append_capped(slot, line.as_bytes()).is_err() {
        eprintln!("rusticdl: wake diagnostic log write failed");
        ENABLED.store(false, Ordering::Relaxed);
    }
}

fn format_rect(rect: (i32, i32, i32, i32)) -> String {
    format!("{};{};{};{}", rect.0, rect.1, rect.2, rect.3)
}

fn open_diag_file() -> std::io::Result<DiagFile> {
    let dir = diag_dir();
    fs::create_dir_all(&dir)?;
    let (_iso, stamp) = utc_text(SystemTime::now());
    let path = dir.join(format!("wake-{stamp}-{}.csv", std::process::id()));
    open_capped_csv(&path, true)
}

const WAKE_CSV_HEADER: &[u8] = b"t_ms_monotonic,wall_utc,msg,wparam,gap_open,gap_reason,recorded_state,live_visible,live_iconic,live_zoomed,rect,monitor_count,action_taken\n";

/// Open `wake-*.csv` or `diag-*.csv` and remember whether it is already capped.
fn open_capped_csv(path: &Path, write_header: bool) -> std::io::Result<DiagFile> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut bytes = file.metadata()?.len();
    if bytes == 0 && write_header {
        file.write_all(WAKE_CSV_HEADER)?;
        file.flush()?;
        bytes = WAKE_CSV_HEADER.len() as u64;
    }
    let truncated = csv_already_truncated(path, bytes)?;
    Ok(DiagFile {
        file,
        bytes,
        truncated,
    })
}

fn csv_already_truncated(path: &Path, bytes: u64) -> std::io::Result<bool> {
    if bytes >= DIAG_LOG_MAX_BYTES {
        return Ok(true);
    }
    let marker_len = TRUNCATION_MARKER.len() as u64;
    if bytes < marker_len {
        return Ok(false);
    }
    // A second read handle, so the append cursor on the writer stays put.
    let mut tail_file = File::open(path)?;
    tail_file.seek(SeekFrom::End(-(marker_len as i64)))?;
    let mut tail = vec![0u8; TRUNCATION_MARKER.len()];
    tail_file.read_exact(&mut tail)?;
    Ok(tail == TRUNCATION_MARKER)
}

/// Append `line`, or one `# truncated` line when the file is at the cap.
/// Later calls write nothing. A write error is returned; this does not panic.
fn append_capped(slot: &mut DiagFile, line: &[u8]) -> std::io::Result<()> {
    if slot.truncated {
        return Ok(());
    }
    let line_len = line.len() as u64;
    if slot.bytes.saturating_add(line_len) > DIAG_LOG_MAX_BYTES {
        slot.file.write_all(TRUNCATION_MARKER)?;
        slot.bytes = slot.bytes.saturating_add(TRUNCATION_MARKER.len() as u64);
        slot.truncated = true;
        slot.file.flush()?;
        return Ok(());
    }
    slot.file.write_all(line)?;
    slot.bytes = slot.bytes.saturating_add(line_len);
    slot.file.flush()?;
    Ok(())
}

fn diag_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_DIR.lock().ok().and_then(|guard| guard.clone()) {
        return dir;
    }
    platform_diag_dir()
}

fn platform_diag_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join(APP_DATA_DIR_NAME).join("diag");
        }
    }
    if let Some(state) = dirs::state_dir() {
        return state.join(APP_DATA_DIR_NAME).join("diag");
    }
    if let Some(local) = dirs::data_local_dir() {
        return local.join(APP_DATA_DIR_NAME).join("diag");
    }
    Path::new(".").join(APP_DATA_DIR_NAME).join("diag")
}

/// `(wall_utc, filename stamp)`.
fn utc_text(now: SystemTime) -> (String, String) {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let hour = tod / 3600;
    let minute = (tod % 3600) / 60;
    let second = tod % 60;
    let (year, month, day) = civil_from_days(days);
    (
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"),
        format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"),
    )
}

/// Howard Hinnant, days since 1970-01-01 to a civil date.
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (y + i64::from(month <= 2)) as i32;
    (year, month, day)
}

#[cfg(test)]
pub fn set_enabled_for_test(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        *FILE.lock().unwrap_or_else(|err| err.into_inner()) = None;
    }
}

#[cfg(test)]
pub fn set_dir_for_test(dir: Option<PathBuf>) {
    *TEST_DIR.lock().unwrap_or_else(|err| err.into_inner()) = dir;
    *FILE.lock().unwrap_or_else(|err| err.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    fn lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    #[test]
    fn diag_requested_trims_like_the_speed_log() {
        assert!(diag_requested(Some("1"), std::iter::empty::<&str>()));
        assert!(diag_requested(Some(" 1 "), std::iter::empty::<&str>()));
        assert!(diag_requested(Some("1\n"), std::iter::empty::<&str>()));
        assert!(!diag_requested(Some("0"), std::iter::empty::<&str>()));
        assert!(!diag_requested(Some(" 1 2"), std::iter::empty::<&str>()));
        assert!(!diag_requested(None, std::iter::empty::<&str>()));
        assert!(diag_requested(None, ["--diag-log"]));
        assert!(!diag_requested(Some("0"), ["--minimized"]));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn wake_diag_writes_nothing_when_off() {
        let _guard = lock();
        let dir =
            std::env::temp_dir().join(format!("rusticdl-wake-diag-off-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        set_dir_for_test(Some(dir.clone()));
        set_enabled_for_test(false);
        record(&WakeDiagRow {
            t_ms: 1,
            msg: "WM_DISPLAYCHANGE",
            wparam: 32,
            gap_open: false,
            gap_reason: "none",
            recorded: "normal",
            live_visible: 1,
            live_iconic: 0,
            live_zoomed: 0,
            rect: (0, 0, 10, 10),
            monitor_count: 1,
            action: "forward",
        });
        let wrote = dir.exists()
            && fs::read_dir(&dir)
                .ok()
                .is_some_and(|mut rd| rd.next().is_some());
        set_dir_for_test(None);
        let _ = fs::remove_dir_all(&dir);
        assert!(!wrote, "wake diag wrote a file while RUSTICDL_DIAG was off");
    }

    #[test]
    fn wake_diag_appends_a_row_when_on() {
        let _guard = lock();
        let dir =
            std::env::temp_dir().join(format!("rusticdl-wake-diag-on-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        set_dir_for_test(Some(dir.clone()));
        set_enabled_for_test(true);
        record(&WakeDiagRow {
            t_ms: 12,
            msg: "WM_DISPLAYCHANGE",
            wparam: 0x20,
            gap_open: false,
            gap_reason: "display-change",
            recorded: "min",
            live_visible: 1,
            live_iconic: 1,
            live_zoomed: 0,
            rect: (40, 40, 360, 240),
            monitor_count: 1,
            action: "skip",
        });
        set_enabled_for_test(false);
        let csv = fs::read_dir(&dir)
            .expect("diag dir")
            .next()
            .expect("csv")
            .expect("entry")
            .path();
        let text = fs::read_to_string(&csv).expect("read csv");
        set_dir_for_test(None);
        let _ = fs::remove_dir_all(&dir);
        let mut lines = text.lines();
        let header = lines.next().unwrap_or("");
        assert!(header.starts_with("t_ms_monotonic,wall_utc,msg,"));
        let row = lines.next().unwrap_or("");
        assert!(
            row.contains(",WM_DISPLAYCHANGE,0x20,0,display-change,min,1,1,0,40;40;360;240,1,skip"),
            "row={row}"
        );
        assert!(row.contains('Z'), "wall_utc={row}");
    }

    #[test]
    fn diag_and_wake_csv_stop_at_the_byte_cap() {
        let _lock = lock();
        let dir = std::env::temp_dir().join(format!("rusticdl-diag-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("diag cap dir");

        let diag_path = dir.join("diag-cap.csv");
        fill_until_capped(&diag_path, false);
        assert_one_marker(&diag_path, "diag-*.csv truncation marker");
        let diag_len = fs::metadata(&diag_path).expect("diag-*.csv").len();
        assert!(
            diag_len <= DIAG_LOG_MAX_BYTES + TRUNCATION_MARKER.len() as u64,
            "diag-*.csv grew past the byte cap"
        );
        let mut again = open_capped_csv(&diag_path, false).expect("diag-*.csv");
        append_capped(&mut again, b"after-cap\n").expect("diag-*.csv");
        drop(again);
        assert_eq!(
            fs::metadata(&diag_path).expect("diag-*.csv").len(),
            diag_len,
            "diag-*.csv grew past the byte cap"
        );
        assert_one_marker(&diag_path, "diag-*.csv truncation marker");

        set_dir_for_test(Some(dir.clone()));
        set_enabled_for_test(true);
        let row = WakeDiagRow {
            t_ms: 1,
            msg: "WM_DISPLAYCHANGE",
            wparam: 0x20,
            gap_open: false,
            gap_reason: "display-change",
            recorded: "min",
            live_visible: 1,
            live_iconic: 1,
            live_zoomed: 0,
            rect: (40, 40, 360, 240),
            monitor_count: 1,
            action: "skip",
        };
        let mut wake_path = None;
        let mut last_len = 0u64;
        let mut stalled = 0u32;
        for _ in 0..20_000 {
            record(&row);
            if wake_path.is_none() {
                wake_path = fs::read_dir(&dir).ok().and_then(|entries| {
                    entries.filter_map(|entry| entry.ok()).find_map(|entry| {
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with("wake-") && name.ends_with(".csv") {
                            Some(entry.path())
                        } else {
                            None
                        }
                    })
                });
            }
            let Some(path) = wake_path.as_ref() else {
                continue;
            };
            let len = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
            if len == last_len {
                stalled += 1;
                if stalled >= 2 {
                    break;
                }
            } else {
                stalled = 0;
                last_len = len;
            }
        }
        let wake_path = wake_path.expect("wake-*.csv");
        assert!(
            wake_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("wake-") && name.ends_with(".csv")),
            "wake-*.csv"
        );
        assert_one_marker(&wake_path, "wake-*.csv truncation marker");
        let wake_len = fs::metadata(&wake_path).expect("wake-*.csv").len();
        assert!(
            wake_len <= DIAG_LOG_MAX_BYTES + TRUNCATION_MARKER.len() as u64,
            "wake-*.csv grew past the byte cap"
        );
        record(&row);
        set_enabled_for_test(false);
        set_dir_for_test(None);
        assert_eq!(
            fs::metadata(&wake_path).expect("wake-*.csv").len(),
            wake_len,
            "wake-*.csv grew past the byte cap"
        );
        assert_one_marker(&wake_path, "wake-*.csv truncation marker");
        let _ = fs::remove_dir_all(&dir);
    }

    fn fill_until_capped(path: &Path, header: bool) {
        let mut slot = open_capped_csv(path, header).expect("diag-*.csv");
        let line = vec![b'x'; 1024];
        for _ in 0..8_192 {
            if slot.truncated {
                break;
            }
            append_capped(&mut slot, &line).expect("diag-*.csv");
        }
        assert!(slot.truncated, "diag-*.csv truncation marker");
    }

    fn assert_one_marker(path: &Path, token: &str) {
        let text = fs::read_to_string(path).unwrap_or_default();
        assert_eq!(text.matches("# truncated").count(), 1, "{token}");
    }
}
