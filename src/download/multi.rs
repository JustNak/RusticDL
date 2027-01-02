use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use tokio::sync::Notify;

use super::body::{open_stream, reject_encoded_body, OpenStream, PositionedSink, StreamEnd};
use super::client::download_client_for_slot;
use super::conn_budget::{host_key_for_budget, ConnectionBudget, ConnectionPermit};
use super::context::TransferContext;
use super::direct::PrimedSegment;
use super::eta::EtaSmoother;
use super::fetch::{
    classify_segment_status, control_outcome, etags_differ, fetch_charged, fetch_hedged,
    fetch_traced, last_modified_differs, present, sleep_interruptible, Charge, FetchOutcome,
    FetchRequest, HopTrace, RangeSpec, RangeStatus, STALL_TIMEOUT,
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
use super::schedule::{
    min_piece, split_keep, worth_waiting, Clock, ConnMonitor, Observed, Supervisor, EVICT_COLLAPSE,
    EVICT_NONE, TICK_MS,
};
use super::segment::{partition, Segment, SegmentMap, SegmentState, MIN_SEGMENT_SIZE};
use super::segment_io::{try_preallocate, SegmentFileWriter};
use super::verify::verify_sha256_if_expected;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(400);
const MIN_SPLIT_HALF: u64 = 512 * 1024;
const MIN_SPLIT_REMAINING: u64 = MIN_SPLIT_HALF * 2;
const SPLIT_ALIGN: u64 = 4096;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(30);
const CHECKPOINT_MIN_DIRTY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RESPAWNS: u32 = 2;
const DROPS_BEFORE_RETIRE: u32 = 2;
const SIBLING_GRACE: Duration = Duration::from_millis(1500);
const DENIED_RETRY_DELAY: Duration = Duration::from_millis(300);
const MAX_ROUTE_REFRESHES: u32 = 16;
const RATE_LIMIT_HITS_BEFORE_RETIRE: u32 = 2;
const REFRESH_RETRIES: u32 = 4;
/// How long an open body waits for requests inside the range it covers
/// before it takes their segments over.
const COVER_WAIT: Duration = Duration::from_secs(3);
/// How long a body the supervisor wants replaced gives its replacement,
/// retries included, before it carries on itself.
const SPARE_WAIT: Duration = Duration::from_secs(5);
/// Pause before a retired worker tries the host again.
const REVIVE_AFTER_DROP: Duration = Duration::from_secs(1);
const REVIVE_AFTER_REFUSAL: Duration = Duration::from_secs(4);
const MAX_FAILED_REVIVALS: u32 = 2;
/// Seconds a running segment must have left to be shared with a returning
/// worker.
const REVIVE_SPLIT_MIN_S: f64 = 1.0;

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
        ctx.direct.release();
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
        ctx.direct.release();
        return finalize_completed(ctx, writer, &map).await;
    }

    let result = run_segment_workers(ctx, writer.clone(), map).await;

    match result {
        Ok((DownloadOutcome::Completed, map)) => finalize_completed(ctx, writer, &map).await,
        Ok((outcome, map)) => {
            // `run_segment_workers` already waited for in-flight writes and
            // fsynced `writer` once before returning a clean Pause/Cancel.
            persist_map_exit(ctx, &map, 0).await?;
            drop(writer);
            Ok(outcome)
        }
        Err((error, map)) => {
            persist_map_exit(ctx, &map, 0).await?;
            if control_outcome(&ctx.control).is_none() && may_convert_multi_to_single(&map) {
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
        .map_err(disk_flush)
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
) -> Result<SegmentMap, DownloadError> {
    // Capture per-slot (id, committed_written) BEFORE `flush_sync_data` so writes
    // that land concurrently during `sync_data` cannot raise the confirmed floor.
    let sampled_before: Vec<(u64, u64)> = {
        let state = lock_state(&shared.state);
        state
            .slots
            .iter()
            .map(|slot| (slot.id, slot.committed_written()))
            .collect()
    };
    let flush_result = flush_writer_to_disk(writer).await;
    let mut state = lock_state(&shared.state);
    let previous: Vec<u64> = state.slots.iter().map(|slot| slot.synced_written).collect();
    let aligned_sampled: Vec<u64> = state
        .slots
        .iter()
        .map(|slot| {
            sampled_before
                .iter()
                .find(|(id, _)| *id == slot.id)
                .map(|(_, written)| (*written).min(slot.length()))
                .unwrap_or(slot.synced_written)
        })
        .collect();
    let next = floor_after_flush(&previous, &aligned_sampled, flush_result.is_ok());
    if let Err(error) = flush_result {
        for (slot, durable) in state.slots.iter_mut().zip(next.iter()) {
            slot.clamp_to_durable(*durable);
        }
        return Err(error);
    }
    for (slot, durable) in state.slots.iter_mut().zip(next.iter()) {
        slot.synced_written = (*durable).min(slot.length());
    }
    shared.dirty_bytes.store(0, Ordering::Relaxed);
    Ok(state.snapshot_synced_map())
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

    if reused && !all_written_zero(&map) {
        drop_unbacked_progress(&mut map, &ctx.job.temp_path).await?;
    }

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

/// Forget progress the `.part` file cannot hold, for example after the user
/// deleted, truncated, or replaced it. Trusting the map would fill that range
/// with zeros.
async fn drop_unbacked_progress(
    map: &mut SegmentMap,
    temp_path: &Path,
) -> Result<(), DownloadError> {
    let path = temp_path.to_path_buf();
    let ranges: Vec<(u64, u64)> = map.segments.iter().map(|s| (s.start, s.written)).collect();
    let backed = tokio::task::spawn_blocking(move || backed_progress(&path, &ranges))
        .await
        .map_err(std::io::Error::other)
        .and_then(|result| result)
        .map_err(|error| {
            download_error(
                FailureCategory::Disk,
                format!("Could not inspect the partial download file: {error}"),
                false,
            )
        })?;
    for (segment, backed) in map.segments.iter_mut().zip(backed) {
        if segment.written > backed {
            segment.written = backed;
            segment.state = if backed == 0 {
                SegmentState::Pending
            } else {
                SegmentState::Active
            };
        }
    }
    Ok(())
}

/// How much of each `(start, written)` range the file really holds.
fn backed_progress(path: &Path, ranges: &[(u64, u64)]) -> std::io::Result<Vec<u64>> {
    let on_disk = match std::fs::symlink_metadata(super::filesystem::io_path(path)) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => {
            return Err(std::io::Error::other("it is not a regular file"));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    let mut backed: Vec<u64> = ranges
        .iter()
        .map(|&(start, written)| written.min(on_disk.saturating_sub(start)))
        .collect();
    if backed.iter().any(|&n| n > 0) {
        let file = super::filesystem::open_download_file(path, true, false, false, false)?;
        for (&(start, _), len) in ranges.iter().zip(backed.iter_mut()) {
            if *len > 0 {
                *len = super::segment_io::data_before_hole(&file, start, *len);
            }
        }
    }
    Ok(backed)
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
    ctx.direct.release();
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

struct SegmentSlot {
    id: u64,
    start: u64,
    end: u64,
    /// Shared with the owning `PositionedSink` for zero-lock Dekker splitting.
    dynamic_end: Arc<AtomicU64>,
    /// Highest file offset accepted into the owning `PositionedSink` buffer.
    accepted_cursor: Arc<AtomicU64>,
    /// Highest file offset actually written to `SegmentFileWriter`.
    committed_offset: Arc<AtomicU64>,
    /// Highest relative `written` confirmed by `sync_data`.
    synced_written: u64,
    claimed: bool,
    /// Set once this slot has received live 206 bytes during this run.
    proven_live: Arc<AtomicBool>,
    monitor: Arc<ConnMonitor>,
    state: SegmentState,
    /// Last byte carried by the response body its owner holds open.
    cover: Option<u64>,
    /// The host refused a request for this slot. The open body of the slot
    /// with this id will fill it.
    orphan_of: Option<u64>,
    /// A request for this slot has no definite answer yet. Only an accepted
    /// response or a hand-over to an open body clears it. Transient failures
    /// and a worker that retires leave it set.
    expected: bool,
    /// Nobody is about to ask for this unanswered slot: its worker is queued
    /// for a connection or gave it back.
    parked: bool,
    /// Its body carried on after no replacement answered. It is not replaced
    /// again.
    settled: bool,
}

impl SegmentSlot {
    fn from_segment(id: u64, segment: &Segment) -> Self {
        let offset = segment.start.saturating_add(segment.written);
        Self {
            id,
            start: segment.start,
            end: segment.end,
            dynamic_end: Arc::new(AtomicU64::new(segment.end)),
            accepted_cursor: Arc::new(AtomicU64::new(offset)),
            committed_offset: Arc::new(AtomicU64::new(offset)),
            synced_written: segment.written.min(segment.length()),
            claimed: false,
            proven_live: Arc::new(AtomicBool::new(false)),
            monitor: Arc::default(),
            state: segment.state,
            cover: None,
            orphan_of: None,
            expected: false,
            parked: false,
            settled: false,
        }
    }

    fn incomplete(&self) -> bool {
        self.committed_written() < self.length()
    }

    fn queued(&self) -> bool {
        !self.claimed && self.orphan_of.is_none() && self.incomplete()
    }

    fn claim(&mut self) -> ClaimedSlot {
        self.claimed = true;
        self.monitor.clear_recall();
        self.parked = false;
        // A body opened while planning is already an answer.
        self.expected = self.cover.is_none();
        self.orphan_of = None;
        self.state = SegmentState::Active;
        ClaimedSlot {
            id: self.id,
            start: self.start,
            dynamic_end: self.dynamic_end.clone(),
            accepted_cursor: self.accepted_cursor.clone(),
            committed_offset: self.committed_offset.clone(),
            proven_live: self.proven_live.clone(),
            monitor: self.monitor.clone(),
        }
    }

    /// The owner holds an accepted response through `end`.
    fn answered(&mut self, end: u64) {
        self.cover = Some(end);
        self.expected = false;
        self.monitor.clear_recall();
    }

    /// Give this slot up to the open body of `owner`.
    fn hand_to(&mut self, owner: u64) {
        self.claimed = false;
        self.expected = false;
        self.parked = false;
        self.monitor.clear_recall();
        self.orphan_of = Some(owner);
        self.state = SegmentState::Pending;
        self.proven_live.store(false, Ordering::Release);
        let committed = self.committed_offset.load(Ordering::Acquire);
        self.accepted_cursor.store(committed, Ordering::Release);
    }

    fn cursor(&self) -> u64 {
        self.accepted_cursor
            .load(Ordering::SeqCst)
            .max(self.committed_offset.load(Ordering::SeqCst))
            .max(self.start)
    }

    fn remaining(&self) -> u64 {
        self.end.saturating_add(1).saturating_sub(self.cursor())
    }

    fn length(&self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }

    fn committed_written(&self) -> u64 {
        self.committed_offset
            .load(Ordering::Acquire)
            .saturating_sub(self.start)
            .min(self.length())
    }

    fn live_written(&self) -> u64 {
        let accepted = self.accepted_cursor.load(Ordering::Acquire);
        let committed = self.committed_offset.load(Ordering::Acquire);
        accepted
            .max(committed)
            .saturating_sub(self.start)
            .min(self.length())
    }

    fn clamp_to_durable(&mut self, durable: u64) {
        let clamped = durable.min(self.length());
        self.synced_written = clamped;
        let offset = self.start.saturating_add(clamped);
        self.committed_offset.store(offset, Ordering::Release);
        self.accepted_cursor.store(offset, Ordering::Release);
        if clamped < self.length() && self.state == SegmentState::Completed {
            self.state = SegmentState::Active;
        }
    }
}

struct MultiState {
    total_bytes: u64,
    preallocated: bool,
    slots: Vec<SegmentSlot>,
    next_id: u64,
    splits_done: u32,
    max_splits: u32,
    /// The host stopped granting requests. Open bodies finish the file.
    refused: Option<DownloadError>,
    /// Workers retired under a connection cap. Splitting would only add
    /// requests the host turns away.
    capped: bool,
}

impl MultiState {
    fn from_map(map: &SegmentMap, max_segments: u32) -> Self {
        let slots: Vec<SegmentSlot> = map
            .segments
            .iter()
            .enumerate()
            .map(|(idx, seg)| SegmentSlot::from_segment(idx as u64, seg))
            .collect();
        let next_id = slots.len() as u64;
        Self {
            total_bytes: map.total_bytes,
            preallocated: map.preallocated,
            slots,
            next_id,
            splits_done: 0,
            max_splits: max_segments.max(1).saturating_mul(8),
            refused: None,
            capped: false,
        }
    }

    fn may_split(&self) -> bool {
        self.splits_done < self.max_splits && self.refused.is_none() && !self.capped
    }

    /// One worker back from retirement may share a running segment to find
    /// out whether the host takes more connections again.
    fn may_try_split(&self) -> bool {
        self.capped && self.splits_done < self.max_splits && self.refused.is_none()
    }

    /// The nearest open body that still carries every byte `id` lacks.
    fn cover_for(&self, id: u64) -> Option<u64> {
        let slot = self.slots.iter().find(|s| s.id == id)?;
        let from = slot.cursor();
        self.slots
            .iter()
            .filter(|s| s.id != id)
            .filter(|s| {
                // The accepted cursor can overshoot a split point.
                let at = s.cursor().min(s.end.saturating_add(1));
                s.cover.is_some_and(|end| end >= slot.end) && at <= from
            })
            .max_by_key(|s| s.cursor())
            .map(|s| s.id)
    }

    /// The body of `id` is gone. Its orphans move to another body or back to
    /// the queue.
    fn drop_cover(&mut self, id: u64) {
        if let Some(slot) = self.slot_mut(id) {
            slot.cover = None;
        }
        let orphans: Vec<u64> = self
            .slots
            .iter()
            .filter(|s| s.orphan_of == Some(id))
            .map(|s| s.id)
            .collect();
        for orphan in orphans {
            let next = self.cover_for(orphan);
            if let Some(slot) = self.slot_mut(orphan) {
                slot.orphan_of = next;
                if next.is_none() {
                    slot.expected = true;
                    slot.parked = true;
                }
            }
        }
    }

    fn slot_mut(&mut self, id: u64) -> Option<&mut SegmentSlot> {
        self.slots.iter_mut().find(|s| s.id == id)
    }

    fn snapshot_map(&self) -> SegmentMap {
        let segments: Vec<Segment> = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let written = slot.committed_written();
                let state = if written >= slot.length() {
                    SegmentState::Completed
                } else {
                    slot.state
                };
                Segment {
                    index: i as u32,
                    start: slot.start,
                    end: slot.end,
                    written,
                    state,
                }
            })
            .collect();
        SegmentMap {
            total_bytes: self.total_bytes,
            segment_count: segments.len() as u32,
            segments,
            preallocated: self.preallocated,
        }
    }

    fn snapshot_synced_map(&self) -> SegmentMap {
        let segments: Vec<Segment> = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let written = slot.synced_written.min(slot.length());
                let state = if written >= slot.length() {
                    SegmentState::Completed
                } else if slot.state == SegmentState::Completed {
                    SegmentState::Active
                } else {
                    slot.state
                };
                Segment {
                    index: i as u32,
                    start: slot.start,
                    end: slot.end,
                    written,
                    state,
                }
            })
            .collect();
        SegmentMap {
            total_bytes: self.total_bytes,
            segment_count: segments.len() as u32,
            segments,
            preallocated: self.preallocated,
        }
    }

    fn live_progress(&self) -> (u64, u64, Vec<u64>) {
        let mut downloaded = 0u64;
        let mut written = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let w = slot.live_written();
            downloaded = downloaded.saturating_add(w);
            written.push(w);
        }
        (downloaded, self.total_bytes, written)
    }

    fn all_completed(&self) -> bool {
        self.slots
            .iter()
            .all(|slot| slot.committed_written() >= slot.length())
    }
}

struct ClaimedSlot {
    id: u64,
    start: u64,
    dynamic_end: Arc<AtomicU64>,
    accepted_cursor: Arc<AtomicU64>,
    committed_offset: Arc<AtomicU64>,
    proven_live: Arc<AtomicBool>,
    monitor: Arc<ConnMonitor>,
}

impl ClaimedSlot {
    fn remaining(&self) -> u64 {
        let cursor = self
            .accepted_cursor
            .load(Ordering::Acquire)
            .max(self.committed_offset.load(Ordering::Acquire))
            .max(self.start);
        self.dynamic_end
            .load(Ordering::Acquire)
            .saturating_add(1)
            .saturating_sub(cursor)
    }
}

struct SharedMulti {
    state: Mutex<MultiState>,
    active: AtomicU32,
    healthy_workers: AtomicU32,
    reconnects: AtomicU32,
    window_bytes: AtomicU64,
    dirty_bytes: AtomicU64,
    received: AtomicU64,
    finished: AtomicBool,
    window: Mutex<SpeedWindow>,
    work_notify: Notify,
    /// Wakes open bodies waiting to learn whether they are needed.
    cover_notify: Notify,
    clock: Clock,
    supervisor: Supervisor,
    route: Mutex<Route>,
    /// Serializes redirect resolution and refresh across workers.
    route_lock: tokio::sync::Mutex<()>,
    /// ETag and Last-Modified every segment body must agree with.
    identity: Mutex<ContentValidators>,
    /// Mirrors `MultiState::refused` for readers that hold no lock.
    refused: AtomicBool,
    revival: Mutex<Revival>,
}

/// Workers that stepped back, and when one of them may try again.
#[derive(Default)]
struct Revival {
    retired: u32,
    /// One retired worker is trying the host right now.
    trying: bool,
    failures: u32,
    not_before: Option<Instant>,
}

/// The URL segment requests go to, shared by all workers.
#[derive(Default)]
struct Route {
    url: String,
    generation: u64,
    /// A response from this generation was accepted.
    served: bool,
    refreshes: u32,
    /// Bytes received in this transfer when the last refresh happened.
    refreshed_at: Option<u64>,
    /// This URL may redirect, so one worker asks before the others do.
    unresolved: bool,
    trace: HopTrace,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg_attr(not(test), allow(dead_code))]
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
    eta: EtaSmoother,
}

fn lock_state(state: &Mutex<MultiState>) -> std::sync::MutexGuard<'_, MultiState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record_window_bytes(shared: &SharedMulti, n: u64) {
    if n > 0 {
        shared.window_bytes.fetch_add(n, Ordering::Relaxed);
        shared.dirty_bytes.fetch_add(n, Ordering::Relaxed);
    }
}

fn take_due_sample(shared: &SharedMulti, remaining: u64) -> Option<(u64, u64)> {
    let mut window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if window.start.elapsed() < PROGRESS_INTERVAL {
        return None;
    }
    let elapsed = window.start.elapsed().as_secs_f64().max(0.001);
    let bytes = shared.window_bytes.swap(0, Ordering::Relaxed);
    let speed = (bytes as f64 / elapsed) as u64;
    window.start = Instant::now();
    let (_, eta) = window.eta.observe(speed, remaining);
    Some((speed, eta))
}

fn last_smoothed(shared: &SharedMulti) -> (Option<u64>, Option<u64>) {
    let window = shared
        .window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (window.eta.last_speed(), window.eta.last_eta())
}

fn claim_or_steal_work(
    shared: &SharedMulti,
    preferred_id: Option<u64>,
    thief_rate: f64,
    trial: bool,
) -> Option<ClaimedSlot> {
    let mut state = lock_state(&shared.state);

    // 1. Honor the worker's initial segment assignment if still unclaimed and incomplete.
    if let Some(id) = preferred_id {
        if let Some(slot) = state.slot_mut(id) {
            if slot.queued() {
                return Some(slot.claim());
            }
        }
    }

    // 2. Claim the largest unclaimed incomplete slot (including segments returned by
    //    workers that retired under adaptive concurrency backoff).
    let best_unclaimed = state
        .slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.queued())
        .max_by_key(|(_, s)| s.length().saturating_sub(s.committed_written()))
        .map(|(idx, _)| idx);

    if let Some(idx) = best_unclaimed {
        return Some(state.slots[idx].claim());
    }

    // 3. Dynamic work-stealing: split the active segment expected to finish
    //    last, in proportion to how fast each side is moving.
    let trial = trial && state.may_try_split();
    if !state.may_split() && !trial {
        return None;
    }
    let (thief, setup) = steal_terms(shared, thief_rate);
    let (victim_idx, mid) = state
        .slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| !trial || long_running(slot))
        .filter_map(|(idx, slot)| {
            let (mid, cost) = split_candidate(slot, thief, setup)?;
            Some(((idx, mid), cost))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(found, _)| found)?;
    let old_end = state.slots[victim_idx].end;

    // Dekker SeqCst handshake with the victim's `PositionedSink`: shrink `dynamic_end`
    // first, then re-read `accepted_cursor`. If the victim already raced past `mid`,
    // restore `dynamic_end` and skip this split.
    let victim_slot = &mut state.slots[victim_idx];
    victim_slot
        .dynamic_end
        .store(mid.saturating_sub(1), Ordering::SeqCst);
    let recheck = victim_slot.accepted_cursor.load(Ordering::SeqCst);
    if recheck > mid {
        victim_slot.dynamic_end.store(old_end, Ordering::SeqCst);
        return None;
    }

    victim_slot.end = mid.saturating_sub(1);
    victim_slot.synced_written = victim_slot.synced_written.min(victim_slot.length());

    let new_id = state.next_id;
    state.next_id = state.next_id.saturating_add(1);
    state.splits_done = state.splits_done.saturating_add(1);

    let mut new_slot = SegmentSlot::from_segment(
        new_id,
        &Segment {
            index: 0,
            start: mid,
            end: old_end,
            written: 0,
            state: SegmentState::Active,
        },
    );
    let claimed = new_slot.claim();
    state.slots.insert(victim_idx + 1, new_slot);
    Some(claimed)
}

fn long_running(slot: &SegmentSlot) -> bool {
    let rate = slot.monitor.rate();
    slot.claimed
        && slot.remaining() >= MIN_SPLIT_REMAINING
        && (rate <= 0.0 || slot.remaining() as f64 / rate >= REVIVE_SPLIT_MIN_S)
}

fn steal_terms(shared: &SharedMulti, thief_rate: f64) -> (f64, f64) {
    let thief = if thief_rate > 0.0 {
        thief_rate
    } else {
        shared.supervisor.peer_rate()
    };
    (thief, shared.supervisor.ttfb_s())
}

/// Where to split `slot` and how costly leaving it alone would be.
fn split_candidate(slot: &SegmentSlot, thief: f64, setup: f64) -> Option<(u64, f64)> {
    // A response that has not delivered yet has no speed to judge.
    if !slot.claimed
        || slot.monitor.is_recalled()
        || !slot.proven_live.load(Ordering::Acquire)
        || !slot.monitor.has_data()
    {
        return None;
    }
    let cursor = slot.cursor();
    let end = slot.end.saturating_add(1);
    let remaining = end.saturating_sub(cursor);
    let victim = slot.monitor.rate();
    let keep = split_keep(remaining, victim, thief, setup, MIN_SPLIT_REMAINING)?;
    let measured = victim > 0.0 && thief > 0.0;
    let floor = if measured {
        min_piece(remaining, MIN_SPLIT_REMAINING)
    } else {
        MIN_SPLIT_HALF
    };
    let raw_mid = cursor.saturating_add(keep);
    let mut mid = raw_mid.div_ceil(SPLIT_ALIGN).saturating_mul(SPLIT_ALIGN);
    if measured && end.saturating_sub(mid) < floor {
        mid = raw_mid / SPLIT_ALIGN * SPLIT_ALIGN;
    }
    if mid <= cursor || mid - cursor < floor || end.saturating_sub(mid) < floor {
        return None;
    }
    // Rank by expected seconds. An unmeasured victim is assumed to run at the
    // thief's pace, so both kinds compare on one scale.
    let pace = if victim > 0.0 {
        victim
    } else if thief > 0.0 {
        thief
    } else {
        1.0
    };
    Some((mid, remaining as f64 / pace))
}

fn has_potential_future_work(shared: &SharedMulti) -> bool {
    if shared.finished.load(Ordering::Acquire) {
        return false;
    }
    let state = lock_state(&shared.state);
    if state.all_completed() {
        return false;
    }
    if state.slots.iter().any(SegmentSlot::queued) {
        return true;
    }
    if !state.may_split() {
        return false;
    }
    let setup = shared.supervisor.ttfb_s();
    state.slots.iter().any(|s| {
        s.claimed && worth_waiting(s.remaining(), s.monitor.rate(), setup, MIN_SPLIT_REMAINING)
    })
}

fn finish_slot(shared: &SharedMulti, slot_id: u64, state_val: SegmentState) {
    {
        let mut state = lock_state(&shared.state);
        state.drop_cover(slot_id);
        if let Some(slot) = state.slot_mut(slot_id) {
            slot.claimed = false;
            slot.expected = false;
            slot.state = state_val;
        }
    }
    shared.cover_notify.notify_waiters();
}

fn drop_cover(shared: &SharedMulti, slot_id: u64) {
    lock_state(&shared.state).drop_cover(slot_id);
    shared.cover_notify.notify_waiters();
}

/// The body of `slot_id` is gone and its owner has to ask again.
fn ask_again(shared: &SharedMulti, slot_id: u64) {
    {
        let mut state = lock_state(&shared.state);
        state.drop_cover(slot_id);
        if let Some(slot) = state.slot_mut(slot_id) {
            slot.expected = true;
        }
    }
    shared.cover_notify.notify_waiters();
}

fn release_slot_to_queue(shared: &SharedMulti, slot_id: u64) {
    {
        let mut state = lock_state(&shared.state);
        state.drop_cover(slot_id);
        if let Some(slot) = state.slot_mut(slot_id) {
            slot.claimed = false;
            slot.monitor.clear_recall();
            // Giving up on a request is not an answer to it.
            slot.expected = slot.incomplete();
            slot.parked = slot.expected;
            slot.proven_live.store(false, Ordering::Release);
            let committed = slot.committed_offset.load(Ordering::Acquire);
            slot.accepted_cursor.store(committed, Ordering::Release);
            if slot.committed_written() < slot.length() {
                slot.state = SegmentState::Pending;
            } else {
                slot.state = SegmentState::Completed;
            }
        }
    }
    shared.work_notify.notify_waiters();
}

struct WorkerTask {
    worker_slot: usize,
    initial_slot_id: Option<u64>,
    is_helper: bool,
    job_url: String,
    /// Connection this worker holds while it works.
    permit: Option<ConnectionPermit>,
    control: Arc<std::sync::atomic::AtomicU8>,
    on_progress: TransferEventCallback,
    handoff: Option<super::handoff::HandoffAuth>,
    limiter: Arc<super::bandwidth::GlobalBandwidthLimiter>,
    budget: Arc<ConnectionBudget>,
    writer: Arc<SegmentFileWriter>,
    shared: Arc<SharedMulti>,
    validators: ContentValidators,
    /// Response opened while planning, for `initial_slot_id`.
    primed: Option<PrimedSegment>,
    /// Rate of the last response this worker finished.
    last_rate: f64,
    /// Why this worker stepped back, if it did.
    retired: Option<Retirement>,
    /// Back from retirement and not served yet.
    revived: bool,
    /// This return may split a running segment.
    trial_split: bool,
    /// What ends the wait for an answer to the current request.
    halt: Halt,
}

/// Ends any wait for an answer: an open body recalled the segment, or the
/// body set aside for it has waited long enough.
#[derive(Clone, Default)]
struct Halt {
    monitor: Option<Arc<ConnMonitor>>,
    /// Deadline and the transfer whose refusal also ends the wait.
    spare: Option<(tokio::time::Instant, Arc<SharedMulti>)>,
}

impl Halt {
    fn on_recall(claim: &ClaimedSlot) -> Self {
        Self {
            monitor: Some(claim.monitor.clone()),
            spare: None,
        }
    }

    async fn now(&self) {
        let Some(monitor) = &self.monitor else {
            return std::future::pending().await;
        };
        let Some((deadline, shared)) = &self.spare else {
            return monitor.recalled().await;
        };
        let refused = async {
            loop {
                let mut notified = std::pin::pin!(shared.work_notify.notified());
                notified.as_mut().enable();
                if shared.refused.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        };
        tokio::select! {
            _ = tokio::time::sleep_until(*deadline) => {}
            _ = refused => {}
        }
    }

    /// `None` when the wait was cut short.
    async fn or<T>(&self, wait: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            done = wait => Some(done),
            _ = self.now() => None,
        }
    }

    fn is_now(&self) -> bool {
        match &self.spare {
            Some((deadline, shared)) => {
                tokio::time::Instant::now() >= *deadline || shared.refused.load(Ordering::Acquire)
            }
            None => self.monitor.as_ref().is_some_and(|m| m.is_recalled()),
        }
    }

    /// Whether a pause of `delay` would outlast the wait.
    fn outlasts(&self, delay: Duration) -> bool {
        self.spare
            .as_ref()
            .is_some_and(|(deadline, _)| tokio::time::Instant::now() + delay >= *deadline)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retirement {
    Dropped,
    Refused,
}

async fn run_segment_workers(
    ctx: &mut TransferContext,
    writer: Arc<SegmentFileWriter>,
    map: SegmentMap,
) -> Result<(DownloadOutcome, SegmentMap), (DownloadError, SegmentMap)> {
    let resumed = map.written_sum() > 0;
    // Bytes already on disk belong to the stored identity. On a fresh start
    // the stored one may come from HEAD, so the first body decides.
    let seed = |value: &Option<String>| {
        present(value.as_deref())
            .filter(|_| resumed)
            .map(str::to_string)
    };
    let identity = ContentValidators {
        etag: seed(&ctx.job.validators.etag),
        last_modified: seed(&ctx.job.validators.last_modified),
        expected_size: ctx.job.validators.expected_size,
    };
    let shared = Arc::new(SharedMulti {
        state: Mutex::new(MultiState::from_map(&map, ctx.multi_max_segments)),
        active: AtomicU32::new(0),
        healthy_workers: AtomicU32::new(0),
        reconnects: AtomicU32::new(ctx.job.reconnect_count),
        window_bytes: AtomicU64::new(0),
        dirty_bytes: AtomicU64::new(0),
        received: AtomicU64::new(0),
        finished: AtomicBool::new(false),
        window: Mutex::new(SpeedWindow {
            start: Instant::now(),
            eta: EtaSmoother::new(),
        }),
        work_notify: Notify::new(),
        cover_notify: Notify::new(),
        clock: Clock::default(),
        supervisor: Supervisor::default(),
        route: Mutex::new(Route {
            url: ctx.resolved_url.clone(),
            // Also when a probe was redirected: its target may redirect again.
            unresolved: ctx.direct.wanted,
            ..Default::default()
        }),
        route_lock: tokio::sync::Mutex::new(()),
        identity: Mutex::new(identity),
        refused: AtomicBool::new(false),
        revival: Mutex::default(),
    });

    let mut incomplete_ids: Vec<u64> = {
        let state = lock_state(&shared.state);
        state
            .slots
            .iter()
            .filter(|s| s.committed_written() < s.length())
            .map(|s| s.id)
            .collect()
    };

    if incomplete_ids.is_empty() {
        ctx.direct.release();
        return Ok((DownloadOutcome::Completed, map));
    }

    // Slots with an open response go to the first workers.
    let mut primed: Vec<Option<PrimedSegment>> = Vec::new();
    for body in ctx.direct.take_segments() {
        let id = lock_state(&shared.state)
            .slots
            .iter()
            .find(|s| s.start == body.start && s.committed_written() == 0)
            .map(|s| s.id);
        let Some(pos) = id.and_then(|id| incomplete_ids.iter().position(|&i| i == id)) else {
            continue;
        };
        let id = incomplete_ids.remove(pos);
        incomplete_ids.insert(primed.len(), id);
        check_identity(&shared, body.outcome.response.headers()).ok();
        // Known before any worker runs, so an early refusal can rely on it.
        if let Some(slot) = lock_state(&shared.state).slot_mut(id) {
            slot.cover = Some(body.end);
        }
        primed.push(Some(body));
    }

    let total_remaining = map.total_bytes.saturating_sub(map.written_sum());
    let max_useful_workers = (total_remaining / MIN_SEGMENT_SIZE).max(1) as usize;
    // A resumed map can hold more pieces than the configured connection count.
    let desired_workers = (ctx.multi_max_segments.max(1) as usize)
        .min(max_useful_workers.max(incomplete_ids.len()))
        .max(primed.len());
    {
        let mut state = lock_state(&shared.state);
        for (i, &id) in incomplete_ids.iter().enumerate() {
            if let Some(slot) = state.slot_mut(id) {
                slot.expected = slot.cover.is_none();
                slot.parked = slot.expected && i >= desired_workers;
            }
        }
    }

    let make_task =
        |ctx: &TransferContext, worker_slot: usize, initial_slot_id, primed| WorkerTask {
            worker_slot,
            initial_slot_id,
            is_helper: initial_slot_id.is_none(),
            job_url: ctx.job.url.clone(),
            permit: None,
            retired: None,
            revived: false,
            trial_split: false,
            halt: Halt::default(),
            control: ctx.control.clone(),
            on_progress: ctx.on_progress.clone(),
            handoff: ctx.handoff_auth.clone(),
            limiter: ctx.limiter.clone(),
            budget: ctx.conn_budget.clone(),
            writer: writer.clone(),
            shared: shared.clone(),
            // An ETag stored before any size leaves `expected_size` empty.
            // Every segment must still come from a file of the map's size.
            validators: ContentValidators {
                expected_size: Some(map.total_bytes),
                ..ctx.job.validators.clone()
            },
            primed,
            last_rate: 0.0,
        };

    let mut set = tokio::task::JoinSet::new();
    for worker_slot in 0..desired_workers {
        let client = match download_client_for_slot(worker_slot) {
            Ok(client) => client,
            Err(error) => {
                shared.finished.store(true, Ordering::Release);
                shared.work_notify.notify_waiters();
                set.abort_all();
                while set.join_next().await.is_some() {}
                writer.wait_in_flight().await;
                return Err((error, map));
            }
        };
        let task = make_task(
            ctx,
            worker_slot,
            incomplete_ids.get(worker_slot).copied(),
            primed.get_mut(worker_slot).and_then(Option::take),
        );
        set.spawn(async move { run_worker(client, task).await });
    }

    let mut checkpoint_tick = tokio::time::interval(CHECKPOINT_INTERVAL);
    checkpoint_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip the immediate t=0 tick.
    checkpoint_tick.tick().await;
    let mut health_tick = tokio::time::interval(Duration::from_millis(TICK_MS));
    health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut first_error = None;
    let mut respawns = 0;
    loop {
        tokio::select! {
            next = set.join_next() => {
                let Some(result) = next else {
                    break;
                };
                match result {
                    Ok(Ok(())) => {
                        let all_done = lock_state(&shared.state).all_completed();
                        if all_done {
                            shared.finished.store(true, Ordering::Release);
                            shared.work_notify.notify_waiters();
                        } else if set.is_empty()
                            && first_error.is_none()
                            && control_outcome(&ctx.control).is_none()
                            && respawns < MAX_RESPAWNS
                        {
                            // The last serving worker left just as another
                            // handed its segment back.
                            respawns += 1;
                            if let Ok(client) = download_client_for_slot(0) {
                                let task = make_task(ctx, 0, None, None);
                                set.spawn(async move { run_worker(client, task).await });
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                        shared.finished.store(true, Ordering::Release);
                        shared.work_notify.notify_waiters();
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
                        shared.finished.store(true, Ordering::Release);
                        shared.work_notify.notify_waiters();
                        set.abort_all();
                    }
                }
            }
            _ = health_tick.tick(), if first_error.is_none() => {
                // A user speed limit makes every connection look slow or idle.
                // Replacing a connection is pointless once the host refuses.
                if !ctx.limiter.is_limited() && !shared.refused.load(Ordering::Acquire) {
                    supervise(&shared);
                }
            }
            _ = checkpoint_tick.tick(), if first_error.is_none() => {
                if shared.dirty_bytes.load(Ordering::Relaxed) >= CHECKPOINT_MIN_DIRTY_BYTES {
                    if let Ok(durable_map) = sync_writer_or_clamp(&writer, &shared).await {
                        remember_identity(ctx, &shared).await;
                        let _ = commit_multi_identity(ctx, &durable_map).await;
                    }
                }
            }
        }
    }

    shared.finished.store(true, Ordering::Release);
    shared.work_notify.notify_waiters();
    // Ensure every detached double-buffered `spawn_blocking` write completes before
    // `sync_data` and before `drop(writer)` can release the OS file handle.
    writer.wait_in_flight().await;

    let sync_result = sync_writer_or_clamp(&writer, &shared).await;
    if let Err(error) = &sync_result {
        if first_error.is_none() {
            first_error = Some(error.clone());
        }
    }

    let map = lock_state(&shared.state).snapshot_map();
    ctx.job.reconnect_count = shared.reconnects.load(Ordering::Relaxed);
    ctx.job.segment_map = Some(map.clone());
    ctx.job.downloaded_bytes = map.written_sum();
    if map.written_sum() > 0 && map.written_sum() < map.total_bytes {
        remember_identity(ctx, &shared).await;
    }

    if let Some(outcome) = control_outcome(&ctx.control) {
        // A failed `sync_data` on Pause/Cancel must not persist the exit as clean.
        if let Err(error) = sync_result {
            return Err((error, map));
        }
        return Ok((outcome, map));
    }

    if map.segments.iter().all(|s| s.written >= s.length()) {
        return Ok((DownloadOutcome::Completed, map));
    }

    if let Some(error) = first_error.or_else(|| lock_state(&shared.state).refused.take()) {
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

fn supervise(shared: &SharedMulti) {
    let conns: Vec<(Arc<ConnMonitor>, u64)> = lock_state(&shared.state)
        .slots
        .iter()
        .filter(|s| s.claimed && !s.settled)
        .map(|s| (s.monitor.clone(), s.remaining()))
        .collect();
    let observed: Vec<Observed<'_>> = conns
        .iter()
        .map(|(monitor, remaining)| Observed {
            monitor,
            remaining: *remaining,
        })
        .collect();
    shared.supervisor.tick(
        shared.clock.now_ms(),
        shared.received.load(Ordering::Relaxed),
        &observed,
    );
}

/// Store the identity the bodies carried, so a later resume compares like
/// with like.
async fn remember_identity(ctx: &mut TransferContext, shared: &SharedMulti) {
    let seen = lock(&shared.identity).clone();
    let stored = &ctx.job.validators;
    if shared.received.load(Ordering::Relaxed) == 0
        || (present(stored.etag.as_deref()) == seen.etag.as_deref()
            && present(stored.last_modified.as_deref()) == seen.last_modified.as_deref())
    {
        return;
    }
    let expected_size = stored.expected_size;
    let _ = ctx
        .committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                validators: Some(ContentValidators {
                    etag: seen.etag,
                    last_modified: seen.last_modified,
                    expected_size,
                }),
                replace_validators: true,
                ..Default::default()
            },
        )
        .await;
}

fn worker_should_stop(task: &WorkerTask) -> bool {
    control_outcome(&task.control).is_some() || task.shared.finished.load(Ordering::Acquire)
}

/// Wait, holding no connection, until work may be available.
async fn wait_for_work(task: &WorkerTask) -> bool {
    loop {
        if worker_should_stop(task) {
            return false;
        }
        let mut notified = std::pin::pin!(task.shared.work_notify.notified());
        notified.as_mut().enable();
        if has_stealable_or_unclaimed(&task.shared, task.last_rate) {
            return true;
        }
        if !has_potential_future_work(&task.shared) {
            return false;
        }
        tokio::select! {
            _ = notified.as_mut() => {}
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}

/// Queue for a connection, giving up once the transfer no longer needs one.
async fn acquire_for_worker(task: &WorkerTask) -> Option<ConnectionPermit> {
    // The host the bodies come from now, which a redirect may have changed.
    let host = host_key_for_budget(&current_route(&task.shared).0);
    let acquire = task.budget.acquire_interruptible(&host, &task.control);
    tokio::pin!(acquire);
    loop {
        let mut notified = std::pin::pin!(task.shared.work_notify.notified());
        notified.as_mut().enable();
        if worker_should_stop(task) {
            return None;
        }
        tokio::select! {
            biased;
            permit = &mut acquire => return permit.ok(),
            _ = notified.as_mut() => {}
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}

async fn run_worker(client: reqwest::Client, mut task: WorkerTask) -> Result<(), DownloadError> {
    // Helper workers (spawned on resume when fewer segments than max_segments remain)
    // wait to acquire a connection permit until a primary segment has proven 206 works
    // and can actually be split.
    let mut must_wait = task.is_helper;
    let result = loop {
        if must_wait && !wait_for_work(&task).await {
            break Ok(());
        }
        let permit = match task.primed.as_mut().and_then(|body| body.permit.take()) {
            Some(permit) => permit,
            None => {
                let host = host_key_for_budget(&current_route(&task.shared).0);
                match task.budget.try_acquire(&host).await {
                    Some(permit) => permit,
                    None => {
                        // Nobody should wait for a worker that is queued
                        // behind it. An open body fills its slot instead.
                        if let Some(id) = task.initial_slot_id {
                            park(&task.shared, id);
                        }
                        match acquire_for_worker(&task).await {
                            Some(permit) => permit,
                            None => break Ok(()),
                        }
                    }
                }
            }
        };

        task.permit = Some(permit);
        task.active_add();
        emit_progress(&task, false);
        let mut counted_healthy = false;
        let result = run_worker_loop(&client, &mut task, &mut counted_healthy).await;
        if counted_healthy {
            task.shared.healthy_workers.fetch_sub(1, Ordering::Relaxed);
        }
        task.active_sub();
        emit_progress(&task, false);
        task.permit = None;
        task.primed = None;

        // Nothing to take right now. Give the connection back and come back
        // if a sibling turns out slow or hands its segment back.
        match result {
            Ok(true) => must_wait = true,
            Ok(false) => match task.retired.take() {
                Some(why) if wait_for_revival(&mut task, why).await => must_wait = false,
                _ => break Ok(()),
            },
            Err(error) => break Err(error),
        }
    };
    if task.revived {
        lock(&task.shared.revival).trying = false;
    }
    if let Some(id) = task.initial_slot_id.take() {
        let mut state = lock_state(&task.shared.state);
        if let Some(slot) = state.slot_mut(id) {
            if slot.queued() {
                state.drop_cover(id);
            }
            if let Some(slot) = state.slot_mut(id).filter(|s| s.queued()) {
                slot.expected = true;
                slot.parked = true;
            }
        }
        drop(state);
        task.shared.cover_notify.notify_waiters();
    }
    result
}

/// Sit out a cooldown without a connection. `true` when this worker may try
/// the host again: what looked like a cap can be a brief outage.
async fn wait_for_revival(task: &mut WorkerTask, why: Retirement) -> bool {
    let shared = task.shared.clone();
    {
        let mut revival = lock(&shared.revival);
        revival.retired += 1;
        if std::mem::take(&mut task.revived) {
            revival.trying = false;
            revival.failures += 1;
        }
        let base = match why {
            Retirement::Dropped => REVIVE_AFTER_DROP,
            Retirement::Refused => REVIVE_AFTER_REFUSAL,
        };
        let at = Instant::now() + base * (1 << (2 * revival.failures.min(3)));
        if revival.not_before.is_none_or(|t| t < Instant::now()) || revival.failures > 0 {
            revival.not_before = Some(at);
        }
    }
    loop {
        if worker_should_stop(task) || shared.refused.load(Ordering::Acquire) {
            return false;
        }
        let (queued, shareable, done) = {
            let state = lock_state(&shared.state);
            (
                state.slots.iter().any(SegmentSlot::queued),
                why == Retirement::Dropped
                    && state.may_try_split()
                    && state.slots.iter().any(long_running),
                state.all_completed(),
            )
        };
        if done {
            return false;
        }
        {
            let mut revival = lock(&shared.revival);
            if revival.failures >= MAX_FAILED_REVIVALS {
                return false;
            }
            // A split that fails leaves one more piece behind, so try once.
            let shareable = shareable && revival.failures == 0;
            let due = revival.not_before.is_none_or(|t| Instant::now() >= t);
            if due && (queued || shareable) && !revival.trying {
                revival.trying = true;
                task.revived = true;
                task.trial_split = !queued;
                task.initial_slot_id = None;
                return true;
            }
            let pending = revival.trying && why == Retirement::Dropped;
            if !(queued || shareable || pending) {
                // Only claimed segments are left, and splitting is off.
                return false;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The host served a worker that had stepped back.
fn revival_succeeded(task: &mut WorkerTask) {
    if !std::mem::take(&mut task.revived) {
        return;
    }
    let mut revival = lock(&task.shared.revival);
    revival.trying = false;
    revival.failures = 0;
    revival.not_before = None;
    revival.retired = revival.retired.saturating_sub(1);
    if revival.retired == 0 {
        lock_state(&task.shared.state).capped = false;
    }
}

fn has_stealable_or_unclaimed(shared: &SharedMulti, thief_rate: f64) -> bool {
    let state = lock_state(&shared.state);
    if state.slots.iter().any(SegmentSlot::queued) {
        return true;
    }
    if !state.may_split() {
        return false;
    }
    let (thief, setup) = steal_terms(shared, thief_rate);
    state
        .slots
        .iter()
        .any(|s| split_candidate(s, thief, setup).is_some())
}

impl WorkerTask {
    fn active_add(&self) {
        self.shared.active.fetch_add(1, Ordering::Relaxed);
    }

    fn active_sub(&self) {
        self.shared.active.fetch_sub(1, Ordering::Relaxed);
    }
}

enum SlotOutcome {
    Completed,
    Control,
    RetireWorker(Retirement),
    /// Left to another worker's open body.
    Orphaned,
    /// Left to an open body that stopped waiting for an answer.
    Yielded,
}

/// `Ok(true)` when the worker ran out of work it could take.
async fn run_worker_loop(
    client: &reqwest::Client,
    task: &mut WorkerTask,
    counted_healthy: &mut bool,
) -> Result<bool, DownloadError> {
    loop {
        if worker_should_stop(task) {
            return Ok(false);
        }

        let preferred = task.initial_slot_id.take();
        let trial = std::mem::take(&mut task.trial_split);
        let Some(mut claim) = claim_or_steal_work(&task.shared, preferred, task.last_rate, trial)
        else {
            return Ok(true);
        };
        let primed = task
            .primed
            .take()
            .filter(|body| Some(claim.id) == preferred && body.start == claim.start);

        let outcome = run_claimed_slot(client, task, &mut claim, primed, counted_healthy).await;
        task.halt = Halt::default();
        claim.monitor.forget();
        match outcome {
            Ok(SlotOutcome::Completed) => {
                finish_slot(&task.shared, claim.id, SegmentState::Completed);
                emit_progress(task, false);
                continue;
            }
            Ok(SlotOutcome::Control) => {
                release_slot_to_queue(&task.shared, claim.id);
                return Ok(false);
            }
            Ok(SlotOutcome::RetireWorker(why)) => {
                lock_state(&task.shared.state).capped = true;
                task.shared.supervisor.disable_chunking();
                task.retired = Some(why);
                release_slot_to_queue(&task.shared, claim.id);
                return Ok(false);
            }
            Ok(SlotOutcome::Orphaned) => return Ok(false),
            Ok(SlotOutcome::Yielded) => return Ok(true),
            Err(error) => {
                finish_slot(&task.shared, claim.id, SegmentState::Failed);
                return Err(error);
            }
        }
    }
}

fn segment_request<'a>(
    client: &'a reqwest::Client,
    task: &'a WorkerTask,
    url: &'a str,
    range: RangeSpec,
    validators: &'a ContentValidators,
    follow_redirects: bool,
) -> FetchRequest<'a> {
    FetchRequest {
        client,
        job_url: &task.job_url,
        url,
        range,
        validators,
        handoff: task.handoff.as_ref(),
        follow_redirects,
        control: &task.control,
        header_timeout: STALL_TIMEOUT,
    }
}

/// Send one segment request with the identity learned so far, charging the
/// connection to whichever host answers. `None` when the wait was cut short.
async fn send_segment_traced(
    client: &reqwest::Client,
    task: &mut WorkerTask,
    url: &str,
    range: RangeSpec,
    follow: Follow,
    trace: &HopTrace,
) -> Option<Result<FetchOutcome, DownloadError>> {
    let mut permit = task.permit.take();
    let budget = task.budget.clone();
    let halt = task.halt.clone();
    let validators = lock(&task.shared.identity).clone();
    let request = segment_request(client, task, url, range, &validators, true);
    let charge = Charge {
        budget: &budget,
        permit: &mut permit,
    };
    let result = halt
        .or(async {
            match follow {
                Follow::Yes => fetch_traced(request, None, Some(charge), trace).await,
                Follow::Hedged => fetch_hedged(request, charge, trace, RESOLVE_HEDGE_AFTER).await,
                Follow::From(redirect) => {
                    fetch_traced(request, Some(*redirect), Some(charge), trace).await
                }
            }
        })
        .await;
    task.permit = permit;
    result
}

/// How long the request that resolves the route for every worker may go
/// unanswered before a second one is sent alongside it.
const RESOLVE_HEDGE_AFTER: Duration = Duration::from_secs(2);

enum Follow {
    Yes,
    Hedged,
    From(Box<reqwest::Response>),
}

fn current_route(shared: &SharedMulti) -> (String, u64) {
    let route = lock(&shared.route);
    (route.url.clone(), route.generation)
}

fn publish_route(route: &mut Route, url: String) {
    route.url = url;
    route.generation += 1;
    route.served = true;
    route.unresolved = false;
}

fn accepts(task: &WorkerTask, outcome: &FetchOutcome, start: u64, end: u64) -> bool {
    classify_segment_status(&outcome.status, start, end, task.validators.expected_size).is_ok()
}

enum Fetched {
    Got(Box<FetchOutcome>, u64),
    /// The shared URL changed under this request; ask again.
    Rerouted,
    Evicted,
    /// The wait for an answer was cut short.
    Halted,
}

/// Request one segment range, following a redirect the way the single-stream
/// path does and sharing the target with every worker.
async fn fetch_segment(
    client: &reqwest::Client,
    task: &mut WorkerTask,
    claim: &ClaimedSlot,
    start: u64,
    end: u64,
) -> Result<Fetched, DownloadError> {
    let range = RangeSpec::Closed { start, end };
    let shared = task.shared.clone();

    let halt = task.halt.clone();

    // A URL nobody has probed may redirect. One request finds out for all.
    if lock(&shared.route).unresolved {
        claim.monitor.idle();
        let Some(_resolving) = halt.or(shared.route_lock.lock()).await else {
            return Ok(Fetched::Halted);
        };
        if lock(&shared.route).unresolved {
            let (url, _) = current_route(&shared);
            claim.monitor.begin_request(shared.clock.now_ms());
            let trace = lock(&shared.route).trace.clone();
            let result =
                send_segment_traced(client, task, &url, range, Follow::Hedged, &trace).await;
            keep_reached_hop(&shared, &trace, result.as_ref());
            let Some(result) = result else {
                return Ok(Fetched::Halted);
            };
            let outcome = result?;
            let mut route = lock(&shared.route);
            if accepts(task, &outcome, start, end) {
                if outcome.final_url != url || url != task.job_url {
                    publish_route(&mut route, outcome.final_url.clone());
                }
                route.unresolved = false;
            } else if !is_transient(&outcome.status) {
                route.unresolved = false;
            }
            return Ok(Fetched::Got(Box::new(outcome), route.generation));
        }
        return Ok(Fetched::Rerouted);
    }

    let (url, generation) = current_route(&shared);
    let outcome = {
        let mut permit = task.permit.take();
        let budget = task.budget.clone();
        let validators = lock(&shared.identity).clone();
        let result = tokio::select! {
            biased;
            result = fetch_charged(
                segment_request(client, task, &url, range, &validators, false),
                Some(Charge { budget: &budget, permit: &mut permit }),
            ) => Ok(result),
            _ = halt.now() => Err(Fetched::Halted),
            _ = claim.monitor.eviction() => Err(Fetched::Evicted),
        };
        task.permit = match permit {
            Some(permit) => Some(permit),
            None if matches!(result, Err(Fetched::Halted)) => None,
            // Evicted while moving to another host.
            None => match halt.or(acquire_for_worker(task)).await {
                Some(permit) => permit,
                None => return Ok(Fetched::Halted),
            },
        };
        match result {
            Ok(result) => result?,
            Err(cut) => return Ok(cut),
        }
    };
    if outcome.status != RangeStatus::RedirectWhenPinned {
        return Ok(Fetched::Got(Box::new(outcome), generation));
    }

    claim.monitor.idle();
    let Some(_resolving) = halt.or(shared.route_lock.lock()).await else {
        return Ok(Fetched::Halted);
    };
    if lock(&shared.route).generation != generation {
        return Ok(Fetched::Rerouted);
    }
    let follow = Follow::From(Box::new(outcome.response));
    let trace = lock(&shared.route).trace.clone();
    let result = send_segment_traced(client, task, &url, range, follow, &trace).await;
    keep_reached_hop(&shared, &trace, result.as_ref());
    let Some(result) = result else {
        return Ok(Fetched::Halted);
    };
    let resolved = result?;
    let mut route = lock(&shared.route);
    if accepts(task, &resolved, start, end) && resolved.final_url != url {
        publish_route(&mut route, resolved.final_url.clone());
    }
    Ok(Fetched::Got(Box::new(resolved), route.generation))
}

/// A redirect target failed for a moment, or its answer was not awaited. The
/// redirector before it may work only once, so the next attempt starts at
/// that target.
fn keep_reached_hop(
    shared: &SharedMulti,
    trace: &HopTrace,
    result: Option<&Result<FetchOutcome, DownloadError>>,
) {
    let transient = match result {
        Some(Ok(outcome)) => is_transient(&outcome.status),
        Some(Err(error)) => error.retryable,
        None => true,
    };
    if let (true, Some(target)) = (transient, trace.target()) {
        let mut route = lock(&shared.route);
        route.url = target;
        route.generation += 1;
        route.served = false;
        route.unresolved = true;
    }
}

fn is_transient(status: &RangeStatus) -> bool {
    matches!(
        status,
        RangeStatus::Other {
            retryable: true,
            ..
        }
    )
}

fn may_have_expired(status: &RangeStatus) -> bool {
    matches!(
        status,
        RangeStatus::AuthDenied { .. }
            | RangeStatus::Other {
                status: StatusCode::GONE | StatusCode::NOT_FOUND,
                ..
            }
    )
}

enum Refreshed {
    Fresh(Box<FetchOutcome>, u64),
    /// The refusal stands.
    Stands,
    Halted,
}

/// A redirect target that worked and now refuses has usually expired. Go back
/// to the original URL once for all workers. `Err` is a failure that
/// outlasted the retries or must stop.
async fn refresh_route(
    client: &reqwest::Client,
    task: &mut WorkerTask,
    generation: u64,
    start: u64,
    end: u64,
) -> Result<Refreshed, DownloadError> {
    let shared = task.shared.clone();
    let halt = task.halt.clone();
    let Some(_resolving) = halt.or(shared.route_lock.lock()).await else {
        return Ok(Refreshed::Halted);
    };
    let received = shared.received.load(Ordering::Relaxed);
    let before = {
        let mut route = lock(&shared.route);
        if route.generation != generation {
            return Ok(Refreshed::Stands);
        }
        // However young the target is: some links last for one request.
        if route.url == task.job_url
            || !route.served
            || route.refreshes >= MAX_ROUTE_REFRESHES
            || route.refreshed_at == Some(received)
        {
            return Ok(Refreshed::Stands);
        }
        route.refreshes += 1;
        route.refreshed_at.replace(received)
    };
    let range = RangeSpec::Closed { start, end };
    let mut url = task.job_url.clone();
    let mut attempt = 0;
    let trace = HopTrace::default();
    let outcome = loop {
        let result = send_segment_traced(client, task, &url, range, Follow::Yes, &trace).await;
        // The original URL may mint a target only once. Retry that target.
        if let Some(target) = trace.target() {
            url = target;
        }
        let Some(result) = result else {
            break None;
        };
        let (error, retry_after) = match result {
            Ok(outcome) => {
                match classify_segment_status(
                    &outcome.status,
                    start,
                    end,
                    task.validators.expected_size,
                ) {
                    Ok(()) => break Some(outcome),
                    Err(error) if is_transient(&outcome.status) => (error, outcome.retry_after),
                    Err(_) => return Ok(Refreshed::Stands),
                }
            }
            Err(error) if error.retryable && error.category == FailureCategory::Network => {
                (error, None)
            }
            Err(error) => return Err(error),
        };
        attempt += 1;
        if attempt > REFRESH_RETRIES {
            let mut route = lock(&shared.route);
            // Let the next refusal try the original URL again.
            route.refreshed_at = None;
            if url != task.job_url {
                keep_minted(&mut route, url, trace);
            }
            return Err(error);
        }
        let delay = multi_reconnect_delay(attempt, task.worker_slot, retry_after);
        if halt.outlasts(delay) {
            break None;
        }
        match halt.or(sleep_interruptible(&task.control, delay)).await {
            Some(Some(stop)) => return Err(super::fetch::download_error_from_control(stop)),
            Some(None) => {}
            None => break None,
        }
    };
    let mut route = lock(&shared.route);
    let Some(outcome) = outcome else {
        // Nothing was learned, so the next refusal may ask again.
        route.refreshes -= 1;
        route.refreshed_at = before;
        if url != task.job_url {
            keep_minted(&mut route, url, trace);
        }
        return Ok(Refreshed::Halted);
    };
    publish_route(&mut route, outcome.final_url.clone());
    Ok(Refreshed::Fresh(Box::new(outcome), route.generation))
}

/// The minted target has not served yet. Later attempts go on resolving it
/// under the same retry rules.
fn keep_minted(route: &mut Route, url: String, trace: HopTrace) {
    route.url = url;
    route.generation += 1;
    route.served = false;
    route.unresolved = true;
    route.trace = trace;
}

fn sibling_streaming(shared: &SharedMulti, own: u64) -> bool {
    lock_state(&shared.state)
        .slots
        .iter()
        .any(|s| s.id != own && s.claimed && s.monitor.is_streaming())
}

/// Another connection delivered data after `since`, so the host is up and
/// turning away only this one.
fn sibling_delivered_after(shared: &SharedMulti, own: u64, since: u64) -> bool {
    lock_state(&shared.state)
        .slots
        .iter()
        .any(|s| s.id != own && s.claimed && s.monitor.delivered_after(since))
}

/// Whether another connection is being served, waiting briefly for siblings
/// whose response has not arrived yet.
async fn sibling_is_served(task: &WorkerTask, own: u64) -> bool {
    let deadline = Instant::now() + SIBLING_GRACE;
    loop {
        if sibling_streaming(&task.shared, own) {
            return true;
        }
        let pending = lock_state(&task.shared.state)
            .slots
            .iter()
            .any(|s| s.id != own && s.claimed && s.monitor.is_connecting());
        if !pending || Instant::now() >= deadline || worker_should_stop(task) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn check_identity(
    shared: &SharedMulti,
    headers: &reqwest::header::HeaderMap,
) -> Result<(), DownloadError> {
    let read = |name| present(headers.get(name).and_then(|v| v.to_str().ok()));
    let etag = read(reqwest::header::ETAG);
    let modified = read(reqwest::header::LAST_MODIFIED);
    let mut known = lock(&shared.identity);
    if etags_differ(known.etag.as_deref(), etag)
        || last_modified_differs(known.last_modified.as_deref(), modified)
    {
        return Err(download_error(
            FailureCategory::Resume,
            "Remote content identity changed (ETag or Last-Modified). Use Restart.".into(),
            false,
        ));
    }
    if known.etag.is_none() {
        known.etag = etag.map(str::to_string);
    }
    if known.last_modified.is_none() {
        known.last_modified = modified.map(str::to_string);
    }
    Ok(())
}

/// Hand a refused slot to an open body that carries its bytes.
fn orphan_slot(shared: &SharedMulti, claim: &ClaimedSlot, error: &DownloadError) -> bool {
    let mut state = lock_state(&shared.state);
    let Some(owner) = state.cover_for(claim.id) else {
        return false;
    };
    state.refused.get_or_insert_with(|| error.clone());
    if let Some(slot) = state.slot_mut(claim.id) {
        slot.hand_to(owner);
    }
    drop(state);
    shared.refused.store(true, Ordering::Release);
    shared.supervisor.disable_chunking();
    shared.work_notify.notify_waiters();
    true
}

/// The host refused to replace an open body. Open bodies finish the file.
fn stop_replacing(shared: &SharedMulti, error: DownloadError) {
    lock_state(&shared.state).refused.get_or_insert(error);
    shared.refused.store(true, Ordering::Release);
    shared.supervisor.disable_chunking();
    shared.work_notify.notify_waiters();
}

/// Give up the body kept for `id` in favor of its replacement. `false` when
/// the host refused another request meanwhile, so the kept body is needed.
fn release_spare(shared: &SharedMulti, id: u64) -> bool {
    let mut state = lock_state(&shared.state);
    if state.refused.is_some() {
        return false;
    }
    state.drop_cover(id);
    drop(state);
    shared.cover_notify.notify_waiters();
    true
}

/// No replacement answered. The body set aside for `id` carries on and is
/// left alone from here.
fn settle_for_spare(shared: &SharedMulti, id: u64) {
    if let Some(slot) = lock_state(&shared.state).slot_mut(id) {
        slot.settled = true;
    }
    shared.supervisor.disable_chunking();
}

/// What an open body does next.
#[derive(Debug, PartialEq, Eq)]
enum Ahead {
    /// Every segment it carries has an answer.
    Done,
    /// Fill the slot at this index.
    Take(usize),
    /// The earliest segment without an answer may still get one.
    Wait,
}

impl MultiState {
    /// Incomplete slots whose missing bytes an open body at `position`,
    /// carrying bytes through `body_end`, can fill, in file order.
    fn inside(&self, own: u64, position: u64, body_end: u64) -> Vec<usize> {
        let mut found: Vec<usize> = (0..self.slots.len())
            .filter(|&i| {
                let s = &self.slots[i];
                s.id != own && s.incomplete() && s.cursor() >= position && s.end <= body_end
            })
            .collect();
        found.sort_by_key(|&i| self.slots[i].start);
        found
    }

    /// The one rule for moving an open body forward. The earliest slot
    /// without an answer decides, however a later one came to be free:
    /// reading past it would give it up.
    fn ahead(&self, own: u64, position: u64, body_end: u64) -> Ahead {
        let refused = self.refused.is_some();
        for i in self.inside(own, position, body_end) {
            let slot = &self.slots[i];
            if slot.orphan_of.is_some() {
                return Ahead::Take(i);
            }
            if slot.claimed {
                if slot.expected {
                    return Ahead::Wait;
                }
            } else if refused || slot.parked || !slot.expected {
                // Nobody is about to ask for it.
                return Ahead::Take(i);
            } else {
                return Ahead::Wait;
            }
        }
        Ahead::Done
    }

    /// Stop waiting for answers inside that range. Workers give their slots
    /// up at once, whatever they are waiting on.
    fn recall_inside(&mut self, own: u64, position: u64, body_end: u64) {
        for i in self.inside(own, position, body_end) {
            let slot = &mut self.slots[i];
            if slot.claimed {
                if slot.expected {
                    slot.monitor.recall();
                }
            } else if slot.queued() {
                slot.parked = true;
            }
        }
    }
}

/// Next slot an open body at `position`, carrying bytes through `body_end`,
/// should fill. Waits for requests inside that range to settle, and takes
/// over those that stay unanswered.
async fn next_covered(
    task: &WorkerTask,
    own: u64,
    position: u64,
    body_end: u64,
) -> Option<ClaimedSlot> {
    let shared = &task.shared;
    let started = Instant::now();
    loop {
        let mut notified = std::pin::pin!(shared.work_notify.notified());
        notified.as_mut().enable();
        let mut settled = std::pin::pin!(shared.cover_notify.notified());
        settled.as_mut().enable();
        if worker_should_stop(task) {
            return None;
        }
        {
            let mut state = lock_state(&shared.state);
            if started.elapsed() >= COVER_WAIT {
                // No answer in time. Fill those bytes from this body rather
                // than close it and depend on an answer that may be a refusal.
                state.recall_inside(own, position, body_end);
            }
            match state.ahead(own, position, body_end) {
                Ahead::Take(idx) => {
                    let claimed = state.slots[idx].claim();
                    state.slots[idx].answered(body_end);
                    for slot in &mut state.slots {
                        if slot.orphan_of == Some(own) {
                            slot.orphan_of = Some(claimed.id);
                        }
                    }
                    if let Some(slot) = state.slot_mut(own) {
                        slot.cover = None;
                    }
                    return Some(claimed);
                }
                Ahead::Done => {
                    state.drop_cover(own);
                    return None;
                }
                Ahead::Wait => {}
            }
        }
        tokio::select! {
            _ = notified.as_mut() => {}
            _ = settled.as_mut() => {}
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

/// Hand a slot without an answer to an open body that carries its bytes.
fn hand_over(shared: &SharedMulti, claim: &ClaimedSlot) -> bool {
    let mut state = lock_state(&shared.state);
    let owner = state.cover_for(claim.id);
    let Some(slot) = state.slot_mut(claim.id) else {
        return false;
    };
    let Some(owner) = owner else {
        slot.monitor.clear_recall();
        return false;
    };
    slot.hand_to(owner);
    drop(state);
    shared.cover_notify.notify_waiters();
    true
}

/// Hand a slot without an answer to the open body that recalled it.
fn yield_slot(shared: &SharedMulti, claim: &ClaimedSlot) -> bool {
    claim.monitor.is_recalled() && hand_over(shared, claim)
}

fn park(shared: &SharedMulti, id: u64) {
    if let Some(slot) = lock_state(&shared.state).slot_mut(id) {
        if slot.queued() && slot.expected {
            slot.parked = true;
        }
    }
    shared.cover_notify.notify_waiters();
}

/// What follows a request or a body that failed.
enum Recovery {
    Retry,
    /// The body set aside carries on.
    Resume,
    Done(SlotOutcome),
}

/// What one worker remembers about the slot it is failing to fill.
#[derive(Default)]
struct Failures {
    short_reconnects: u32,
    failing_since: Option<u64>,
    refusals: u32,
}

impl Failures {
    fn clear(&mut self) {
        self.short_reconnects = 0;
        self.failing_since = None;
    }
}

enum Failure {
    /// No usable response arrived.
    Broken,
    /// The host answered with a retryable status.
    Status {
        retry_after: Option<Duration>,
        rate_limited: bool,
    },
}

fn is_passing(error: &DownloadError) -> bool {
    error.retryable
        && matches!(
            error.category,
            FailureCategory::Network | FailureCategory::Http
        )
}

/// Retry, hand the segment to a sibling that is still being served, or fail.
/// An open body that carries these bytes is the way out of every failure
/// that is not a definite answer.
async fn recover(
    task: &WorkerTask,
    claim: &ClaimedSlot,
    error: DownloadError,
    failure: Failure,
    failures: &mut Failures,
) -> Result<Recovery, DownloadError> {
    let shared = &task.shared;
    claim.monitor.idle();
    if control_outcome(&task.control).is_some() {
        return Ok(Recovery::Done(SlotOutcome::Control));
    }
    let sparing = task.halt.spare.is_some();
    let halt = if sparing {
        task.halt.clone()
    } else {
        Halt::on_recall(claim)
    };
    let give_up = |otherwise: Result<Retirement, DownloadError>| {
        if sparing {
            settle_for_spare(shared, claim.id);
            return Ok(Recovery::Resume);
        }
        match otherwise {
            Ok(why) => Ok(Recovery::Done(SlotOutcome::RetireWorker(why))),
            Err(error) if is_passing(&error) && hand_over(shared, claim) => {
                Ok(Recovery::Done(SlotOutcome::Yielded))
            }
            Err(error) => Err(error),
        }
    };
    if !is_passing(&error) {
        return Err(error);
    }
    if !sparing && yield_slot(shared, claim) {
        return Ok(Recovery::Done(SlotOutcome::Yielded));
    }

    let retry_after = match failure {
        Failure::Broken => {
            // Some hosts drop connections beyond their limit. In an outage
            // the siblings go quiet too, and everyone keeps retrying.
            if error.category == FailureCategory::Network {
                let since = *failures
                    .failing_since
                    .get_or_insert_with(|| shared.clock.now_ms());
                let excess = if task.revived {
                    sibling_streaming(shared, claim.id)
                } else {
                    failures.short_reconnects + 1 >= DROPS_BEFORE_RETIRE
                        && sibling_delivered_after(shared, claim.id, since)
                };
                if excess {
                    return give_up(Ok(Retirement::Dropped));
                }
            }
            None
        }
        // Adaptive concurrency backoff: if the server turns away excess
        // connections (429, 503, or another 5xx) while sibling workers are
        // downloading, retire this worker and return the segment to the
        // queue instead of exhausting retries and aborting healthy siblings.
        Failure::Status {
            retry_after,
            rate_limited,
        } => {
            failures.refusals = failures.refusals.saturating_add(1);
            let served = sibling_streaming(shared, claim.id)
                || (rate_limited
                    && shared.active.load(Ordering::Relaxed) > 1
                    && shared.healthy_workers.load(Ordering::Relaxed) >= 1);
            if served && (task.revived || failures.refusals >= RATE_LIMIT_HITS_BEFORE_RETIRE) {
                return give_up(Ok(Retirement::Refused));
            }
            retry_after
        }
    };

    match try_segment_reconnect(
        task,
        &halt,
        &error,
        retry_after,
        &mut failures.short_reconnects,
    )
    .await
    {
        Backoff::Over => Ok(Recovery::Retry),
        Backoff::Control => Ok(Recovery::Done(SlotOutcome::Control)),
        Backoff::Spent => give_up(Err(error)),
        Backoff::Halted if sparing => {
            if !shared.refused.load(Ordering::Acquire) {
                settle_for_spare(shared, claim.id);
            }
            Ok(Recovery::Resume)
        }
        // The top of the loop hands the segment over.
        Backoff::Halted => Ok(Recovery::Retry),
    }
}

async fn run_claimed_slot(
    client: &reqwest::Client,
    task: &mut WorkerTask,
    claim: &mut ClaimedSlot,
    mut primed: Option<PrimedSegment>,
    counted_healthy: &mut bool,
) -> Result<SlotOutcome, DownloadError> {
    let mut failures = Failures::default();
    let mut denied_once = false;
    let shared = task.shared.clone();
    // The body the supervisor wants replaced, kept open with its last byte
    // until a replacement answers. The link may have expired meanwhile.
    let mut spare = None;
    let mut resume_spare = false;

    macro_rules! recover {
        ($error:expr, $failure:expr) => {
            match recover(task, claim, $error, $failure, &mut failures).await? {
                Recovery::Retry => {}
                Recovery::Resume => resume_spare = true,
                Recovery::Done(done) => return Ok(done),
            }
        };
    }

    loop {
        if control_outcome(&task.control).is_some() {
            return Ok(SlotOutcome::Control);
        }

        let current_end = claim.dynamic_end.load(Ordering::Acquire);
        let committed = claim.committed_offset.load(Ordering::Acquire);
        let written = committed.saturating_sub(claim.start);
        let seg_len = current_end.saturating_sub(claim.start).saturating_add(1);

        if written >= seg_len {
            return Ok(SlotOutcome::Completed);
        }

        let mut range_start = claim.start.saturating_add(written);
        claim.accepted_cursor.store(range_start, Ordering::Release);

        if spare.is_some() && task.halt.is_now() {
            if !shared.refused.load(Ordering::Acquire) {
                settle_for_spare(&shared, claim.id);
            }
            resume_spare = true;
        }
        let (mut stream, body_end, mut buffered) =
            if let Some((stream, end)) = spare.take_if(|_| std::mem::take(&mut resume_spare)) {
                task.halt = Halt::default();
                (stream, end, true)
            } else if let Some(body) = primed.take() {
                // Validated when it was opened. It may run past this segment.
                lock(&shared.route).served = true;
                check_identity(&shared, body.outcome.response.headers())?;
                (open_stream(body.outcome.response)?, body.end, true)
            } else {
                if spare.is_none() {
                    task.halt = Halt::on_recall(claim);
                    ask_again(&shared, claim.id);
                    if yield_slot(&shared, claim) {
                        return Ok(SlotOutcome::Yielded);
                    }
                    let refusal = lock_state(&shared.state).refused.clone();
                    if let Some(error) = refusal {
                        if orphan_slot(&shared, claim, &error) {
                            return Ok(SlotOutcome::Orphaned);
                        }
                    }
                }
                let request_end = match shared.supervisor.chunk_cap() {
                    Some(cap) if !task.limiter.is_limited() => {
                        current_end.min(range_start.saturating_add(cap - 1))
                    }
                    _ => current_end,
                };
                if task.permit.is_none() {
                    // Cut short while moving to another host.
                    task.permit = acquire_for_worker(task).await;
                }
                let asked = Instant::now();
                claim.monitor.begin_request(shared.clock.now_ms());
                let fetched = fetch_segment(client, task, claim, range_start, request_end).await;
                claim.monitor.idle();

                let (mut outcome, mut generation) = match fetched {
                    Ok(Fetched::Got(outcome, generation)) => (*outcome, generation),
                    // The top of the loop acts on a halt.
                    Ok(Fetched::Rerouted | Fetched::Evicted | Fetched::Halted) => continue,
                    Err(error) => {
                        recover!(error, Failure::Broken);
                        continue;
                    }
                };

                if control_outcome(&task.control).is_some() {
                    return Ok(SlotOutcome::Control);
                }

                if may_have_expired(&outcome.status) {
                    match refresh_route(client, task, generation, range_start, request_end).await {
                        Ok(Refreshed::Fresh(fresh, next)) => {
                            outcome = *fresh;
                            generation = next;
                        }
                        Ok(Refreshed::Stands) => {
                            if lock(&shared.route).generation != generation {
                                continue;
                            }
                        }
                        Ok(Refreshed::Halted) => continue,
                        Err(error) => {
                            drop(outcome);
                            recover!(error, Failure::Broken);
                            continue;
                        }
                    }
                }

                let FetchOutcome {
                    response,
                    status: range_status,
                    retry_after,
                    ..
                } = outcome;

                // A 206 is about to be written at this offset. Name a non-identity
                // coding before the range-size check, and before `stream_segment`.
                if matches!(range_status, RangeStatus::Partial { .. }) {
                    if let Err(error) = reject_encoded_body(response.headers()) {
                        if control_outcome(&task.control).is_some() {
                            return Ok(SlotOutcome::Control);
                        }
                        return Err(error);
                    }
                }

                let rate_limited = matches!(
                    range_status,
                    RangeStatus::Other {
                        status: StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE,
                        ..
                    }
                );
                if rate_limited {
                    shared.supervisor.disable_chunking();
                }

                if let Err(error) = classify_segment_status(
                    &range_status,
                    range_start,
                    request_end,
                    task.validators.expected_size,
                ) {
                    if is_passing(&error) {
                        drop(response);
                        recover!(
                            error,
                            Failure::Status {
                                retry_after,
                                rate_limited,
                            }
                        );
                        continue;
                    }
                    if spare.is_some() {
                        if may_have_expired(&range_status) {
                            stop_replacing(&shared, error);
                            resume_spare = true;
                            continue;
                        }
                        spare = None;
                        task.halt = Halt::default();
                        drop_cover(&shared, claim.id);
                    }
                    // A spent quota or an expired link. A response that is still
                    // open and carries these bytes can finish them.
                    if may_have_expired(&range_status) && orphan_slot(&shared, claim, &error) {
                        return Ok(SlotOutcome::Orphaned);
                    }
                    // Other hosts answer the connection over their limit with 403.
                    if matches!(
                        range_status,
                        RangeStatus::AuthDenied {
                            status: StatusCode::FORBIDDEN
                        }
                    ) {
                        drop(response);
                        if sibling_is_served(task, claim.id).await {
                            return Ok(SlotOutcome::RetireWorker(Retirement::Refused));
                        }
                        // The host may still count the connection this worker
                        // just finished. One short wait tells that apart.
                        if !denied_once && shared.received.load(Ordering::Relaxed) > 0 {
                            denied_once = true;
                            if sleep_interruptible(&task.control, DENIED_RETRY_DELAY)
                                .await
                                .is_some()
                            {
                                return Ok(SlotOutcome::Control);
                            }
                            continue;
                        }
                    }
                    if control_outcome(&task.control).is_some() {
                        return Ok(SlotOutcome::Control);
                    }
                    return Err(error);
                }

                if spare.is_some() {
                    if !release_spare(&shared, claim.id) {
                        resume_spare = true;
                        continue;
                    }
                    spare = None;
                }
                task.halt = Halt::default();
                failures.refusals = 0;
                denied_once = false;
                revival_succeeded(task);
                shared
                    .supervisor
                    .note_ttfb(asked.elapsed().as_millis() as u64);
                {
                    let mut route = lock(&shared.route);
                    if route.generation == generation {
                        route.served = true;
                    }
                }

                // Honor a shorter 206. The next loop requests the remainder.
                let response_end = match range_status {
                    RangeStatus::Partial { end: got, .. } => got,
                    _ => request_end,
                };
                check_identity(&shared, response.headers())?;
                (open_stream(response)?, response_end, false)
            };
        if let Some(slot) = lock_state(&shared.state).slot_mut(claim.id) {
            slot.answered(body_end);
        }
        shared.cover_notify.notify_waiters();

        // One body can feed several slots when the host refuses new requests.
        loop {
            let response_end = body_end.min(claim.dynamic_end.load(Ordering::Acquire));
            let began = Instant::now();
            let streamed = stream_segment(
                &mut stream,
                task,
                claim,
                range_start,
                response_end,
                body_end > response_end,
                buffered,
                counted_healthy,
            )
            .await;
            match streamed {
                Ok(StreamSegmentEnd::Done { gap }) => {
                    let latest_committed = claim.committed_offset.load(Ordering::Acquire);
                    let got = latest_committed.saturating_sub(range_start);
                    if got >= 64 * 1024 {
                        let flowing = began.elapsed().saturating_sub(gap);
                        let rate = got as f64 / flowing.as_secs_f64().max(0.001);
                        task.last_rate = rate;
                        shared.supervisor.note_rate(rate);
                    }
                    failures.clear();
                    if claim.remaining() > 0 {
                        ask_again(&shared, claim.id);
                        break;
                    }
                    if latest_committed > body_end {
                        drop_cover(&shared, claim.id);
                        return Ok(SlotOutcome::Completed);
                    }
                    let Some(next) = next_covered(task, claim.id, latest_committed, body_end).await
                    else {
                        return Ok(SlotOutcome::Completed);
                    };
                    finish_slot(&shared, claim.id, SegmentState::Completed);
                    claim.monitor.forget();
                    *claim = next;
                    range_start = claim.committed_offset.load(Ordering::Acquire);
                    claim.accepted_cursor.store(range_start, Ordering::Release);
                    buffered = true;
                    match stream
                        .skip(range_start - latest_committed, &task.control)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => return Ok(SlotOutcome::Control),
                        Err(error) => {
                            ask_again(&shared, claim.id);
                            recover!(error, Failure::Broken);
                            break;
                        }
                    }
                }
                Ok(StreamSegmentEnd::Recycled) => {
                    if claim.remaining() > 0 {
                        spare = Some((stream, body_end));
                        let wait = SPARE_WAIT
                            .max(Duration::from_secs_f64(shared.supervisor.ttfb_s() * 8.0))
                            .min(STALL_TIMEOUT);
                        task.halt = Halt {
                            monitor: Some(claim.monitor.clone()),
                            spare: Some((tokio::time::Instant::now() + wait, shared.clone())),
                        };
                    } else {
                        drop_cover(&shared, claim.id);
                    }
                    failures.clear();
                    break;
                }
                Ok(StreamSegmentEnd::Control) => return Ok(SlotOutcome::Control),
                Err(error) => {
                    ask_again(&shared, claim.id);
                    let latest_committed = claim.committed_offset.load(Ordering::Acquire);
                    if latest_committed > range_start {
                        failures.clear();
                    }
                    recover!(error, Failure::Broken);
                    break;
                }
            }
        }
    }
}

enum StreamSegmentEnd {
    /// `gap` passed between the headers and the first byte.
    Done {
        gap: Duration,
    },
    Recycled,
    Control,
}

#[allow(clippy::too_many_arguments)]
async fn stream_segment<S, B>(
    stream: &mut OpenStream<S>,
    task: &WorkerTask,
    claim: &ClaimedSlot,
    offset: u64,
    end: u64,
    overruns: bool,
    buffered: bool,
    counted_healthy: &mut bool,
) -> Result<StreamSegmentEnd, DownloadError>
where
    S: futures_util::Stream<Item = Result<B, DownloadError>> + Unpin,
    B: AsRef<[u8]>,
{
    let mut sink = PositionedSink::new(task.writer.clone(), offset, end)
        .with_coordination(
            claim.dynamic_end.clone(),
            claim.accepted_cursor.clone(),
            claim.committed_offset.clone(),
        )
        .with_overrunning_body(overruns);
    let shared = &task.shared;
    let monitor = &claim.monitor;
    let now = shared.clock.now_ms();
    if buffered {
        monitor.begin_buffered_body(now);
    } else {
        monitor.begin_body(now);
    }
    let mut last_progress = Instant::now();
    let mut marked_live = claim.proven_live.load(Ordering::Relaxed);
    let mut first = !buffered;
    let evict = || monitor.should_evict() && !shared.refused.load(Ordering::Relaxed);

    let result = stream
        .stream_into(
            &mut sink,
            &task.control,
            &evict,
            task.limiter.as_ref(),
            |n| {
                record_window_bytes(shared, n);
                if n > 0 {
                    monitor.on_bytes(n, shared.clock.now_ms());
                    if first {
                        first = false;
                        shared.supervisor.note_gap(monitor.first_byte_gap());
                    }
                    shared.received.fetch_add(n, Ordering::Relaxed);
                    if !marked_live {
                        marked_live = true;
                        claim.proven_live.store(true, Ordering::Release);
                        shared.work_notify.notify_waiters();
                    }
                    if !*counted_healthy {
                        *counted_healthy = true;
                        shared.healthy_workers.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if last_progress.elapsed() >= PROGRESS_INTERVAL {
                    emit_progress(task, true);
                    last_progress = Instant::now();
                }
            },
        )
        .await;

    let gap = Duration::from_millis(monitor.first_byte_gap());
    let recycled = monitor.reason() != EVICT_NONE
        && !(shared.refused.load(Ordering::Relaxed) && claim.remaining() == 0);
    if recycled && monitor.reason() == EVICT_COLLAPSE {
        // Keep the trial open for the next response.
        monitor.idle();
    } else {
        monitor.end_body(&shared.supervisor, shared.clock.now_ms());
    }

    match result {
        Ok(StreamEnd::Control(_outcome)) => {
            emit_progress(task, false);
            Ok(StreamSegmentEnd::Control)
        }
        Ok(StreamEnd::Exhausted { .. }) => {
            if recycled {
                Ok(StreamSegmentEnd::Recycled)
            } else {
                Ok(StreamSegmentEnd::Done { gap })
            }
        }
        Err(error) => Err(error),
    }
}

fn multi_reconnect_delay(
    attempt_1_based: u32,
    worker_slot: usize,
    retry_after: Option<Duration>,
) -> Duration {
    let base = reconnect_backoff(attempt_1_based);
    // Deterministic per-slot spread (0%..+30%) avoids lockstep thundering herd.
    let spread_pct = ((worker_slot as u64 * 7 + attempt_1_based as u64 * 13) % 31) as u64;
    let base_ms = base.as_millis() as u64;
    let jittered = Duration::from_millis(base_ms + (base_ms * spread_pct) / 100);
    match retry_after {
        Some(ra) => jittered.max(ra),
        None => jittered,
    }
}

enum Backoff {
    Over,
    Control,
    /// No retries left.
    Spent,
    Halted,
}

async fn try_segment_reconnect(
    task: &WorkerTask,
    halt: &Halt,
    error: &DownloadError,
    retry_after: Option<Duration>,
    short_reconnects: &mut u32,
) -> Backoff {
    if *short_reconnects >= RECONNECT_MAX || !is_passing(error) {
        return Backoff::Spent;
    }

    let next = *short_reconnects + 1;
    let delay = multi_reconnect_delay(next, task.worker_slot, retry_after);
    if halt.outlasts(delay) {
        return Backoff::Halted;
    }
    match task
        .halt
        .or(sleep_interruptible(&task.control, delay))
        .await
    {
        Some(Some(_)) => return Backoff::Control,
        Some(None) => {}
        None => return Backoff::Halted,
    }

    *short_reconnects = next;
    let total = task.shared.reconnects.fetch_add(1, Ordering::Relaxed) + 1;
    if task.shared.active.load(Ordering::Relaxed) <= 1 {
        emit_progress(task, false);
        (task.on_progress)(TransferEvent::Tick(reconnect_progress_tick(total)));
    } else {
        (task.on_progress)(TransferEvent::Tick(ProgressTick {
            reconnect_count: Some(total),
            ..Default::default()
        }));
    }
    Backoff::Over
}

fn reconnect_progress_tick(reconnect_count: u32) -> ProgressTick {
    ProgressTick {
        speed: Some(0),
        eta_secs: Some(0),
        reconnect_count: Some(reconnect_count),
        state_hint: Some(ProgressHint::Starting),
        ..Default::default()
    }
}

fn emit_progress(task: &WorkerTask, sample_window: bool) {
    let (downloaded, total, written) = {
        let state = lock_state(&task.shared.state);
        state.live_progress()
    };
    let remaining = total.saturating_sub(downloaded);
    let (speed, eta) = if sample_window {
        let Some((s, e)) = take_due_sample(&task.shared, remaining) else {
            // Another worker already published a sample within PROGRESS_INTERVAL.
            return;
        };
        if s == 0 {
            (Some(0), Some(0))
        } else {
            (Some(s), Some(e))
        }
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
        apply_commit_identity, IdentityCommit, MemoryIdentity, NoopIdentity, TestProgress,
    };
    use crate::download::segment::{Segment, MIN_SEGMENT_SIZE};
    use crate::download::transfer::run_transfer;
    use crate::download::verify::{sha256_hex, SHA256_EMPTY};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU8;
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
    fn reconnect_tick_zeros_speed_so_merge_cannot_keep_stale_live() {
        let live = ProgressTick {
            speed: Some(1_140_000),
            eta_secs: Some(40),
            ..Default::default()
        };
        let merged = live.merge(reconnect_progress_tick(3));
        assert_eq!(merged.speed, Some(0));
        assert_eq!(merged.eta_secs, Some(0));
        assert_eq!(merged.reconnect_count, Some(3));
        assert_eq!(merged.state_hint, Some(ProgressHint::Starting));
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
        let toasts: Vec<_> = progress
            .events()
            .iter()
            .filter_map(|event| match event {
                TransferEvent::Toast(msg) => Some(msg.clone()),
                _ => None,
            })
            .collect();
        assert!(
            toasts.is_empty(),
            "Range ignored on a fresh large file must not toast, got {toasts:?}"
        );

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
            state: Mutex::new(MultiState::from_map(&map, 1)),
            active: AtomicU32::new(0),
            healthy_workers: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            window_bytes: AtomicU64::new(0),
            dirty_bytes: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            window: Mutex::new(SpeedWindow {
                start: Instant::now(),
                eta: EtaSmoother::new(),
            }),
            work_notify: Notify::new(),
            cover_notify: Notify::new(),
            received: AtomicU64::new(0),
            clock: Clock::default(),
            supervisor: Supervisor::default(),
            route: Mutex::new(Route {
                url: url.clone(),
                ..Default::default()
            }),
            route_lock: tokio::sync::Mutex::new(()),
            identity: Mutex::default(),
            refused: AtomicBool::new(false),
            revival: Mutex::default(),
        });
        let task = WorkerTask {
            worker_slot: 0,
            initial_slot_id: Some(0),
            is_helper: false,
            job_url: url,
            primed: None,
            last_rate: 0.0,
            permit: None,
            retired: None,
            revived: false,
            trial_split: false,
            halt: Halt::default(),
            control: Arc::new(AtomicU8::new(0)),
            on_progress: Arc::new(|_: TransferEvent| {}),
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
        let client = crate::download::client::download_client().expect("client");
        let err = run_worker(client, task)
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
        let written = lock_state(&shared.state).snapshot_map().segments[0].written;
        assert_eq!(written, 0, "segment writer must not receive payload bytes");
        assert_eq!(
            std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0),
            0,
            "SegmentFileWriter::open can leave an empty file; the claim is no payload bytes"
        );
    }

    /// Three segments. The body of the first carries all of them. The second
    /// has no answer yet and the third was already handed to that body.
    async fn takeover_behind_unanswered(refused: bool) -> Vec<u64> {
        let dir = std::env::temp_dir().join(format!("rusticdl-cover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let writer = Arc::new(SegmentFileWriter::open(&dir.join("out.bin.part")).unwrap());
        let segments = (0..3u64)
            .map(|i| Segment {
                index: i as u32,
                start: i * 100,
                end: i * 100 + 99,
                written: if i == 0 { 100 } else { 0 },
                state: SegmentState::Pending,
            })
            .collect();
        let map = SegmentMap {
            total_bytes: 300,
            segment_count: 3,
            segments,
            preallocated: false,
        };
        let mut state = MultiState::from_map(&map, 3);
        state.slots[0].claim();
        state.slots[0].cover = Some(299);
        state.slots[0].expected = false;
        state.slots[1].claim();
        state.slots[1].expected = true;
        state.slots[2].orphan_of = Some(0);
        if refused {
            state.refused = Some(download_error(
                FailureCategory::Http,
                "Download failed with HTTP 410 Gone.".into(),
                false,
            ));
        }
        let url = "http://127.0.0.1:9/file.bin".to_string();
        let shared = Arc::new(SharedMulti {
            state: Mutex::new(state),
            active: AtomicU32::new(0),
            healthy_workers: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            window_bytes: AtomicU64::new(0),
            dirty_bytes: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            window: Mutex::new(SpeedWindow {
                start: Instant::now(),
                eta: EtaSmoother::new(),
            }),
            work_notify: Notify::new(),
            cover_notify: Notify::new(),
            received: AtomicU64::new(0),
            clock: Clock::default(),
            supervisor: Supervisor::default(),
            route: Mutex::new(Route {
                url: url.clone(),
                ..Default::default()
            }),
            route_lock: tokio::sync::Mutex::new(()),
            identity: Mutex::default(),
            refused: AtomicBool::new(refused),
            revival: Mutex::default(),
        });
        let task = WorkerTask {
            worker_slot: 0,
            initial_slot_id: None,
            is_helper: false,
            job_url: url,
            primed: None,
            last_rate: 0.0,
            permit: None,
            retired: None,
            revived: false,
            trial_split: false,
            halt: Halt::default(),
            control: Arc::new(AtomicU8::new(0)),
            on_progress: Arc::new(|_: TransferEvent| {}),
            handoff: None,
            limiter: GlobalBandwidthLimiter::new(None),
            budget: ConnectionBudget::new(32, 8),
            writer,
            shared: shared.clone(),
            validators: ContentValidators::default(),
        };
        let mut next = std::pin::pin!(next_covered(&task, 0, 100, 299));
        // One poll decides on the state as it is.
        if let Some(taken) = futures_util::FutureExt::now_or_never(next.as_mut()) {
            return taken.into_iter().map(|t| t.id).collect();
        }
        {
            let mut state = lock_state(&shared.state);
            let slot = &mut state.slots[1];
            slot.claimed = false;
            slot.expected = false;
            slot.orphan_of = Some(0);
        }
        shared.cover_notify.notify_waiters();
        let first = next.await.expect("a slot to fill");
        let second = next_covered(&task, first.id, 200, 299)
            .await
            .expect("a slot to fill");
        vec![first.id, second.id]
    }

    #[tokio::test]
    async fn r3_n4_takeover_waits_for_earlier_unanswered_segment() {
        assert_eq!(takeover_behind_unanswered(false).await, [1, 2]);
    }

    #[tokio::test]
    async fn r3_n4_refused_takeover_waits_for_earlier_unanswered_segment() {
        assert_eq!(takeover_behind_unanswered(true).await, [1, 2]);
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

    #[test]
    fn multi_reconnect_delay_spreads_workers_and_respects_retry_after() {
        let d0 = multi_reconnect_delay(1, 0, None);
        let d1 = multi_reconnect_delay(1, 1, None);
        let d2 = multi_reconnect_delay(1, 2, None);
        assert!(d0 >= Duration::from_millis(200));
        assert_ne!(d0, d1, "adjacent workers should jitter apart");
        assert_ne!(d1, d2, "adjacent workers should jitter apart");

        let honored = multi_reconnect_delay(1, 0, Some(Duration::from_secs(5)));
        assert_eq!(honored, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn work_stealing_rescues_slow_segment_and_assembles_exact_file() {
        let total = 8 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| ((i * 31 + 7) % 251) as u8).collect();
        let expected_sha = sha256_hex(&body);
        let range_gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let range_gets_srv = range_gets.clone();
        let payload = Arc::new(body.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let payload = payload.clone();
                let range_gets = range_gets_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut collected = Vec::new();
                    loop {
                        let n = match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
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
                        return;
                    }
                    let Some((start, end_opt)) = parse_test_range(&req) else {
                        return;
                    };
                    let start = start as usize;
                    let end = end_opt.map(|e| e as usize).unwrap_or(payload.len() - 1);
                    let is_probe = start == end && start <= 1;
                    if !is_probe {
                        range_gets.fetch_add(1, Ordering::Relaxed);
                    }
                    let slice = &payload[start..=end];
                    let reply = format!(
                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        payload.len(),
                        slice.len()
                    );
                    if socket.write_all(reply.as_bytes()).await.is_err() {
                        return;
                    }
                    // Throttle ONLY the initial segment 0 request (start == 0 and length > 1).
                    // Stolen sub-segments (start > 0) serve at full speed!
                    if start == 0 && !is_probe {
                        for chunk in slice.chunks(32 * 1024) {
                            if socket.write_all(chunk).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(35)).await;
                        }
                    } else {
                        let _ = socket.write_all(slice).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("rusticdl-steal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let mut job = Job::new(
            format!("http://{addr}/file.bin"),
            "out.bin".into(),
            target.clone(),
            temp,
        );
        job.expected_sha256 = Some(expected_sha);

        let ctx = test_ctx(job, Arc::new(|_| {}), None, 4);
        let outcome = tokio::time::timeout(Duration::from_secs(15), run_transfer(ctx))
            .await
            .expect("work stealing must finish promptly")
            .expect("transfer must succeed with valid sha256");
        server.abort();

        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);
        assert!(
            range_gets.load(Ordering::Relaxed) > 4,
            "expected dynamic work-stealing to split slow segment (>4 GETs), got {}",
            range_gets.load(Ordering::Relaxed)
        );
    }

    #[tokio::test]
    async fn adaptive_concurrency_backoff_completes_under_host_429_cap() {
        let total = 4 * MIN_SEGMENT_SIZE as usize;
        let body: Vec<u8> = (0..total).map(|i| ((i * 19 + 5) % 251) as u8).collect();
        let payload = Arc::new(body.clone());
        let in_flight_body = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rejected_429 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let in_flight_srv = in_flight_body.clone();
        let rejected_srv = rejected_429.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let payload = payload.clone();
                let in_flight = in_flight_srv.clone();
                let rejected = rejected_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut collected = Vec::new();
                    loop {
                        let n = match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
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
                        return;
                    }
                    let Some((start, end_opt)) = parse_test_range(&req) else {
                        return;
                    };
                    let start = start as usize;
                    let end = end_opt.map(|e| e as usize).unwrap_or(payload.len() - 1);
                    let is_probe = start == end && start <= 1;
                    if !is_probe {
                        let prev = in_flight.fetch_add(1, Ordering::AcqRel);
                        if prev >= 2 {
                            in_flight.fetch_sub(1, Ordering::AcqRel);
                            rejected.fetch_add(1, Ordering::Relaxed);
                            let reply = "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                            let _ = socket.write_all(reply.as_bytes()).await;
                            let _ = socket.shutdown().await;
                            return;
                        }
                    }
                    let slice = &payload[start..=end];
                    let reply = format!(
                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        payload.len(),
                        slice.len()
                    );
                    if socket.write_all(reply.as_bytes()).await.is_ok() {
                        if !is_probe {
                            // Hold accepted body streams briefly so excess connections reliably hit the 2-conn cap.
                            for chunk in slice.chunks(128 * 1024) {
                                if socket.write_all(chunk).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        } else {
                            let _ = socket.write_all(slice).await;
                        }
                    }
                    if !is_probe {
                        in_flight.fetch_sub(1, Ordering::AcqRel);
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("rusticdl-429-cap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let job = Job::new(
            format!("http://{addr}/file.bin"),
            "out.bin".into(),
            target.clone(),
            temp,
        );

        // Request 4 segments against a host that strictly allows only 2 concurrent streams.
        let ctx = test_ctx(job, Arc::new(|_| {}), None, 4);
        let outcome = tokio::time::timeout(Duration::from_secs(15), run_transfer(ctx))
            .await
            .expect("adaptive backoff must finish without hanging")
            .expect("transfer must succeed despite 429 cap on excess connections");
        server.abort();

        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::read(&target).unwrap(), body);
        assert!(
            rejected_429.load(Ordering::Relaxed) > 0,
            "server should have rejected excess connections with 429"
        );
    }

    #[tokio::test]
    async fn high_throughput_multi_segment_transfer_integrity() {
        let total = 32 * 1024 * 1024usize;
        let body: Vec<u8> = (0..total).map(|i| ((i * 13 + 3) % 251) as u8).collect();
        let expected_sha = sha256_hex(&body);
        let payload = Arc::new(body);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let _ = socket.set_nodelay(true);
                let payload = payload.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut collected = Vec::new();
                    loop {
                        let n = match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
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
                        return;
                    }
                    let Some((start, end_opt)) = parse_test_range(&req) else {
                        return;
                    };
                    let start = start as usize;
                    let end = end_opt.map(|e| e as usize).unwrap_or(payload.len() - 1);
                    let slice = &payload[start..=end];
                    let reply = format!(
                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        payload.len(),
                        slice.len()
                    );
                    if socket.write_all(reply.as_bytes()).await.is_ok() {
                        let _ = socket.write_all(slice).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("rusticdl-thru-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TestDir(dir.clone());
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let mut job = Job::new(
            format!("http://{addr}/big.bin"),
            "out.bin".into(),
            target.clone(),
            temp,
        );
        job.expected_sha256 = Some(expected_sha);

        let started = Instant::now();
        let ctx = test_ctx(job, Arc::new(|_| {}), None, 8);
        let outcome = run_transfer(ctx).await.expect("32 MiB multi transfer");
        let elapsed = started.elapsed();
        server.abort();

        assert!(matches!(outcome, DownloadOutcome::Completed));
        assert_eq!(std::fs::metadata(&target).unwrap().len(), total as u64);
        eprintln!(
            "32 MiB 8-segment loopback transfer + SHA-256 verify finished in {:?} ({:.1} MiB/s)",
            elapsed,
            (total as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(0.0001)
        );
    }
}
