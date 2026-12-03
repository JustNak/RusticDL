use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio::time::{sleep, sleep_until, Instant as TokioInstant};

use super::bandwidth::GlobalBandwidthLimiter;
use super::conn_budget::ConnectionBudget;
use super::filesystem::FilenameConflictPolicy;
use super::handoff::{EnqueueOutcome, HandoffAuth};
use super::job::{Job, JobState};
use super::progress::{apply_tick, suppress_stale_sample, ProgressTick, TransferEvent};
use crate::settings::Settings;

mod commands;
#[cfg(test)]
mod ignored_range;
mod persist;
mod worker;

#[cfg(test)]
mod content_encoding_tests;

pub(crate) use persist::EngineIdentity;
#[cfg(test)]
pub use persist::MemoryJobStore;
pub use persist::{FileJobStore, JobStore};

#[derive(Debug, Clone)]
pub struct EngineRuntimeConfig {
    pub max_concurrent: u32,
    pub auto_retry: u32,
    pub speed_limit_kib: u32,
    pub multi_max_segments: u32,
    pub multi_min_bytes: u64,
    pub max_total_connections: u32,
    pub max_connections_per_host: u32,
    pub multi_connection_enabled: bool,
}

impl EngineRuntimeConfig {
    pub fn from_settings(s: &Settings) -> Self {
        let mut cfg = Self {
            max_concurrent: s.max_concurrent_downloads,
            auto_retry: s.auto_retry_attempts,
            speed_limit_kib: s.speed_limit_kib_per_second,
            multi_max_segments: s.multi_max_segments,
            multi_min_bytes: s.multi_min_bytes,
            max_total_connections: s.max_total_connections,
            max_connections_per_host: s.max_connections_per_host,
            multi_connection_enabled: s.multi_connection_enabled,
        };
        cfg.sanitize();
        cfg
    }

    pub fn sanitize(&mut self) {
        self.max_concurrent = self.max_concurrent.clamp(1, 64);
        self.auto_retry = self.auto_retry.min(100);
        self.multi_max_segments = self.multi_max_segments.clamp(1, 16);
        self.multi_min_bytes = self.multi_min_bytes.clamp(1024 * 1024, 1024 * 1024 * 1024);
        self.max_total_connections = self.max_total_connections.clamp(1, 256);
        self.max_connections_per_host = self.max_connections_per_host.clamp(1, 64);
        self.max_connections_per_host = self
            .max_connections_per_host
            .min(self.max_total_connections);
    }

    pub fn speed_limit_bytes_per_second(&self) -> Option<u64> {
        if self.speed_limit_kib == 0 {
            None
        } else {
            Some(self.speed_limit_kib as u64 * 1024)
        }
    }
}

impl Default for EngineRuntimeConfig {
    fn default() -> Self {
        Self::from_settings(&Settings::default())
    }
}

const PROGRESS_COALESCE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone)]
pub enum EngineEvent {
    JobsChanged(Arc<Vec<Job>>),
    Toast(String),
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum EngineCommand {
    Add {
        url: String,
        filename: Option<String>,
        directory: PathBuf,
        handoff_auth: Option<HandoffAuth>,
        conflict: FilenameConflictPolicy,
        total_bytes: Option<u64>,
        reply: Option<oneshot::Sender<EnqueueOutcome>>,
    },
    Pause(String),
    Resume(String),
    Cancel {
        id: String,
        delete_partial: bool,
    },
    Retry(String),
    Restart(String),
    Remove {
        id: String,
        delete_partial: bool,
        delete_file: bool,
    },
    PauseAll,
    Drain {
        ack: Option<oneshot::Sender<()>>,
    },
    ResumeAll,
    RetryAll,
    UpdateSettings(EngineRuntimeConfig),
    #[cfg(test)]
    ReplaceJobs(Vec<Job>),
    Shutdown,
}

#[derive(Clone)]
pub struct EngineHandle {
    tx: mpsc::UnboundedSender<EngineCommand>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.tx.send(cmd);
    }

    #[cfg(test)]
    pub(crate) fn stub() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        std::mem::forget(rx);
        Self { tx }
    }
}

pub(super) struct EngineInner {
    jobs: Vec<Job>,
    /// Bumped on every durable job mutation. The persist actor rewrites when
    /// this moves during a snapshot write so a stale clone cannot land last.
    jobs_generation: u64,
    controls: HashMap<String, Arc<AtomicU8>>,
    active: HashMap<String, ()>,
    handoff_auth: HashMap<String, HandoffAuth>,
    requeue_on_cancel: HashMap<String, ()>,
    pending_partial_deletes: HashMap<String, PathBuf>,
    pending_final_deletes: HashMap<String, ()>,
    produced_files: HashMap<String, PathBuf>,
    pub(super) config: EngineRuntimeConfig,
    pub(super) limiter: Arc<GlobalBandwidthLimiter>,
    pub(super) conn_budget: Arc<ConnectionBudget>,
    event_tx: mpsc::UnboundedSender<EngineEvent>,
    wake: Arc<Notify>,
    store: Arc<dyn JobStore>,
    persist_tx: mpsc::Sender<persist::PersistReq>,
}

pub fn spawn_engine(
    initial_jobs: Vec<Job>,
    config: EngineRuntimeConfig,
    store: Arc<dyn JobStore>,
) -> (EngineHandle, mpsc::UnboundedReceiver<EngineEvent>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (persist_tx, persist_rx) = mpsc::channel(64);
    let wake = Arc::new(Notify::new());

    let mut config = config;
    config.sanitize();
    let limiter = GlobalBandwidthLimiter::new(config.speed_limit_bytes_per_second());
    let conn_budget = ConnectionBudget::new(
        config.max_total_connections,
        config.max_connections_per_host,
    );

    let mut jobs = initial_jobs;
    for job in &mut jobs {
        if matches!(job.state, JobState::Starting | JobState::Downloading) {
            job.state = JobState::Queued;
            clear_live_metrics(job);
        }
    }

    let inner = Arc::new(Mutex::new(EngineInner {
        jobs,
        jobs_generation: 0,
        controls: HashMap::new(),
        active: HashMap::new(),
        handoff_auth: HashMap::new(),
        requeue_on_cancel: HashMap::new(),
        pending_partial_deletes: HashMap::new(),
        pending_final_deletes: HashMap::new(),
        produced_files: HashMap::new(),
        config,
        limiter,
        conn_budget,
        event_tx,
        wake: wake.clone(),
        store,
        persist_tx,
    }));

    tokio::spawn(persist::persist_actor(inner.clone(), persist_rx));
    tokio::spawn(command_loop(inner.clone(), cmd_rx));
    tokio::spawn(scheduler_loop(inner));

    (EngineHandle { tx: cmd_tx }, event_rx)
}

async fn command_loop(
    inner: Arc<Mutex<EngineInner>>,
    mut cmd_rx: mpsc::UnboundedReceiver<EngineCommand>,
) {
    let wake = {
        let guard = inner.lock().await;
        guard.wake.clone()
    };
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            EngineCommand::Shutdown => break,
            other => {
                commands::handle_command(&inner, other).await;
                wake.notify_one();
            }
        }
    }
}

fn scheduler_should_park(guard: &EngineInner) -> bool {
    guard.active.is_empty()
        && guard.requeue_on_cancel.is_empty()
        && guard.pending_partial_deletes.is_empty()
        && !guard.jobs.iter().any(job_keeps_scheduler_awake)
}

fn job_keeps_scheduler_awake(job: &Job) -> bool {
    matches!(
        job.state,
        JobState::Queued | JobState::Starting | JobState::Downloading
    )
}

fn reserve_startable_jobs(guard: &mut EngineInner) -> Vec<String> {
    let max = guard.config.max_concurrent as usize;
    let active = guard.active.len();
    if active >= max {
        return Vec::new();
    }
    let slots = max - active;
    let mut ids = Vec::new();
    for job in &guard.jobs {
        if ids.len() >= slots {
            break;
        }
        if job_is_startable(guard, &job.id) {
            ids.push(job.id.clone());
        }
    }
    for id in &ids {
        if let Some(job) = find_job_mut(&mut guard.jobs, id) {
            job.state = JobState::Starting;
        }
        guard.active.insert(id.clone(), ());
        guard
            .controls
            .entry(id.clone())
            .or_insert_with(|| Arc::new(AtomicU8::new(0)));
    }
    if !ids.is_empty() {
        bump_jobs(guard);
        emit_jobs_locked(guard);
    }
    ids
}

async fn scheduler_loop(inner: Arc<Mutex<EngineInner>>) {
    loop {
        let to_start = {
            let mut guard = inner.lock().await;
            reserve_startable_jobs(&mut guard)
        };

        for id in to_start {
            worker::start_worker(inner.clone(), id);
        }

        let (wake, park) = {
            let guard = inner.lock().await;
            (guard.wake.clone(), scheduler_should_park(&guard))
        };
        if park {
            wake.notified().await;
        } else {
            tokio::select! {
                _ = wake.notified() => {}
                _ = sleep(Duration::from_millis(500)) => {}
            }
        }
    }
}

fn spawn_progress_pump(
    inner: Arc<Mutex<EngineInner>>,
    job_id: String,
    mut progress_rx: mpsc::UnboundedReceiver<TransferEvent>,
    progress_epoch: Arc<AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut pending: Option<ProgressTick> = None;
        let mut flush_at: Option<TokioInstant> = None;

        loop {
            match flush_at {
                None => match progress_rx.recv().await {
                    Some(TransferEvent::Tick(tick)) => {
                        coalesce_push(&mut pending, tick);
                        flush_at = Some(TokioInstant::now() + PROGRESS_COALESCE);
                    }
                    Some(TransferEvent::Toast(message)) => {
                        emit_toast(&inner, message).await;
                    }
                    None => {
                        if let Some(tick) = pending.take() {
                            apply_tick_event(&inner, &job_id, &progress_epoch, tick).await;
                        }
                        break;
                    }
                },
                Some(deadline) => {
                    tokio::select! {
                        item = progress_rx.recv() => {
                            match item {
                                Some(TransferEvent::Tick(tick)) => {
                                    coalesce_push(&mut pending, tick);
                                }
                                Some(TransferEvent::Toast(message)) => {
                                    emit_toast(&inner, message).await;
                                }
                                None => {
                                    if let Some(tick) = pending.take() {
                                        apply_tick_event(&inner, &job_id, &progress_epoch, tick).await;
                                    }
                                    break;
                                }
                            }
                        }
                        _ = sleep_until(deadline) => {
                            if let Some(tick) = pending.take() {
                                apply_tick_event(&inner, &job_id, &progress_epoch, tick).await;
                            }
                            flush_at = None;
                        }
                    }
                }
            }
        }
    })
}

fn coalesce_push(pending: &mut Option<ProgressTick>, tick: ProgressTick) {
    *pending = Some(match pending.take() {
        Some(prev) => prev.merge(tick),
        None => tick,
    });
}

async fn apply_tick_event(
    inner: &Arc<Mutex<EngineInner>>,
    id: &str,
    progress_epoch: &AtomicU64,
    tick: ProgressTick,
) {
    let mut guard = inner.lock().await;
    let tick = suppress_stale_sample(tick, progress_epoch.load(Ordering::Acquire));
    if let Some(job) = find_job_mut(&mut guard.jobs, id) {
        if apply_tick(job, tick) {
            emit_jobs_locked(&guard);
        }
    }
}

pub(super) fn job_is_startable(guard: &EngineInner, id: &str) -> bool {
    guard.jobs.iter().any(|job| {
        job.id == id
            && job.state == JobState::Queued
            && !guard.active.contains_key(id)
            && !guard.requeue_on_cancel.contains_key(id)
            && !guard.pending_partial_deletes.contains_key(id)
    })
}

fn clear_live_metrics(job: &mut Job) {
    job.speed = 0;
    job.eta_secs = 0;
    job.active_connections = 0;
}

fn apply_failed_lifecycle(job: &mut Job, error: super::job::DownloadError) {
    job.state = JobState::Failed;
    job.error = Some(error.message);
    job.failure_category = Some(error.category);
    job.mark_finished();
    clear_live_metrics(job);
}

pub(super) fn find_job_mut<'a>(jobs: &'a mut [Job], id: &str) -> Option<&'a mut Job> {
    jobs.iter_mut().find(|j| j.id == id)
}

/// Durable queue/identity changes. Live progress ticks must not call this —
/// a moving generation would keep the persist actor rewriting forever.
pub(super) fn bump_jobs(guard: &mut EngineInner) {
    guard.jobs_generation = guard.jobs_generation.wrapping_add(1);
}

pub(super) fn emit_jobs_locked(guard: &EngineInner) {
    crate::download::diag::observe_jobs(&guard.jobs);
    let _ = guard
        .event_tx
        .send(EngineEvent::JobsChanged(Arc::new(guard.jobs.clone())));
}

pub(super) async fn emit_toast(inner: &Arc<Mutex<EngineInner>>, message: String) {
    let guard = inner.lock().await;
    let _ = guard.event_tx.send(EngineEvent::Toast(message));
}

pub fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        open::that(path).map_err(|e| format!("Could not open path: {e}"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        open::that_detached(path).map_err(|e| format!("Could not open path: {e}"))
    }
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            return open_path(parent);
        }
        return Err("Path does not exist.".into());
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Could not reveal file: {e}"))?;
        return Ok(());
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(parent) = path.parent() {
            open_path(parent)
        } else {
            open_path(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::job::{download_error, ContentValidators, FailureCategory};
    use super::super::progress::{CommitIdentity, IdentityCommit, MapUpdate, ProgressHint};
    use super::super::segment::{Segment, SegmentMap, SegmentState};
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn sample_job(state: JobState) -> Job {
        let target = PathBuf::from("C:\\downloads\\file.bin");
        let temp = PathBuf::from("C:\\downloads\\file.bin.part");
        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.state = state;
        job.downloaded_bytes = 10;
        job.total_bytes = 100;
        job.speed = 1;
        job.eta_secs = 90;
        job.progress = 10.0;
        job
    }

    fn idle_engine_inner(job: Job) -> EngineInner {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let (persist_tx, persist_rx) = mpsc::channel(1);
        std::mem::forget(persist_rx);
        EngineInner {
            jobs: vec![job],
            jobs_generation: 0,
            controls: HashMap::new(),
            active: HashMap::new(),
            handoff_auth: HashMap::new(),
            requeue_on_cancel: HashMap::new(),
            pending_partial_deletes: HashMap::new(),
            pending_final_deletes: HashMap::new(),
            produced_files: HashMap::new(),
            config: EngineRuntimeConfig::default(),
            limiter: GlobalBandwidthLimiter::new(None),
            conn_budget: ConnectionBudget::new(32, 8),
            event_tx,
            wake: Arc::new(Notify::new()),
            store: Arc::new(MemoryJobStore::default()),
            persist_tx,
        }
    }

    fn test_inner(
        job: Job,
        event_tx: mpsc::UnboundedSender<EngineEvent>,
    ) -> Arc<Mutex<EngineInner>> {
        let (persist_tx, persist_rx) = mpsc::channel(32);
        let inner = Arc::new(Mutex::new(EngineInner {
            jobs: vec![job],
            jobs_generation: 0,
            controls: HashMap::new(),
            active: HashMap::new(),
            handoff_auth: HashMap::new(),
            requeue_on_cancel: HashMap::new(),
            pending_partial_deletes: HashMap::new(),
            pending_final_deletes: HashMap::new(),
            produced_files: HashMap::new(),
            config: EngineRuntimeConfig::default(),
            limiter: GlobalBandwidthLimiter::new(None),
            conn_budget: ConnectionBudget::new(32, 8),
            event_tx,
            wake: Arc::new(Notify::new()),
            store: Arc::new(MemoryJobStore::default()),
            persist_tx,
        }));
        tokio::spawn(persist::persist_actor(inner.clone(), persist_rx));
        inner
    }

    #[test]
    fn state_hint_none_does_not_clobber_state() {
        let mut job = sample_job(JobState::Downloading);
        let ok = apply_tick(
            &mut job,
            ProgressTick {
                downloaded_bytes: Some(40),
                total_bytes: None,
                speed: Some(8),
                eta_secs: Some(7),
                progress: Some(40.0),
                state_hint: None,
                ..Default::default()
            },
        );
        assert!(ok);
        assert_eq!(job.state, JobState::Downloading);
        assert_eq!(job.downloaded_bytes, 40);
        assert_eq!(job.total_bytes, 100); // unchanged
        assert_eq!(job.speed, 8);
        assert_eq!(job.eta_secs, 7);
        assert_eq!(job.progress, 40.0);
    }

    #[test]
    fn state_hint_none_preserves_starting() {
        let mut job = sample_job(JobState::Starting);
        apply_tick(
            &mut job,
            ProgressTick {
                downloaded_bytes: Some(0),
                speed: Some(0),
                state_hint: None,
                ..Default::default()
            },
        );
        assert_eq!(job.state, JobState::Starting);
    }

    #[test]
    fn state_hint_some_transitions_to_downloading() {
        let mut job = sample_job(JobState::Starting);
        apply_tick(&mut job, ProgressTick::downloading(1, 100, 1, 99, 1.0));
        assert_eq!(job.state, JobState::Downloading);
    }

    #[test]
    fn apply_tick_skips_terminal_jobs() {
        let mut job = sample_job(JobState::Completed);
        let before = job.downloaded_bytes;
        let ok = apply_tick(&mut job, ProgressTick::downloading(99, 100, 1, 0, 99.0));
        assert!(!ok);
        assert_eq!(job.downloaded_bytes, before);
        assert_eq!(job.state, JobState::Completed);
    }

    #[test]
    fn apply_tick_skips_queued_jobs() {
        let mut job = sample_job(JobState::Queued);
        job.downloaded_bytes = 0;
        job.total_bytes = 0;
        job.progress = 0.0;
        let ok = apply_tick(&mut job, ProgressTick::downloading(50, 100, 10, 5, 50.0));
        assert!(!ok);
        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.total_bytes, 0);
        assert_eq!(job.progress, 0.0);
    }

    #[test]
    fn apply_tick_skips_paused_jobs() {
        let mut job = sample_job(JobState::Paused);
        let before = job.downloaded_bytes;
        let ok = apply_tick(&mut job, ProgressTick::downloading(99, 100, 1, 0, 99.0));
        assert!(!ok);
        assert_eq!(job.downloaded_bytes, before);
        assert_eq!(job.state, JobState::Paused);
    }

    #[test]
    fn option_none_scalars_leave_job_unchanged() {
        let mut job = sample_job(JobState::Downloading);
        apply_tick(
            &mut job,
            ProgressTick {
                active_connections: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(job.active_connections, 1);
        assert_eq!(job.downloaded_bytes, 10);
        assert_eq!(job.total_bytes, 100);
        assert_eq!(job.speed, 1);
        assert_eq!(job.eta_secs, 90);
        assert_eq!(job.progress, 10.0);
        assert_eq!(job.state, JobState::Downloading);
    }

    #[test]
    fn apply_tick_does_not_clear_validators_or_map() {
        let mut job = sample_job(JobState::Downloading);
        let validators = ContentValidators {
            etag: Some("\"etag-1\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            expected_size: Some(100),
        };
        let map = SegmentMap {
            total_bytes: 1000,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 999,
                written: 10,
                state: SegmentState::Active,
            }],
            preallocated: true,
        };
        job.validators = validators.clone();
        job.segment_map = Some(map.clone());
        apply_tick(&mut job, ProgressTick::downloading(20, 100, 5, 16, 20.0));
        assert_eq!(job.validators, validators);
        assert_eq!(job.segment_map, Some(map));
        assert_eq!(job.downloaded_bytes, 20);
    }

    #[test]
    fn apply_tick_sets_live_metrics() {
        let mut job = sample_job(JobState::Downloading);
        apply_tick(
            &mut job,
            ProgressTick {
                active_connections: Some(4),
                reconnect_count: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(job.active_connections, 4);
        assert_eq!(job.reconnect_count, 2);
        assert_eq!(job.transfer_format_version, 0);
        assert!(job.transfer_mode.is_none());
    }

    #[test]
    fn apply_failed_lifecycle_retains_map() {
        let mut job = sample_job(JobState::Downloading);
        let map = SegmentMap {
            total_bytes: 1000,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 999,
                written: 40,
                state: SegmentState::Active,
            }],
            preallocated: true,
        };
        job.transfer_format_version = 1;
        job.segment_map = Some(map.clone());
        job.reconnect_count = 4;
        job.validators.etag = Some("\"keep\"".into());

        apply_failed_lifecycle(
            &mut job,
            download_error(FailureCategory::Network, "boom".into(), true),
        );

        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.segment_map, Some(map));
        assert_eq!(job.transfer_format_version, 1);
        assert_eq!(job.reconnect_count, 4);
        assert_eq!(job.validators.etag.as_deref(), Some("\"keep\""));
        assert_eq!(job.active_connections, 0);
        assert_eq!(job.error.as_deref(), Some("boom"));
        assert_eq!(job.failure_category, Some(FailureCategory::Network));
    }

    #[test]
    fn worker_finalizer_zeros_active_connections() {
        let mut job = sample_job(JobState::Downloading);
        job.active_connections = 4;
        job.speed = 1200;
        job.eta_secs = 30;
        clear_live_metrics(&mut job);
        assert_eq!(job.active_connections, 0);
        assert_eq!(job.speed, 0);
        assert_eq!(job.eta_secs, 0);
    }

    #[tokio::test]
    async fn restart_marks_block_start_until_partial_gone() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Queued);
        job.id = "block-start".into();
        let job_id = job.id.clone();
        let temp = job.temp_path.clone();
        let inner = test_inner(job, event_tx);
        {
            let guard = inner.lock().await;
            assert!(job_is_startable(&guard, &job_id));
        }
        {
            let mut guard = inner.lock().await;
            guard.pending_partial_deletes.insert(job_id.clone(), temp);
            assert!(!job_is_startable(&guard, &job_id));
            guard.pending_partial_deletes.remove(&job_id);
            guard.requeue_on_cancel.insert(job_id.clone(), ());
            assert!(!job_is_startable(&guard, &job_id));
            guard.requeue_on_cancel.remove(&job_id);
            assert!(job_is_startable(&guard, &job_id));
        }
    }

    #[test]
    fn coalesce_push_merges_then_take_flushes_once() {
        let mut pending: Option<ProgressTick> = None;
        coalesce_push(
            &mut pending,
            ProgressTick {
                downloaded_bytes: Some(10),
                total_bytes: Some(100),
                state_hint: Some(ProgressHint::Starting),
                ..Default::default()
            },
        );
        coalesce_push(
            &mut pending,
            ProgressTick::downloading(50, 100, 5, 10, 50.0),
        );
        coalesce_push(
            &mut pending,
            ProgressTick {
                speed: Some(9),
                ..Default::default()
            },
        );

        let flushed = pending.take().expect("pending after pushes");
        assert!(pending.is_none());
        assert_eq!(flushed.downloaded_bytes, Some(50));
        assert_eq!(flushed.total_bytes, Some(100));
        assert_eq!(flushed.speed, Some(9)); // latest wins
        assert_eq!(flushed.eta_secs, Some(10));
        assert_eq!(flushed.progress, Some(50.0));
        assert_eq!(flushed.state_hint, Some(ProgressHint::Downloading));
    }

    #[tokio::test]
    async fn progress_pump_flushes_pending_on_channel_close() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Downloading);
        job.id = "pump-test".into();
        let job_id = job.id.clone();

        let inner = test_inner(job, event_tx);

        let (tx, rx) = mpsc::unbounded_channel();
        let pump = spawn_progress_pump(
            inner.clone(),
            job_id.clone(),
            rx,
            Arc::new(AtomicU64::new(0)),
        );

        tx.send(TransferEvent::Tick(ProgressTick::downloading(
            10, 100, 1, 90, 10.0,
        )))
        .unwrap();
        tx.send(TransferEvent::Tick(ProgressTick::downloading(
            40, 100, 4, 15, 40.0,
        )))
        .unwrap();
        drop(tx);

        pump.await.expect("pump join");

        let guard = inner.lock().await;
        let job = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(job.downloaded_bytes, 40);
        assert_eq!(job.speed, 4);
        assert_eq!(job.progress, 40.0);
        assert_eq!(job.state, JobState::Downloading);
        drop(guard);

        let mut emits = 0;
        while event_rx.try_recv().is_ok() {
            emits += 1;
        }
        assert!(emits >= 1, "expected flush emit(s), got {emits}");
    }

    #[tokio::test]
    async fn progress_pump_does_not_apply_when_job_queued() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Queued);
        job.id = "queued-test".into();
        job.downloaded_bytes = 0;
        job.total_bytes = 0;
        job.progress = 0.0;
        job.speed = 0;
        let job_id = job.id.clone();

        let inner = test_inner(job, event_tx);

        let (tx, rx) = mpsc::unbounded_channel();
        let pump = spawn_progress_pump(
            inner.clone(),
            job_id.clone(),
            rx,
            Arc::new(AtomicU64::new(0)),
        );
        tx.send(TransferEvent::Tick(ProgressTick::downloading(
            80, 100, 10, 2, 80.0,
        )))
        .unwrap();
        drop(tx);
        pump.await.expect("pump join");

        let guard = inner.lock().await;
        let job = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.progress, 0.0);
        assert_eq!(job.speed, 0);
    }

    #[tokio::test]
    async fn persist_tick_without_written_does_not_roll_map_backward_after_commit() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Downloading);
        job.id = "persist-stale-written".into();
        job.segment_map = Some(SegmentMap {
            total_bytes: 100,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 99,
                written: 0,
                state: SegmentState::Active,
            }],
            preallocated: true,
        });
        let job_id = job.id.clone();
        let inner = test_inner(job, event_tx);

        let committer = EngineIdentity::new(inner.clone());
        let mut worker_job = {
            let guard = inner.lock().await;
            guard.jobs.iter().find(|j| j.id == job_id).unwrap().clone()
        };
        let mut committed = worker_job.segment_map.clone().unwrap();
        committed.segments[0].written = 100;
        committer
            .commit(
                &mut worker_job,
                CommitIdentity {
                    downloaded_bytes: Some(100),
                    map: MapUpdate::Set(committed),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let (tx, rx) = mpsc::unbounded_channel();
        let pump = spawn_progress_pump(
            inner.clone(),
            job_id.clone(),
            rx,
            Arc::new(AtomicU64::new(0)),
        );
        tx.send(TransferEvent::Tick(ProgressTick {
            segment_written: Some(vec![80]),
            ..Default::default()
        }))
        .unwrap();
        tx.send(TransferEvent::Tick(ProgressTick {
            downloaded_bytes: Some(100),
            segment_written: None,
            ..Default::default()
        }))
        .unwrap();
        drop(tx);
        pump.await.expect("pump join");

        let guard = inner.lock().await;
        let job = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(job.downloaded_bytes, 100);
        assert_eq!(job.segment_map.as_ref().unwrap().segments[0].written, 100);
    }

    #[tokio::test]
    async fn engine_identity_skips_set_after_restart_requeue() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Queued);
        job.id = "restart-set".into();
        job.downloaded_bytes = 0;
        job.total_bytes = 0;
        job.progress = 0.0;
        job.clear_transfer_identity();
        let job_id = job.id.clone();
        let inner = test_inner(job.clone(), event_tx);
        inner
            .lock()
            .await
            .requeue_on_cancel
            .insert(job_id.clone(), ());

        let committer = EngineIdentity::new(inner.clone());
        committer
            .commit(
                &mut job,
                CommitIdentity {
                    downloaded_bytes: Some(50),
                    transfer_format_version: Some(1),
                    map: MapUpdate::Set(SegmentMap {
                        total_bytes: 1000,
                        segment_count: 1,
                        segments: vec![Segment {
                            index: 0,
                            start: 0,
                            end: 999,
                            written: 50,
                            state: SegmentState::Active,
                        }],
                        preallocated: true,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let guard = inner.lock().await;
        let canonical = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert!(canonical.segment_map.is_none());
        assert_eq!(canonical.transfer_format_version, 0);
        assert_eq!(canonical.downloaded_bytes, 0);
    }

    #[tokio::test]
    async fn engine_identity_skips_set_after_cancel_delete_partial() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Downloading);
        job.id = "cancel-set".into();
        job.clear_transfer_identity();
        let job_id = job.id.clone();
        let temp_path = job.temp_path.clone();
        let inner = test_inner(job.clone(), event_tx);
        inner
            .lock()
            .await
            .pending_partial_deletes
            .insert(job_id.clone(), temp_path);

        let committer = EngineIdentity::new(inner.clone());
        committer
            .commit(
                &mut job,
                CommitIdentity {
                    downloaded_bytes: Some(50),
                    transfer_format_version: Some(1),
                    map: MapUpdate::Set(SegmentMap {
                        total_bytes: 1000,
                        segment_count: 1,
                        segments: vec![Segment {
                            index: 0,
                            start: 0,
                            end: 999,
                            written: 50,
                            state: SegmentState::Active,
                        }],
                        preallocated: true,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let guard = inner.lock().await;
        let canonical = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert!(canonical.segment_map.is_none());
        assert_eq!(canonical.transfer_format_version, 0);
    }

    #[tokio::test]
    async fn engine_identity_skips_unchanged_after_restart_requeue() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Queued);
        job.id = "restart-unchanged".into();
        job.downloaded_bytes = 0;
        job.total_bytes = 0;
        job.progress = 0.0;
        job.clear_transfer_identity();
        let job_id = job.id.clone();
        let inner = test_inner(job.clone(), event_tx);
        inner
            .lock()
            .await
            .requeue_on_cancel
            .insert(job_id.clone(), ());

        let committer = EngineIdentity::new(inner.clone());
        committer
            .commit(
                &mut job,
                CommitIdentity {
                    downloaded_bytes: Some(50),
                    total_bytes: Some(1000),
                    progress: Some(5.0),
                    resume_supported: Some(true),
                    map: MapUpdate::Unchanged,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let guard = inner.lock().await;
        let canonical = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(canonical.downloaded_bytes, 0);
        assert_eq!(canonical.total_bytes, 0);
        assert_eq!(canonical.progress, 0.0);
        assert!(!canonical.resume_supported);
        assert!(canonical.segment_map.is_none());
        assert_eq!(canonical.transfer_format_version, 0);
    }

    #[tokio::test]
    async fn engine_identity_patches_canonical_job_without_state_change() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Queued);
        job.id = "commit-test".into();
        let inner = test_inner(job.clone(), event_tx);
        let committer = EngineIdentity::new(inner.clone());
        committer
            .commit(
                &mut job,
                CommitIdentity {
                    transfer_format_version: Some(1),
                    map: super::super::progress::MapUpdate::Set(SegmentMap {
                        total_bytes: 1000,
                        segment_count: 1,
                        segments: vec![Segment {
                            index: 0,
                            start: 0,
                            end: 999,
                            written: 0,
                            state: SegmentState::Pending,
                        }],
                        preallocated: false,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.transfer_format_version, 1);
        assert!(job.segment_map.is_some());

        let guard = inner.lock().await;
        let canonical = guard.jobs.iter().find(|j| j.id == "commit-test").unwrap();
        assert_eq!(canonical.state, JobState::Queued);
        assert_eq!(canonical.transfer_format_version, 1);
        assert!(canonical.segment_map.is_some());
        drop(guard);

        assert!(matches!(
            event_rx.try_recv(),
            Ok(EngineEvent::JobsChanged(_))
        ));
    }

    #[test]
    fn scheduler_parks_when_queue_is_idle() {
        assert!(scheduler_should_park(&idle_engine_inner(sample_job(
            JobState::Completed
        ))));
        assert!(scheduler_should_park(&idle_engine_inner(sample_job(
            JobState::Paused
        ))));
    }

    #[test]
    fn scheduler_stays_awake_for_queued_or_in_flight_work() {
        for state in [JobState::Queued, JobState::Starting, JobState::Downloading] {
            let inner = idle_engine_inner(sample_job(state));
            assert!(
                !scheduler_should_park(&inner),
                "{state:?} must keep the scheduler polling"
            );
        }
    }

    #[test]
    fn scheduler_stays_awake_for_restart_bookkeeping() {
        let job = sample_job(JobState::Paused);
        let id = job.id.clone();
        let temp = job.temp_path.clone();
        let mut inner = idle_engine_inner(job);
        assert!(scheduler_should_park(&inner));
        inner.pending_partial_deletes.insert(id.clone(), temp);
        assert!(!scheduler_should_park(&inner));
        inner.pending_partial_deletes.remove(&id);
        inner.requeue_on_cancel.insert(id, ());
        assert!(!scheduler_should_park(&inner));
    }

    #[test]
    fn scheduler_reserves_occupancy_before_spawn() {
        let mut inner = idle_engine_inner(sample_job(JobState::Queued));
        inner.config.max_concurrent = 2;
        inner.jobs.clear();
        for i in 0..5 {
            let mut job = sample_job(JobState::Queued);
            job.id = format!("q{i}");
            inner.jobs.push(job);
        }
        let ids = reserve_startable_jobs(&mut inner);
        assert_eq!(ids.len(), 2);
        assert!(inner.active.len() <= 2);
        assert_eq!(inner.active.len(), 2);
        assert_eq!(inner.controls.len(), 2);
        assert_eq!(
            inner
                .jobs
                .iter()
                .filter(|job| job.state == JobState::Starting)
                .count(),
            2
        );
        assert_eq!(
            inner
                .jobs
                .iter()
                .filter(|job| job.state == JobState::Queued)
                .count(),
            3
        );
        let more = reserve_startable_jobs(&mut inner);
        assert!(more.is_empty());
        assert_eq!(inner.active.len(), 2);
    }

    #[tokio::test]
    async fn scheduler_parks_while_idle_and_wakes_on_queued_job() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut idle = sample_job(JobState::Completed);
        idle.id = "idle".into();
        let inner = test_inner(idle, event_tx);
        tokio::spawn(scheduler_loop(inner.clone()));

        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            event_rx.try_recv().is_err(),
            "idle scheduler must not emit or clone the queue"
        );

        {
            let mut guard = inner.lock().await;
            let mut queued = sample_job(JobState::Queued);
            queued.id = "wake-me".into();
            guard.jobs.push(queued);
            guard.wake.notify_one();
        }

        let ev = tokio::time::timeout(Duration::from_millis(200), event_rx.recv())
            .await
            .expect("parked scheduler must wake immediately")
            .expect("event");
        assert!(matches!(ev, EngineEvent::JobsChanged(_)));
        let guard = inner.lock().await;
        let started = guard
            .jobs
            .iter()
            .find(|job| job.id == "wake-me")
            .expect("queued job");
        assert_eq!(started.state, JobState::Starting);
    }

    #[tokio::test]
    async fn command_wakes_parked_scheduler_to_start_queued_job() {
        let (handle, mut event_rx) = spawn_engine(
            Vec::new(),
            EngineRuntimeConfig::default(),
            Arc::new(MemoryJobStore::default()),
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
        while event_rx.try_recv().is_ok() {}

        let mut queued = sample_job(JobState::Queued);
        queued.id = "via-cmd".into();
        handle.send(EngineCommand::ReplaceJobs(vec![queued]));

        let jobs = tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                match event_rx.recv().await {
                    Some(EngineEvent::JobsChanged(jobs))
                        if jobs
                            .iter()
                            .any(|job| job.id == "via-cmd" && job.state == JobState::Starting) =>
                    {
                        break jobs;
                    }
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        })
        .await
        .expect("command must wake the parked scheduler");
        assert!(
            jobs.iter()
                .any(|job| job.id == "via-cmd" && job.state == JobState::Starting),
            "queued job must start without waiting out a 500ms poll"
        );
        handle.send(EngineCommand::Shutdown);
    }

    #[tokio::test]
    async fn spawn_engine_remaps_downloading_to_queued() {
        let mut first = sample_job(JobState::Downloading);
        first.id = "loaded-dl".into();
        first.speed = 99;
        first.eta_secs = 12;
        first.active_connections = 4;
        let mut second = sample_job(JobState::Downloading);
        second.id = "loaded-queued".into();
        second.speed = 88;
        second.eta_secs = 9;
        second.active_connections = 3;
        let mut config = EngineRuntimeConfig::default();
        config.max_concurrent = 1;
        let (handle, mut event_rx) = spawn_engine(
            vec![first, second],
            config,
            Arc::new(MemoryJobStore::default()),
        );
        let jobs = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                match event_rx.recv().await {
                    Some(EngineEvent::JobsChanged(jobs)) => break jobs,
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        })
        .await
        .expect("spawn remap must emit jobs");
        let leftover = jobs
            .iter()
            .find(|job| job.id == "loaded-queued")
            .expect("second job");
        assert_eq!(leftover.state, JobState::Queued);
        assert_eq!(leftover.speed, 0);
        assert_eq!(leftover.eta_secs, 0);
        assert_eq!(leftover.active_connections, 0);
        handle.send(EngineCommand::Shutdown);
    }

    #[tokio::test]
    async fn drain_pauses_in_flight_worker_and_acks() {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hang = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    std::future::pending::<()>().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("rusticdl-drain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut job = Job::new(
            format!("http://{addr}/file.bin"),
            "file.bin".into(),
            dir.join("file.bin"),
            dir.join("file.bin.part"),
        );
        job.state = JobState::Queued;
        let job_id = job.id.clone();
        let mut config = EngineRuntimeConfig::default();
        config.auto_retry = 0;
        let (handle, mut event_rx) =
            spawn_engine(vec![job], config, Arc::new(MemoryJobStore::default()));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match event_rx.recv().await {
                    Some(EngineEvent::JobsChanged(jobs))
                        if jobs.iter().any(|job| {
                            job.id == job_id
                                && matches!(job.state, JobState::Starting | JobState::Downloading)
                        }) =>
                    {
                        break;
                    }
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        })
        .await
        .expect("worker must start");

        let (ack_tx, ack_rx) = oneshot::channel();
        handle.send(EngineCommand::Drain { ack: Some(ack_tx) });
        tokio::time::timeout(Duration::from_secs(3), ack_rx)
            .await
            .expect("drain ack timeout")
            .expect("drain ack dropped");

        let mut last = None;
        while let Ok(ev) = event_rx.try_recv() {
            if let EngineEvent::JobsChanged(jobs) = ev {
                last = Some(jobs);
            }
        }
        let paused = last
            .expect("paused jobs emit")
            .iter()
            .find(|job| job.id == job_id)
            .expect("job")
            .state;
        assert_eq!(paused, JobState::Paused);

        handle.send(EngineCommand::Shutdown);
        hang.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drain_does_not_ack_when_the_snapshot_write_fails() {
        struct RejectStore;
        impl JobStore for RejectStore {
            fn persist_jobs(&self, _jobs: &[Job]) -> Result<(), String> {
                Err("disk full".into())
            }
        }

        let mut job = sample_job(JobState::Paused);
        job.id = "paused".into();
        let (handle, mut event_rx) = spawn_engine(
            vec![job],
            EngineRuntimeConfig::default(),
            Arc::new(RejectStore),
        );
        let (ack_tx, ack_rx) = oneshot::channel();
        handle.send(EngineCommand::Drain { ack: Some(ack_tx) });
        let ack = tokio::time::timeout(Duration::from_secs(2), ack_rx)
            .await
            .expect("drain should finish without hanging the command loop");
        assert!(
            ack.is_err(),
            "quit must not be acked when the queue write fails"
        );

        let mut saw_toast = false;
        while let Ok(event) = event_rx.try_recv() {
            if let EngineEvent::Toast(message) = event {
                assert!(message.contains("Could not save the queue"), "{message}");
                saw_toast = true;
            }
        }
        assert!(saw_toast, "drain must surface the failed snapshot write");
        handle.send(EngineCommand::Shutdown);
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn reveal_in_folder_missing_path_opens_parent_via_that_detached() {
        let parent = std::env::temp_dir().join("rusticdl_reveal_parent_that_detached");
        std::fs::create_dir_all(&parent).unwrap();
        let missing = parent.join("rusticdl-missing-download.bin");
        assert!(!missing.exists());
        assert!(parent.is_dir());

        let result = reveal_in_folder(&missing);
        assert!(
            result.is_ok(),
            "missing file {:?} should open parent {:?} via open_path/that_detached",
            missing,
            parent
        );

        let _ = std::fs::remove_dir(parent);
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn open_path_non_windows_uses_that_detached_not_blocking_that() {
        let src = include_str!("mod.rs");
        let non_windows_start = src
            .find("#[cfg(not(target_os = \"windows\"))]")
            .expect("non-Windows open_path branch must exist in mod.rs");
        let non_windows_body = &src[non_windows_start..];
        let next_cfg = non_windows_body[1..]
            .find("#[cfg(")
            .unwrap_or(non_windows_body.len() - 1);
        let open_path_non_windows = &non_windows_body[..next_cfg];

        assert!(
            open_path_non_windows.contains("that_detached"),
            "open_path on Linux must call open::that_detached"
        );
        assert!(
            !open_path_non_windows.contains("open::that("),
            "open_path on Linux must not call blocking open::that"
        );
    }

    async fn read_http_headers(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let n = match socket.read(&mut byte).await {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") || buf.len() > 64 * 1024 {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Local HTTP server. `gap` sleeps between 32 KiB body slices so a transfer
    /// spans more than one progress interval.
    async fn spawn_body_server(body: Vec<u8>, gap: Option<Duration>) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let headers = read_http_headers(&mut socket).await;
                    let head = headers.starts_with("HEAD ");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if socket.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                    if head {
                        return;
                    }
                    if let Some(gap) = gap {
                        for chunk in body.chunks(32 * 1024) {
                            if socket.write_all(chunk).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(gap).await;
                        }
                    } else if socket.write_all(&body).await.is_err() {
                        return;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}/payload.bin")
    }

    async fn collect_download(url: &str, timeout: Duration) -> (Vec<Job>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("rusticdl-progress-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("payload.bin");
        let mut job = Job::new(
            url.to_string(),
            "payload.bin".into(),
            target.clone(),
            dir.join("payload.bin.part"),
        );
        job.state = JobState::Queued;
        let job_id = job.id.clone();
        let config = EngineRuntimeConfig {
            auto_retry: 0,
            ..EngineRuntimeConfig::default()
        };
        let (handle, mut event_rx) =
            spawn_engine(vec![job], config, Arc::new(MemoryJobStore::default()));
        let mut snaps = Vec::new();
        let finished = tokio::time::timeout(timeout, async {
            loop {
                match event_rx.recv().await {
                    Some(EngineEvent::JobsChanged(jobs)) => {
                        if let Some(job) = jobs.iter().find(|job| job.id == job_id).cloned() {
                            let done = matches!(
                                job.state,
                                JobState::Completed | JobState::Failed | JobState::Canceled
                            );
                            snaps.push(job);
                            if done {
                                break;
                            }
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        })
        .await;
        handle.send(EngineCommand::Shutdown);
        finished.expect("download timed out");
        (snaps, target)
    }

    #[tokio::test]
    async fn fast_download_keeps_committed_downloaded_bytes() {
        let body = vec![9u8; 65_536];
        let url = spawn_body_server(body.clone(), None).await;
        let (snaps, target) = collect_download(&url, Duration::from_secs(15)).await;
        let file = std::fs::read(&target).expect("finished file");
        assert_eq!(file.len(), 65_536);
        assert_eq!(file, body);
        let last = snaps.last().expect("job snapshots");
        assert_eq!(last.state, JobState::Completed);
        assert_eq!(last.downloaded_bytes, 65_536);
        assert_eq!(last.total_bytes, 65_536);
        assert_eq!(last.progress, 100.0);
        let mut saw_full = false;
        let mut prev_bytes = 0u64;
        let mut prev_progress = 0.0f64;
        for snap in &snaps {
            assert!(
                snap.downloaded_bytes >= prev_bytes,
                "downloaded_bytes went from {prev_bytes} to {} in {:?}",
                snap.downloaded_bytes,
                snap.state
            );
            assert!(
                snap.progress >= prev_progress,
                "progress went from {prev_progress} to {} in {:?}",
                snap.progress,
                snap.state
            );
            prev_bytes = snap.downloaded_bytes;
            prev_progress = snap.progress;
            if snap.downloaded_bytes == 65_536 {
                saw_full = true;
            }
            if saw_full {
                assert_eq!(
                    snap.downloaded_bytes, 65_536,
                    "downloaded_bytes regressed in state {:?}",
                    snap.state
                );
            }
        }
        assert!(
            saw_full,
            "identity commit must publish downloaded_bytes 65536"
        );
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[tokio::test]
    async fn chunk_gap_does_not_reset_speed_to_zero() {
        let len = 128 * 1024;
        let body = vec![4u8; len];
        let url = spawn_body_server(body.clone(), Some(Duration::from_millis(800))).await;
        let (snaps, target) = collect_download(&url, Duration::from_secs(20)).await;
        let file = std::fs::read(&target).expect("finished file");
        assert_eq!(file.len(), len);
        assert_eq!(file, body);
        let last = snaps.last().expect("job snapshots");
        assert_eq!(last.state, JobState::Completed);
        assert_eq!(last.downloaded_bytes, len as u64);
        assert_eq!(last.total_bytes, len as u64);
        assert_eq!(last.progress, 100.0);

        let mut prev_bytes = 0u64;
        let mut prev_speed = 0u64;
        let mut saw_live = false;
        for snap in snaps
            .iter()
            .filter(|snap| matches!(snap.state, JobState::Downloading | JobState::Starting))
        {
            if saw_live {
                assert_ne!(
                    snap.speed, 0,
                    "speed at downloaded_bytes {}",
                    snap.downloaded_bytes
                );
                if snap.downloaded_bytes == prev_bytes {
                    assert_eq!(snap.speed, prev_speed);
                }
                assert_eq!(
                    snap.downloaded_bytes.max(prev_bytes),
                    snap.downloaded_bytes,
                    "downloaded_bytes moved backward"
                );
            }
            if snap.speed > 0 {
                saw_live = true;
                prev_speed = snap.speed;
            }
            prev_bytes = snap.downloaded_bytes;
        }
        assert!(saw_live, "expected a non-zero speed sample");
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[tokio::test]
    async fn pump_drops_tick_sampled_before_byte_commit() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = sample_job(JobState::Downloading);
        job.id = "stale-bytes".into();
        job.downloaded_bytes = 1_000;
        job.total_bytes = 65_536;
        job.progress = 1.5;
        job.speed = 109_032;
        job.eta_secs = 4;
        let job_id = job.id.clone();
        let inner = test_inner(job, event_tx);
        let epoch = Arc::new(AtomicU64::new(0));
        let committer = EngineIdentity::with_epoch(inner.clone(), epoch.clone());
        let mut worker_job = {
            let guard = inner.lock().await;
            guard.jobs.iter().find(|j| j.id == job_id).unwrap().clone()
        };
        committer
            .commit(
                &mut worker_job,
                CommitIdentity {
                    downloaded_bytes: Some(65_536),
                    total_bytes: Some(65_536),
                    progress: Some(100.0),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(epoch.load(Ordering::Acquire), 1);

        let (tx, rx) = mpsc::unbounded_channel();
        let pump = spawn_progress_pump(inner.clone(), job_id.clone(), rx, epoch);
        tx.send(TransferEvent::Tick(ProgressTick {
            observed_epoch: 0,
            downloaded_bytes: Some(0),
            total_bytes: Some(65_536),
            progress: Some(0.0),
            speed: Some(0),
            eta_secs: Some(0),
            state_hint: Some(ProgressHint::Downloading),
            ..Default::default()
        }))
        .unwrap();
        drop(tx);
        pump.await.expect("pump join");

        let guard = inner.lock().await;
        let job = guard.jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(job.downloaded_bytes, 65_536);
        assert_eq!(job.total_bytes, 65_536);
        assert_eq!(job.progress, 100.0);
        assert_eq!(job.speed, 109_032);
        assert_eq!(job.eta_secs, 4);
        assert_eq!(job.state, JobState::Downloading);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn commit_bumps_epoch_only_while_holding_the_job_lock() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let job = Job::new(
            "http://127.0.0.1/payload.bin".into(),
            "payload.bin".into(),
            PathBuf::from("payload.bin"),
            PathBuf::from("payload.bin.part"),
        );
        let inner = test_inner(job, event_tx);
        let epoch = Arc::new(AtomicU64::new(0));
        let committer = EngineIdentity::with_epoch(inner.clone(), epoch.clone());
        let guard = inner.lock().await;
        let mut worker_job = guard.jobs[0].clone();
        let commit = tokio::spawn(async move {
            committer
                .commit(
                    &mut worker_job,
                    CommitIdentity {
                        downloaded_bytes: Some(65_536),
                        total_bytes: Some(65_536),
                        progress: Some(100.0),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            epoch.load(Ordering::Acquire),
            0,
            "epoch bumped before the job lock"
        );
        drop(guard);
        commit.await.unwrap();
        assert_eq!(epoch.load(Ordering::Acquire), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tick_cannot_sample_the_epoch_before_the_job_lock() {
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let mut job = Job::new(
            "http://127.0.0.1/payload.bin".into(),
            "payload.bin".into(),
            PathBuf::from("payload.bin"),
            PathBuf::from("payload.bin.part"),
        );
        job.state = JobState::Downloading;
        job.downloaded_bytes = 100;
        job.total_bytes = 65_536;
        job.progress = 1.0;
        job.speed = 40_000;
        job.eta_secs = 9;
        let job_id = job.id.clone();
        let inner = test_inner(job, event_tx);
        let epoch = Arc::new(AtomicU64::new(0));
        let mut guard = inner.lock().await;
        let inner_tick = inner.clone();
        let epoch_tick = epoch.clone();
        let id_tick = job_id.clone();
        let apply = tokio::spawn(async move {
            apply_tick_event(
                &inner_tick,
                &id_tick,
                &epoch_tick,
                ProgressTick {
                    observed_epoch: 0,
                    downloaded_bytes: Some(0),
                    total_bytes: Some(65_536),
                    progress: Some(0.0),
                    speed: Some(0),
                    eta_secs: Some(0),
                    state_hint: Some(ProgressHint::Downloading),
                    ..Default::default()
                },
            )
            .await;
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        epoch.fetch_add(1, Ordering::Release);
        {
            let job = find_job_mut(&mut guard.jobs, &job_id).unwrap();
            job.downloaded_bytes = 65_536;
            job.progress = 100.0;
        }
        drop(guard);
        apply.await.unwrap();
        let guard = inner.lock().await;
        let job = guard.jobs.iter().find(|job| job.id == job_id).unwrap();
        assert_eq!(job.downloaded_bytes, 65_536);
        assert_eq!(job.progress, 100.0);
        assert_eq!(job.speed, 40_000);
        assert_eq!(job.eta_secs, 9);
    }

    #[tokio::test]
    async fn worker_stamps_ticks_so_bytes_advance_after_preflight() {
        let len = 96 * 1024;
        let body = vec![7u8; len];
        let url = spawn_body_server(body, Some(Duration::from_millis(450))).await;
        let (snaps, target) = collect_download(&url, Duration::from_secs(15)).await;
        let file = std::fs::read(&target).expect("finished file");
        assert_eq!(file.len(), len);
        assert!(
            snaps.iter().any(|snap| {
                snap.total_bytes == len as u64
                    && snap.downloaded_bytes > 0
                    && snap.downloaded_bytes < len as u64
            }),
            "a stamped tick must advance downloaded_bytes after the preflight commit, got {:?}",
            snaps
                .iter()
                .map(|snap| (snap.state, snap.downloaded_bytes, snap.total_bytes))
                .collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }
}
