use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::body::{reject_encoded_body, stream_body, PositionedSink, StreamEnd};
use super::client::download_client;
use super::conn_budget::{host_key_for_budget, ConnectionBudget};
use super::context::TransferContext;
use super::eta::{sample_live_speed, EtaSmoother};
use super::fetch::{
    classify_segment_status, control_outcome, fetch_range, idle_rate, is_stall_error,
    sleep_interruptible, FetchRequest, IdleRate, RangeSpec, RangeStatus, NO_PROGRESS_ZERO,
    STALL_TIMEOUT,
};
use super::filesystem::{ensure_parent_directory, is_untracked_preallocate_hole, metadata_len};
use super::http::{
    move_to_final_path_unless_discarded, progress_percent, reconnect_backoff,
    remove_and_forget_produced, run_http_download_with_ctx, RECONNECT_MAX,
};
use super::job::{
    download_error, ContentValidators, DownloadError, DownloadOutcome, FailureCategory,
    TransferMode,
};
use super::progress::{
    CommitIdentity, IdentityCommit, MapUpdate, ProgressHint, ProgressTick, TransferEvent,
    TransferEventCallback,
};
use super::resume::{
    resume_oracle, ResumeOracle, FALLBACK_LEGACY_PARTIAL, FALLBACK_MAP_INCONSISTENT,
    FALLBACK_MAP_MISSING,
};
use super::segment::{partition, SegmentMap, SegmentState};
use super::segment_io::{try_preallocate, SegmentFileWriter};
use super::verify::verify_sha256_if_expected;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(400);

pub(crate) const RESUME_RESTART_MESSAGE: &str = "Multi-part incomplete; Restart required.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreparedMap {
    Reuse(SegmentMap),
    Fresh(SegmentMap),
}

pub(crate) fn prepare_segment_map(
    job: &super::job::Job,
    total_bytes: u64,
    max_segments: u32,
) -> Result<PreparedMap, DownloadError> {
    if let Some(map) = job.segment_map.as_ref() {
        if map_consistent_with_total(map, total_bytes, &job.validators) {
            return Ok(PreparedMap::Reuse(map.clone()));
        }
        return Err(resume_restart_required());
    }
    if job.transfer_format_version >= 1 {
        return Err(resume_restart_required());
    }
    Ok(PreparedMap::Fresh(partition(total_bytes, max_segments)))
}

pub(crate) fn resume_restart_required() -> DownloadError {
    download_error(
        FailureCategory::Resume,
        RESUME_RESTART_MESSAGE.into(),
        false,
    )
}

pub(crate) fn map_consistent_with_total(
    map: &SegmentMap,
    total_bytes: u64,
    validators: &ContentValidators,
) -> bool {
    map.is_consistent()
        && map.total_bytes == total_bytes
        && validators
            .expected_size
            .map(|size| size == total_bytes)
            .unwrap_or(true)
}

pub(crate) fn all_written_zero(map: &SegmentMap) -> bool {
    map.segments.iter().all(|segment| segment.written == 0)
}

pub(crate) fn may_convert_multi_to_single(map: &SegmentMap) -> bool {
    all_written_zero(map)
}

pub async fn run_multi_segment_download(
    ctx: &mut TransferContext,
) -> Result<DownloadOutcome, DownloadError> {
    // A fully written map would finalize the file without fetching. Those
    // bytes were rejected, so this attempt is a single download from 0.
    if ctx.job.rejected_partial {
        return run_http_download_with_ctx(ctx).await;
    }
    if matches!(resume_oracle(&ctx.job), ResumeOracle::LegacySingle) {
        return fallback_to_single(ctx, FALLBACK_LEGACY_PARTIAL).await;
    }

    if ctx.job.segment_map.is_none() && ctx.job.transfer_format_version == 0 {
        let on_disk = metadata_len(&ctx.job.temp_path).await.unwrap_or(0);
        if is_untracked_preallocate_hole(&ctx.job, on_disk) {
            // Crash window after set_len, before map persist — do not metadata_len resume.
            let _ = tokio::fs::remove_file(&ctx.job.temp_path).await;
        } else if on_disk > 0 {
            return fallback_to_single(ctx, FALLBACK_LEGACY_PARTIAL).await;
        }
    }

    let persist = Arc::clone(&ctx.committer);
    let reused = ctx.job.segment_map.is_some();
    let map = multi_start_checklist(ctx, persist.as_ref(), |path, total, remaining| {
        let path = path.to_path_buf();
        async move { try_preallocate(&path, total, remaining).await }
    })
    .await?;
    let did_preallocate = map.preallocated;

    let temp_path = ctx.job.temp_path.clone();
    let writer =
        match tokio::task::spawn_blocking(move || SegmentFileWriter::open(&temp_path)).await {
            Ok(Ok(writer)) => Arc::new(writer),
            Ok(Err(error)) => {
                return fail_before_workers(
                    ctx,
                    reused,
                    did_preallocate,
                    download_error(
                        FailureCategory::Disk,
                        format!("Could not open multi-segment file: {error}"),
                        false,
                    ),
                )
                .await;
            }
            Err(error) => {
                return fail_before_workers(
                    ctx,
                    reused,
                    did_preallocate,
                    download_error(
                        FailureCategory::Disk,
                        format!("Could not open multi-segment file: {error}"),
                        false,
                    ),
                )
                .await;
            }
        };

    let total = map.total_bytes;
    if map.written_sum() >= total && total > 0 {
        return finalize_completed(ctx, writer, &map).await;
    }

    let result = run_segment_workers(ctx, writer.clone(), map).await;

    match result {
        Ok((DownloadOutcome::Completed, map)) => finalize_completed(ctx, writer, &map).await,
        Ok((outcome, map)) => {
            // Workers already fsynced. A second failure must not persist a
            // pause as clean, and must not advance written past that sync.
            if matches!(outcome, DownloadOutcome::Paused | DownloadOutcome::Canceled) {
                if let Err(error) = flush_writer_to_disk(&writer).await {
                    persist_map_exit(ctx, &map, 0).await?;
                    drop(writer);
                    return Err(error);
                }
            }
            persist_map_exit(ctx, &map, 0).await?;
            drop(writer);
            Ok(outcome)
        }
        Err((error, map)) => {
            if !may_convert_multi_to_single(&map) {
                let _ = flush_writer_to_disk(&writer).await;
            }
            persist_map_exit(ctx, &map, 0).await?;
            if may_convert_multi_to_single(&map) {
                drop(writer);
                remove_unwritten_partial(ctx).await?;
                fallback_to_single(ctx, fallback_reason_for(&error)).await
            } else {
                drop(writer);
                Err(error)
            }
        }
    }
}

fn disk_flush(err: impl std::fmt::Display) -> DownloadError {
    download_error(
        FailureCategory::Disk,
        format!("Could not flush download file: {err}"),
        false,
    )
}

async fn flush_writer_to_disk(writer: &Arc<SegmentFileWriter>) -> Result<(), DownloadError> {
    let flush = writer.clone();
    tokio::task::spawn_blocking(move || flush.flush_sync_data())
        .await
        .map_err(disk_flush)?
        .map_err(disk_flush)?;
    super::diag::note_synced();
    Ok(())
}

/// Bytes observed before `flush_sync_data` are the only ones this sync can
/// confirm. A sibling `write_chunk` that lands after the flush must not raise
/// the floor; a failed flush keeps the previous floor.
fn floor_after_flush(previous: &[u64], sampled_before: &[u64], flush_ok: bool) -> Vec<u64> {
    if flush_ok {
        sampled_before.to_vec()
    } else {
        previous.to_vec()
    }
}

async fn sync_writer_or_clamp(
    writer: &Arc<SegmentFileWriter>,
    shared: &SharedMulti,
) -> Result<(), DownloadError> {
    let sampled_before: Vec<u64> = {
        let map = lock_map(&shared.map);
        map.segments.iter().map(|segment| segment.written).collect()
    };
    let flush_result = flush_writer_to_disk(writer).await;
    let previous = shared
        .synced_written
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let next = floor_after_flush(&previous, &sampled_before, flush_result.is_ok());
    if let Err(error) = flush_result {
        let mut map = lock_map(&shared.map);
        clamp_written_to_synced(&mut map, &next);
        return Err(error);
    }
    let mut floor = shared
        .synced_written
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *floor = next;
    Ok(())
}

fn known_total(job: &super::job::Job) -> Result<u64, DownloadError> {
    if let Some(map) = job.segment_map.as_ref() {
        if map.total_bytes > 0 {
            return Ok(map.total_bytes);
        }
    }
    if job.total_bytes > 0 {
        return Ok(job.total_bytes);
    }
    if let Some(size) = job.validators.expected_size {
        if size > 0 {
            return Ok(size);
        }
    }
    Err(download_error(
        FailureCategory::Internal,
        "Multi-connection requires a known file size.".into(),
        false,
    ))
}

async fn multi_start_checklist<F, Fut>(
    ctx: &mut TransferContext,
    persist: &dyn IdentityCommit,
    preallocate: F,
) -> Result<SegmentMap, DownloadError>
where
    F: FnOnce(&Path, u64, u64) -> Fut,
    Fut: std::future::Future<Output = Result<bool, String>>,
{
    let total = known_total(&ctx.job)?;
    let prepared = match prepare_segment_map(&ctx.job, total, ctx.multi_max_segments) {
        Ok(prepared) => prepared,
        Err(error) => {
            let reason = match ctx.job.segment_map.as_ref() {
                None => FALLBACK_MAP_MISSING,
                Some(_) => FALLBACK_MAP_INCONSISTENT,
            };
            ctx.job.fallback_reason = Some(reason.to_string());
            if let Err(message) = persist
                .commit(
                    &mut ctx.job,
                    CommitIdentity {
                        fallback_reason: Some(reason.to_string()),
                        ..Default::default()
                    },
                )
                .await
            {
                return Err(download_error(FailureCategory::Internal, message, false));
            }
            return Err(error);
        }
    };
    let reused = matches!(prepared, PreparedMap::Reuse(_));
    let mut map = match prepared {
        PreparedMap::Reuse(map) | PreparedMap::Fresh(map) => map,
    };

    apply_multi_identity(ctx, &map, total);
    if let Err(message) = persist
        .commit(&mut ctx.job, multi_identity_commit(&map))
        .await
    {
        return Err(fail_start(
            ctx,
            reused,
            false,
            download_error(FailureCategory::Disk, message, false),
        )
        .await);
    }

    if let Err(message) = ensure_parent_directory(&ctx.job.target_path).await {
        return Err(fail_start(
            ctx,
            reused,
            false,
            download_error(FailureCategory::Disk, message, false),
        )
        .await);
    }
    if let Err(message) = ensure_parent_directory(&ctx.job.temp_path).await {
        return Err(fail_start(
            ctx,
            reused,
            false,
            download_error(FailureCategory::Disk, message, false),
        )
        .await);
    }

    let remaining = total.saturating_sub(map.written_sum());
    if remaining != 0 {
        match preallocate(&ctx.job.temp_path, total, remaining).await {
            Ok(true) => {
                map.preallocated = true;
                ctx.job.segment_map = Some(map.clone());
                if let Err(message) = persist
                    .commit(&mut ctx.job, multi_identity_commit(&map))
                    .await
                {
                    return Err(fail_start(
                        ctx,
                        reused,
                        true,
                        download_error(FailureCategory::Disk, message, false),
                    )
                    .await);
                }
            }
            Ok(false) => {}
            Err(message) => {
                return Err(fail_start(
                    ctx,
                    reused,
                    false,
                    download_error(FailureCategory::Disk, message, false),
                )
                .await);
            }
        }
    }

    Ok(map)
}

fn apply_multi_identity(ctx: &mut TransferContext, map: &SegmentMap, total: u64) {
    ctx.job.transfer_format_version = 1;
    ctx.job.segment_map = Some(map.clone());
    ctx.job.transfer_mode = Some(TransferMode::Multi);
    ctx.job.total_bytes = total;
    ctx.job.downloaded_bytes = map.written_sum();
    ctx.job.resume_supported = true;
    ctx.job.progress = progress_percent(ctx.job.downloaded_bytes, total);
}

fn multi_identity_commit(map: &SegmentMap) -> CommitIdentity {
    let downloaded = map.written_sum();
    CommitIdentity {
        downloaded_bytes: Some(downloaded),
        total_bytes: Some(map.total_bytes),
        progress: Some(progress_percent(downloaded, map.total_bytes)),
        resume_supported: Some(true),
        transfer_format_version: Some(1),
        transfer_mode: Some(TransferMode::Multi),
        map: MapUpdate::Set(map.clone()),
        ..Default::default()
    }
}

async fn commit_multi_identity(
    ctx: &mut TransferContext,
    map: &SegmentMap,
) -> Result<(), DownloadError> {
    ctx.committer
        .commit(&mut ctx.job, multi_identity_commit(map))
        .await
        .map_err(|message| download_error(FailureCategory::Internal, message, false))
}

async fn persist_map_exit(
    ctx: &mut TransferContext,
    map: &SegmentMap,
    active: u32,
) -> Result<(), DownloadError> {
    ctx.job.segment_map = Some(map.clone());
    ctx.job.downloaded_bytes = map.written_sum();
    ctx.job.progress = progress_percent(map.written_sum(), map.total_bytes);
    commit_multi_identity(ctx, map).await?;
    let written: Vec<u64> = map.segments.iter().map(|segment| segment.written).collect();
    (ctx.on_progress)(TransferEvent::Tick(ProgressTick {
        downloaded_bytes: Some(map.written_sum()),
        total_bytes: Some(map.total_bytes),
        progress: Some(progress_percent(map.written_sum(), map.total_bytes)),
        active_connections: Some(active),
        segment_written: Some(written),
        ..Default::default()
    }));
    Ok(())
}

const MULTI_FALLBACK_TOAST: &str = "Fell back to a single connection.";

async fn rollback_multi_identity(
    ctx: &mut TransferContext,
    reason: &str,
    continue_as_single: bool,
) {
    let should_toast = continue_as_single && ctx.job.fallback_reason.as_deref() != Some(reason);
    ctx.job.transfer_format_version = 0;
    ctx.job.segment_map = None;
    ctx.job.transfer_mode = Some(TransferMode::Single);
    ctx.job.fallback_reason = Some(reason.to_string());
    let active = if continue_as_single { 1 } else { 0 };
    ctx.job.active_connections = active;
    let _ = ctx
        .committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                transfer_format_version: Some(0),
                map: MapUpdate::Clear,
                transfer_mode: Some(TransferMode::Single),
                fallback_reason: Some(reason.to_string()),
                ..Default::default()
            },
        )
        .await;
    (ctx.on_progress)(TransferEvent::Tick(ProgressTick {
        active_connections: Some(active),
        ..Default::default()
    }));
    if should_toast {
        (ctx.on_progress)(TransferEvent::Toast(MULTI_FALLBACK_TOAST.to_string()));
    }
}

async fn fail_start(
    ctx: &mut TransferContext,
    reused: bool,
    did_preallocate: bool,
    error: DownloadError,
) -> DownloadError {
    if !reused {
        if did_preallocate {
            let _ = tokio::fs::remove_file(&ctx.job.temp_path).await;
        }
        rollback_multi_identity(ctx, "multi_start_failed", false).await;
    }
    error
}

async fn fail_before_workers(
    ctx: &mut TransferContext,
    reused: bool,
    did_preallocate: bool,
    error: DownloadError,
) -> Result<DownloadOutcome, DownloadError> {
    Err(fail_start(ctx, reused, did_preallocate, error).await)
}

async fn fallback_to_single(
    ctx: &mut TransferContext,
    reason: &str,
) -> Result<DownloadOutcome, DownloadError> {
    rollback_multi_identity(ctx, reason, true).await;
    run_http_download_with_ctx(ctx).await
}

async fn remove_unwritten_partial(ctx: &TransferContext) -> Result<(), DownloadError> {
    if ctx.job.temp_path.exists() {
        tokio::fs::remove_file(&ctx.job.temp_path)
            .await
            .map_err(|io_err| {
                download_error(
                    FailureCategory::Disk,
                    format!(
                        "Could not remove preallocated file before single-stream fallback: {io_err}"
                    ),
                    false,
                )
            })?;
    }
    Ok(())
}

fn fallback_reason_for(error: &DownloadError) -> &'static str {
    match error.category {
        FailureCategory::Http => "multi_http_fallback",
        FailureCategory::Network => "multi_network_fallback",
        FailureCategory::Resume => "multi_resume_fallback",
        FailureCategory::Disk => "multi_disk_fallback",
        FailureCategory::Internal => "multi_internal_fallback",
    }
}

struct SharedMulti {
    map: Mutex<SegmentMap>,
    /// `segment.written` values last confirmed by a successful `sync_data`.
    synced_written: Mutex<Vec<u64>>,
    active: AtomicU32,
    /// Segment bodies currently inside `stream_segment`. Zero means every
    /// attempt is between bodies, so the no-progress clock can run.
    bodies: AtomicU32,
    reconnects: AtomicU32,
    window: Mutex<SpeedWindow>,
}

pub(crate) fn clamp_written_to_synced(map: &mut SegmentMap, synced: &[u64]) {
    for (segment, durable) in map.segments.iter_mut().zip(synced.iter()) {
        if segment.written > *durable {
            segment.written = *durable;
            if segment.written < segment.length() && segment.state == SegmentState::Completed {
                segment.state = SegmentState::Active;
            }
        }
    }
}

struct SpeedWindow {
    start: Instant,
    bytes: u64,
    eta: EtaSmoother,
    /// Last payload byte from any segment. Idle polls do not move it.
    last_byte: Instant,
    /// Job-wide idle latch. One segment's stall does not set this.
    idle: Option<IdleRate>,
}

fn fresh_speed_window(eta: EtaSmoother) -> SpeedWindow {
    let now = Instant::now();
    SpeedWindow {
        start: now,
        bytes: 0,
        eta,
        last_byte: now,
        idle: None,
    }
}

fn lock_map(map: &Mutex<SegmentMap>) -> std::sync::MutexGuard<'_, SegmentMap> {
    map.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record_window_bytes(shared: &SharedMulti, n: u64) {
    // An idle poll records 0. Falling through would clear the job-wide latch
    // and a sibling's empty read would publish the pre-idle EMA again.
    if n == 0 {
        return;
    }
    let mut window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    window.bytes = window.bytes.saturating_add(n);
    window.last_byte = Instant::now();
    window.idle = None;
}

fn idle_pair(rate: IdleRate) -> (Option<u64>, Option<u64>) {
    match rate {
        IdleRate::Hold => (None, None),
        // ETA 0 is what apply_tick can write. None would leave the old ETA
        // on the row. format_eta(0) is "—".
        IdleRate::SoftZero => (Some(0), Some(0)),
        IdleRate::HardZero => (Some(0), Some(0)),
    }
}

/// Latch a job-wide hard zero. Sibling bytes are cleared only here, when no
/// segment has delivered a byte inside the idle window.
fn latch_hard_zero(shared: &SharedMulti) {
    let mut window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    window.eta.clear();
    window.bytes = 0;
    window.idle = Some(IdleRate::HardZero);
}

fn take_due_sample(shared: &SharedMulti, remaining: u64) -> Option<(Option<u64>, Option<u64>)> {
    let mut window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if window.start.elapsed() < PROGRESS_INTERVAL {
        return None;
    }
    let bytes = window.bytes;
    let elapsed = window.start.elapsed().as_secs_f64().max(0.001);
    let idle_for = window.last_byte.elapsed();
    window.start = Instant::now();
    window.bytes = 0;
    if bytes > 0 {
        window.idle = None;
        let raw = (bytes as f64 / elapsed) as u64;
        return Some(sample_live_speed(&mut window.eta, raw, remaining));
    }
    // Samples from this path are body polls. A closed body uses the
    // reconnect clock instead, so body_open stays true here.
    let decision = idle_rate(idle_for, true);
    if decision == IdleRate::Hold {
        if let Some(latched) = window.idle {
            return Some(idle_pair(latched));
        }
        return Some((None, None));
    }
    if decision == IdleRate::HardZero {
        window.eta.clear();
    }
    window.idle = Some(decision);
    Some(idle_pair(decision))
}

fn last_smoothed(shared: &SharedMulti) -> (Option<u64>, Option<u64>) {
    let window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(latched) = window.idle {
        return idle_pair(latched);
    }
    (window.eta.last_speed(), window.eta.last_eta())
}

struct SegmentTask {
    index: u32,
    job_url: String,
    pinned_url: String,
    host: String,
    control: Arc<std::sync::atomic::AtomicU8>,
    on_progress: TransferEventCallback,
    progress_epoch: Arc<AtomicU64>,
    handoff: Option<super::handoff::HandoffAuth>,
    limiter: Arc<super::bandwidth::GlobalBandwidthLimiter>,
    budget: Arc<ConnectionBudget>,
    writer: Arc<SegmentFileWriter>,
    shared: Arc<SharedMulti>,
    validators: ContentValidators,
}

async fn run_segment_workers(
    ctx: &mut TransferContext,
    writer: Arc<SegmentFileWriter>,
    map: SegmentMap,
) -> Result<(DownloadOutcome, SegmentMap), (DownloadError, SegmentMap)> {
    super::diag::announce(map.total_bytes, map.segment_count);
    let client = match download_client() {
        Ok(client) => client,
        Err(error) => return Err((error, map)),
    };

    let host = host_key_for_budget(&ctx.resolved_url);
    let shared = Arc::new(SharedMulti {
        map: Mutex::new(map.clone()),
        synced_written: Mutex::new(map.segments.iter().map(|segment| segment.written).collect()),
        active: AtomicU32::new(0),
        bodies: AtomicU32::new(0),
        reconnects: AtomicU32::new(ctx.job.reconnect_count),
        window: Mutex::new(fresh_speed_window(EtaSmoother::new())),
    });

    let diag_counters = super::diag::current_counters();
    let mut set = tokio::task::JoinSet::new();
    for segment in &map.segments {
        if segment.written >= segment.length() {
            continue;
        }
        let task = SegmentTask {
            index: segment.index,
            job_url: ctx.job.url.clone(),
            pinned_url: ctx.resolved_url.clone(),
            host: host.clone(),
            control: ctx.control.clone(),
            on_progress: ctx.on_progress.clone(),
            progress_epoch: ctx.progress_epoch.clone(),
            handoff: ctx.handoff_auth.clone(),
            limiter: ctx.limiter.clone(),
            budget: ctx.conn_budget.clone(),
            writer: writer.clone(),
            shared: shared.clone(),
            validators: ctx.job.validators.clone(),
        };
        let client = client.clone();
        let diag_counters = diag_counters.clone();
        set.spawn(async move {
            if let Some(counters) = diag_counters {
                super::diag::enter(counters, task.index, run_segment(client, task)).await
            } else {
                run_segment(client, task).await
            }
        });
    }

    if set.is_empty() {
        return Ok((DownloadOutcome::Completed, map));
    }

    let mut first_error = None;
    while let Some(result) = set.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                set.abort_all();
            }
            Err(join) if join.is_cancelled() => {}
            Err(join) => {
                if first_error.is_none() {
                    first_error = Some(download_error(
                        FailureCategory::Internal,
                        format!("Segment worker failed: {join}"),
                        false,
                    ));
                }
                set.abort_all();
            }
        }
    }

    if let Err(error) = sync_writer_or_clamp(&writer, &shared).await {
        if first_error.is_none() {
            first_error = Some(error);
        }
    }

    let map = lock_map(&shared.map).clone();
    ctx.job.reconnect_count = shared.reconnects.load(Ordering::Relaxed);
    ctx.job.segment_map = Some(map.clone());
    ctx.job.downloaded_bytes = map.written_sum();

    if let Some(outcome) = control_outcome(&ctx.control) {
        return Ok((outcome, map));
    }

    if map.segments.iter().all(|s| s.written >= s.length()) {
        return Ok((DownloadOutcome::Completed, map));
    }

    if let Some(error) = first_error {
        return Err((error, map));
    }

    Err((
        download_error(
            FailureCategory::Resume,
            "Multi-connection failed; use Restart.".into(),
            false,
        ),
        map,
    ))
}

async fn run_segment(client: reqwest::Client, task: SegmentTask) -> Result<(), DownloadError> {
    let permit = match task
        .budget
        .acquire_interruptible(&task.host, &task.control)
        .await
    {
        Ok(permit) => permit,
        Err(_) => return Ok(()),
    };

    task.active_add();
    emit_progress(&task, false);
    let result = run_segment_loop(&client, &task).await;
    task.active_sub();
    emit_progress(&task, false);
    drop(permit);
    result
}

impl SegmentTask {
    fn active_add(&self) {
        self.shared.active.fetch_add(1, Ordering::Relaxed);
    }

    fn active_sub(&self) {
        self.shared.active.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn run_segment_loop(
    client: &reqwest::Client,
    task: &SegmentTask,
) -> Result<(), DownloadError> {
    let mut short_reconnects = 0u32;

    loop {
        if control_outcome(&task.control).is_some() {
            return Ok(());
        }

        let (start, end, written) = {
            let map = lock_map(&task.shared.map);
            let segment = map.segments.get(task.index as usize).ok_or_else(|| {
                download_error(
                    FailureCategory::Internal,
                    "Segment index missing from map.".into(),
                    false,
                )
            })?;
            (segment.start, segment.end, segment.written)
        };

        if written >= end.saturating_sub(start).saturating_add(1) {
            mark_segment(&task.shared, task.index, |s| {
                s.state = SegmentState::Completed;
            });
            super::diag::note_state(super::diag::ConnState::Done);
            return Ok(());
        }

        {
            let mut map = lock_map(&task.shared.map);
            if let Some(segment) = map.segments.get_mut(task.index as usize) {
                if segment.state != SegmentState::Completed {
                    segment.state = SegmentState::Active;
                }
            }
        }

        let range_start = start.saturating_add(written);
        let fetch = fetch_range(FetchRequest {
            client,
            job_url: &task.job_url,
            url: &task.pinned_url,
            range: RangeSpec::Closed {
                start: range_start,
                end,
            },
            validators: &task.validators,
            handoff: task.handoff.as_ref(),
            follow_redirects: false,
            control: &task.control,
            header_timeout: STALL_TIMEOUT,
        })
        .await;

        let (response, range_status) = match fetch {
            Ok(outcome) => (outcome.response, outcome.status),
            Err(error) => match fail_or_reconnect(task, error, &mut short_reconnects).await {
                Ok(true) => continue,
                Ok(false) => return Ok(()),
                Err(error) => return Err(error),
            },
        };

        if control_outcome(&task.control).is_some() {
            return Ok(());
        }

        // A 206 is about to be written at this offset. Name a non-identity
        // coding before the range-size check, and before `stream_segment`.
        if matches!(range_status, RangeStatus::Partial { .. }) {
            if let Err(error) = reject_encoded_body(response.headers()) {
                if control_outcome(&task.control).is_some() {
                    return Ok(());
                }
                mark_segment(&task.shared, task.index, |segment| {
                    segment.state = SegmentState::Failed;
                });
                super::diag::note_state(super::diag::ConnState::Failed);
                return Err(error);
            }
        }

        if let Err(error) = classify_segment_status(
            &range_status,
            range_start,
            end,
            task.validators.expected_size,
        ) {
            if error.retryable && try_segment_reconnect(task, &error, &mut short_reconnects).await?
            {
                continue;
            }
            if control_outcome(&task.control).is_some() {
                return Ok(());
            }
            mark_segment(&task.shared, task.index, |s| {
                s.state = SegmentState::Failed;
            });
            super::diag::note_state(super::diag::ConnState::Failed);
            return Err(error);
        }

        // Honor a shorter 206. The next loop requests the remainder.
        let response_end = match range_status {
            RangeStatus::Partial { end: got, .. } => got,
            _ => end,
        };

        match stream_segment(response, task, range_start, response_end).await {
            Ok(true) => {
                let complete = {
                    let map = lock_map(&task.shared.map);
                    map.segments
                        .get(task.index as usize)
                        .is_some_and(|segment| segment.written >= segment.length())
                };
                if complete {
                    mark_segment(&task.shared, task.index, |s| {
                        s.state = SegmentState::Completed;
                    });
                    super::diag::note_state(super::diag::ConnState::Done);
                    emit_progress(task, false);
                    return Ok(());
                }
                short_reconnects = 0;
                continue;
            }
            Ok(false) => return Ok(()),
            Err(error) => {
                let wrote = {
                    let map = lock_map(&task.shared.map);
                    map.segments
                        .get(task.index as usize)
                        .is_some_and(|segment| segment.written > written)
                };
                if wrote {
                    short_reconnects = 0;
                }
                match fail_or_reconnect(task, error, &mut short_reconnects).await {
                    Ok(true) => continue,
                    Ok(false) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

async fn fail_or_reconnect(
    task: &SegmentTask,
    error: DownloadError,
    short_reconnects: &mut u32,
) -> Result<bool, DownloadError> {
    if control_outcome(&task.control).is_some() {
        return Ok(false);
    }
    if try_segment_reconnect(task, &error, short_reconnects).await? {
        return Ok(true);
    }
    if control_outcome(&task.control).is_some() {
        return Ok(false);
    }
    mark_segment(&task.shared, task.index, |s| {
        s.state = SegmentState::Failed;
    });
    super::diag::note_state(super::diag::ConnState::Failed);
    Err(error)
}

struct BodiesOpen<'a>(&'a AtomicU32);

impl Drop for BodiesOpen<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn stream_segment(
    response: reqwest::Response,
    task: &SegmentTask,
    offset: u64,
    end: u64,
) -> Result<bool, DownloadError> {
    task.shared.bodies.fetch_add(1, Ordering::Relaxed);
    let _open = BodiesOpen(&task.shared.bodies);
    let mut sink = PositionedSink::new(task.writer.clone(), offset, end);
    let mut last_progress = Instant::now();
    let mut written_at = offset;
    let result = stream_body(
        response,
        &mut sink,
        &task.control,
        task.limiter.as_ref(),
        |n| {
            written_at = written_at.saturating_add(n);
            record_window_bytes(&task.shared, n);
            {
                let mut map = lock_map(&task.shared.map);
                if let Some(segment) = map.segments.get_mut(task.index as usize) {
                    segment.written = written_at
                        .saturating_sub(segment.start)
                        .min(segment.length());
                    if segment.written >= segment.length() {
                        segment.state = SegmentState::Completed;
                    }
                }
            }
            if last_progress.elapsed() >= PROGRESS_INTERVAL {
                emit_progress(task, true);
                last_progress = Instant::now();
            }
        },
    )
    .await;

    match result {
        Ok(StreamEnd::Control(outcome)) => {
            if matches!(outcome, DownloadOutcome::Paused) {
                sync_writer_or_clamp(&task.writer, &task.shared).await?;
            }
            emit_progress(task, false);
            Ok(false)
        }
        Ok(StreamEnd::Exhausted { .. }) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Returns false when pause or cancel interrupts the backoff.
async fn publish_idle_zero_before_backoff(
    task: &SegmentTask,
    stalled: bool,
    backoff: Duration,
) -> bool {
    let bodies = task.shared.bodies.load(Ordering::Relaxed);
    let idle = task
        .shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last_byte
        .elapsed();

    // Every segment has been idle for the hard stall. A segment whose
    // siblings just wrote does not enter this branch: its stall contributes 0
    // by adding no bytes, and the sibling window stays intact.
    if stalled && idle >= STALL_TIMEOUT {
        publish_hard_zero(task);
        return sleep_interruptible(&task.control, backoff).await.is_none();
    }
    if bodies > 0 {
        return sleep_interruptible(&task.control, backoff).await.is_none();
    }
    if idle >= NO_PROGRESS_ZERO {
        publish_hard_zero(task);
        return sleep_interruptible(&task.control, backoff).await.is_none();
    }

    let until = NO_PROGRESS_ZERO.saturating_sub(idle);
    if until >= backoff {
        return sleep_interruptible(&task.control, backoff).await.is_none();
    }
    if sleep_interruptible(&task.control, until).await.is_some() {
        return false;
    }
    let still_closed = task.shared.bodies.load(Ordering::Relaxed) == 0
        && task
            .shared
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_byte
            .elapsed()
            >= NO_PROGRESS_ZERO;
    if still_closed {
        publish_hard_zero(task);
    }
    sleep_interruptible(&task.control, backoff.saturating_sub(until))
        .await
        .is_none()
}

fn publish_hard_zero(task: &SegmentTask) {
    latch_hard_zero(&task.shared);
    (task.on_progress)(TransferEvent::Tick(ProgressTick {
        speed: Some(0),
        eta_secs: Some(0),
        ..Default::default()
    }));
}

async fn try_segment_reconnect(
    task: &SegmentTask,
    error: &DownloadError,
    short_reconnects: &mut u32,
) -> Result<bool, DownloadError> {
    if *short_reconnects >= RECONNECT_MAX
        || !error.retryable
        || !matches!(
            error.category,
            FailureCategory::Network | FailureCategory::Http
        )
    {
        return Ok(false);
    }
    super::diag::note_state(super::diag::ConnState::Reconnecting);

    let next = *short_reconnects + 1;
    let stalled = is_stall_error(error);
    let backoff = reconnect_backoff(next);
    if !publish_idle_zero_before_backoff(task, stalled, backoff).await {
        return Ok(false);
    }

    *short_reconnects = next;
    let total = task.shared.reconnects.fetch_add(1, Ordering::Relaxed) + 1;
    // A latched zero must survive this byte update. A sibling that is still
    // moving republishes its own rate, because this segment did not latch.
    let latched = task
        .shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .idle
        .is_some();
    emit_progress_with_rate(task, false, !latched);
    (task.on_progress)(TransferEvent::Tick(reconnect_progress_tick(total)));
    Ok(true)
}

fn reconnect_progress_tick(reconnect_count: u32) -> ProgressTick {
    ProgressTick {
        reconnect_count: Some(reconnect_count),
        state_hint: Some(ProgressHint::Starting),
        ..Default::default()
    }
}

fn mark_segment(shared: &SharedMulti, index: u32, f: impl FnOnce(&mut super::segment::Segment)) {
    let mut map = lock_map(&shared.map);
    if let Some(segment) = map.segments.get_mut(index as usize) {
        f(segment);
    }
}

fn emit_progress(task: &SegmentTask, sample_window: bool) {
    emit_progress_with_rate(task, sample_window, true);
}

fn emit_progress_with_rate(task: &SegmentTask, sample_window: bool, publish_rate: bool) {
    // Load the commit generation before the byte counter. A stale sum then
    // carries the old epoch, and suppress drops it instead of rewinding.
    let observed_epoch = task.progress_epoch.load(Ordering::Acquire);
    let (downloaded, total, written) = {
        let map = lock_map(&task.shared.map);
        let downloaded = map.written_sum();
        let total = map.total_bytes;
        let written = map.segments.iter().map(|segment| segment.written).collect();
        (downloaded, total, written)
    };
    let remaining = total.saturating_sub(downloaded);
    let (speed, eta) = if !publish_rate {
        (None, None)
    } else if sample_window {
        take_due_sample(&task.shared, remaining).unwrap_or_else(|| last_smoothed(&task.shared))
    } else {
        last_smoothed(&task.shared)
    };
    (task.on_progress)(TransferEvent::Tick(ProgressTick {
        downloaded_bytes: Some(downloaded),
        total_bytes: Some(total),
        speed,
        eta_secs: eta,
        progress: Some(progress_percent(downloaded, total)),
        state_hint: Some(ProgressHint::Downloading),
        segment_written: Some(written),
        active_connections: Some(task.shared.active.load(Ordering::Relaxed)),
        observed_epoch,
        epoch_sampled: true,
        ..Default::default()
    }));
}

async fn finalize_completed(
    ctx: &mut TransferContext,
    writer: Arc<SegmentFileWriter>,
    map: &SegmentMap,
) -> Result<DownloadOutcome, DownloadError> {
    let writer_flush = writer.clone();
    tokio::task::spawn_blocking(move || writer_flush.flush_sync_data())
        .await
        .map_err(|error| {
            download_error(
                FailureCategory::Disk,
                format!("Could not flush download file: {error}"),
                false,
            )
        })?
        .map_err(|error| {
            download_error(
                FailureCategory::Disk,
                format!("Could not flush download file: {error}"),
                false,
            )
        })?;
    super::diag::note_synced();
    drop(writer);

    if let Err(error) =
        verify_sha256_if_expected(&ctx.job.temp_path, ctx.job.expected_sha256.as_deref()).await
    {
        persist_map_exit(ctx, map, 0).await?;
        return Err(error);
    }

    let Some(final_path) = move_to_final_path_unless_discarded(
        ctx.committer.as_ref(),
        &ctx.job.id,
        &ctx.job.temp_path,
        &ctx.job.target_path,
        ctx.job.replace_existing,
    )
    .await?
    else {
        return Ok(DownloadOutcome::Canceled);
    };

    let downloaded = map.written_sum().max(map.total_bytes);
    ctx.job.downloaded_bytes = downloaded;
    let temp_path = ctx.job.temp_path.clone();
    ctx.committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                downloaded_bytes: Some(downloaded),
                total_bytes: Some(map.total_bytes.max(downloaded)),
                progress: Some(100.0),
                filename: final_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string()),
                target_path: Some(final_path.clone()),
                temp_path: Some(temp_path),
                resume_supported: Some(true),
                ..Default::default()
            },
        )
        .await
        .map_err(|message| download_error(FailureCategory::Internal, message, false))?;
    if ctx.committer.output_discarded(&ctx.job.id).await {
        remove_and_forget_produced(ctx.committer.as_ref(), &ctx.job.id, &final_path).await;
        return Ok(DownloadOutcome::Canceled);
    }
    Ok(DownloadOutcome::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::bandwidth::GlobalBandwidthLimiter;
    use crate::download::engine::EngineRuntimeConfig;
    use crate::download::fetch::RANGE_IGNORED_MESSAGE;
    use crate::download::filesystem::{looks_like_preallocate_hole, reconcile_partial_progress};
    use crate::download::handoff::{HandoffAuth, HandoffAuthHeader};
    use crate::download::job::Job;
    use crate::download::progress::{
        apply_commit_identity, stamp_unsampled_epoch, suppress_stale_sample, IdentityCommit,
        MemoryIdentity, NoopIdentity, ProgressHint, TestProgress,
    };
    use crate::download::segment::{Segment, MIN_SEGMENT_SIZE};
    use crate::download::transfer::run_transfer;
    use crate::download::verify::{sha256_hex, SHA256_EMPTY};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_job() -> Job {
        Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            PathBuf::from("C:\\dl\\file.bin"),
            PathBuf::from("C:\\dl\\file.bin.part"),
        )
    }

    #[test]
    fn sync_floor_ignores_bytes_that_land_after_the_sample() {
        let previous = vec![5, 5];
        let sampled_before = vec![10, 5];
        let raced_after_flush = vec![10, 40];
        let confirmed = floor_after_flush(&previous, &sampled_before, true);
        assert_eq!(confirmed, sampled_before);
        assert_ne!(confirmed, raced_after_flush);
        assert_eq!(
            floor_after_flush(&previous, &sampled_before, false),
            previous
        );
    }

    #[test]
    fn clamp_written_drops_bytes_sync_did_not_confirm() {
        let mut map = SegmentMap {
            total_bytes: 100,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 99,
                written: 40,
                state: SegmentState::Completed,
            }],
            preallocated: true,
        };
        clamp_written_to_synced(&mut map, &[10]);
        assert_eq!(map.segments[0].written, 10);
        assert_eq!(map.segments[0].state, SegmentState::Active);
        assert_eq!(map.written_sum(), 10);
    }

    #[test]
    fn closed_body_clock_zeroes_and_bookkeeping_tick_does_not() {
        // The Starting tick carries no rate, so it cannot zero a sibling that
        // is still moving. The zero comes from the job clock, not this merge.
        let live = ProgressTick {
            speed: Some(1_140_000),
            eta_secs: Some(40),
            ..Default::default()
        };
        let merged = live.clone().merge(reconnect_progress_tick(3));
        assert_eq!(merged.speed, Some(1_140_000));
        assert_eq!(merged.eta_secs, Some(40));
        assert_eq!(merged.reconnect_count, Some(3));
        assert_eq!(merged.state_hint, Some(ProgressHint::Starting));

        assert_eq!(
            idle_rate(NO_PROGRESS_ZERO, false),
            IdleRate::HardZero,
            "NO_PROGRESS_ZERO on a closed body is speed 0 and ETA 0"
        );
        let just_under = NO_PROGRESS_ZERO
            .checked_sub(Duration::from_nanos(1))
            .unwrap();
        assert_eq!(idle_rate(just_under, false), IdleRate::Hold);
        let zero = idle_pair(IdleRate::HardZero);
        let replaced = live.merge(ProgressTick {
            speed: zero.0,
            eta_secs: zero.1,
            ..Default::default()
        });
        assert_eq!(replaced.speed, Some(0));
        assert_eq!(replaced.eta_secs, Some(0));
    }

    #[test]
    fn empty_due_window_leaves_speed_unset() {
        let mut eta = EtaSmoother::new();
        assert_eq!(eta.observe(80_000, 1_000_000).0, 80_000);
        let shared = SharedMulti {
            map: Mutex::new(SegmentMap {
                total_bytes: 1_000_000,
                segment_count: 0,
                segments: Vec::new(),
                preallocated: false,
            }),
            synced_written: Mutex::new(Vec::new()),
            active: AtomicU32::new(0),
            bodies: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            window: Mutex::new(SpeedWindow {
                start: Instant::now() - Duration::from_millis(500),
                bytes: 0,
                eta,
                last_byte: Instant::now(),
                idle: None,
            }),
        };
        let (speed, eta_secs) = take_due_sample(&shared, 20_000_000).expect("window due");
        assert_eq!(speed, None);
        assert_eq!(eta_secs, None);
        let window = shared
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(window.eta.last_speed(), Some(80_000));
        assert_eq!(window.eta.last_eta(), Some(12));
    }

    #[test]
    fn soft_stall_publishes_zero_speed_and_unset_eta_without_reconnecting() {
        use crate::download::fetch::SOFT_STALL;

        let mut eta = EtaSmoother::new();
        assert_eq!(eta.observe(80_000, 1_000_000).0, 80_000);
        let shared = SharedMulti {
            map: Mutex::new(SegmentMap {
                total_bytes: 1_000_000,
                segment_count: 0,
                segments: Vec::new(),
                preallocated: false,
            }),
            synced_written: Mutex::new(Vec::new()),
            active: AtomicU32::new(1),
            bodies: AtomicU32::new(1),
            reconnects: AtomicU32::new(0),
            window: Mutex::new(SpeedWindow {
                start: Instant::now() - Duration::from_millis(500),
                bytes: 0,
                eta,
                last_byte: Instant::now() - SOFT_STALL,
                idle: None,
            }),
        };
        let (speed, eta_secs) = take_due_sample(&shared, 20_000_000).expect("window due");
        assert_eq!(
            speed,
            Some(0),
            "SOFT_STALL in take_due_sample publishes speed 0"
        );
        assert_eq!(
            eta_secs,
            Some(0),
            "SOFT_STALL writes ETA 0 so the row shows —; it does not reconnect"
        );
        // The body loop reconnects only at STALL_TIMEOUT. This sample does not,
        // and it keeps the EMA so the next real window blends.
        assert_eq!(last_smoothed(&shared), (Some(0), Some(0)));
        {
            let window = shared
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(window.eta.last_speed(), Some(80_000));
        }
        record_window_bytes(&shared, 0);
        assert_eq!(
            last_smoothed(&shared),
            (Some(0), Some(0)),
            "record_window_bytes(0) must not clear the SOFT_STALL latch"
        );

        {
            let mut window = shared
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            window.last_byte = Instant::now() - (SOFT_STALL - Duration::from_millis(1));
            window.start = Instant::now() - Duration::from_millis(500);
            window.bytes = 0;
            window.idle = None;
            window.eta = EtaSmoother::new();
            assert_eq!(window.eta.observe(80_000, 1_000_000).0, 80_000);
        }
        let (speed, eta_secs) = take_due_sample(&shared, 20_000_000).expect("window due");
        assert_eq!(speed, None, "just under SOFT_STALL holds the previous rate");
        assert_eq!(eta_secs, None);

        {
            let mut window = shared
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            window.last_byte = Instant::now() - STALL_TIMEOUT;
            window.start = Instant::now() - Duration::from_millis(500);
            window.bytes = 0;
            window.idle = None;
        }
        let (speed, eta_secs) = take_due_sample(&shared, 20_000_000).expect("window due");
        assert_eq!(speed, Some(0));
        assert_eq!(
            eta_secs,
            Some(0),
            "STALL_TIMEOUT still publishes ETA 0 from take_due_sample"
        );
        let window = shared
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            window.eta.last_speed(),
            None,
            "STALL_TIMEOUT clears the EMA; SOFT_STALL above kept 80_000"
        );
    }

    #[tokio::test]
    async fn stall_reconnect_publishes_zero_before_backoff_and_keeps_it() {
        use crate::download::fetch::{stall_error, CONTROL_CONTINUE};

        async fn drive(stalled: bool) -> Vec<TransferEvent> {
            let dir = std::env::temp_dir().join(format!(
                "rusticdl-multi-stall-{}-{}",
                std::process::id(),
                stalled as u8
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("f.part");
            std::fs::write(&path, b"abcdefgh").unwrap();
            let events = Arc::new(Mutex::new(Vec::new()));
            let events_cb = events.clone();
            let control = Arc::new(AtomicU8::new(CONTROL_CONTINUE));
            let on_progress: TransferEventCallback = Arc::new(move |event| {
                events_cb
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event);
            });
            let mut eta = EtaSmoother::new();
            assert_eq!(eta.observe(80_000, 1_000_000).0, 80_000);
            let task = SegmentTask {
                index: 0,
                job_url: "http://127.0.0.1/file.bin".into(),
                pinned_url: "http://127.0.0.1/file.bin".into(),
                host: "127.0.0.1".into(),
                control,
                on_progress,
                progress_epoch: Arc::new(AtomicU64::new(0)),
                handoff: None,
                limiter: GlobalBandwidthLimiter::new(None),
                budget: ConnectionBudget::new(8, 4),
                writer: Arc::new(SegmentFileWriter::open(&path).unwrap()),
                shared: Arc::new(SharedMulti {
                    map: Mutex::new(SegmentMap {
                        total_bytes: 1_000_000,
                        segment_count: 0,
                        segments: Vec::new(),
                        preallocated: false,
                    }),
                    synced_written: Mutex::new(Vec::new()),
                    active: AtomicU32::new(0),
                    bodies: AtomicU32::new(0),
                    reconnects: AtomicU32::new(0),
                    window: Mutex::new(SpeedWindow {
                        start: Instant::now(),
                        bytes: 0,
                        eta,
                        last_byte: Instant::now(),
                        idle: None,
                    }),
                }),
                validators: ContentValidators::default(),
            };
            let error = if stalled {
                stall_error(Duration::from_secs(30))
            } else {
                download_error(
                    FailureCategory::Network,
                    "Download incomplete (8 of 100 bytes).".into(),
                    true,
                )
            };
            {
                let mut window = task
                    .shared
                    .window
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // The body is already closed. Age the job clock to the
                // threshold this error represents: hard stall, or one
                // progress interval with no byte.
                window.last_byte = Instant::now()
                    - if stalled {
                        STALL_TIMEOUT
                    } else {
                        NO_PROGRESS_ZERO
                    };
            }
            let mut shorts = 0u32;
            let _ = try_segment_reconnect(&task, &error, &mut shorts)
                .await
                .unwrap();
            if stalled {
                // Not-due idle poll. Speed stays Some(0) only while the job-wide
                // hard latch is set. None or the old EMA both fail below.
                {
                    let mut window = task
                        .shared
                        .window
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    window.start = Instant::now();
                    window.bytes = 0;
                }
                emit_progress(&task, true);
            }
            let held = events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let _ = std::fs::remove_dir_all(&dir);
            held
        }

        // Do not pause during the backoff. Pausing returns inside
        // sleep_interruptible before any post-sleep tick is recorded, and
        // `all()` on an empty list would pass a speed-0 mutation.
        let closed = drive(false).await;
        let closed_ticks: Vec<_> = closed
            .iter()
            .filter_map(|event| match event {
                TransferEvent::Tick(tick) => Some(tick),
                TransferEvent::Toast(_) => None,
            })
            .collect();
        assert!(
            !closed_ticks.is_empty(),
            "short close must publish at least one tick after backoff, got {closed:?}"
        );
        assert!(
            closed_ticks
                .iter()
                .any(|tick| tick.speed == Some(0) && tick.eta_secs == Some(0)),
            "NO_PROGRESS_ZERO on a closed body publishes speed 0 and ETA 0, got {closed_ticks:?}"
        );

        let stalled = drive(true).await;
        let stalled_ticks: Vec<_> = stalled
            .iter()
            .filter_map(|event| match event {
                TransferEvent::Tick(tick) => Some(tick),
                TransferEvent::Toast(_) => None,
            })
            .collect();
        assert_eq!(
            stalled_ticks.len(),
            4,
            "stall zero, post-backoff byte tick, Starting tick, idle poll: {stalled_ticks:?}"
        );
        // Confirmed stall, before backoff. Explicit zero.
        assert_eq!(stalled_ticks[0].speed, Some(0));
        assert_eq!(stalled_ticks[0].eta_secs, Some(0));
        assert!(
            stalled_ticks[0].downloaded_bytes.is_none(),
            "the stall zero is rate-only, got {:?}",
            stalled_ticks[0]
        );
        // Post-backoff byte update. publish_rate is false for a stall, so
        // speed and ETA stay unset. None is required here: this tick must
        // not attach a rate at all.
        assert_eq!(stalled_ticks[1].speed, None);
        assert_eq!(stalled_ticks[1].eta_secs, None);
        assert_eq!(stalled_ticks[1].downloaded_bytes, Some(0));
        // Reconnect bookkeeping. No rate fields.
        assert_eq!(stalled_ticks[2].speed, None);
        assert_eq!(stalled_ticks[2].eta_secs, None);
        assert_eq!(stalled_ticks[2].reconnect_count, Some(1));
        assert_eq!(stalled_ticks[2].state_hint, Some(ProgressHint::Starting));
        // Idle poll after the zero. Some(0), not None and not 80_000.
        assert_eq!(stalled_ticks[3].speed, Some(0));
        assert_eq!(stalled_ticks[3].eta_secs, Some(0));
    }

    fn four_segment_plateau() -> (SegmentMap, u64) {
        let seg = MIN_SEGMENT_SIZE;
        let written = [64 * 1024, 768 * 1024, 768 * 1024, 768 * 1024];
        let plateau = written.iter().sum();
        let segments = written
            .into_iter()
            .enumerate()
            .map(|(index, n)| Segment {
                index: index as u32,
                start: seg * index as u64,
                end: seg * (index as u64 + 1) - 1,
                written: n,
                state: SegmentState::Active,
            })
            .collect();
        (
            SegmentMap {
                total_bytes: seg * 4,
                segment_count: 4,
                segments,
                preallocated: true,
            },
            plateau,
        )
    }

    fn segment_task(
        index: u32,
        shared: Arc<SharedMulti>,
        on_progress: TransferEventCallback,
        epoch: Arc<AtomicU64>,
        writer: Arc<SegmentFileWriter>,
        control: Arc<AtomicU8>,
    ) -> SegmentTask {
        SegmentTask {
            index,
            job_url: "http://127.0.0.1/file.bin".into(),
            pinned_url: "http://127.0.0.1/file.bin".into(),
            host: "127.0.0.1".into(),
            control,
            on_progress,
            progress_epoch: epoch,
            handoff: None,
            limiter: GlobalBandwidthLimiter::new(None),
            budget: ConnectionBudget::new(8, 4),
            writer,
            shared,
            validators: ContentValidators::default(),
        }
    }

    #[tokio::test]
    async fn one_segment_stall_does_not_clear_sibling_window_bytes() {
        use crate::download::fetch::{stall_error, CONTROL_CONTINUE};

        const OLD_RATE: u64 = 887_294;
        const SIBLING_BYTES: u64 = 100_000;
        let (map, plateau) = four_segment_plateau();
        assert_eq!(plateau, 2_424_832);

        let dir =
            std::env::temp_dir().join(format!("rusticdl-stagger-stall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.part");
        std::fs::write(&path, b"abcdefgh").unwrap();
        let writer = Arc::new(SegmentFileWriter::open(&path).unwrap());
        let control = Arc::new(AtomicU8::new(CONTROL_CONTINUE));
        let epoch = Arc::new(AtomicU64::new(3));

        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = events.clone();
        let on_progress: TransferEventCallback = Arc::new(move |event| {
            events_cb
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        });

        let mut eta = EtaSmoother::new();
        assert_eq!(eta.observe(OLD_RATE, map.total_bytes).0, OLD_RATE);
        let shared = Arc::new(SharedMulti {
            map: Mutex::new(map),
            synced_written: Mutex::new(vec![64 * 1024, 768 * 1024, 768 * 1024, 768 * 1024]),
            active: AtomicU32::new(4),
            bodies: AtomicU32::new(3),
            reconnects: AtomicU32::new(0),
            window: Mutex::new(SpeedWindow {
                start: Instant::now(),
                bytes: 0,
                eta,
                last_byte: Instant::now(),
                idle: None,
            }),
        });
        record_window_bytes(&shared, SIBLING_BYTES);
        let tasks: Vec<_> = (0..4)
            .map(|index| {
                segment_task(
                    index,
                    shared.clone(),
                    on_progress.clone(),
                    epoch.clone(),
                    writer.clone(),
                    control.clone(),
                )
            })
            .collect();
        let error = stall_error(Duration::from_secs(30));
        let mut shorts = 0u32;
        try_segment_reconnect(&tasks[0], &error, &mut shorts)
            .await
            .unwrap();

        let bytes_after = shared
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bytes;
        assert_eq!(
            bytes_after, SIBLING_BYTES,
            "one stalled segment must not clear sibling window bytes via latch_hard_zero"
        );
        let held = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert!(
            held.iter().all(|event| match event {
                TransferEvent::Tick(tick) => tick.speed != Some(0),
                TransferEvent::Toast(_) => true,
            }),
            "one stalled segment must not publish job speed 0, got {held:?}"
        );
        assert_eq!(last_smoothed(&shared).0, Some(OLD_RATE));

        // Not-due sibling poll. An empty read must not publish 0 either.
        {
            let mut window = shared
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            window.start = Instant::now();
        }
        record_window_bytes(&shared, 0);
        emit_progress(&tasks[1], true);
        let polled = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .rev()
            .find_map(|event| match event {
                TransferEvent::Tick(tick) => Some(tick.speed),
                TransferEvent::Toast(_) => None,
            })
            .expect("sibling poll");
        assert_eq!(
            polled,
            Some(OLD_RATE),
            "sibling poll keeps the pre-stall rate while its body is open"
        );
        assert_eq!(
            shared
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .bytes,
            SIBLING_BYTES
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn emit_progress_keeps_the_epoch_sampled_before_the_byte_counter() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-epoch-sample-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.part");
        std::fs::write(&path, b"abcdefgh").unwrap();
        let (map, plateau) = four_segment_plateau();
        let epoch = Arc::new(AtomicU64::new(4));
        let seen = Arc::new(Mutex::new(None));
        let epoch_cb = epoch.clone();
        let seen_cb = seen.clone();
        let on_progress: TransferEventCallback = Arc::new(move |event| {
            // A commit bumps the epoch after the byte read and before the
            // worker stamps the tick.
            epoch_cb.fetch_add(1, Ordering::Release);
            let TransferEvent::Tick(mut tick) = event else {
                return;
            };
            stamp_unsampled_epoch(&mut tick, &epoch_cb);
            *seen_cb
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tick);
        });
        let task = segment_task(
            1,
            Arc::new(SharedMulti {
                map: Mutex::new(map),
                synced_written: Mutex::new(vec![64 * 1024, 768 * 1024, 768 * 1024, 768 * 1024]),
                active: AtomicU32::new(1),
                bodies: AtomicU32::new(0),
                reconnects: AtomicU32::new(0),
                window: Mutex::new(SpeedWindow {
                    start: Instant::now(),
                    bytes: 0,
                    eta: EtaSmoother::new(),
                    last_byte: Instant::now(),
                    idle: None,
                }),
            }),
            on_progress,
            epoch.clone(),
            Arc::new(SegmentFileWriter::open(&path).unwrap()),
            Arc::new(AtomicU8::new(0)),
        );
        emit_progress(&task, false);
        let tick = seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .expect("tick");
        assert!(tick.epoch_sampled);
        assert_eq!(tick.downloaded_bytes, Some(plateau));
        assert_eq!(tick.observed_epoch, 4);
        let suppressed = suppress_stale_sample(tick, epoch.load(Ordering::Acquire));
        assert_eq!(suppressed.downloaded_bytes, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_ctx(
        job: Job,
        on_progress: TransferEventCallback,
        handoff: Option<HandoffAuth>,
        max_segments: u32,
    ) -> TransferContext {
        test_ctx_commit(
            job,
            on_progress,
            handoff,
            max_segments,
            Arc::new(NoopIdentity),
        )
    }

    fn test_ctx_commit(
        job: Job,
        on_progress: TransferEventCallback,
        handoff: Option<HandoffAuth>,
        max_segments: u32,
        committer: Arc<dyn crate::download::progress::IdentityCommit>,
    ) -> TransferContext {
        TransferContext::from_runtime(
            job,
            Arc::new(AtomicU8::new(0)),
            on_progress,
            handoff,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            committer,
            &EngineRuntimeConfig {
                multi_min_bytes: 1,
                multi_max_segments: max_segments,
                ..Default::default()
            },
        )
    }

    fn two_seg_map(written0: u64, written1: u64) -> SegmentMap {
        let total = 2 * MIN_SEGMENT_SIZE;
        SegmentMap {
            total_bytes: total,
            segment_count: 2,
            segments: vec![
                Segment {
                    index: 0,
                    start: 0,
                    end: MIN_SEGMENT_SIZE - 1,
                    written: written0,
                    state: SegmentState::Active,
                },
                Segment {
                    index: 1,
                    start: MIN_SEGMENT_SIZE,
                    end: total - 1,
                    written: written1,
                    state: SegmentState::Pending,
                },
            ],
            preallocated: true,
        }
    }

    #[test]
    fn prepare_reuses_consistent_map_and_preserves_written() {
        let mut job = sample_job();
        let map = two_seg_map(100, 50);
        let bounds = (
            map.segments[0].start,
            map.segments[0].end,
            map.segments[1].start,
            map.segments[1].end,
        );
        job.segment_map = Some(map);
        job.transfer_format_version = 1;
        job.total_bytes = 2 * MIN_SEGMENT_SIZE;
        job.validators.expected_size = Some(2 * MIN_SEGMENT_SIZE);

        let prepared = prepare_segment_map(&job, 2 * MIN_SEGMENT_SIZE, 8).unwrap();
        let PreparedMap::Reuse(reused) = prepared else {
            panic!("expected reuse");
        };
        assert_eq!(reused.segments[0].written, 100);
        assert_eq!(reused.segments[1].written, 50);
        assert_eq!(
            (
                reused.segments[0].start,
                reused.segments[0].end,
                reused.segments[1].start,
                reused.segments[1].end
            ),
            bounds
        );
    }

    #[test]
    fn prepare_failed_resume_preserves_bounds_like_fresh_start() {
        let mut failed = sample_job();
        let map = two_seg_map(4096, 0);
        failed.segment_map = Some(map.clone());
        failed.transfer_format_version = 1;
        failed.total_bytes = map.total_bytes;
        failed.validators.expected_size = Some(map.total_bytes);

        let prepared = prepare_segment_map(&failed, map.total_bytes, 2).unwrap();
        match prepared {
            PreparedMap::Reuse(reused) => {
                assert_eq!(reused.segments[0].start, map.segments[0].start);
                assert_eq!(reused.segments[0].end, map.segments[0].end);
                assert_eq!(reused.segments[0].written, 4096);
                assert_eq!(reused.segments[1].written, 0);
            }
            PreparedMap::Fresh(_) => panic!("must not re-partition after Failed"),
        }
    }

    #[test]
    fn prepare_fresh_when_no_map() {
        let mut job = sample_job();
        job.total_bytes = 2 * MIN_SEGMENT_SIZE;
        let prepared = prepare_segment_map(&job, 2 * MIN_SEGMENT_SIZE, 2).unwrap();
        let PreparedMap::Fresh(map) = prepared else {
            panic!("expected fresh");
        };
        assert_eq!(map.segment_count, 2);
        assert!(all_written_zero(&map));
        assert!(!map.preallocated);
    }

    #[test]
    fn prepare_inconsistent_or_v1_missing_is_resume() {
        let mut job = sample_job();
        job.transfer_format_version = 1;
        let err = prepare_segment_map(&job, 1000, 2).unwrap_err();
        assert_eq!(err.category, FailureCategory::Resume);

        job.segment_map = Some(two_seg_map(0, 0));
        job.validators.expected_size = Some(99);
        let err = prepare_segment_map(&job, 2 * MIN_SEGMENT_SIZE, 2).unwrap_err();
        assert_eq!(err.category, FailureCategory::Resume);
    }

    #[test]
    fn convert_only_when_all_written_zero() {
        assert!(all_written_zero(&two_seg_map(0, 0)));
        assert!(may_convert_multi_to_single(&two_seg_map(0, 0)));
        assert!(!all_written_zero(&two_seg_map(1, 0)));
        assert!(!may_convert_multi_to_single(&two_seg_map(1, 0)));
        assert!(!may_convert_multi_to_single(&two_seg_map(
            MIN_SEGMENT_SIZE,
            0
        )));
    }

    #[test]
    fn resume_oracle_legacy_and_map_errors() {
        let mut job = sample_job();
        job.downloaded_bytes = 10;
        assert_eq!(resume_oracle(&job), ResumeOracle::LegacySingle);
        assert_eq!(
            resume_oracle(&job).fallback_reason(),
            Some(FALLBACK_LEGACY_PARTIAL)
        );

        job.downloaded_bytes = 0;
        job.transfer_format_version = 1;
        assert_eq!(resume_oracle(&job), ResumeOracle::RestartRequired);
        assert!(resume_oracle(&job).is_resume_error());

        job.segment_map = Some(SegmentMap {
            total_bytes: 100,
            segment_count: 2,
            segments: vec![],
            preallocated: false,
        });
        assert_eq!(resume_oracle(&job), ResumeOracle::RestartRequired);
    }

    #[test]
    fn legacy_partial_blocks_multi() {
        let mut job = sample_job();
        job.downloaded_bytes = 10;
        job.transfer_format_version = 0;
        assert!(matches!(resume_oracle(&job), ResumeOracle::LegacySingle));
        job.downloaded_bytes = 0;
        assert!(matches!(resume_oracle(&job), ResumeOracle::FreshSingle));
        job.segment_map = Some(two_seg_map(10, 0));
        job.downloaded_bytes = 10;
        job.transfer_format_version = 1;
        assert!(matches!(resume_oracle(&job), ResumeOracle::Multi { .. }));
    }

    #[tokio::test]
    async fn map_present_progress_ignores_metadata_len() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("file.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        std::fs::write(&temp, vec![0u8; 10_000]).unwrap();

        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            target,
            temp,
        );
        job.transfer_format_version = 1;
        job.total_bytes = 10_000;
        job.downloaded_bytes = 9_999;
        job.segment_map = Some(SegmentMap {
            total_bytes: 10_000,
            segment_count: 2,
            segments: vec![
                Segment {
                    index: 0,
                    start: 0,
                    end: 4_999,
                    written: 100,
                    state: SegmentState::Active,
                },
                Segment {
                    index: 1,
                    start: 5_000,
                    end: 9_999,
                    written: 50,
                    state: SegmentState::Pending,
                },
            ],
            preallocated: true,
        });

        let result = reconcile_partial_progress(&mut job).await;
        assert!(result.used_map_sum);
        assert!(!result.used_metadata_len);
        assert_eq!(job.downloaded_bytes, 150);

        let prepared = prepare_segment_map(&job, 10_000, 8).unwrap();
        match prepared {
            PreparedMap::Reuse(map) => assert_eq!(map.written_sum(), 150),
            PreparedMap::Fresh(_) => panic!("must reuse"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mock_multi_range_assembles_file() {
        let body: Vec<u8> = (0..2 * MIN_SEGMENT_SIZE as usize)
            .map(|i| (i % 251) as u8)
            .collect();
        let (base, seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target.clone(), temp);

        let progress = TestProgress::new();
        let ctx = TransferContext::from_runtime(
            job,
            Arc::new(AtomicU8::new(0)),
            progress.callback(),
            None,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(8, 4),
            progress.identity.clone(),
            &EngineRuntimeConfig {
                multi_min_bytes: 1,
                multi_max_segments: 2,
                ..Default::default()
            },
        );

        let outcome = run_transfer(ctx).await.expect("multi transfer");
        assert!(matches!(outcome, DownloadOutcome::Completed));

        let data = std::fs::read(&target).expect("final");
        assert_eq!(data, body);

        let seen = seen.lock().unwrap();
        let ranges: Vec<_> = seen
            .iter()
            .filter(|r| r.starts_with("GET ") && r.to_ascii_lowercase().contains("range: bytes="))
            .cloned()
            .collect();
        assert!(
            ranges.len() >= 2,
            "expected per-segment Range GETs, got {seen:?}"
        );

        let snaps = progress.snapshots();
        assert!(snaps
            .iter()
            .any(|job| job.transfer_mode == Some(TransferMode::Multi)));
        assert!(snaps
            .iter()
            .any(|job| job.transfer_format_version == 1 && job.segment_map.is_some()));
        let published = progress.events();
        let mid_downloading = published.iter().filter_map(|event| match event {
            TransferEvent::Tick(tick)
                if tick.state_hint == Some(ProgressHint::Downloading)
                    && tick.progress.is_some_and(|pct| pct < 100.0) =>
            {
                Some(tick)
            }
            _ => None,
        });
        for tick in mid_downloading {
            if let Some(bytes) = tick.downloaded_bytes {
                assert!(
                    bytes < body.len() as u64,
                    "pre-complete tick must not use file len ({bytes} >= {})",
                    body.len()
                );
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resume_reuses_map_and_skips_completed_segment() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| (i % 199) as u8).collect();
        let (base, seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-rs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));

        let mut part = vec![0u8; total];
        part[..MIN_SEGMENT_SIZE as usize].copy_from_slice(&body[..MIN_SEGMENT_SIZE as usize]);
        std::fs::write(&temp, &part).unwrap();

        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp);
        job.total_bytes = total as u64;
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.validators.expected_size = Some(total as u64);
        job.segment_map = Some(two_seg_map(MIN_SEGMENT_SIZE, 0));
        job.downloaded_bytes = MIN_SEGMENT_SIZE;

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 2);

        let outcome = run_transfer(ctx).await.expect("resume multi");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);

        let seen = seen.lock().unwrap();
        let body_ranges: Vec<_> = seen
            .iter()
            .filter(|r| {
                let l = r.to_ascii_lowercase();
                l.starts_with("get ")
                    && l.contains("range: bytes=")
                    && !l.contains("range: bytes=0-0")
            })
            .cloned()
            .collect();
        for req in &body_ranges {
            let lower = req.to_ascii_lowercase();
            assert!(
                !lower.contains(&format!("range: bytes=0-{}", MIN_SEGMENT_SIZE - 1)),
                "completed segment was re-fetched: {req}"
            );
        }
        assert!(
            body_ranges.iter().any(|r| r
                .to_ascii_lowercase()
                .contains(&format!("range: bytes={}-", MIN_SEGMENT_SIZE))),
            "expected remaining segment Range, got {body_ranges:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn handoff_cookie_applied_to_segment_gets() {
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 17) as u8).collect();
        let (base, seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-ho-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/auth.bin");
        let job = Job::new(url, "out.bin".into(), target.clone(), temp);

        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "sid=abc123".into(),
            }],
            ..Default::default()
        };
        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, Some(auth), 1);

        let outcome = run_transfer(ctx).await.expect("handoff multi");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);

        let seen = seen.lock().unwrap();
        let gets: Vec<_> = seen
            .iter()
            .filter(|r| {
                r.starts_with("GET ") && !r.to_ascii_lowercase().contains("range: bytes=0-0")
            })
            .cloned()
            .collect();
        assert!(!gets.is_empty(), "expected segment GET, got {seen:?}");
        for req in &gets {
            assert!(
                req.to_ascii_lowercase().contains("cookie: sid=abc123"),
                "segment GET missing handoff cookie: {req}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preallocate_hole_is_not_legacy_partial() {
        assert!(looks_like_preallocate_hole(0, 10_000, 10_000));
        assert!(!looks_like_preallocate_hole(100, 10_000, 10_000));
        assert!(!looks_like_preallocate_hole(0, 50, 10_000));
        assert!(looks_like_preallocate_hole(0, 10_000, 0));
        assert!(!looks_like_preallocate_hole(0, 0, 0));
    }

    #[tokio::test]
    async fn unknown_total_hole_is_deleted_not_completed_as_zeros() {
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 89) as u8).collect();
        let (base, _seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-hole-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        std::fs::write(&temp, vec![0u8; body.len()]).unwrap();

        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());
        job.total_bytes = 0;
        job.downloaded_bytes = 0;
        job.transfer_format_version = 0;

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 1);

        let outcome = run_transfer(ctx)
            .await
            .expect("hole must not complete as zeros");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        let data = std::fs::read(&target).expect("final");
        assert_eq!(data, body, "must re-download after deleting the hole");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn multi_sha256_match_renames() {
        let body: Vec<u8> = (0..2 * MIN_SEGMENT_SIZE as usize)
            .map(|i| (i % 251) as u8)
            .collect();
        let expected = sha256_hex(&body);
        let (base, _seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-sha-ok-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());
        job.expected_sha256 = Some(expected);

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 2);

        let outcome = run_transfer(ctx).await.expect("hash match");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);
        assert!(!temp.exists(), "match must rename .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn multi_sha256_mismatch_keeps_part_and_map() {
        let body: Vec<u8> = (0..2 * MIN_SEGMENT_SIZE as usize)
            .map(|i| (i % 251) as u8)
            .collect();
        let (base, _seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-sha-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());
        job.expected_sha256 = Some(SHA256_EMPTY.into());

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let err = run_transfer(ctx)
            .await
            .expect_err("hash mismatch must fail");
        assert_eq!(err.category, FailureCategory::Internal);
        assert!(err.message.contains("SHA-256 mismatch"));
        assert!(temp.exists(), "hash fail must keep .part");
        assert!(!target.exists(), "hash fail must not rename");

        let snaps = progress.snapshots();
        let last_map = snaps.iter().rev().find_map(|job| job.segment_map.as_ref());
        let map = last_map.expect("hash fail must retain segment map");
        assert_eq!(map.written_sum(), body.len() as u64);
        assert!(snaps.iter().any(|job| job.transfer_format_version == 1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn two_hundred_on_nonzero_segment_falls_back_to_single() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| (i % 211) as u8).collect();
        let (base, _seen, _handle) =
            spawn_range_server(body.clone(), RangeServeMode::FullBodyOnNonzeroRange).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-200-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let outcome = run_transfer(ctx)
            .await
            .expect("ignored Range must fall back to single-stream");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).expect("final file"), body);

        let snaps = progress.snapshots();
        assert!(snaps.iter().any(|job| {
            job.fallback_reason.as_deref() == Some("ranges_unsupported")
                && job.transfer_mode == Some(TransferMode::Single)
        }));
        assert!(progress.events().iter().any(|event| {
            matches!(
                event,
                TransferEvent::Toast(msg) if msg
                    == "Multi-connection unavailable for this large file; using a single connection."
            )
        }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn range_ignored_on_resume_is_restart_not_salvage() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| (i % 193) as u8).collect();
        let (base, _seen, _handle) =
            spawn_range_server(body.clone(), RangeServeMode::FullBodyOnNonzeroRange).await;

        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-200r-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));

        let mut part = vec![0u8; total];
        part[..MIN_SEGMENT_SIZE as usize].copy_from_slice(&body[..MIN_SEGMENT_SIZE as usize]);
        std::fs::write(&temp, &part).unwrap();

        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());
        job.total_bytes = total as u64;
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.validators.expected_size = Some(total as u64);
        job.segment_map = Some(two_seg_map(MIN_SEGMENT_SIZE, 0));
        job.downloaded_bytes = MIN_SEGMENT_SIZE;

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let err = run_transfer(ctx)
            .await
            .expect_err("Range ignored after written > 0 must be Resume, not convert");
        assert_eq!(err.category, FailureCategory::Resume);
        assert_eq!(err.message, RANGE_IGNORED_MESSAGE);
        assert!(!target.exists(), "must not complete as single-stream");
        assert_eq!(
            std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0),
            total as u64,
            ".part must stay preallocated length; no set_len(prefix)"
        );

        let snaps = progress.snapshots();
        assert!(
            snaps.iter().all(|job| job.segment_map.is_some()),
            "map must be retained, not cleared"
        );
        assert!(
            snaps.iter().all(|job| job.transfer_format_version != 0),
            "must not roll back version after written > 0"
        );
        assert!(
            !snaps.iter().any(|job| {
                job.fallback_reason.as_deref() == Some("multi_resume_fallback")
                    || job.transfer_mode == Some(TransferMode::Single)
            }),
            "must not enter single-stream fallback"
        );
        let last_map = snaps
            .iter()
            .rev()
            .find_map(|job| job.segment_map.clone())
            .expect("map must stay published");
        assert_eq!(last_map.segments[0].written, MIN_SEGMENT_SIZE);
        assert_eq!(last_map.segments[1].written, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn convert_to_single_only_when_written_zero_removes_prealloc() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = vec![0xABu8; total];
        let (base, _seen, _handle) = spawn_range_server(body, RangeServeMode::ForbiddenBody).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-403-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target, temp.clone());

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 2);

        let result = run_transfer(ctx).await;
        assert!(result.is_err(), "403 should fail after fallback");
        if temp.exists() {
            let len = std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0);
            assert_ne!(
                len, total as u64,
                "preallocated hole must not remain for single-stream metadata_len"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn convert_to_single_publishes_live_connection_and_one_shot_toast() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = vec![0xABu8; total];
        let (base, _seen, _handle) = spawn_range_server(body, RangeServeMode::ForbiddenBody).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-fb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target, temp);

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let result = run_transfer(ctx).await;
        assert!(result.is_err(), "403 should fail after fallback");

        let snaps = progress.snapshots();
        let rollback = snaps
            .iter()
            .find(|job| job.fallback_reason.as_deref() == Some("multi_http_fallback"))
            .expect("convert should publish fallback_reason");
        assert_eq!(rollback.transfer_mode, Some(TransferMode::Single));
        let events = progress.events();
        assert!(
            events.iter().any(|event| matches!(
                event,
                TransferEvent::Tick(tick) if tick.active_connections == Some(1)
            )),
            "continuing as single must keep a live connection"
        );
        let toasts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TransferEvent::Toast(msg) => Some(msg.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(toasts.len(), 1, "convert toast must be one-shot");
        assert_eq!(toasts[0], MULTI_FALLBACK_TOAST);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn convert_retry_same_reason_skips_toast() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = vec![0xABu8; total];
        let (base, _seen, _handle) = spawn_range_server(body, RangeServeMode::ForbiddenBody).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-fb2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target, temp);
        job.fallback_reason = Some("multi_http_fallback".into());

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let _ = run_transfer(ctx).await;

        let events = progress.events();
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, TransferEvent::Toast(_))),
            "same convert reason must not re-toast"
        );
        assert!(progress
            .snapshots()
            .iter()
            .any(|job| job.fallback_reason.as_deref() == Some("multi_http_fallback")));
        assert!(events.iter().any(|event| matches!(
            event,
            TransferEvent::Tick(tick) if tick.active_connections == Some(1)
        )));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persist_map_exit_tick_includes_written() {
        let mut job = sample_job();
        job.total_bytes = 100;
        let map = SegmentMap {
            total_bytes: 100,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 99,
                written: 40,
                state: SegmentState::Active,
            }],
            preallocated: true,
        };
        let progress = TestProgress::new();
        let mut ctx = test_ctx_commit(job, progress.callback(), None, 1, progress.identity.clone());
        persist_map_exit(&mut ctx, &map, 0).await.unwrap();

        let ticks: Vec<_> = progress
            .events()
            .into_iter()
            .filter_map(|event| match event {
                TransferEvent::Tick(tick) => Some(tick),
                TransferEvent::Toast(_) => None,
            })
            .collect();
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].downloaded_bytes, Some(40));
        assert_eq!(ticks[0].segment_written.as_deref(), Some(&[40][..]));
    }

    #[tokio::test]
    async fn v1_map_is_committed_before_set_len() {
        struct OrderIdentity {
            snaps: Mutex<Vec<(u32, bool, u64)>>,
        }

        #[async_trait::async_trait]
        impl IdentityCommit for OrderIdentity {
            async fn commit(
                &self,
                job: &mut crate::download::job::Job,
                c: CommitIdentity,
            ) -> Result<(), String> {
                apply_commit_identity(job, &c);
                let len = std::fs::metadata(&job.temp_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                self.snaps.lock().unwrap().push((
                    job.transfer_format_version,
                    job.segment_map.as_ref().is_some_and(|m| m.preallocated),
                    len,
                ));
                Ok(())
            }
        }

        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 17) as u8).collect();
        let (base, _seen, _handle) = spawn_range_server(body.clone(), RangeServeMode::Honest).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-ord-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target, temp);

        let identity = Arc::new(OrderIdentity {
            snaps: Mutex::new(Vec::new()),
        });
        let ctx = test_ctx_commit(job, Arc::new(|_| {}), None, 1, identity.clone());
        let outcome = run_transfer(ctx).await.expect("transfer");
        assert!(matches!(outcome, DownloadOutcome::Completed));

        let snaps = identity.snaps.lock().unwrap().clone();
        let first_v1 = snaps
            .iter()
            .find(|(version, _, _)| *version >= 1)
            .expect("v1+map must be committed");
        assert_eq!(first_v1.2, 0, "v1+map must be committed before set_len");
        assert!(
            snaps
                .iter()
                .any(|(version, preallocated, len)| *version >= 1 && *preallocated && *len > 0),
            "set_len must run after the first v1+map commit, got {snaps:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn preallocate_sees_memory_identity_v1_map_snapshot() {
        let dir = std::env::temp_dir().join(format!("rusticdl-chk-pre-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = dir.join("out.bin.part");
        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "out.bin".into(),
            target,
            temp,
        );
        job.total_bytes = 2 * MIN_SEGMENT_SIZE;
        job.validators.expected_size = Some(2 * MIN_SEGMENT_SIZE);

        let identity = Arc::new(MemoryIdentity::default());
        let persist = identity.clone();
        let mut ctx = test_ctx_commit(job, Arc::new(|_| {}), None, 2, identity.clone());
        let saw_v1 = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_v1_flag = saw_v1.clone();
        let persist_for_pre = persist.clone();

        let result =
            multi_start_checklist(&mut ctx, persist.as_ref(), move |_path, _total, _rem| {
                let persist_for_pre = persist_for_pre.clone();
                let saw_v1_flag = saw_v1_flag.clone();
                async move {
                    let snaps = persist_for_pre.snapshots.lock().unwrap();
                    let last = snaps.last().expect("commit before preallocate");
                    assert_eq!(last.transfer_format_version, 1);
                    assert!(last.segment_map.is_some());
                    saw_v1_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(false)
                }
            })
            .await;

        assert!(result.is_ok(), "{result:?}");
        assert!(
            saw_v1.load(std::sync::atomic::Ordering::SeqCst),
            "injected preallocate must run after v1+map commit"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persist_failure_aborts_multi_start_and_rolls_back() {
        struct FailPersist;

        #[async_trait::async_trait]
        impl IdentityCommit for FailPersist {
            async fn commit(
                &self,
                job: &mut crate::download::job::Job,
                c: CommitIdentity,
            ) -> Result<(), String> {
                apply_commit_identity(job, &c);
                Err("disk persist failed".into())
            }
        }

        let dir = std::env::temp_dir().join(format!("rusticdl-chk-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = dir.join("out.bin.part");
        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "out.bin".into(),
            target,
            temp,
        );
        job.total_bytes = 2 * MIN_SEGMENT_SIZE;
        job.validators.expected_size = Some(2 * MIN_SEGMENT_SIZE);

        let persist = Arc::new(FailPersist);
        let mut ctx = test_ctx_commit(job, Arc::new(|_| {}), None, 2, persist.clone());
        let persist = Arc::clone(&ctx.committer);

        let result =
            multi_start_checklist(&mut ctx, persist.as_ref(), |_path, _total, _rem| async {
                panic!("preallocate must not run after persist failure");
            })
            .await;

        assert!(result.is_err(), "persist failure must abort start");
        let err = result.unwrap_err();
        assert_eq!(err.category, FailureCategory::Disk);
        assert_eq!(ctx.job.transfer_format_version, 0);
        assert!(ctx.job.segment_map.is_none());
        assert_eq!(
            ctx.job.fallback_reason.as_deref(),
            Some("multi_start_failed")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fail_before_workers_zeros_connections_without_toast() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = vec![0xABu8; total];
        let (base, _seen, _handle) = spawn_range_server(body, RangeServeMode::Honest).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-ff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let target = blocker.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target, temp);

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let result = run_transfer(ctx).await;
        assert!(result.is_err(), "start checklist should fail");

        assert!(progress
            .snapshots()
            .iter()
            .any(|job| job.fallback_reason.as_deref() == Some("multi_start_failed")));
        let events = progress.events();
        assert!(events.iter().any(|event| matches!(
            event,
            TransferEvent::Tick(tick) if tick.active_connections == Some(0)
        )));
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, TransferEvent::Toast(_))),
            "hard fail must not toast"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn non_prefix_failure_keeps_map() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| (i % 173) as u8).collect();
        let (base, _seen, _handle) =
            spawn_range_server(body.clone(), RangeServeMode::FailNonPrefix).await;

        let dir = std::env::temp_dir().join(format!("rusticdl-multi-np-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));

        let mut part = vec![0u8; total];
        part[..MIN_SEGMENT_SIZE as usize].copy_from_slice(&body[..MIN_SEGMENT_SIZE as usize]);
        std::fs::write(&temp, &part).unwrap();

        let url = format!("{base}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target, temp.clone());
        job.total_bytes = total as u64;
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.validators.expected_size = Some(total as u64);
        job.segment_map = Some(two_seg_map(MIN_SEGMENT_SIZE, 0));
        job.downloaded_bytes = MIN_SEGMENT_SIZE;

        let progress = TestProgress::new();
        let ctx = test_ctx_commit(job, progress.callback(), None, 2, progress.identity.clone());

        let err = run_transfer(ctx)
            .await
            .expect_err("non-prefix failure must not convert to single");
        assert_ne!(
            err.category,
            FailureCategory::Internal,
            "expected transfer error, got {err:?}"
        );

        let snaps = progress.snapshots();
        assert!(
            snaps.iter().all(|job| job.segment_map.is_some()),
            "must not clear the map on non-prefix failure"
        );
        assert!(
            snaps.iter().all(|job| job.transfer_format_version != 0),
            "must not roll back version on non-prefix failure"
        );
        let last_map = snaps
            .iter()
            .rev()
            .find_map(|job| job.segment_map.clone())
            .expect("map must stay published");
        assert_eq!(last_map.segments[0].start, 0);
        assert_eq!(last_map.segments[0].end, MIN_SEGMENT_SIZE - 1);
        assert_eq!(last_map.segments[0].written, MIN_SEGMENT_SIZE);
        assert_eq!(last_map.segments[1].start, MIN_SEGMENT_SIZE);
        assert_eq!(last_map.segments[1].end, total as u64 - 1);
        assert!(
            !snaps.iter().any(|job| {
                job.fallback_reason.as_deref() == Some("multi_http_fallback")
                    || job.fallback_reason.as_deref() == Some("multi_network_fallback")
            }),
            "convert fallback_reason must not be set when written > 0"
        );
        assert!(temp.exists(), "non-prefix failure must keep the .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shorter_206_is_a_prefix_and_segment_resumes() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let prefix_len = 8192usize;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = body.clone();
        let _handle = tokio::spawn(async move {
            let mut served_prefix = false;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 16 * 1024];
                let mut collected = Vec::new();
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    collected.extend_from_slice(&buf[..n]);
                    if collected.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&collected);
                if req.starts_with("HEAD ") {
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n\r\n",
                        payload.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    continue;
                }
                if !req.starts_with("GET ") {
                    let _ = socket.shutdown().await;
                    continue;
                }
                let lower = req.to_ascii_lowercase();
                let (start, end) = match parse_test_range(&lower) {
                    Some((start, Some(end))) => (start as usize, end as usize),
                    Some((start, None)) => (start as usize, payload.len().saturating_sub(1)),
                    None => (0, payload.len().saturating_sub(1)),
                };
                let start = start.min(payload.len().saturating_sub(1));
                let end = end.min(payload.len().saturating_sub(1)).max(start);
                let mut slice_end = end;
                if start >= MIN_SEGMENT_SIZE as usize && !served_prefix {
                    served_prefix = true;
                    slice_end = (start + prefix_len - 1).min(end);
                }
                let slice = &payload[start..=slice_end];
                let reply = format!(
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{slice_end}/{}\r\nContent-Length: {}\r\n\r\n",
                    payload.len(),
                    slice.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(slice).await;
                let _ = socket.shutdown().await;
            }
        });

        let dir =
            std::env::temp_dir().join(format!("rusticdl-poor-prefix-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let mut part = vec![0u8; total];
        part[..MIN_SEGMENT_SIZE as usize].copy_from_slice(&body[..MIN_SEGMENT_SIZE as usize]);
        std::fs::write(&temp, &part).unwrap();

        let url = format!("http://{addr}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp);
        job.total_bytes = total as u64;
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.validators.expected_size = Some(total as u64);
        job.segment_map = Some(two_seg_map(MIN_SEGMENT_SIZE, 0));
        job.downloaded_bytes = MIN_SEGMENT_SIZE;

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 2);
        let outcome = run_transfer(ctx)
            .await
            .expect("a short 206 must not fail the segment");
        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Clone, Copy)]
    enum RangeServeMode {
        Honest,
        FullBodyOnNonzeroRange,
        ForbiddenBody,
        FailNonPrefix,
    }

    async fn spawn_range_server(
        body: Vec<u8>,
        mode: RangeServeMode,
    ) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_task = seen.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 16 * 1024];
                let mut collected = Vec::new();
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    collected.extend_from_slice(&buf[..n]);
                    if collected.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&collected).to_string();
                seen_task.lock().unwrap().push(req.clone());

                if req.starts_with("HEAD ") {
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: {}\r\n\
\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    continue;
                }

                if !req.starts_with("GET ") {
                    let _ = socket.shutdown().await;
                    continue;
                }

                if matches!(mode, RangeServeMode::ForbiddenBody) {
                    let range = parse_test_range(&req);
                    let probe = range.is_some_and(|(start, end)| end == Some(start));
                    if !probe {
                        let reply = "HTTP/1.1 403 Forbidden\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n";
                        let _ = socket.write_all(reply.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        continue;
                    }
                }

                let range = parse_test_range(&req);
                if matches!(mode, RangeServeMode::FailNonPrefix) {
                    if range.is_some_and(|(start, _)| start >= MIN_SEGMENT_SIZE) {
                        let reply = "HTTP/1.1 416 Range Not Satisfiable\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n";
                        let _ = socket.write_all(reply.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        continue;
                    }
                }

                let (start, end) = match range {
                    Some((start, Some(end))) => (start as usize, end as usize),
                    Some((start, None)) => (start as usize, body.len().saturating_sub(1)),
                    None => (0, body.len().saturating_sub(1)),
                };
                let end = end.min(body.len().saturating_sub(1));
                let start = start.min(end + 1);

                if matches!(mode, RangeServeMode::FullBodyOnNonzeroRange) && start > 0 {
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: {}\r\n\
\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                    continue;
                }

                let slice = if start < body.len() {
                    &body[start..=end]
                } else {
                    &[]
                };
                let reply = format!(
                    "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Range: bytes {start}-{end}/{}\r\n\
Content-Length: {}\r\n\
\r\n",
                    body.len(),
                    slice.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(slice).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{addr}"), seen, handle)
    }

    fn parse_test_range(req: &str) -> Option<(u64, Option<u64>)> {
        let lower = req.to_ascii_lowercase();
        let line = lower.lines().find(|l| l.starts_with("range:"))?;
        let spec = line.split_once(':')?.1.trim();
        let spec = spec.strip_prefix("bytes=")?;
        let (start, end) = spec.split_once('-')?;
        let start = start.parse().ok()?;
        let end = if end.is_empty() {
            None
        } else {
            Some(end.parse().ok()?)
        };
        Some((start, end))
    }

    /// A 206 whose Content-Range would fail `classify_segment_status` still
    /// reports the encoding error. That is the pre-check at the segment loop:
    /// `SegmentFileWriter::open` has already run, and the claim is no payload
    /// bytes plus an error classify would not produce.
    #[tokio::test]
    async fn issue188_multi_gzip_206_rejected_before_classify_segment_status() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let mut collected = Vec::new();
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    collected.extend_from_slice(&buf[..n]);
                    if collected.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let reply = "HTTP/1.1 206 Partial Content\r\n\
                    Connection: close\r\n\
                    Accept-Ranges: bytes\r\n\
                    Content-Encoding: gzip\r\n\
                    Content-Range: bytes 1-15/16\r\n\
                    Content-Length: 15\r\n\r\n";
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(&[b'Z'; 15]).await;
                let _ = socket.shutdown().await;
            }
        });

        let dir =
            std::env::temp_dir().join(format!("rusticdl-multi-precheck-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let path = dir.join("out.bin.part");
        let writer = Arc::new(SegmentFileWriter::open(&path).unwrap());
        let url = format!("http://{addr}/file.bin");
        let map = SegmentMap {
            total_bytes: 16,
            segment_count: 1,
            segments: vec![Segment {
                index: 0,
                start: 0,
                end: 15,
                written: 0,
                state: SegmentState::Pending,
            }],
            preallocated: false,
        };
        let shared = Arc::new(SharedMulti {
            map: Mutex::new(map),
            synced_written: Mutex::new(vec![0]),
            active: AtomicU32::new(0),
            bodies: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            window: Mutex::new(SpeedWindow {
                start: Instant::now(),
                bytes: 0,
                eta: EtaSmoother::new(),
                last_byte: Instant::now(),
                idle: None,
            }),
        });
        let task = SegmentTask {
            index: 0,
            job_url: url.clone(),
            pinned_url: url,
            host: host_key_for_budget("http://127.0.0.1/file.bin"),
            control: Arc::new(AtomicU8::new(0)),
            on_progress: Arc::new(|_: TransferEvent| {}),
            progress_epoch: Arc::new(AtomicU64::new(0)),
            handoff: None,
            limiter: GlobalBandwidthLimiter::new(None),
            budget: ConnectionBudget::new(32, 8),
            writer,
            shared: shared.clone(),
            validators: ContentValidators {
                expected_size: Some(16),
                ..ContentValidators::default()
            },
        };
        let client = download_client().expect("client");
        let err = run_segment(client, task)
            .await
            .expect_err("gzip 206 must fail before classify_segment_status");
        server.abort();

        assert!(!err.retryable, "{err:?}");
        assert_eq!(err.category, FailureCategory::Resume);
        assert_eq!(
            err.message,
            "Response is Content-Encoding: gzip; asked for identity. Use a URL that sends the decoded file.",
            "pre-check must win over classify_segment_status, which would report \
             Unexpected resume range (got 1-15, expected 0-15). Use Restart."
        );
        let written = lock_map(&shared.map).segments[0].written;
        assert_eq!(written, 0, "segment writer must not receive payload bytes");
        assert_eq!(
            std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0),
            0,
            "SegmentFileWriter::open can leave an empty file; the claim is no payload bytes"
        );
    }

    struct TestDir(std::path::PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Resume with segment 0 already written, so a bad segment cannot fall
    /// back to single-stream. The 206 is gzip and its Content-Range would fail
    /// `classify_segment_status`. The encoding error must be the one returned.
    #[tokio::test]
    async fn issue188_multi_gzip_206_resume_fails_before_classify() {
        let total = 2 * MIN_SEGMENT_SIZE as usize;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let mut collected = Vec::new();
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    collected.extend_from_slice(&buf[..n]);
                    if collected.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&collected);
                let reply = if req.starts_with("HEAD ") {
                    format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\n\r\n"
                    )
                } else if req.to_ascii_lowercase().contains("range: bytes=0-0")
                    || req.to_ascii_lowercase().contains("range: bytes=1-1")
                {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Range: bytes 0-0/{total}\r\nContent-Length: 1\r\n\r\nx"
                    )
                } else {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Encoding: gzip\r\n\
Content-Range: bytes 1-15/{total}\r\n\
Content-Length: 15\r\n\r\n"
                    )
                };
                let _ = socket.write_all(reply.as_bytes()).await;
                if reply.contains("Content-Encoding: gzip") {
                    let _ = socket.write_all(&[b'Z'; 15]).await;
                }
                let _ = socket.shutdown().await;
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "rusticdl-multi-gzip-resume-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let part = vec![b'A'; total];
        std::fs::write(&temp, &part).unwrap();

        let url = format!("http://{addr}/file.bin");
        let mut job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());
        job.total_bytes = total as u64;
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.validators.expected_size = Some(total as u64);
        job.segment_map = Some(two_seg_map(MIN_SEGMENT_SIZE, 0));
        job.downloaded_bytes = MIN_SEGMENT_SIZE;

        let on_progress: TransferEventCallback = Arc::new(|_: TransferEvent| {});
        let ctx = test_ctx(job, on_progress, None, 2);
        let err = run_transfer(ctx)
            .await
            .expect_err("gzip 206 must fail before classify");
        server.abort();

        assert!(!err.retryable, "{err:?}");
        assert_eq!(err.category, FailureCategory::Resume);
        assert_eq!(
            err.message,
            "Response is Content-Encoding: gzip; asked for identity. Use a URL that sends the decoded file.",
            "pre-check must win over classify_segment_status, which would report \
             Unexpected resume range (got 1-15, expected {}-{}). Use Restart.",
            MIN_SEGMENT_SIZE,
            total as u64 - 1
        );
        assert!(!target.exists(), "must not complete the target");
        assert_eq!(
            std::fs::read(&temp).unwrap_or_default(),
            part,
            "the written prefix must stay byte-for-byte"
        );
    }
}
