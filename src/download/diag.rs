//! Opt-in speed-versus-disk CSV.
//!
//! Off unless `RUSTICDL_DIAG=1` or the process was started with `--diag-log`.
//! While off, the write loop does one relaxed flag load and returns. While on,
//! a separate 100 ms task reads atomics. It never takes the segment-file lock.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{BufWriter, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Once};
#[cfg(any(unix, test))]
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant, SystemTime};

use tokio::task::JoinHandle;

use super::job::Job;
use crate::branding::{APP_DATA_DIR_NAME, APP_VERSION};

const MAX_CONN: usize = 16;
const STATE_ACTIVE: u8 = 1;
const STATE_STALLED: u8 = 3;
const STATE_RECONNECTING: u8 = 4;
const STATE_DONE: u8 = 5;
const STATE_FAILED: u8 = 6;

const GIT_SHA: &str = env!("RUSTICDL_GIT_SHA");

static ENABLED: AtomicBool = AtomicBool::new(false);
static READY: Once = Once::new();
static REGISTRY: Mutex<Vec<RegistryEntry>> = Mutex::new(Vec::new());

tokio::task_local! {
    static DIAG_SLOT: Slot;
}

struct RegistryEntry {
    job_id: String,
    counters: Arc<Counters>,
}

struct Slot {
    counters: Arc<Counters>,
    conn: u8,
}

pub(crate) struct Counters {
    started: Instant,
    net: AtomicU64,
    written: AtomicU64,
    synced: AtomicU64,
    shown_speed: AtomicU64,
    shown_eta: AtomicU64,
    reconnects: AtomicU32,
    retries: AtomicU32,
    file_size: AtomicU64,
    connections: AtomicU32,
    announced: AtomicBool,
    header_written: AtomicBool,
    header_conns: AtomicU32,
    conn_net: [AtomicU64; MAX_CONN],
    conn_last_ms: [AtomicU64; MAX_CONN],
    conn_state: [AtomicU8; MAX_CONN],
    conn_http: [AtomicU32; MAX_CONN],
    job_id: String,
    host: String,
    ip: Mutex<String>,
    start_stamp: Mutex<String>,
}

struct Session {
    inner: Arc<SessionInner>,
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

struct SessionInner {
    counters: Arc<Counters>,
    path: PathBuf,
    writer: Mutex<BufWriter<File>>,
}

#[derive(Clone, Copy)]
pub(crate) enum ConnState {
    Active,
    Stalled,
    Reconnecting,
    Done,
    Failed,
}

impl ConnState {
    fn code(self) -> u8 {
        match self {
            Self::Active => STATE_ACTIVE,
            Self::Stalled => STATE_STALLED,
            Self::Reconnecting => STATE_RECONNECTING,
            Self::Done => STATE_DONE,
            Self::Failed => STATE_FAILED,
        }
    }
}

/// Latch the env var and the hidden `--diag-log` flag. Later calls are a load.
pub(crate) fn init() {
    READY.call_once(|| {
        let env_value = std::env::var("RUSTICDL_DIAG").ok();
        let on = diag_requested(env_value.as_deref(), std::env::args());
        ENABLED.store(on, Ordering::Relaxed);
    });
}

pub(crate) fn diag_enabled() -> bool {
    init();
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn diag_requested(
    env_value: Option<&str>,
    args: impl IntoIterator<Item = impl AsRef<str>>,
) -> bool {
    env_value.map(str::trim) == Some("1")
        || args.into_iter().any(|arg| arg.as_ref() == "--diag-log")
}

/// One CSV for this download, including retries. No file and no task when off.
pub(crate) async fn scope_download<T>(job_id: &str, url: &str, fut: impl Future<Output = T>) -> T {
    if !diag_enabled() {
        return fut.await;
    }
    let session = match Session::start(job_id, url, true) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("rusticdl: diagnostic log: {error}");
            return fut.await;
        }
    };
    let slot = session.slot(0);
    let output = DIAG_SLOT.scope(slot, fut).await;
    session.finish().await;
    output
}

pub(crate) fn current_counters() -> Option<Arc<Counters>> {
    if !diag_enabled() {
        return None;
    }
    DIAG_SLOT.try_with(|slot| Arc::clone(&slot.counters)).ok()
}

pub(crate) async fn enter<T>(
    counters: Arc<Counters>,
    index: u32,
    fut: impl Future<Output = T>,
) -> T {
    let conn = if (index as usize) < MAX_CONN {
        index as u8
    } else {
        u8::MAX
    };
    DIAG_SLOT.scope(Slot { counters, conn }, fut).await
}

#[inline]
pub(crate) fn note_bytes(net: u64, written: u64) {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        slot.counters.net.fetch_add(net, Ordering::Relaxed);
        slot.counters.written.fetch_add(written, Ordering::Relaxed);
        let Some(index) = conn_index(slot.conn) else {
            return;
        };
        slot.counters.conn_net[index].fetch_add(net, Ordering::Relaxed);
        let elapsed = slot.counters.started.elapsed().as_millis() as u64;
        slot.counters.conn_last_ms[index].store(elapsed, Ordering::Relaxed);
        let state = &slot.counters.conn_state[index];
        let current = state.load(Ordering::Relaxed);
        if current != STATE_DONE && current != STATE_FAILED {
            state.store(ConnState::Active.code(), Ordering::Relaxed);
        }
    });
}

#[inline]
pub(crate) fn note_synced() {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        let written = slot.counters.written.load(Ordering::Relaxed);
        raise_to(&slot.counters.synced, written);
    });
}

#[inline]
pub(crate) fn note_http(status: u16) {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        let Some(index) = conn_index(slot.conn) else {
            return;
        };
        slot.counters.conn_http[index].store(u32::from(status), Ordering::Relaxed);
    });
}

#[inline]
pub(crate) fn note_state(state: ConnState) {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        let Some(index) = conn_index(slot.conn) else {
            return;
        };
        slot.counters.conn_state[index].store(state.code(), Ordering::Relaxed);
    });
}

pub(crate) fn note_attempt_end(completed: bool) {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        let terminal = if completed { STATE_DONE } else { STATE_FAILED };
        for state in &slot.counters.conn_state {
            let current = state.load(Ordering::Relaxed);
            if matches!(
                current,
                0 | STATE_ACTIVE | STATE_STALLED | STATE_RECONNECTING
            ) {
                let _ =
                    state.compare_exchange(current, terminal, Ordering::Relaxed, Ordering::Relaxed);
            }
        }
    });
}

pub(crate) fn announce(file_size: u64, connections: u32) {
    if !diag_enabled() {
        return;
    }
    let _ = DIAG_SLOT.try_with(|slot| {
        if slot.counters.header_written.load(Ordering::Relaxed) {
            return;
        }
        if file_size > 0 {
            slot.counters.file_size.store(file_size, Ordering::Relaxed);
        }
        if connections > 0 {
            let count = connections.clamp(1, MAX_CONN as u32);
            slot.counters.connections.store(count, Ordering::Relaxed);
            slot.counters.announced.store(true, Ordering::Relaxed);
        }
    });
}

/// Copy the speed and ETA the window is about to show. No lock when off.
pub(crate) fn observe_jobs(jobs: &[Job]) {
    if !diag_enabled() {
        return;
    }
    let registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for job in jobs {
        for entry in registry.iter() {
            if entry.job_id != job.id {
                continue;
            }
            entry
                .counters
                .shown_speed
                .store(job.speed, Ordering::Relaxed);
            entry
                .counters
                .shown_eta
                .store(job.eta_secs, Ordering::Relaxed);
            entry
                .counters
                .reconnects
                .store(job.reconnect_count, Ordering::Relaxed);
            entry
                .counters
                .retries
                .store(job.retry_attempts, Ordering::Relaxed);
            if job.total_bytes > 0 {
                entry
                    .counters
                    .file_size
                    .store(job.total_bytes, Ordering::Relaxed);
            }
        }
    }
}

fn conn_index(conn: u8) -> Option<usize> {
    let index = usize::from(conn);
    (index < MAX_CONN).then_some(index)
}

fn raise_to(atomic: &AtomicU64, value: u64) {
    let mut current = atomic.load(Ordering::Relaxed);
    while value > current {
        match atomic.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(seen) => current = seen,
        }
    }
}

impl Session {
    fn start(job_id: &str, url: &str, resolve_ip: bool) -> Result<Self, String> {
        Self::open(diag_dir(), job_id, url, resolve_ip, true)
    }

    fn open(
        dir: PathBuf,
        job_id: &str,
        url: &str,
        resolve_ip: bool,
        spawn_sampler: bool,
    ) -> Result<Self, String> {
        fs::create_dir_all(&dir)
            .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
        let clock = local_clock(SystemTime::now());
        let path = unique_path(&dir, job_id, &format_stamp(&clock));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))?;
        let counters = Arc::new(Counters::new(
            job_id.to_string(),
            host_only(url),
            format_iso(&clock),
        ));
        if resolve_ip {
            spawn_ip_lookup(&counters);
        }
        register(&counters);
        let inner = Arc::new(SessionInner {
            counters,
            path,
            writer: Mutex::new(BufWriter::new(file)),
        });
        eprintln!("rusticdl: diagnostic log: {}", inner.path.display());
        let stop = Arc::new(AtomicBool::new(false));
        let task = if spawn_sampler {
            let sampled = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            Some(tokio::spawn(sample_loop(sampled, stop)))
        } else {
            None
        };
        Ok(Self { inner, stop, task })
    }

    fn slot(&self, conn: u8) -> Slot {
        Slot {
            counters: Arc::clone(&self.inner.counters),
            conn,
        }
    }

    async fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        unregister(&self.inner.counters.job_id);
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        }
        self.inner.flush();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        unregister(&self.inner.counters.job_id);
    }
}

impl Counters {
    fn new(job_id: String, host: String, start_stamp: String) -> Self {
        Self {
            started: Instant::now(),
            net: AtomicU64::new(0),
            written: AtomicU64::new(0),
            synced: AtomicU64::new(0),
            shown_speed: AtomicU64::new(0),
            shown_eta: AtomicU64::new(0),
            reconnects: AtomicU32::new(0),
            retries: AtomicU32::new(0),
            file_size: AtomicU64::new(0),
            connections: AtomicU32::new(0),
            announced: AtomicBool::new(false),
            header_written: AtomicBool::new(false),
            header_conns: AtomicU32::new(1),
            conn_net: std::array::from_fn(|_| AtomicU64::new(0)),
            conn_last_ms: std::array::from_fn(|_| AtomicU64::new(0)),
            conn_state: std::array::from_fn(|_| AtomicU8::new(0)),
            conn_http: std::array::from_fn(|_| AtomicU32::new(0)),
            job_id,
            host,
            ip: Mutex::new(String::new()),
            start_stamp: Mutex::new(start_stamp),
        }
    }
}

async fn sample_loop(inner: Arc<SessionInner>, stop: Arc<AtomicBool>) {
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buffered: Vec<(String, u64)> = Vec::new();
    loop {
        tick.tick().await;
        let stopping = stop.load(Ordering::Relaxed);
        let elapsed = inner.counters.started.elapsed().as_millis() as u64;
        if !inner.counters.header_written.load(Ordering::Relaxed) {
            let ready = inner.counters.announced.load(Ordering::Relaxed)
                || stopping
                || inner.counters.started.elapsed() >= Duration::from_secs(2);
            if !ready {
                buffered.push((local_iso_now(), elapsed));
                if buffered.len() > 20 {
                    buffered.remove(0);
                }
                continue;
            }
            for (time, sample_elapsed) in buffered.drain(..) {
                inner.write_row(&time, sample_elapsed);
            }
        }
        inner.write_row(&local_iso_now(), elapsed);
        inner.flush();
        if stopping {
            break;
        }
    }
}

impl SessionInner {
    fn write_row(&self, time: &str, elapsed_ms: u64) {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.counters.header_written.load(Ordering::Relaxed) {
            let connections = self
                .counters
                .connections
                .load(Ordering::Relaxed)
                .clamp(1, MAX_CONN as u32);
            self.counters
                .header_conns
                .store(connections, Ordering::Relaxed);
            let file_size = self.counters.file_size.load(Ordering::Relaxed);
            let start = self
                .counters
                .start_stamp
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let mut lines = String::new();
            push_comment(&mut lines, "app_version", APP_VERSION);
            push_comment(&mut lines, "git_sha", GIT_SHA);
            push_comment(&mut lines, "os", &os_version());
            push_comment(&mut lines, "connections", &connections.to_string());
            push_comment(&mut lines, "file_size", &file_size.to_string());
            push_comment(&mut lines, "start", &start);
            lines.push_str(&column_header(connections));
            lines.push('\n');
            let _ = writer.write_all(lines.as_bytes());
            self.counters.header_written.store(true, Ordering::Relaxed);
        }
        let row = format_data_row(&self.counters, time, elapsed_ms);
        let _ = writer.write_all(row.as_bytes());
    }

    fn flush(&self) {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writer.flush();
    }
}

fn push_comment(out: &mut String, key: &str, value: &str) {
    out.push_str("# ");
    out.push_str(key);
    out.push('=');
    for ch in value.chars() {
        if ch != '\n' && ch != '\r' {
            out.push(ch);
        }
    }
    out.push('\n');
}

fn column_header(connections: u32) -> String {
    let mut header = String::from(
        "time,elapsed_ms,job_id,shown_speed_bps,shown_eta_secs,net_bytes,written_bytes,synced_bytes,reconnects,retries,host,resolved_ip",
    );
    for index in 0..connections {
        header.push_str(&format!(
            ",c{index}_index,c{index}_recv_bytes,c{index}_state,c{index}_http"
        ));
    }
    header
}

fn format_data_row(counters: &Counters, time: &str, elapsed_ms: u64) -> String {
    let connections = counters.header_conns.load(Ordering::Relaxed).max(1);
    let ip = counters
        .ip
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let mut row = format!(
        "{time},{elapsed_ms},{},{},{},{},{},{},{},{},{},{}",
        csv_token(&counters.job_id),
        counters.shown_speed.load(Ordering::Relaxed),
        counters.shown_eta.load(Ordering::Relaxed),
        counters.net.load(Ordering::Relaxed),
        counters.written.load(Ordering::Relaxed),
        counters.synced.load(Ordering::Relaxed),
        counters.reconnects.load(Ordering::Relaxed),
        counters.retries.load(Ordering::Relaxed),
        csv_token(&counters.host),
        csv_token(&ip),
    );
    for index in 0..connections {
        let slot = index as usize;
        let state = state_name(
            counters.conn_state[slot].load(Ordering::Relaxed),
            counters.conn_last_ms[slot].load(Ordering::Relaxed),
            elapsed_ms,
        );
        row.push_str(&format!(
            ",{index},{},{state},{}",
            counters.conn_net[slot].load(Ordering::Relaxed),
            counters.conn_http[slot].load(Ordering::Relaxed),
        ));
    }
    row.push('\n');
    row
}

fn state_name(state: u8, last_ms: u64, now_ms: u64) -> &'static str {
    match state {
        STATE_RECONNECTING => "reconnecting",
        STATE_STALLED => "stalled",
        STATE_DONE => "done",
        STATE_FAILED => "failed",
        STATE_ACTIVE => {
            if last_ms == 0 || now_ms.saturating_sub(last_ms) > 1_000 {
                "idle"
            } else {
                "active"
            }
        }
        _ => "idle",
    }
}

fn csv_token(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | ':' | '_' => ch,
            _ => '_',
        })
        .collect()
}

/// Host only. A URL that does not parse contributes an empty host, never the raw text.
pub(crate) fn host_only(raw: &str) -> String {
    let Ok(url) = url::Url::parse(raw) else {
        return String::new();
    };
    url.host_str().unwrap_or("").to_string()
}

fn register(counters: &Arc<Counters>) {
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.push(RegistryEntry {
        job_id: counters.job_id.clone(),
        counters: Arc::clone(counters),
    });
}

fn unregister(job_id: &str) {
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.retain(|entry| entry.job_id != job_id);
}

fn spawn_ip_lookup(counters: &Arc<Counters>) {
    let host = counters.host.clone();
    if host.is_empty() {
        return;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        *counters
            .ip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = host;
        return;
    }
    let dest = Arc::clone(counters);
    let _ = std::thread::Builder::new()
        .name("rusticdl-diag-dns".into())
        .spawn(move || {
            let ip = (host.as_str(), 443)
                .to_socket_addrs()
                .ok()
                .and_then(|mut addrs| addrs.next())
                .map(|addr| addr.ip().to_string())
                .unwrap_or_default();
            *dest
                .ip
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = ip;
        });
}

fn diag_dir() -> PathBuf {
    platform_state_base().join(APP_DATA_DIR_NAME).join("diag")
}

fn platform_state_base() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local);
        }
        if let Some(local) = dirs::data_local_dir() {
            return local;
        }
        return PathBuf::from(".");
    }
    #[cfg(not(windows))]
    {
        if let Some(state) = dirs::state_dir() {
            return state;
        }
        if let Some(data) = dirs::data_dir() {
            return data;
        }
        PathBuf::from(".")
    }
}

fn unique_path(dir: &Path, job_id: &str, stamp: &str) -> PathBuf {
    let id = csv_token(job_id);
    let id = if id.is_empty() { "job".to_string() } else { id };
    let primary = dir.join(format!("diag-{stamp}-{id}.csv"));
    if !primary.exists() {
        return primary;
    }
    for suffix in 2..100 {
        let path = dir.join(format!("diag-{stamp}-{id}-{suffix}.csv"));
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("diag-{stamp}-{id}-{}.csv", std::process::id()))
}

fn local_iso_now() -> String {
    format_iso(&local_clock(SystemTime::now()))
}

struct LocalClock {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millis: u32,
    offset_seconds: i32,
}

fn format_iso(clock: &LocalClock) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}",
        clock.year,
        clock.month,
        clock.day,
        clock.hour,
        clock.minute,
        clock.second,
        clock.millis,
        format_offset(clock.offset_seconds),
    )
}

fn format_stamp(clock: &LocalClock) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        clock.year, clock.month, clock.day, clock.hour, clock.minute, clock.second
    )
}

fn format_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let abs = seconds.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    format!("{sign}{hours:02}:{minutes:02}")
}

fn local_clock(system: SystemTime) -> LocalClock {
    #[cfg(unix)]
    {
        unix_local_clock(system).unwrap_or_else(|| utc_clock(system))
    }
    #[cfg(windows)]
    {
        let _ = system;
        windows_local_clock()
    }
}

#[cfg(unix)]
fn unix_local_clock(system: SystemTime) -> Option<LocalClock> {
    let dur = system.duration_since(UNIX_EPOCH).ok()?;
    let secs = dur.as_secs() as libc::time_t;
    let millis = dur.subsec_millis();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&secs, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some(LocalClock {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
        millis,
        offset_seconds: tm.tm_gmtoff as i32,
    })
}

#[cfg(windows)]
fn windows_local_clock() -> LocalClock {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
        fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
    }
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    unsafe {
        let mut time: SystemTime = std::mem::zeroed();
        GetLocalTime(&mut time);
        let mut zone: TimeZoneInformation = std::mem::zeroed();
        let kind = GetTimeZoneInformation(&mut zone);
        let extra = if kind == TIME_ZONE_ID_DAYLIGHT {
            zone.daylight_bias
        } else {
            zone.standard_bias
        };
        let offset_minutes = -(zone.bias + extra);
        LocalClock {
            year: i32::from(time.year),
            month: u32::from(time.month),
            day: u32::from(time.day),
            hour: u32::from(time.hour),
            minute: u32::from(time.minute),
            second: u32::from(time.second),
            millis: u32::from(time.millis),
            offset_seconds: offset_minutes * 60,
        }
    }
}

#[cfg(not(windows))]
fn utc_clock(system: SystemTime) -> LocalClock {
    let dur = system.duration_since(UNIX_EPOCH).unwrap_or_default();
    let days = (dur.as_secs() / 86_400) as i64;
    let tod = dur.as_secs() % 86_400;
    let (year, month, day) = civil_from_days(days);
    LocalClock {
        year,
        month,
        day,
        hour: (tod / 3600) as u32,
        minute: ((tod % 3600) / 60) as u32,
        second: (tod % 60) as u32,
        millis: dur.subsec_millis(),
        offset_seconds: 0,
    }
}

/// Howard Hinnant, `civil_from_days`, public domain.
#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year as i32, month as u32, day as u32)
}

fn os_version() -> String {
    #[cfg(windows)]
    {
        windows_os_version()
    }
    #[cfg(not(windows))]
    {
        unix_os_version()
    }
}

#[cfg(not(windows))]
fn unix_os_version() -> String {
    let pretty = fs::read_to_string("/etc/os-release").ok().and_then(|text| {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix("PRETTY_NAME=")?;
            Some(rest.trim_matches('"').trim().to_string())
        })
    });
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let kernel = kernel.trim();
    match (pretty, kernel.is_empty()) {
        (Some(pretty), false) => format!("{pretty} {kernel}"),
        (Some(pretty), true) => pretty,
        (None, false) => format!("Linux {kernel}"),
        (None, true) => std::env::consts::OS.to_string(),
    }
}

#[cfg(windows)]
fn windows_os_version() -> String {
    #[repr(C)]
    struct OsVersionInfoExW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
        service_pack_major: u16,
        service_pack_minor: u16,
        suite_mask: u16,
        product_type: u8,
        reserved: u8,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoExW) -> i32;
    }
    unsafe {
        let mut info: OsVersionInfoExW = std::mem::zeroed();
        info.size = std::mem::size_of::<OsVersionInfoExW>() as u32;
        if RtlGetVersion(&mut info) == 0 {
            format!("Windows {}.{}.{}", info.major, info.minor, info.build)
        } else {
            "Windows".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER_ONE: &str = "time,elapsed_ms,job_id,shown_speed_bps,shown_eta_secs,net_bytes,written_bytes,synced_bytes,reconnects,retries,host,resolved_ip,c0_index,c0_recv_bytes,c0_state,c0_http";
    const ROW_ONE: &str = "2026-12-03T12:00:00.100-05:00,100,job-7,48000000,33,5000,4800,4800,2,1,cdn.example,203.0.113.9,0,5000,active,206";

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-diag-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fill_fake(counters: &Counters) {
        counters.shown_speed.store(48_000_000, Ordering::Relaxed);
        counters.shown_eta.store(33, Ordering::Relaxed);
        counters.net.store(5_000, Ordering::Relaxed);
        counters.written.store(4_800, Ordering::Relaxed);
        counters.synced.store(4_800, Ordering::Relaxed);
        counters.reconnects.store(2, Ordering::Relaxed);
        counters.retries.store(1, Ordering::Relaxed);
        counters.conn_net[0].store(5_000, Ordering::Relaxed);
        counters.conn_last_ms[0].store(100, Ordering::Relaxed);
        counters.conn_state[0].store(STATE_ACTIVE, Ordering::Relaxed);
        counters.conn_http[0].store(206, Ordering::Relaxed);
        *counters
            .ip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = "203.0.113.9".to_string();
    }

    #[test]
    fn diag_requested_accepts_a_trailing_space_from_cmd() {
        assert!(diag_requested(Some("1 "), ["rusticdl"]));
        assert!(!diag_requested(Some("0"), ["rusticdl"]));
        assert!(!diag_requested(Some(""), ["rusticdl"]));
        assert!(!diag_requested(None, ["rusticdl"]));
    }

    #[tokio::test]
    async fn diag_off_by_default_creates_no_file() {
        assert_ne!(std::env::var("RUSTICDL_DIAG").ok().as_deref(), Some("1"));
        assert!(!diag_requested(None, std::iter::empty::<&str>()));
        assert!(!diag_requested(Some("0"), ["rusticdl"]));
        assert!(!diag_requested(Some(""), ["rusticdl"]));
        assert!(!diag_requested(Some("true"), ["rusticdl"]));
        assert!(diag_requested(Some("1"), ["rusticdl"]));
        assert!(diag_requested(None, ["rusticdl", "--diag-log"]));
        assert!(!diag_enabled());

        let dir = test_dir("off");
        let created = if diag_enabled() {
            Session::open(
                dir.clone(),
                "job-off",
                "https://cdn.example/a",
                false,
                false,
            )
            .ok()
        } else {
            None
        };
        assert!(created.is_none());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        let real = diag_dir();
        let before = diag_csv_names(&real);
        let value = scope_download("job-off", "https://cdn.example/a.bin", async { 7 }).await;
        assert_eq!(value, 7);
        assert_eq!(diag_csv_names(&real), before);
        let _ = fs::remove_dir_all(&dir);
    }

    fn diag_csv_names(dir: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return names;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("diag-") && name.ends_with(".csv") {
                names.push(name);
            }
        }
        names.sort();
        names
    }

    #[test]
    fn sampler_writes_exact_header_and_one_row() {
        let dir = test_dir("sampler");
        let session = Session::open(
            dir.clone(),
            "job-7",
            "https://cdn.example/file.bin",
            false,
            false,
        )
        .unwrap();
        session
            .inner
            .counters
            .file_size
            .store(1_610_612_736, Ordering::Relaxed);
        session
            .inner
            .counters
            .connections
            .store(1, Ordering::Relaxed);
        session
            .inner
            .counters
            .announced
            .store(true, Ordering::Relaxed);
        *session.inner.counters.start_stamp.lock().unwrap() =
            "2026-12-03T12:00:00.100-05:00".to_string();
        fill_fake(&session.inner.counters);
        session
            .inner
            .write_row("2026-12-03T12:00:00.100-05:00", 100);
        session.inner.flush();
        let text = fs::read_to_string(&session.inner.path).unwrap();
        assert_eq!(column_header(1), HEADER_ONE);
        assert_eq!(
            column_header(2),
            format!("{HEADER_ONE},c1_index,c1_recv_bytes,c1_state,c1_http")
        );
        let lines: Vec<&str> = text.lines().collect();
        let header_at = lines.iter().position(|line| *line == HEADER_ONE).unwrap();
        assert_eq!(lines[header_at + 1], ROW_ONE);
        assert!(lines.contains(&"# connections=1"));
        assert!(lines.contains(&"# file_size=1610612736"));
        assert!(lines.iter().any(|line| line.starts_with("# app_version=")));
        assert!(lines.iter().any(|line| line.starts_with("# git_sha=")));
        assert!(lines.iter().any(|line| line.starts_with("# os=")));
        assert!(lines.contains(&"# start=2026-12-03T12:00:00.100-05:00"));
        drop(session);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sampler_timer_writes_the_fake_job_counters() {
        let dir = test_dir("timer");
        let session = Session::open(
            dir.clone(),
            "job-timer",
            "https://cdn.example/a",
            false,
            true,
        )
        .unwrap();
        session
            .inner
            .counters
            .file_size
            .store(100, Ordering::Relaxed);
        session
            .inner
            .counters
            .connections
            .store(1, Ordering::Relaxed);
        session
            .inner
            .counters
            .announced
            .store(true, Ordering::Relaxed);
        session.inner.counters.net.store(42, Ordering::Relaxed);
        session.inner.counters.written.store(40, Ordering::Relaxed);
        session
            .inner
            .counters
            .shown_speed
            .store(1_000, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(350)).await;
        let path = session.inner.path.clone();
        session.finish().await;
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.lines().any(|line| line == HEADER_ONE));
        assert!(text.contains(",job-timer,1000,"));
        assert!(text.contains(",42,40,"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn url_redaction_writes_only_the_host() {
        let raw = "https://user:SECRET@cdn.example/dl/files/a.bin?token=SECRET&sig=abc123";
        assert_eq!(host_only(raw), "cdn.example");
        assert_eq!(host_only("not a url SECRET /secret/path?sig=abc"), "");
        let dir = test_dir("redact");
        let session = Session::open(dir.clone(), "job-redact", raw, false, false).unwrap();
        session
            .inner
            .counters
            .connections
            .store(1, Ordering::Relaxed);
        session
            .inner
            .counters
            .announced
            .store(true, Ordering::Relaxed);
        session
            .inner
            .write_row("2026-12-03T12:00:00.100+00:00", 100);
        session.inner.flush();
        let text = fs::read_to_string(&session.inner.path).unwrap();
        eprintln!("--- redaction csv ---\n{text}--- end ---");
        assert!(text.contains("cdn.example"));
        assert!(!text.contains("SECRET"));
        assert!(!text.contains("sig="));
        assert!(!text.contains("files/a.bin"));
        assert!(!text.contains("/dl/"));
        assert!(!text.contains("token"));
        assert!(!text.contains("user"));
        drop(session);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_stamp_is_iso_with_an_offset() {
        let clock = local_clock(SystemTime::now());
        let iso = format_iso(&clock);
        assert_eq!(iso.len(), "2026-12-03T12:00:00.100+00:00".len());
        assert_eq!(&iso[4..5], "-");
        assert_eq!(&iso[10..11], "T");
        assert!(
            iso.ends_with("Z")
                || iso.as_bytes()[iso.len() - 6] == b'+'
                || iso.as_bytes()[iso.len() - 6] == b'-'
        );
        let stamp = format_stamp(&clock);
        assert_eq!(stamp.len(), 15);
        assert_eq!(&stamp[8..9], "-");
    }
}
