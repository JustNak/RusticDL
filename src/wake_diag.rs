//! Opt-in wake CSV. Off unless `RUSTICDL_DIAG=1` (trimmed, same rule as the
//! speed log) or the process was started with `--diag-log`.
#![cfg_attr(not(windows), allow(dead_code))]
//!
//! While off, a hook event is one relaxed flag load and returns. No file,
//! no clock read, no monitor enumeration. The file is
//! `%LOCALAPPDATA%\RusticDL\diag\wake-YYYYMMDD-HHMMSS-<pid>.csv`
//! (UTC stamp). Rows name messages and placement only: no paths, titles,
//! or user text.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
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

struct DiagFile {
    file: File,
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
            Err(_) => {
                eprintln!("rusticdl: wake diagnostic log could not be opened");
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
    if slot.file.write_all(line.as_bytes()).is_err() || slot.file.flush().is_err() {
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
    let (iso, stamp) = utc_text(SystemTime::now());
    let _ = iso;
    let path = dir.join(format!("wake-{stamp}-{}.csv", std::process::id()));
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    if file.metadata().map(|meta| meta.len()).unwrap_or(0) == 0 {
        file.write_all(
            b"t_ms_monotonic,wall_utc,msg,wparam,gap_open,gap_reason,recorded_state,live_visible,live_iconic,live_zoomed,rect,monitor_count,action_taken\n",
        )?;
    }
    Ok(DiagFile { file })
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
}
