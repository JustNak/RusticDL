use reqwest::header::{ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_RANGE, ETAG, LAST_MODIFIED};
use reqwest::StatusCode;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU8;
#[cfg(any(test, windows, target_os = "linux"))]
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::bandwidth::GlobalBandwidthLimiter;
use super::body::{
    is_incomplete_download, is_lengthless_eof, is_remote_size_mismatch, reject_encoded_body,
    remote_size_changed_error, stream_body, AppendSink, BodySink, CountingSink, StreamEnd,
};
use super::client::download_client;
use super::conn_budget::host_key_for_budget;
#[cfg(any(test, windows, target_os = "linux"))]
use super::conn_budget::ConnectionBudget;
#[cfg(any(test, windows, target_os = "linux"))]
use super::engine::EngineRuntimeConfig;
use super::eta::EtaSmoother;
use super::fetch::{
    content_range_size_mismatch, fetch_traced, missing_content_range_error, sleep_interruptible,
    Charge, FetchRequest, RangeSpec, RangeStatus, STALL_TIMEOUT,
};
use super::filesystem::{
    clear_rejected_partial, ensure_parent_directory, metadata_len, move_to_final_path,
    parse_content_disposition_filename, remove_partial, sanitize_filename, RejectedPartialClear,
};
use super::handoff::session_url_after_auth_denied;
#[cfg(any(windows, target_os = "linux"))]
use super::handoff::HandoffAuth;
use super::job::{
    download_error, ContentValidators, DownloadError, DownloadOutcome, FailureCategory, Job,
};
#[cfg(any(test, windows, target_os = "linux"))]
use super::progress::NoopIdentity;
use super::progress::{
    CommitIdentity, IdentityCommit, MapUpdate, ProgressHint, ProgressTick, TransferEvent,
    TransferEventCallback,
};
use super::resume::{resume_oracle, ResumeOracle};
use super::verify::verify_sha256_if_expected;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(400);

const IGNORED_RANGE_PARTIAL_KEPT: &str =
    "Server ignored Range; partial kept. Use Restart to download from zero.";

pub(crate) const RECONNECT_MAX: u32 = 12;
pub(crate) const RECONNECT_BASE: Duration = Duration::from_millis(200);
pub(crate) const RECONNECT_CAP: Duration = Duration::from_secs(8);
/// Full-file restarts when the server rejects or ignores Range. Not reset by
/// byte progress — a host that never honors Range must not spin forever.
const FRESH_RESTART_MAX: u32 = 6;
/// A single 416 is often a proxy glitch. Retry the same offset this many
/// times before throwing away a partial.
const RANGE_REJECT_BEFORE_RESTART: u32 = 2;
/// How many same-validator lengthless bodies may disagree with the candidate
/// before this attempt stops. One disagreement is reconnected so a following
/// 416 can still confirm the bytes already saved.
const LENGTHLESS_MISMATCH_BEFORE_GIVEUP: u32 = 1;
/// A 206 slice at least this long is continued at once. Tiny slices keep the
/// reconnect backoff so a server dripping bytes cannot cause a request storm.
const MIN_CONTINUED_SLICE: u64 = 16 * 1024;
/// How often one attempt may go back to `job.url` for a fresh redirect target.
const MAX_REDIRECT_REFRESHES: u32 = 8;

const FULL_REPLACE_NOTICE: &str =
    "Remote file changed or server ignored resume; restarting download from the beginning.";

pub use super::context::TransferContext;
pub(crate) use super::fetch::control_outcome;
pub use super::fetch::store_control;

#[cfg(any(windows, target_os = "linux"))]
pub async fn run_http_download(
    job: &Job,
    limiter: Arc<GlobalBandwidthLimiter>,
    control: Arc<AtomicU8>,
    on_progress: TransferEventCallback,
    handoff_auth: Option<&HandoffAuth>,
) -> Result<DownloadOutcome, DownloadError> {
    let config = EngineRuntimeConfig::default();
    let mut ctx = TransferContext::from_runtime(
        job.clone(),
        control,
        on_progress,
        handoff_auth.cloned(),
        limiter,
        ConnectionBudget::new(
            config.max_total_connections,
            config.max_connections_per_host,
        ),
        Arc::new(NoopIdentity),
        &config,
    );
    run_http_download_with_ctx(&mut ctx).await
}

pub async fn run_http_download_with_ctx(
    ctx: &mut TransferContext,
) -> Result<DownloadOutcome, DownloadError> {
    ensure_parent_directory(&ctx.job.target_path)
        .await
        .map_err(|message| download_error(FailureCategory::Disk, message, false))?;

    let client = download_client()?;

    apply_preflight(ctx).await;

    if let Some(outcome) = control_outcome(&ctx.control) {
        return Ok(outcome);
    }

    // A rejected `.part` is not a resume point, for a single stream or a
    // segment map. Delete and truncate can both fail and leave that length
    // on disk; the next attempt still starts at 0 and truncates on open.
    // A partial this engine did not reject still resumes from the file.
    let mut existing_bytes = if ctx.job.rejected_partial {
        0
    } else {
        match resume_oracle(&ctx.job) {
            ResumeOracle::FreshSingle | ResumeOracle::LegacySingle => {
                metadata_len(&ctx.job.temp_path).await.unwrap_or(0)
            }
            ResumeOracle::Multi { .. } => {
                return Err(download_error(
                    FailureCategory::Resume,
                    "Multi-connection partial; single-stream resume is not supported. Use Restart."
                        .into(),
                    false,
                ));
            }
            ResumeOracle::RestartRequired => {
                return Err(download_error(
                    FailureCategory::Resume,
                    "Multi-part incomplete; Restart required.".into(),
                    false,
                ));
            }
        }
    };

    // The GET opened while planning is this loop's first response.
    let mut opened = ctx.direct.take_single();
    if existing_bytes > 0 {
        opened = None;
    }
    let (held_permit, mut opened) = match opened {
        Some(body) => (Some(body.permit), Some(body.result)),
        None => (None, None),
    };
    let host = host_key_for_budget(&ctx.resolved_url);
    let permit = match held_permit {
        Some(permit) => permit,
        None => match ctx
            .conn_budget
            .acquire_interruptible(&host, &ctx.control)
            .await
        {
            Ok(permit) => permit,
            Err(outcome) => return Ok(outcome),
        },
    };
    let mut permit = Some(permit);
    let budget = ctx.conn_budget.clone();

    let job_url = ctx.job.url.clone();
    let mut current_url = ctx.resolved_url.clone();
    let mut validators = ctx.job.validators.clone();
    let mut target_path = ctx.job.target_path.clone();
    let mut temp_path = ctx.job.temp_path.clone();
    let mut filename = ctx.job.filename.clone();
    let mut transfer_format_version = ctx.job.transfer_format_version;
    let mut total_bytes: u64 = ctx.job.total_bytes;
    let mut resume_supported = ctx.job.resume_supported;

    let mut short_reconnects: u32 = 0;
    let mut fresh_restarts: u32 = 0;
    let mut range_rejects: u32 = 0;
    // Set when ETag or Last-Modified changes and the new response has no size.
    // The previous entity length must not cap or reject the replacement.
    let mut known_size_retired = false;
    // Length of a lengthless full body saved after the validators changed.
    // A clean close is not the end of the file; a later 416, 206, or a second
    // full body of this length is.
    let mut lengthless_candidate = pending_lengthless_confirm(&ctx.job, existing_bytes);
    if lengthless_candidate.is_some() {
        known_size_retired = true;
    }
    let mut length_mismatches: u32 = 0;
    let mut cumulative_reconnects = ctx.job.reconnect_count;
    let reconnect_baseline = ctx.job.reconnect_count;
    // One remint from job.url after a 401 on a burned Inst-FS / Drive hop.
    let mut replayed_session = false;
    let mut redirect_refreshes: u32 = 0;
    let mut head_only_size = ctx.direct.head_only_size.take();
    let mut last_progress = Instant::now();
    let mut window_start = last_progress;
    let mut window_bytes: u64 = 0;
    let mut eta_smoother = EtaSmoother::new();
    // True right after a complete but capped 206 slice.
    let mut continuing_slice = false;
    // Offset after a complete `bytes a-b/*` slice. A 416 there ends the file.
    let mut open_ended_at: Option<u64> = None;

    let control = ctx.control.clone();
    let on_progress = ctx.on_progress.clone();
    let committer = ctx.committer.clone();
    let handoff_auth = ctx.handoff_auth.clone();
    let limiter = ctx.limiter.clone();
    let occupied_paths = ctx.occupied_paths.clone();
    let original_filename = ctx.job.filename.clone();

    loop {
        if let Some(outcome) = control_outcome(&control) {
            return Ok(outcome);
        }

        let trace = ctx.direct.trace.clone();
        let fetch_result = match opened.take() {
            Some(result) => result,
            None => {
                fetch_traced(
                    FetchRequest {
                        client: &client,
                        job_url: &job_url,
                        url: &current_url,
                        range: RangeSpec::Open {
                            start: existing_bytes,
                        },
                        validators: &validators,
                        handoff: handoff_auth.as_ref(),
                        follow_redirects: true,
                        control: &control,
                        header_timeout: STALL_TIMEOUT,
                    },
                    None,
                    Some(Charge {
                        budget: &budget,
                        permit: &mut permit,
                    }),
                    &trace,
                )
                .await
            }
        };
        let was_continuing = std::mem::take(&mut continuing_slice);
        let after_open_slice = open_ended_at == Some(existing_bytes);

        let (response, final_url, range_status, retry_after) = match fetch_result {
            Ok(outcome) => (
                outcome.response,
                outcome.final_url,
                outcome.status,
                outcome.retry_after,
            ),
            Err(error) => {
                if let Some(outcome) = control_outcome(&control) {
                    return Ok(outcome);
                }
                // Reconnect to the target that failed, as after a 5xx there.
                if let Some(target) = trace.target() {
                    current_url = target;
                    ctx.resolved_url = current_url.clone();
                }
                match prepare_reconnect(
                    &error,
                    short_reconnects,
                    None,
                    existing_bytes,
                    resume_supported,
                    transfer_format_version,
                    !ctx.job.rejected_partial,
                    &temp_path,
                    &control,
                    &on_progress,
                    &mut cumulative_reconnects,
                )
                .await
                {
                    ReconnectAction::Retry { offset } => {
                        short_reconnects += 1;
                        existing_bytes = offset;
                        continue;
                    }
                    ReconnectAction::Control(outcome) => return Ok(outcome),
                    ReconnectAction::GiveUp => {
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(error);
                    }
                }
            }
        };
        // A redirect target that served bytes and now refuses has usually
        // expired. Ask the original URL for a fresh one.
        let expired_target = current_url != job_url
            && !trace.reasked()
            && existing_bytes > 0
            && redirect_refreshes < MAX_REDIRECT_REFRESHES
            && matches!(
                range_status,
                RangeStatus::AuthDenied { .. }
                    | RangeStatus::Other {
                        status: StatusCode::GONE | StatusCode::NOT_FOUND,
                        ..
                    }
            );
        if expired_target && !replayed_session {
            replayed_session = true;
            redirect_refreshes += 1;
            current_url = job_url.clone();
            ctx.resolved_url = current_url.clone();
            drop(response);
            continue;
        }
        if let RangeStatus::AuthDenied { status } = range_status {
            if let Some(replay) = session_url_after_auth_denied(
                &job_url,
                &final_url,
                handoff_auth.as_ref(),
                replayed_session,
            ) {
                replayed_session = true;
                redirect_refreshes += 1;
                current_url = replay.to_string();
                ctx.resolved_url = current_url.clone();
                drop(response);
                continue;
            }
            return Err(http_status_error(status, false));
        }

        current_url = final_url;
        ctx.resolved_url = current_url.clone();

        if let Some(outcome) = control_outcome(&control) {
            return Ok(outcome);
        }

        let mut full_replace = false;
        let mut replaced_head_identity = false;
        if !matches!(
            range_status,
            RangeStatus::Other {
                retryable: true,
                ..
            }
        ) {
            open_ended_at = None;
        }
        // `bytes a-b/*`: this slice says nothing about where the file ends.
        let open_slice_end = match &range_status {
            RangeStatus::Partial {
                start,
                end,
                total: None,
            } if *start == existing_bytes && end >= start => end.checked_add(1),
            _ => None,
        };
        let slice_end = match &range_status {
            RangeStatus::Partial {
                start,
                end,
                total: None,
            } if *start == existing_bytes && continues_at_once(*start, *end) => end.checked_add(1),
            RangeStatus::Partial {
                start,
                end,
                total: Some(total),
            } if *start == existing_bytes
                && continues_at_once(*start, *end)
                && end.saturating_add(1) < *total =>
            {
                end.checked_add(1)
            }
            _ => None,
        };
        // Offset after every byte this 206 promised.
        let promised_end = match &range_status {
            RangeStatus::Partial { start, end, .. } if *start == existing_bytes && end >= start => {
                end.checked_add(1)
            }
            _ => None,
        };
        let range_total = match &range_status {
            RangeStatus::RangeNotSatisfiable { at } => {
                // The slices ran out exactly here.
                if after_open_slice
                    && existing_bytes > 0
                    && unsatisfied_content_range_total(response.headers())
                        .is_none_or(|total| total == existing_bytes)
                    && !resume_identity_mismatch(
                        &validators,
                        &content_validators_from_headers(response.headers(), 0),
                    )
                {
                    return finish_downloaded_entity(
                        ctx,
                        &temp_path,
                        &target_path,
                        existing_bytes,
                        existing_bytes,
                        resume_supported,
                    )
                    .await;
                }
                // The candidate body closed cleanly and this 416 names that
                // same length. The 416 must repeat every saved validator.
                // A missing ETag or Last-Modified does not prove the bytes.
                if lengthless_candidate == Some(existing_bytes)
                    && existing_bytes > 0
                    && unsatisfied_content_range_total(response.headers()) == Some(existing_bytes)
                    && validators_confirmed(
                        &validators,
                        &content_validators_from_headers(response.headers(), 0),
                    )
                {
                    return finish_downloaded_entity(
                        ctx,
                        &temp_path,
                        &target_path,
                        existing_bytes,
                        existing_bytes,
                        resume_supported,
                    )
                    .await;
                }
                // Keep the partial across a transient 416. Only discard it
                // after the same offset has been rejected and a retry is
                // actually starting — pause and give-up must not wipe it.
                let keep_partial =
                    existing_bytes > 0 && range_rejects < RANGE_REJECT_BEFORE_RESTART;
                if keep_partial {
                    range_rejects = range_rejects.saturating_add(1);
                } else {
                    fresh_restarts = fresh_restarts.saturating_add(1);
                    if fresh_restarts > FRESH_RESTART_MAX {
                        let error = download_error(
                            FailureCategory::Resume,
                            format!(
                                "Server rejected resume at {at} bytes. Use Restart to download from zero."
                            ),
                            true,
                        );
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(error);
                    }
                }
                let error = download_error(
                    FailureCategory::Http,
                    format!("Server rejected resume at {at} bytes; retrying."),
                    true,
                );
                match prepare_reconnect(
                    &error,
                    short_reconnects,
                    retry_after,
                    existing_bytes,
                    true,
                    transfer_format_version,
                    !ctx.job.rejected_partial,
                    &temp_path,
                    &control,
                    &on_progress,
                    &mut cumulative_reconnects,
                )
                .await
                {
                    ReconnectAction::Retry { offset } => {
                        short_reconnects += 1;
                        if keep_partial {
                            existing_bytes = offset;
                        } else {
                            let _ = tokio::fs::remove_file(&temp_path).await;
                            existing_bytes = 0;
                        }
                        continue;
                    }
                    ReconnectAction::Control(outcome) => return Ok(outcome),
                    ReconnectAction::GiveUp => {
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(download_error(
                            FailureCategory::Resume,
                            format!(
                                "Server rejected resume at {at} bytes. Use Restart to download from zero."
                            ),
                            true,
                        ));
                    }
                }
            }
            RangeStatus::AuthDenied { status } => {
                return Err(http_status_error(*status, false));
            }
            RangeStatus::Other { status, retryable } => {
                let error = if *status == StatusCode::PARTIAL_CONTENT && existing_bytes > 0 {
                    missing_content_range_error()
                } else {
                    http_status_error(*status, *retryable)
                };
                if let Some(outcome) = control_outcome(&control) {
                    return Ok(outcome);
                }
                if error.retryable {
                    match prepare_reconnect(
                        &error,
                        short_reconnects,
                        retry_after,
                        existing_bytes,
                        resume_supported,
                        transfer_format_version,
                        !ctx.job.rejected_partial,
                        &temp_path,
                        &control,
                        &on_progress,
                        &mut cumulative_reconnects,
                    )
                    .await
                    {
                        ReconnectAction::Retry { offset } => {
                            short_reconnects += 1;
                            existing_bytes = offset;
                            continue;
                        }
                        ReconnectAction::Control(outcome) => return Ok(outcome),
                        ReconnectAction::GiveUp => {
                            checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                            return Err(error);
                        }
                    }
                }
                checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                return Err(error);
            }
            RangeStatus::RedirectWhenPinned => {
                return Err(download_error(
                    FailureCategory::Network,
                    "Unexpected redirect on segment request.".into(),
                    true,
                ));
            }
            RangeStatus::FullEntityWhenRangeRequested => {
                // A server that never advertised ranges answered the speculative
                // Range with the whole entity. Streaming that 200 deletes the
                // .part first; if the new body also dies, the offset is gone.
                if !resume_supported && existing_bytes > 0 {
                    if let Some(outcome) = control_outcome(&control) {
                        return Ok(outcome);
                    }
                    let error = download_error(
                        FailureCategory::Resume,
                        IGNORED_RANGE_PARTIAL_KEPT.into(),
                        false,
                    );
                    checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                    return Err(error);
                }
                // This 200 would replace the partial. An encoded body is not
                // that file, even when its Content-Length matches.
                reject_encoded_body(response.headers())?;
                // This 200 answered a Range request. It may carry a new size only
                // when ETag or Last-Modified says the resource changed. Reject a
                // conflicting Content-Length before the partial is deleted.
                let announced_length = response.content_length();
                let expected_size = known_expected_size(total_bytes, &validators);
                let identity_changed = resume_identity_mismatch(
                    &validators,
                    &content_validators_from_headers(response.headers(), 0),
                );
                if !identity_changed {
                    if let Some((actual, expected)) = content_length_size_mismatch(
                        StatusCode::OK,
                        announced_length,
                        expected_size,
                    ) {
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(remote_size_changed_error(actual, expected));
                    }
                    // Absent validators are not a mismatch, and they are not
                    // proof either. A lengthless 200 may confirm the candidate
                    // only when it repeats the saved validators and the length.
                    // It must not delete the `.part`.
                    if announced_length.is_none()
                        && (known_size_retired || lengthless_candidate.is_some())
                    {
                        if lengthless_candidate == Some(existing_bytes) && existing_bytes > 0 {
                            let repeated = if validators_confirmed(
                                &validators,
                                &content_validators_from_headers(response.headers(), 0),
                            ) {
                                confirm_repeated_lengthless_body(
                                    response,
                                    existing_bytes,
                                    &control,
                                    limiter.as_ref(),
                                )
                                .await
                            } else {
                                drop(response);
                                RepeatedBody::Differs
                            };
                            let decision = match repeated {
                                RepeatedBody::Matches => RepeatedDecision::Complete,
                                RepeatedBody::Differs => {
                                    length_mismatches = length_mismatches.saturating_add(1);
                                    if length_mismatches > LENGTHLESS_MISMATCH_BEFORE_GIVEUP {
                                        RepeatedDecision::Stop(Err(ignored_range_partial_kept()))
                                    } else {
                                        // One reconnect can still confirm the candidate.
                                        // This signal stays retryable; the worker only
                                        // sees the terminal error below.
                                        RepeatedDecision::Retry(
                                            ignored_range_partial_kept_reconnect(),
                                        )
                                    }
                                }
                                RepeatedBody::Control(outcome) => {
                                    RepeatedDecision::Stop(Ok(outcome))
                                }
                                RepeatedBody::Failed(error) => {
                                    if let Some(outcome) = control_outcome(&control) {
                                        RepeatedDecision::Stop(Ok(outcome))
                                    } else {
                                        RepeatedDecision::Retry(error)
                                    }
                                }
                            };
                            match decision {
                                RepeatedDecision::Complete => {
                                    return finish_downloaded_entity(
                                        ctx,
                                        &temp_path,
                                        &target_path,
                                        existing_bytes,
                                        existing_bytes,
                                        resume_supported,
                                    )
                                    .await;
                                }
                                RepeatedDecision::Stop(Ok(outcome)) => return Ok(outcome),
                                RepeatedDecision::Stop(Err(error)) => {
                                    checkpoint_partial(ctx, existing_bytes, 0).await;
                                    return Err(error);
                                }
                                RepeatedDecision::Retry(error) => {
                                    match prepare_reconnect(
                                        &error,
                                        short_reconnects,
                                        None,
                                        existing_bytes,
                                        true,
                                        transfer_format_version,
                                        !ctx.job.rejected_partial,
                                        &temp_path,
                                        &control,
                                        &on_progress,
                                        &mut cumulative_reconnects,
                                    )
                                    .await
                                    {
                                        ReconnectAction::Retry { offset } => {
                                            short_reconnects += 1;
                                            existing_bytes = offset;
                                            continue;
                                        }
                                        ReconnectAction::Control(outcome) => return Ok(outcome),
                                        ReconnectAction::GiveUp => {
                                            checkpoint_partial(ctx, existing_bytes, 0).await;
                                            return Err(terminal_ignored_range(error));
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(outcome) = control_outcome(&control) {
                            return Ok(outcome);
                        }
                        let error = download_error(
                            FailureCategory::Resume,
                            IGNORED_RANGE_PARTIAL_KEPT.into(),
                            false,
                        );
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(error);
                    }
                }
                fresh_restarts = fresh_restarts.saturating_add(1);
                if fresh_restarts > FRESH_RESTART_MAX {
                    let error = download_error(
                        FailureCategory::Network,
                        "Server ignored resume too many times on an unstable connection.".into(),
                        true,
                    );
                    checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                    return Err(error);
                }
                existing_bytes = 0;
                full_replace = true;
                let _ = tokio::fs::remove_file(&temp_path).await;
                None
            }
            RangeStatus::Partial { start, total, .. } => {
                fresh_restarts = 0;
                range_rejects = 0;
                if *start != existing_bytes {
                    return Err(download_error(
                        FailureCategory::Resume,
                        format!(
                            "Unexpected resume range (got start {start}, expected {existing_bytes}). Use Restart."
                        ),
                        false,
                    ));
                }
                if existing_bytes > 0 {
                    let incoming = content_validators_from_headers(response.headers(), 0);
                    if resume_identity_mismatch(&validators, &incoming) {
                        return Err(download_error(
                            FailureCategory::Resume,
                            "Remote content identity changed (ETag or Last-Modified). Use Restart."
                                .into(),
                            false,
                        ));
                    }
                }
                *total
            }
            RangeStatus::OkFromZero => {
                // The from-zero body is a new partial. One later 416 must not
                // see the counter left at the discard threshold.
                range_rejects = 0;
                None
            }
        };

        let http_status = response.status();
        resume_supported = http_status == StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().contains("bytes"))
            || resume_supported;

        // Captured before Content-Length is allowed to replace the running total.
        // HEAD and a stored expected_size both land here; a later 200 must not
        // quietly adopt a different entity size. A ranged restart may adopt a
        // new size only when ETag or Last-Modified says the resource changed.
        let announced_length = response.content_length();
        let mut expected_size = known_expected_size(total_bytes, &validators);
        let accept_new_size = full_replace
            && resume_identity_mismatch(
                &validators,
                &content_validators_from_headers(response.headers(), 0),
            );
        // Before the size check, and before `AppendSink::open`. A gzip GET
        // whose Content-Length matches HEAD must not be stored, and a gzip
        // GET whose length disagrees must name the coding. A 206 that already
        // holds a prefix keeps that count, the same as the other failures here.
        if let Err(error) = reject_encoded_body(response.headers()) {
            checkpoint_partial(ctx, existing_bytes, total_bytes).await;
            return Err(error);
        }
        // Only HEAD vouched for the expected size. Let a `Content-Range` total
        // settle the disagreement before failing the download.
        if let Some(head_size) = head_only_size.take() {
            // Some servers answer a plain GET with a 206 that names the total.
            let mismatch = content_range_size_mismatch(range_total, expected_size).or_else(|| {
                content_length_size_mismatch(http_status, announced_length, expected_size)
            });
            if let Some((actual, expected)) = mismatch {
                use super::preflight::SizeCheck;
                // With no bytes on disk, a size an earlier attempt stored
                // under the same identity is no better than this HEAD's.
                let same_identity = expected == head_size
                    || !resume_identity_mismatch(
                        &validators,
                        &content_validators_from_headers(response.headers(), 0),
                    );
                if existing_bytes == 0 && same_identity && actual > 0 && current_url == job_url {
                    let checked = if range_total.is_some() {
                        match range_status {
                            RangeStatus::Partial { end, .. } if end < actual => {
                                SizeCheck::Total(actual)
                            }
                            _ => SizeCheck::NoTotal,
                        }
                    } else {
                        super::preflight::confirm_total_with_range(
                            &client,
                            &job_url,
                            &current_url,
                            handoff_auth.as_ref(),
                            &control,
                        )
                        .await
                    };
                    if let Some(outcome) = control_outcome(&control) {
                        return Ok(outcome);
                    }
                    if checked == SizeCheck::Unanswered {
                        return Err(download_error(
                            FailureCategory::Network,
                            format!(
                                "Could not confirm the file size ({actual} bytes vs {expected} from HEAD). Try again."
                            ),
                            true,
                        ));
                    }
                    if checked == SizeCheck::Total(actual) {
                        expected_size = Some(actual);
                        validators = content_validators_from_headers(response.headers(), actual);
                        ctx.job.total_bytes = actual;
                        ctx.job.validators = validators.clone();
                        replaced_head_identity = true;
                    }
                }
            }
        }
        if !accept_new_size {
            if let Some((total, expected)) =
                content_range_size_mismatch(range_total, validators.expected_size)
            {
                return Err(remote_size_changed_error(total, expected));
            }
            if let Some((actual, expected)) =
                content_length_size_mismatch(http_status, announced_length, expected_size)
            {
                return Err(remote_size_changed_error(actual, expected));
            }
        }

        total_bytes = announced_length
            .map(|len| {
                if http_status == StatusCode::PARTIAL_CONTENT {
                    existing_bytes.saturating_add(len)
                } else {
                    len
                }
            })
            .unwrap_or_else(|| {
                known_total_without_content_length(&ctx.job, &validators, known_size_retired)
            });

        if let Some(total) = range_total {
            total_bytes = total;
        }
        // A slice of unknown total is not the file. Keep a size learned
        // elsewhere, or none at all until a 416 marks the end.
        let mut open_ended = false;
        if let Some(slice_stop) = open_slice_end {
            match expected_size {
                Some(known) if known >= slice_stop => total_bytes = known,
                Some(known) => return Err(remote_size_changed_error(slice_stop, known)),
                None => {
                    total_bytes = 0;
                    open_ended = true;
                }
            }
        }
        // A declared length belongs to the response in hand. Forget the retirement
        // and use that length. A changed resource with no length has no size yet:
        // clear the job and the saved total so a reconnect cannot bring the old
        // one back.
        if announced_length.is_some() || range_total.is_some() {
            known_size_retired = false;
        }
        if accept_new_size && announced_length.is_none() && range_total.is_none() {
            total_bytes = 0;
            ctx.job.total_bytes = 0;
            ctx.job.validators.expected_size = None;
            validators.expected_size = None;
            known_size_retired = true;
        }

        // Capture validators for this response; keep local copy for reconnect If-Range.
        let validators_before = validators.clone();
        let validators_patch = if full_replace || replaced_head_identity {
            let snap = content_validators_from_headers(response.headers(), total_bytes);
            validators = snap.clone();
            Some(snap)
        } else {
            let patch = content_validators_patch(response.headers(), total_bytes);
            if let Some(ref p) = patch {
                validators.merge_present(p.clone());
            }
            patch
        };

        if !ctx.job.replace_existing {
            let candidate = if let Some(header_name) = response
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_disposition_filename)
            {
                (filename == "download.bin"
                    || filename_from_url_fallback(&job_url).as_deref() == Some(filename.as_str()))
                .then_some(header_name)
            } else if filename == "download.bin" {
                filename_from_response_url(&current_url)
            } else {
                None
            };
            if let Some(candidate) = candidate {
                ctx.job.filename = filename;
                ctx.job.target_path = target_path;
                ctx.job.temp_path = temp_path;
                adopt_filename(
                    committer.as_ref(),
                    &mut ctx.job,
                    candidate,
                    &original_filename,
                    existing_bytes,
                    &occupied_paths,
                )
                .await;
                filename = ctx.job.filename.clone();
                target_path = ctx.job.target_path.clone();
                temp_path = ctx.job.temp_path.clone();
            }
        }

        if full_replace {
            transfer_format_version = 0;
        }
        // Continuing a capped slice changes nothing durable.
        let unchanged = was_continuing
            && !full_replace
            && validators == validators_before
            && ctx.job.total_bytes == total_bytes
            && ctx.job.temp_path == temp_path;
        if !unchanged {
            committer
                .commit(
                    &mut ctx.job,
                    CommitIdentity {
                        downloaded_bytes: Some(existing_bytes),
                        total_bytes: Some(total_bytes),
                        progress: Some(progress_percent(existing_bytes, total_bytes)),
                        filename: Some(filename.clone()),
                        target_path: Some(target_path.clone()),
                        temp_path: Some(temp_path.clone()),
                        resume_supported: Some(resume_supported),
                        validators: validators_patch,
                        replace_validators: full_replace || replaced_head_identity,
                        transfer_format_version: full_replace.then_some(0),
                        map: if full_replace {
                            MapUpdate::Clear
                        } else {
                            MapUpdate::Unchanged
                        },
                        ..Default::default()
                    },
                )
                .await
                .map_err(|message| download_error(FailureCategory::Internal, message, false))?;
        }
        let mut starting = ProgressTick {
            downloaded_bytes: Some(existing_bytes),
            total_bytes: Some(total_bytes),
            speed: Some(0),
            eta_secs: Some(0),
            progress: Some(progress_percent(existing_bytes, total_bytes)),
            state_hint: Some(ProgressHint::Starting),
            active_connections: Some(1),
            ..Default::default()
        };
        if cumulative_reconnects > reconnect_baseline {
            starting.reconnect_count = Some(cumulative_reconnects);
        }
        if !unchanged {
            on_progress(TransferEvent::Tick(starting));
        }
        if full_replace {
            on_progress(TransferEvent::Toast(FULL_REPLACE_NOTICE.into()));
        }

        ensure_parent_directory(&temp_path)
            .await
            .map_err(|message| download_error(FailureCategory::Disk, message, false))?;

        // A changed resource with no Content-Length has no declared size, so
        // the body is the entity. A retired size must not cap the follow-up
        // either. Every other response stops at the known size.
        let write_limit = if let (true, Some(stop)) = (open_ended, open_slice_end) {
            stop
        } else if announced_length.is_none() && (accept_new_size || known_size_retired) {
            0
        } else {
            total_bytes
        };
        // The open itself is the replace. Offset 0 truncates. A rejected file
        // must not be appended to, even if an earlier reconnect copied its length.
        if ctx.job.rejected_partial {
            existing_bytes = 0;
        }
        let sink = match AppendSink::open(&temp_path, existing_bytes).await {
            Ok(sink) => sink,
            Err(error) if ctx.job.rejected_partial => {
                return Err(rejected_partial_locked_error(&error));
            }
            Err(error) => return Err(error),
        };
        if ctx.job.rejected_partial {
            // The rejected bytes are gone. Later reconnects in this attempt
            // may trust the length of the body we are about to write.
            ctx.job.rejected_partial = false;
            ctx.job.segment_map = None;
            ctx.job.transfer_format_version = 0;
            ctx.job.downloaded_bytes = 0;
            ctx.job.progress = 0.0;
            let _ = ctx
                .committer
                .commit(
                    &mut ctx.job,
                    CommitIdentity {
                        rejected_partial: Some(false),
                        downloaded_bytes: Some(0),
                        progress: Some(0.0),
                        transfer_format_version: Some(0),
                        map: MapUpdate::Clear,
                        ..Default::default()
                    },
                )
                .await;
        }
        let mut sink = sink.with_target(write_limit);
        let mut downloaded = existing_bytes;
        if !unchanged {
            last_progress = Instant::now();
            window_start = last_progress;
            window_bytes = 0;
            eta_smoother = EtaSmoother::new();
            on_progress(TransferEvent::Tick(ProgressTick::downloading(
                downloaded,
                total_bytes,
                0,
                0,
                progress_percent(downloaded, total_bytes),
            )));
        }

        let body_result = stream_body(response, &mut sink, &control, limiter.as_ref(), |n| {
            downloaded = downloaded.saturating_add(n);
            window_bytes = window_bytes.saturating_add(n);
            // Time-based, so a slow steady stream still reports progress.
            if last_progress.elapsed() >= PROGRESS_INTERVAL {
                let elapsed = window_start.elapsed().as_secs_f64().max(0.001);
                let speed = (window_bytes as f64 / elapsed) as u64;
                window_start = Instant::now();
                window_bytes = 0;
                let remaining = total_bytes.saturating_sub(downloaded);
                let eta_secs = if speed == 0 {
                    0
                } else {
                    eta_smoother.observe(speed, remaining).1
                };
                on_progress(TransferEvent::Tick(ProgressTick::downloading(
                    downloaded,
                    total_bytes,
                    speed,
                    eta_secs,
                    progress_percent(downloaded, total_bytes),
                )));
                last_progress = Instant::now();
            }
        })
        .await;

        downloaded = sink.offset();
        match body_result {
            Ok(StreamEnd::Control(outcome)) => {
                if should_sync_data_on_exit(outcome) {
                    sink.sync_data().await?;
                }
                drop(sink);
                emit_control_exit_progress(&on_progress, downloaded, total_bytes);
                return Ok(outcome);
            }
            Ok(StreamEnd::Exhausted { downloaded }) => {
                sink.sync_data().await?;
                drop(sink);
                if open_ended && open_slice_end == Some(downloaded) {
                    if slice_end.is_none() {
                        // Tiny slices keep the backoff of any other short body.
                        let error = download_error(
                            FailureCategory::Network,
                            "Server sent a very short range of unknown total.".into(),
                            true,
                        );
                        match prepare_reconnect(
                            &error,
                            short_reconnects,
                            None,
                            downloaded,
                            resume_supported,
                            transfer_format_version,
                            !ctx.job.rejected_partial,
                            &temp_path,
                            &control,
                            &on_progress,
                            &mut cumulative_reconnects,
                        )
                        .await
                        {
                            ReconnectAction::Retry { .. } => {}
                            ReconnectAction::Control(outcome) => return Ok(outcome),
                            ReconnectAction::GiveUp => {
                                checkpoint_partial(ctx, downloaded, 0).await;
                                return Err(error);
                            }
                        }
                    } else {
                        continuing_slice = true;
                    }
                    short_reconnects = 0;
                    existing_bytes = downloaded;
                    open_ended_at = Some(downloaded);
                    replayed_session = false;
                    continue;
                }
                if let Some((actual, expected)) = lengthless_size_mismatch(
                    accept_new_size,
                    announced_length,
                    expected_size,
                    downloaded,
                ) {
                    discard_rejected_partial(ctx, &temp_path).await;
                    return Err(remote_size_changed_error(actual, expected));
                }
                return finish_downloaded_entity(
                    ctx,
                    &temp_path,
                    &target_path,
                    downloaded,
                    total_bytes,
                    resume_supported,
                )
                .await;
            }
            Err(error) => {
                if let Some(outcome) = control_outcome(&control) {
                    if error.retryable
                        || matches!(
                            error.category,
                            FailureCategory::Network | FailureCategory::Http
                        )
                    {
                        if should_sync_data_on_exit(outcome) {
                            sink.sync_data().await?;
                        }
                        drop(sink);
                        emit_control_exit_progress(&on_progress, downloaded, total_bytes);
                        return Ok(outcome);
                    }
                }
                // A lengthless close never finishes the file. When this response
                // is the one whose validators changed, keep the body and confirm
                // it with Range bytes=N- and If-Range set to the new validators.
                if is_lengthless_eof(&error) && accept_new_size && downloaded > 0 {
                    sink.sync_data().await?;
                    drop(sink);
                    lengthless_candidate = Some(downloaded);
                    length_mismatches = 0;
                    known_size_retired = true;
                    ctx.job.total_bytes = 0;
                    ctx.job.validators.expected_size = None;
                    validators.expected_size = None;
                    checkpoint_partial(ctx, downloaded, 0).await;
                    existing_bytes = downloaded;
                    short_reconnects = 0;
                    match prepare_reconnect(
                        &error,
                        short_reconnects,
                        None,
                        existing_bytes,
                        resume_supported,
                        transfer_format_version,
                        !ctx.job.rejected_partial,
                        &temp_path,
                        &control,
                        &on_progress,
                        &mut cumulative_reconnects,
                    )
                    .await
                    {
                        ReconnectAction::Retry { offset } => {
                            short_reconnects += 1;
                            existing_bytes = offset;
                            continue;
                        }
                        ReconnectAction::Control(outcome) => return Ok(outcome),
                        ReconnectAction::GiveUp => {
                            checkpoint_partial(ctx, existing_bytes, 0).await;
                            return Err(error);
                        }
                    }
                }
                drop(sink);
                // The server delivered every byte this 206 promised and more
                // of the file remains. That is a capped slice, not a failure.
                if is_incomplete_download(&error)
                    && slice_end == Some(downloaded)
                    && write_limit > downloaded
                {
                    short_reconnects = 0;
                    existing_bytes = downloaded;
                    continuing_slice = true;
                    replayed_session = false;
                    continue;
                }
                if is_remote_size_mismatch(&error) {
                    discard_rejected_partial(ctx, &temp_path).await;
                    return Err(error);
                }
                // A complete 206 slice that stops short of the known size is a
                // prefix of the file, however short or however framed.
                let whole_slice = promised_end == Some(downloaded);
                if is_clean_short_body(&error) && !whole_slice {
                    if let Some((actual, expected)) = lengthless_size_mismatch(
                        accept_new_size,
                        announced_length,
                        expected_size,
                        downloaded,
                    ) {
                        discard_rejected_partial(ctx, &temp_path).await;
                        return Err(remote_size_changed_error(actual, expected));
                    }
                }
                if downloaded > existing_bytes {
                    short_reconnects = 0;
                    replayed_session = false;
                }
                existing_bytes = downloaded;
                match prepare_reconnect(
                    &error,
                    short_reconnects,
                    None,
                    existing_bytes,
                    resume_supported,
                    transfer_format_version,
                    !ctx.job.rejected_partial,
                    &temp_path,
                    &control,
                    &on_progress,
                    &mut cumulative_reconnects,
                )
                .await
                {
                    ReconnectAction::Retry { offset } => {
                        short_reconnects += 1;
                        existing_bytes = offset;
                        continue;
                    }
                    ReconnectAction::Control(outcome) => return Ok(outcome),
                    ReconnectAction::GiveUp => {
                        checkpoint_partial(ctx, existing_bytes, total_bytes).await;
                        return Err(error);
                    }
                }
            }
        }
    }
}

/// Whether the slice `start..=end` is long enough to continue without backoff.
/// A slice whose length does not fit in a `u64` is not a slice.
fn continues_at_once(start: u64, end: u64) -> bool {
    end.checked_sub(start)
        .and_then(|span| span.checked_add(1))
        .is_some_and(|len| len >= MIN_CONTINUED_SLICE)
}

enum ReconnectAction {
    Retry { offset: u64 },
    Control(DownloadOutcome),
    GiveUp,
}

#[allow(clippy::too_many_arguments)]
async fn prepare_reconnect(
    error: &DownloadError,
    short_reconnects: u32,
    retry_after: Option<Duration>,
    existing_bytes: u64,
    resume_supported: bool,
    transfer_format_version: u32,
    trust_file_length: bool,
    temp_path: &std::path::Path,
    control: &AtomicU8,
    on_progress: &TransferEventCallback,
    cumulative_reconnects: &mut u32,
) -> ReconnectAction {
    if !can_mid_transfer_reconnect(error, short_reconnects, existing_bytes, resume_supported) {
        return ReconnectAction::GiveUp;
    }

    *cumulative_reconnects = cumulative_reconnects.saturating_add(1);
    let next_short = short_reconnects + 1;

    on_progress(TransferEvent::Tick(ProgressTick {
        downloaded_bytes: Some(existing_bytes),
        speed: Some(0),
        eta_secs: Some(0),
        reconnect_count: Some(*cumulative_reconnects),
        state_hint: Some(ProgressHint::Starting),
        ..Default::default()
    }));

    let delay = reconnect_backoff(next_short).max(retry_after.unwrap_or(Duration::ZERO));
    if let Some(outcome) = sleep_interruptible(control, delay).await {
        return ReconnectAction::Control(outcome);
    }

    let offset = refresh_reconnect_offset(
        transfer_format_version,
        existing_bytes,
        temp_path,
        trust_file_length,
    )
    .await;

    ReconnectAction::Retry { offset }
}

/// Size already known from HEAD, a previous response, or `validators.expected_size`.
fn known_expected_size(total_bytes: u64, validators: &ContentValidators) -> Option<u64> {
    validators
        .expected_size
        .filter(|size| *size > 0)
        .or_else(|| (total_bytes > 0).then_some(total_bytes))
}

/// A fresh 200's Content-Length is the whole entity. Partial responses carry
/// only the slice length, so they are compared via Content-Range instead.
fn content_length_size_mismatch(
    status: StatusCode,
    content_length: Option<u64>,
    expected_size: Option<u64>,
) -> Option<(u64, u64)> {
    if status != StatusCode::OK {
        return None;
    }
    match (content_length, expected_size.filter(|size| *size > 0)) {
        (Some(len), Some(expected)) if len != expected => Some((len, expected)),
        _ => None,
    }
}

fn known_size_differs(downloaded: u64, expected_size: Option<u64>) -> Option<(u64, u64)> {
    match expected_size.filter(|size| *size > 0) {
        Some(expected) if downloaded != expected => Some((downloaded, expected)),
        _ => None,
    }
}

/// Clean end of a 200 that never declared Content-Length, when the bytes
/// received are not a size we already know. A restart that adopted a new
/// entity (`accept_new_size`) and a truncated Content-Length body stay on
/// the existing resume path.
fn lengthless_size_mismatch(
    accept_new_size: bool,
    announced_length: Option<u64>,
    expected_size: Option<u64>,
    downloaded: u64,
) -> Option<(u64, u64)> {
    if accept_new_size || announced_length.is_some() {
        return None;
    }
    known_size_differs(downloaded, expected_size)
}

fn is_clean_short_body(error: &DownloadError) -> bool {
    is_incomplete_download(error) || is_lengthless_eof(error)
}

fn ignored_range_partial_kept() -> DownloadError {
    // A Range GET answered with 200, partial kept. Same stop as the other
    // two ignored-Range sites: Resume, and not a worker retry.
    download_error(
        FailureCategory::Resume,
        IGNORED_RANGE_PARTIAL_KEPT.into(),
        false,
    )
}

/// In-attempt signal for one lengthless mismatch. Same text as the terminal
/// error, but retryable so `prepare_reconnect` can run. GiveUp of this text
/// becomes `ignored_range_partial_kept`.
fn ignored_range_partial_kept_reconnect() -> DownloadError {
    download_error(
        FailureCategory::Network,
        IGNORED_RANGE_PARTIAL_KEPT.into(),
        true,
    )
}

fn terminal_ignored_range(error: DownloadError) -> DownloadError {
    if error.message == IGNORED_RANGE_PARTIAL_KEPT {
        ignored_range_partial_kept()
    } else {
        error
    }
}

/// A saved job whose size was cleared after a lengthless validator change.
/// The bytes on disk are a candidate, not a finished file.
fn pending_lengthless_confirm(job: &Job, on_disk: u64) -> Option<u64> {
    if on_disk == 0 || job.downloaded_bytes != on_disk || job.total_bytes != 0 {
        return None;
    }
    if job.validators.expected_size.is_some() {
        return None;
    }
    if job.validators.etag.is_none() && job.validators.last_modified.is_none() {
        return None;
    }
    Some(on_disk)
}

fn unsatisfied_content_range_total(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    parse_unsatisfied_content_range(value)
}

fn parse_unsatisfied_content_range(value: &str) -> Option<u64> {
    let (unit, rest) = value.trim().split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    if range.trim() != "*" {
        return None;
    }
    let total = total.trim();
    if total.is_empty() || total == "*" {
        return None;
    }
    total.parse().ok()
}

enum RepeatedBody {
    Matches,
    Differs,
    Control(DownloadOutcome),
    Failed(DownloadError),
}

enum RepeatedDecision {
    Complete,
    Retry(DownloadError),
    Stop(Result<DownloadOutcome, DownloadError>),
}

/// Read a same-validator lengthless 200 without writing it over the candidate.
/// Reading stops once the body passes `candidate`.
async fn confirm_repeated_lengthless_body(
    response: reqwest::Response,
    candidate: u64,
    control: &AtomicU8,
    limiter: &GlobalBandwidthLimiter,
) -> RepeatedBody {
    let mut sink = CountingSink::new().stop_after(candidate);
    match stream_body(response, &mut sink, control, limiter, |_| {}).await {
        Ok(StreamEnd::Control(outcome)) => RepeatedBody::Control(outcome),
        Ok(StreamEnd::Exhausted { downloaded }) => {
            if downloaded == candidate {
                RepeatedBody::Matches
            } else {
                RepeatedBody::Differs
            }
        }
        Err(error) if is_lengthless_eof(&error) || is_remote_size_mismatch(&error) => {
            if sink.offset() == candidate {
                RepeatedBody::Matches
            } else {
                RepeatedBody::Differs
            }
        }
        Err(error) => RepeatedBody::Failed(error),
    }
}

fn known_total_without_content_length(
    job: &Job,
    validators: &ContentValidators,
    size_retired: bool,
) -> u64 {
    if size_retired {
        return 0;
    }
    if job.total_bytes > 0 {
        return job.total_bytes;
    }
    validators
        .expected_size
        .filter(|size| *size > 0)
        .unwrap_or(0)
}

async fn finish_downloaded_entity(
    ctx: &mut TransferContext,
    temp_path: &Path,
    target_path: &Path,
    downloaded: u64,
    total_bytes: u64,
    resume_supported: bool,
) -> Result<DownloadOutcome, DownloadError> {
    verify_sha256_if_expected(temp_path, ctx.job.expected_sha256.as_deref()).await?;
    let Some(final_path) = move_to_final_path_unless_discarded(
        ctx.committer.as_ref(),
        &ctx.job.id,
        temp_path,
        target_path,
        ctx.job.replace_existing,
    )
    .await?
    else {
        return Ok(DownloadOutcome::Canceled);
    };
    let total = if total_bytes == 0 {
        downloaded
    } else {
        total_bytes
    };
    ctx.committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                downloaded_bytes: Some(downloaded),
                total_bytes: Some(total),
                progress: Some(100.0),
                filename: final_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.to_string()),
                target_path: Some(final_path.clone()),
                temp_path: Some(temp_path.to_path_buf()),
                resume_supported: Some(resume_supported),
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

/// Switch to a Content-Disposition name only after the existing partial moved,
/// or when nothing has been written and the destination is an absent node.
/// A failed stat is not an empty file.
pub(crate) fn disposition_switch_allowed(
    rename_ok: bool,
    existing_bytes: u64,
    new_file_len: Option<u64>,
) -> bool {
    rename_ok || (existing_bytes == 0 && new_file_len == Some(0))
}

/// Adopt the name this response suggests for a fresh transfer, if it is free.
pub(crate) async fn adopt_paths_for_fresh(
    ctx: &mut TransferContext,
    disposition: Option<String>,
    final_url: &str,
) {
    let job = &ctx.job;
    if job.replace_existing {
        return;
    }
    let candidate = match disposition {
        Some(name)
            if job.filename == "download.bin"
                || filename_from_url_fallback(&job.url).as_deref()
                    == Some(job.filename.as_str()) =>
        {
            name
        }
        Some(_) => return,
        None if job.filename == "download.bin" => match filename_from_response_url(final_url) {
            Some(name) => name,
            None => return,
        },
        None => return,
    };
    let committer = ctx.committer.clone();
    let original = ctx.job.filename.clone();
    let _ = ensure_parent_directory(&ctx.job.temp_path).await;
    adopt_filename(
        committer.as_ref(),
        &mut ctx.job,
        candidate,
        &original,
        0,
        &ctx.occupied_paths,
    )
    .await;
}

fn paths_commit(filename: &str, target: &Path, temp: &Path) -> CommitIdentity {
    CommitIdentity {
        filename: Some(filename.to_string()),
        target_path: Some(target.to_path_buf()),
        temp_path: Some(temp.to_path_buf()),
        ..Default::default()
    }
}

/// Move `job` to `candidate` when no other download holds that name. The
/// paths are reserved with the engine first and the `.part` is then created
/// exclusively, so two downloads can never share one file.
async fn adopt_filename(
    committer: &dyn IdentityCommit,
    job: &mut Job,
    candidate: String,
    original: &str,
    existing_bytes: u64,
    occupied: &[PathBuf],
) {
    let (target, temp) = (job.target_path.clone(), job.temp_path.clone());
    let Some(parent) = target.parent().map(Path::to_path_buf) else {
        job.filename = candidate;
        return;
    };
    let new_target = parent.join(candidate.as_str());
    let new_temp = super::filesystem::temp_path_for(&new_target);
    let fold = cfg!(any(windows, target_os = "macos"));
    if !path_is_free_for_us(&new_temp, &temp, occupied, fold).await
        || !path_is_free_for_us(&new_target, &target, occupied, fold).await
    {
        job.filename = original.to_string();
        return;
    }
    let wanted = paths_commit(&candidate, &new_target, &new_temp);
    if super::filesystem::paths_equal_for_volume(&temp, &new_temp, fold) {
        super::progress::apply_commit_identity(job, &wanted);
        return;
    }
    let undo = paths_commit(&job.filename, &target, &temp);
    let reserved = match committer.reserve_paths(job, wanted.clone()).await {
        Ok(reserved) => reserved,
        Err(_) => {
            let _ = committer.commit(job, undo.clone()).await;
            super::progress::apply_commit_identity(job, &undo);
            false
        }
    };
    if !reserved {
        job.filename = original.to_string();
        return;
    }
    if adopt_renamed_partial(
        &temp,
        &new_temp,
        &target,
        &new_target,
        existing_bytes,
        occupied,
    )
    .await
    {
        super::progress::apply_commit_identity(job, &wanted);
    } else {
        let _ = committer.commit(job, undo.clone()).await;
        super::progress::apply_commit_identity(job, &undo);
        job.filename = original.to_string();
    }
}

async fn adopt_renamed_partial(
    temp_path: &Path,
    new_temp: &Path,
    current_target: &Path,
    new_target: &Path,
    existing_bytes: u64,
    occupied: &[PathBuf],
) -> bool {
    adopt_renamed_partial_with(
        temp_path,
        new_temp,
        current_target,
        new_target,
        existing_bytes,
        occupied,
        cfg!(any(windows, target_os = "macos")),
    )
    .await
}

async fn adopt_renamed_partial_with(
    temp_path: &Path,
    new_temp: &Path,
    current_target: &Path,
    new_target: &Path,
    existing_bytes: u64,
    occupied: &[PathBuf],
    case_insensitive: bool,
) -> bool {
    if !path_is_free_for_us(new_temp, temp_path, occupied, case_insensitive).await
        || !path_is_free_for_us(new_target, current_target, occupied, case_insensitive).await
    {
        return false;
    }
    if super::filesystem::paths_equal_for_volume(temp_path, new_temp, case_insensitive) {
        return true;
    }
    let moving = regular_file_present(temp_path).await;
    if !moving && existing_bytes > 0 {
        return false;
    }
    // Claim the name on disk before anything is written or moved there.
    let claim = new_temp.to_path_buf();
    let claimed = tokio::task::spawn_blocking(move || {
        super::filesystem::create_download_file(&claim).map(drop)
    })
    .await;
    if !matches!(claimed, Ok(Ok(()))) {
        return false;
    }
    if !moving {
        return disposition_switch_allowed(false, existing_bytes, Some(0));
    }
    // The destination is the placeholder this call just created.
    let rename_ok = tokio::fs::rename(
        super::filesystem::io_path(temp_path),
        super::filesystem::io_path(new_temp),
    )
    .await
    .is_ok();
    if !rename_ok && existing_bytes > 0 {
        let _ = tokio::fs::remove_file(super::filesystem::io_path(new_temp)).await;
    }
    disposition_switch_allowed(rename_ok, existing_bytes, (!rename_ok).then_some(0))
}

async fn path_is_free_for_us(
    path: &Path,
    ours: &Path,
    occupied: &[PathBuf],
    case_insensitive: bool,
) -> bool {
    if super::filesystem::paths_equal_for_volume(path, ours, case_insensitive) {
        return true;
    }
    if super::filesystem::path_occupied_with(path, occupied, case_insensitive) {
        return false;
    }
    proven_absent(path).await
}

/// `Ok` only when `symlink_metadata` reports no node. A dangling symlink, a
/// case-variant `.part`, and any other stat failure are not absent.
async fn proven_absent(path: &Path) -> bool {
    match tokio::fs::symlink_metadata(super::filesystem::io_path(path)).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        _ => false,
    }
}

async fn regular_file_present(path: &Path) -> bool {
    match tokio::fs::symlink_metadata(super::filesystem::io_path(path)).await {
        Ok(metadata) => metadata.is_file(),
        Err(_) => false,
    }
}

fn can_mid_transfer_reconnect(
    error: &DownloadError,
    short_reconnects: u32,
    existing_bytes: u64,
    resume_supported: bool,
) -> bool {
    if short_reconnects >= RECONNECT_MAX {
        return false;
    }
    if !is_reconnectable_error(error) {
        return false;
    }
    ranges_usable_for_reconnect(existing_bytes, resume_supported, error)
}

fn is_reconnectable_error(error: &DownloadError) -> bool {
    error.retryable
        && matches!(
            error.category,
            FailureCategory::Network | FailureCategory::Http
        )
}

/// Byte 0 can always be fetched again. A confirmed Range server can resume.
/// Otherwise a retryable network or HTTP error is worth a Range attempt.
/// A clean EOF that never had a length must not spin.
fn ranges_usable_for_reconnect(
    existing_bytes: u64,
    resume_supported: bool,
    error: &DownloadError,
) -> bool {
    if existing_bytes == 0 || resume_supported {
        return true;
    }
    is_reconnectable_error(error) && !is_lengthless_eof(error)
}

/// The bytes on disk belong to a body we rejected. Remove them and forget
/// the offset so Retry starts clean instead of Range-resuming the mismatch.
/// `downloaded_bytes` is committed as 0. When the file survives both delete
/// and truncate, `rejected_partial` is committed too: a reload must not
/// treat that length as progress.
async fn discard_rejected_partial(ctx: &mut TransferContext, temp_path: &Path) {
    let untrusted = clear_rejected_partial(temp_path).await == RejectedPartialClear::Unchanged;
    ctx.job.downloaded_bytes = 0;
    ctx.job.progress = 0.0;
    ctx.job.rejected_partial = untrusted;
    let _ = ctx
        .committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                downloaded_bytes: Some(0),
                progress: Some(0.0),
                rejected_partial: Some(untrusted),
                ..Default::default()
            },
        )
        .await;
}

fn rejected_partial_locked_error(open_error: &DownloadError) -> DownloadError {
    download_error(
        FailureCategory::Disk,
        format!(
            "Could not replace the rejected partial download because another program has the file open. Close that program and use Retry. ({})",
            open_error.message
        ),
        false,
    )
}

async fn checkpoint_partial(ctx: &mut TransferContext, downloaded: u64, total_bytes: u64) {
    if downloaded == 0 {
        return;
    }
    ctx.job.downloaded_bytes = downloaded;
    if total_bytes > 0 {
        ctx.job.total_bytes = total_bytes;
    }
    let _ = ctx
        .committer
        .commit(
            &mut ctx.job,
            CommitIdentity {
                downloaded_bytes: Some(downloaded),
                total_bytes: (total_bytes > 0).then_some(total_bytes),
                progress: Some(progress_percent(downloaded, total_bytes)),
                ..Default::default()
            },
        )
        .await;
}

pub(crate) fn reconnect_backoff(attempt_1_based: u32) -> Duration {
    let shift = attempt_1_based.saturating_sub(1).min(16);
    let ms = (RECONNECT_BASE.as_millis() as u64).saturating_mul(1u64 << shift);
    Duration::from_millis(ms.min(RECONNECT_CAP.as_millis() as u64))
}

async fn refresh_reconnect_offset(
    transfer_format_version: u32,
    tracked_downloaded: u64,
    temp_path: &std::path::Path,
    trust_file_length: bool,
) -> u64 {
    // A rejected `.part` still has a length. That length is not this offset.
    if !trust_file_length || transfer_format_version >= 1 {
        tracked_downloaded
    } else {
        metadata_len(temp_path).await.unwrap_or(tracked_downloaded)
    }
}

fn http_status_error(status: StatusCode, retryable: bool) -> DownloadError {
    let mut message = format!("Download failed with HTTP {status}.");
    if status == StatusCode::BAD_GATEWAY || status == StatusCode::SERVICE_UNAVAILABLE {
        message.push_str(
            " The CDN/origin rejected this request — often a bad or glued download token/URL, \
or a temporary gateway issue. Confirm the full URL is a single link (not two pasted together).",
        );
    } else if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
        message.push_str(
            " Access denied — the link may require a browser session, cookies, or a fresh token.",
        );
    } else if status == StatusCode::NOT_FOUND {
        message.push_str(" File not found — the link may have expired.");
    }
    download_error(FailureCategory::Http, message, retryable)
}

pub(crate) async fn apply_preflight(
    ctx: &mut TransferContext,
) -> Option<super::preflight::PreflightInfo> {
    if ctx.preflight_done {
        return None;
    }
    ctx.preflight_done = true;
    let client = download_client().ok()?;
    // Browser captures and signed links can be single-use. Send them no probe;
    // the GET that downloads the file goes first.
    if ctx.handoff_auth.is_some() || super::preflight::looks_signed(&ctx.resolved_url) {
        ctx.direct.wanted = true;
        return None;
    }

    let oracle = resume_oracle(&ctx.job);
    let plan = super::preflight::PreflightPlan {
        skip_range_probes: oracle.is_resume_error(),
        prove_ranges: matches!(oracle, ResumeOracle::FreshSingle),
        multi_min_bytes: ctx.multi_min_bytes,
    };
    let (probed, head_only) = super::preflight::probe_tracked(
        &client,
        &ctx.job.url,
        &ctx.resolved_url,
        ctx.handoff_auth.as_ref(),
        &ctx.control,
        plan,
    )
    .await;
    let mut info = match probed {
        super::preflight::ProbeOutcome::Probed(info) => info,
        super::preflight::ProbeOutcome::Redirected(target) => {
            // The probe may have spent a one-time redirect. Go on from its target.
            if let Some(target) = target {
                ctx.resolved_url = target;
            }
            ctx.direct.wanted = true;
            return None;
        }
        super::preflight::ProbeOutcome::Unavailable => {
            ctx.direct.wanted = true;
            return None;
        }
    };
    // No Range probe confirmed this size. If the GET disagrees, a
    // `Content-Range` total gets to settle it. An earlier attempt that stored
    // HEAD's size and saved no bytes leaves that open too.
    if head_only && plan.prove_ranges && !ctx.job.rejected_partial {
        ctx.direct.head_only_size = info.total_bytes;
    }
    // A resumed transfer already has a size from a GET body. HEAD alone must
    // not replace it when a `Content-Range` total confirms the stored one.
    if head_only && !plan.prove_ranges && !plan.skip_range_probes && !ctx.job.rejected_partial {
        let stored = match &oracle {
            ResumeOracle::Multi { map } => Some(map.total_bytes).filter(|&n| n > 0),
            _ => known_expected_size(ctx.job.total_bytes, &ctx.job.validators),
        };
        if let (Some(stored), Some(claimed)) = (stored, info.total_bytes) {
            if stored != claimed {
                let confirmed = super::preflight::confirm_total_with_range(
                    &client,
                    &ctx.job.url,
                    &ctx.resolved_url,
                    ctx.handoff_auth.as_ref(),
                    &ctx.control,
                )
                .await;
                // Only a definite answer lets HEAD replace the stored size.
                match confirmed {
                    super::preflight::SizeCheck::Total(total) if total != stored => {}
                    super::preflight::SizeCheck::NoTotal => {}
                    _ => info.total_bytes = Some(stored),
                }
            }
        }
    }
    ctx.resolved_url = info.final_url.clone();
    let identity = preflight_commit_identity(&ctx.job, &info);
    // Do not merge preflight ETag/LM onto the transfer-local job: If-Range on the GET owns identity.
    let _ = ctx.committer.commit(&mut ctx.job, identity).await;
    (ctx.on_progress)(TransferEvent::Tick(ProgressTick {
        total_bytes: info.total_bytes.filter(|&n| n > 0),
        state_hint: Some(ProgressHint::Starting),
        ..Default::default()
    }));
    Some(info)
}

pub(crate) fn preflight_commit_identity(
    job: &Job,
    info: &super::preflight::PreflightInfo,
) -> CommitIdentity {
    let total = info.total_bytes.filter(|&n| n > 0);
    let validators = if job.validators.etag.is_none() && job.validators.last_modified.is_none() {
        let captured = ContentValidators {
            etag: info.etag.clone(),
            last_modified: info.last_modified.clone(),
            expected_size: total,
        };
        if captured.is_empty() {
            None
        } else {
            Some(captured)
        }
    } else {
        None
    };
    let filename = info.filename.as_ref().and_then(|cd_name| {
        let generic = job.filename.is_empty()
            || job.filename == "download.bin"
            || filename_from_url_fallback(&job.url).as_deref() == Some(job.filename.as_str());
        if generic {
            Some(cd_name.clone())
        } else {
            None
        }
    });
    CommitIdentity {
        total_bytes: total,
        filename,
        resume_supported: info.accept_ranges,
        validators,
        ..Default::default()
    }
}
pub(crate) fn progress_percent(downloaded: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
}
/// Completion proof. Every saved ETag and Last-Modified must be present and
/// equal. A 206 may omit them (`resume_identity_mismatch` treats that as
/// "not a change"); a 416 or a second full body may not.
fn validators_confirmed(stored: &ContentValidators, incoming: &ContentValidators) -> bool {
    fn field(stored: Option<&str>, incoming: Option<&str>) -> Option<bool> {
        let stored = stored.map(str::trim).filter(|value| !value.is_empty())?;
        let incoming = incoming.map(str::trim).filter(|value| !value.is_empty());
        Some(incoming == Some(stored))
    }
    match (
        field(stored.etag.as_deref(), incoming.etag.as_deref()),
        field(
            stored.last_modified.as_deref(),
            incoming.last_modified.as_deref(),
        ),
    ) {
        (None, None) => false,
        (Some(etag_ok), None) => etag_ok,
        (None, Some(lm_ok)) => lm_ok,
        (Some(etag_ok), Some(lm_ok)) => etag_ok && lm_ok,
    }
}

fn resume_identity_mismatch(stored: &ContentValidators, incoming: &ContentValidators) -> bool {
    if let (Some(a), Some(b)) = (stored.etag.as_deref(), incoming.etag.as_deref()) {
        if a.trim() != b.trim() {
            return true;
        }
    }
    if let (Some(a), Some(b)) = (
        stored.last_modified.as_deref(),
        incoming.last_modified.as_deref(),
    ) {
        if a.trim() != b.trim() {
            return true;
        }
    }
    false
}

fn content_validators_from_headers(
    headers: &reqwest::header::HeaderMap,
    total_bytes: u64,
) -> ContentValidators {
    ContentValidators {
        etag: headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string()),
        last_modified: headers
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string()),
        expected_size: if total_bytes > 0 {
            Some(total_bytes)
        } else {
            None
        },
    }
}

fn content_validators_patch(
    headers: &reqwest::header::HeaderMap,
    total_bytes: u64,
) -> Option<ContentValidators> {
    let captured = content_validators_from_headers(headers, total_bytes);
    if captured.is_empty() {
        None
    } else {
        Some(captured)
    }
}

fn should_sync_data_on_exit(outcome: DownloadOutcome) -> bool {
    matches!(outcome, DownloadOutcome::Paused)
}

pub(crate) async fn move_to_final_path_unless_discarded(
    committer: &dyn IdentityCommit,
    job_id: &str,
    temp_path: &Path,
    target_path: &Path,
    replace: bool,
) -> Result<Option<std::path::PathBuf>, DownloadError> {
    if committer.output_discarded(job_id).await {
        return Ok(None);
    }
    let final_path = move_to_final_path(temp_path, target_path, replace)
        .await
        .map_err(|message| download_error(FailureCategory::Disk, message, false))?;
    committer
        .note_produced_file(job_id, final_path.clone())
        .await;
    if committer.output_discarded(job_id).await {
        remove_and_forget_produced(committer, job_id, &final_path).await;
        return Ok(None);
    }
    Ok(Some(final_path))
}

pub(crate) async fn remove_and_forget_produced(
    committer: &dyn IdentityCommit,
    job_id: &str,
    path: &Path,
) {
    remove_partial(path).await;
    committer.clear_produced_file(job_id).await;
}

fn emit_control_exit_progress(
    on_progress: &TransferEventCallback,
    downloaded: u64,
    total_bytes: u64,
) {
    on_progress(TransferEvent::Tick(ProgressTick::downloading(
        downloaded,
        total_bytes,
        0,
        0,
        progress_percent(downloaded, total_bytes),
    )));
}

fn filename_from_url_fallback(url: &str) -> Option<String> {
    super::filesystem::derive_filename_from_url(url)
}

fn filename_from_response_url(url: &str) -> Option<String> {
    super::filesystem::derive_filename_from_url(url).map(|s| sanitize_filename(&s))
}

#[cfg(test)]
mod tests {
    use super::super::fetch::CONTROL_CONTINUE;
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn progress_clamps() {
        assert_eq!(progress_percent(50, 100), 50.0);
        assert_eq!(progress_percent(0, 0), 0.0);
        assert_eq!(progress_percent(150, 100), 100.0);
    }

    #[test]
    fn content_validators_from_headers_captures_etag_lm_size() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(ETAG, "\"abc123\"".parse().unwrap());
        headers.insert(
            LAST_MODIFIED,
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        let v = content_validators_from_headers(&headers, 4096);
        assert_eq!(v.etag.as_deref(), Some("\"abc123\""));
        assert_eq!(
            v.last_modified.as_deref(),
            Some("Wed, 21 Oct 2015 07:28:00 GMT")
        );
        assert_eq!(v.expected_size, Some(4096));
    }

    #[test]
    fn content_validators_zero_total_omits_expected_size() {
        let headers = reqwest::header::HeaderMap::new();
        let v = content_validators_from_headers(&headers, 0);
        assert!(v.is_empty());
    }

    #[test]
    fn content_validators_patch_none_when_empty() {
        let headers = reqwest::header::HeaderMap::new();
        assert!(content_validators_patch(&headers, 0).is_none());
    }

    #[test]
    fn content_validators_patch_some_when_present() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(ETAG, "\"x\"".parse().unwrap());
        let patch = content_validators_patch(&headers, 0).expect("non-empty");
        assert_eq!(patch.etag.as_deref(), Some("\"x\""));
    }

    #[test]
    fn starting_commit_empty_validators_leave_none() {
        let identity = CommitIdentity {
            resume_supported: Some(true),
            ..Default::default()
        };
        assert!(identity.validators.is_none());
        assert!(!identity.replace_validators);
    }

    #[tokio::test]
    async fn single_stream_one_segment_map_rejects_without_seek() {
        let dir = std::env::temp_dir().join(format!("rusticdl-http-1seg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("f.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let original = vec![0xABu8; 1000];
        std::fs::write(&temp, &original).unwrap();

        let mut job = Job::new(
            "https://example.com/f.bin".into(),
            "f.bin".into(),
            target,
            temp.clone(),
        );
        job.downloaded_bytes = 250;
        job.total_bytes = 1000;
        job.segment_map = Some(crate::download::segment::SegmentMap {
            total_bytes: 1000,
            segment_count: 1,
            segments: vec![crate::download::segment::Segment {
                index: 0,
                start: 0,
                end: 999,
                written: 250,
                state: crate::download::segment::SegmentState::Active,
            }],
            preallocated: true,
        });
        assert!(matches!(
            resume_oracle(&job),
            ResumeOracle::Multi { ref map } if map.segments.len() == 1
        ));

        let mut ctx = TransferContext::from_runtime(
            job,
            Arc::new(AtomicU8::new(0)),
            Arc::new(|_: TransferEvent| {}),
            None,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            Arc::new(NoopIdentity),
            &EngineRuntimeConfig::default(),
        );
        ctx.preflight_done = true;

        let err = run_http_download_with_ctx(&mut ctx)
            .await
            .expect_err("1-segment map must not enter single-stream");
        assert_eq!(err.category, FailureCategory::Resume);
        assert!(
            err.message
                .contains("single-stream resume is not supported"),
            "got {}",
            err.message
        );
        assert_eq!(
            std::fs::read(&temp).unwrap(),
            original,
            "must not open/seek a preallocated 1-segment .part"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downloading_tick_sets_scalars_only() {
        let tick = ProgressTick::downloading(25, 100, 10, 7, 25.0);
        assert_eq!(tick.downloaded_bytes, Some(25));
        assert_eq!(tick.total_bytes, Some(100));
        assert_eq!(tick.speed, Some(10));
        assert!(tick.segment_written.is_none());
        assert_eq!(tick.eta_secs, Some(7));
        assert_eq!(tick.progress, Some(25.0));
        assert!(tick.active_connections.is_none());
        assert!(tick.reconnect_count.is_none());
        assert_eq!(tick.state_hint, Some(ProgressHint::Downloading));
    }

    #[test]
    fn sync_data_only_on_pause() {
        assert!(should_sync_data_on_exit(DownloadOutcome::Paused));
        assert!(!should_sync_data_on_exit(DownloadOutcome::Canceled));
        assert!(!should_sync_data_on_exit(DownloadOutcome::Completed));
    }

    #[test]
    fn preflight_patch_leaves_progress_none_on_known_total() {
        let job = Job::new(
            "https://example.com/f.bin".into(),
            "f.bin".into(),
            PathBuf::from("C:\\dl\\f.bin"),
            PathBuf::from("C:\\dl\\f.bin.part"),
        );
        let info = super::super::preflight::PreflightInfo {
            total_bytes: Some(1_000_000),
            filename: None,
            accept_ranges: Some(true),
            etag: Some("\"e\"".into()),
            last_modified: None,
            final_url: job.url.clone(),
        };
        let patch = preflight_commit_identity(&job, &info);
        assert_eq!(patch.total_bytes, Some(1_000_000));
        assert!(patch.progress.is_none(), "must not force 0% on resume");
        assert!(patch.downloaded_bytes.is_none());
        assert_eq!(patch.resume_supported, Some(true));
        assert_eq!(
            patch.validators.as_ref().and_then(|v| v.etag.as_deref()),
            Some("\"e\"")
        );
    }

    #[test]
    fn resume_identity_mismatch_compares_present_fields_only() {
        let stored = ContentValidators {
            etag: Some("\"a\"".into()),
            last_modified: Some("Tue, 15 Nov 1994 12:45:26 GMT".into()),
            expected_size: Some(1000),
        };
        let same = ContentValidators {
            etag: Some("\"a\"".into()),
            last_modified: Some("Tue, 15 Nov 1994 12:45:26 GMT".into()),
            expected_size: None,
        };
        assert!(!resume_identity_mismatch(&stored, &same));

        let missing = ContentValidators::default();
        assert!(
            !resume_identity_mismatch(&stored, &missing),
            "absent 206 headers are not a mismatch"
        );

        let weak_changed = ContentValidators {
            etag: Some("W/\"b\"".into()),
            last_modified: None,
            expected_size: None,
        };
        assert!(resume_identity_mismatch(&stored, &weak_changed));

        let lm_changed = ContentValidators {
            etag: None,
            last_modified: Some("Wed, 16 Nov 1994 12:45:26 GMT".into()),
            expected_size: None,
        };
        assert!(resume_identity_mismatch(&stored, &lm_changed));
    }

    #[test]
    fn validators_confirmed_requires_every_saved_field() {
        let stored = ContentValidators {
            etag: Some("\"a\"".into()),
            last_modified: Some("Tue, 15 Nov 1994 12:45:26 GMT".into()),
            expected_size: None,
        };
        let both = stored.clone();
        assert!(validators_confirmed(&stored, &both));
        assert!(!validators_confirmed(
            &stored,
            &ContentValidators {
                etag: Some("\"a\"".into()),
                ..ContentValidators::default()
            }
        ));
        assert!(!validators_confirmed(
            &stored,
            &ContentValidators {
                etag: Some("\"b\"".into()),
                last_modified: Some("Tue, 15 Nov 1994 12:45:26 GMT".into()),
                expected_size: None,
            }
        ));
        let etag_only = ContentValidators {
            etag: Some(" \"a\" ".into()),
            ..ContentValidators::default()
        };
        assert!(validators_confirmed(
            &etag_only,
            &ContentValidators {
                etag: Some("\"a\"".into()),
                ..ContentValidators::default()
            }
        ));
        assert!(!validators_confirmed(
            &etag_only,
            &ContentValidators::default()
        ));
        assert!(!validators_confirmed(
            &ContentValidators::default(),
            &etag_only
        ));
    }

    #[test]
    fn preflight_patch_preserves_user_and_uniquified_filename() {
        let mut job = Job::new(
            "https://example.com/file.zip".into(),
            "file (1).zip".into(),
            PathBuf::from("C:\\dl\\file (1).zip"),
            PathBuf::from("C:\\dl\\file (1).zip.part"),
        );
        let info = super::super::preflight::PreflightInfo {
            total_bytes: Some(10),
            filename: Some("server-name.zip".into()),
            accept_ranges: Some(true),
            etag: None,
            last_modified: None,
            final_url: job.url.clone(),
        };
        let patch = preflight_commit_identity(&job, &info);
        assert!(
            patch.filename.is_none(),
            "uniquified name must not be overwritten"
        );

        job.filename = "download.bin".into();
        let patch = preflight_commit_identity(&job, &info);
        assert_eq!(patch.filename.as_deref(), Some("server-name.zip"));
    }

    #[test]
    fn reconnect_backoff_200ms_to_8s() {
        assert_eq!(reconnect_backoff(1), Duration::from_millis(200));
        assert_eq!(reconnect_backoff(2), Duration::from_millis(400));
        assert_eq!(reconnect_backoff(3), Duration::from_millis(800));
        assert_eq!(reconnect_backoff(4), Duration::from_millis(1600));
        assert_eq!(reconnect_backoff(5), Duration::from_millis(3200));
        assert_eq!(reconnect_backoff(6), Duration::from_millis(6400));
        assert_eq!(reconnect_backoff(7), Duration::from_secs(8)); // 12800 capped
        assert_eq!(reconnect_backoff(12), Duration::from_secs(8));
    }

    #[test]
    fn can_reconnect_body_network_incomplete() {
        let body_err = download_error(
            FailureCategory::Network,
            "Download stream failed: reset".into(),
            true,
        );
        let incomplete = download_error(
            FailureCategory::Network,
            "Download incomplete (100 of 500 bytes).".into(),
            true,
        );
        let stalled = crate::download::body::stall_error(std::time::Duration::from_secs(30));
        assert!(can_mid_transfer_reconnect(&body_err, 0, 100, true));
        assert!(can_mid_transfer_reconnect(&incomplete, 0, 100, true));
        assert!(can_mid_transfer_reconnect(&stalled, 0, 100, true));
        // Unadvertised ranges still get a Range attempt after a stall or a short body.
        assert!(can_mid_transfer_reconnect(&stalled, 0, 100, false));
        assert!(can_mid_transfer_reconnect(&incomplete, 0, 100, false));
        assert!(can_mid_transfer_reconnect(&body_err, 0, 100, false));
        let clean_eof = crate::download::body::lengthless_eof_error(10);
        assert!(!can_mid_transfer_reconnect(&clean_eof, 0, 100, false));
        assert!(!can_mid_transfer_reconnect(
            &body_err,
            RECONNECT_MAX,
            100,
            true
        ));
        assert!(can_mid_transfer_reconnect(&body_err, 0, 0, false));
    }

    #[test]
    fn content_length_mismatch_rejects_fresh_200_only() {
        assert_eq!(
            content_length_size_mismatch(StatusCode::OK, Some(4096), Some(65_536)),
            Some((4096, 65_536))
        );
        assert_eq!(
            content_length_size_mismatch(StatusCode::OK, Some(65_536), Some(4096)),
            Some((65_536, 4096))
        );
        assert_eq!(
            content_length_size_mismatch(StatusCode::OK, Some(4096), Some(4096)),
            None
        );
        assert_eq!(
            content_length_size_mismatch(StatusCode::OK, None, Some(65_536)),
            None
        );
        assert_eq!(
            content_length_size_mismatch(StatusCode::OK, Some(4096), None),
            None
        );
        assert_eq!(
            content_length_size_mismatch(StatusCode::PARTIAL_CONTENT, Some(48), Some(64)),
            None,
            "206 Content-Length is the slice, not the entity size"
        );
    }

    #[test]
    fn known_expected_size_prefers_validator_then_running_total() {
        let validators = ContentValidators {
            expected_size: Some(80),
            ..ContentValidators::default()
        };
        assert_eq!(known_expected_size(0, &validators), Some(80));
        assert_eq!(known_expected_size(4096, &validators), Some(80));
        assert_eq!(
            known_expected_size(4096, &ContentValidators::default()),
            Some(4096)
        );
        assert_eq!(known_expected_size(0, &ContentValidators::default()), None);
    }

    #[test]
    fn lengthless_size_mismatch_rejects_short_and_long_bodies() {
        assert_eq!(
            lengthless_size_mismatch(false, None, Some(65_536), 4096),
            Some((4096, 65_536))
        );
        assert_eq!(
            lengthless_size_mismatch(false, None, Some(65_536), 131_072),
            Some((131_072, 65_536))
        );
        assert_eq!(
            lengthless_size_mismatch(false, None, Some(4096), 4096),
            None
        );
        assert_eq!(
            lengthless_size_mismatch(true, None, Some(65_536), 131_072),
            None,
            "a changed resource may adopt a new length"
        );
        assert_eq!(
            lengthless_size_mismatch(false, Some(65_536), Some(65_536), 4096),
            None
        );
    }

    #[test]
    fn missing_content_length_keeps_preflight_total() {
        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            std::path::PathBuf::from("file.bin"),
            std::path::PathBuf::from("file.bin.part"),
        );
        job.total_bytes = 4096;
        assert_eq!(
            known_total_without_content_length(&job, &ContentValidators::default(), false),
            4096
        );
        job.total_bytes = 0;
        let validators = ContentValidators {
            expected_size: Some(80),
            ..ContentValidators::default()
        };
        assert_eq!(
            known_total_without_content_length(&job, &validators, false),
            80
        );
        assert_eq!(
            known_total_without_content_length(&job, &ContentValidators::default(), false),
            0
        );
        job.total_bytes = 262_144;
        assert_eq!(
            known_total_without_content_length(&job, &validators, true),
            0,
            "a retired size must not come back from the job or its validators"
        );
    }

    #[test]
    fn unsatisfied_content_range_reads_star_total_only() {
        assert_eq!(
            parse_unsatisfied_content_range("bytes */524288"),
            Some(524_288)
        );
        assert_eq!(parse_unsatisfied_content_range("Bytes */8"), Some(8));
        assert_eq!(parse_unsatisfied_content_range("bytes 0-1/8"), None);
        assert_eq!(parse_unsatisfied_content_range("bytes */*"), None);
    }

    #[test]
    fn pending_lengthless_confirm_requires_cleared_size_and_a_validator() {
        let mut job = Job::new(
            "https://example.com/file.bin".into(),
            "file.bin".into(),
            std::path::PathBuf::from("file.bin"),
            std::path::PathBuf::from("file.bin.part"),
        );
        job.downloaded_bytes = 96;
        job.validators.etag = Some("\"e2\"".into());
        assert_eq!(pending_lengthless_confirm(&job, 96), Some(96));
        job.total_bytes = 96;
        assert_eq!(pending_lengthless_confirm(&job, 96), None);
        job.total_bytes = 0;
        job.validators.expected_size = Some(96);
        assert_eq!(pending_lengthless_confirm(&job, 96), None);
        job.validators.expected_size = None;
        job.validators.etag = None;
        assert_eq!(pending_lengthless_confirm(&job, 96), None);
        job.validators.last_modified = Some("Thu, 02 Jan 2020 00:00:00 GMT".into());
        assert_eq!(pending_lengthless_confirm(&job, 96), Some(96));
        assert_eq!(pending_lengthless_confirm(&job, 95), None);
    }

    #[test]
    fn failed_disposition_rename_does_not_switch_a_resumed_partial() {
        assert!(disposition_switch_allowed(true, 100, None));
        assert!(!disposition_switch_allowed(false, 0, None));
        assert!(disposition_switch_allowed(false, 0, Some(0)));
        assert!(!disposition_switch_allowed(false, 100, None));
        assert!(!disposition_switch_allowed(false, 100, Some(0)));
        assert!(!disposition_switch_allowed(false, 0, Some(12)));
    }

    #[test]
    fn can_reconnect_opening_get_uses_short_budget() {
        let connect = download_error(
            FailureCategory::Network,
            "Could not connect: timed out".into(),
            true,
        );
        assert!(can_mid_transfer_reconnect(&connect, 0, 50, true));
        assert!(can_mid_transfer_reconnect(&connect, 1, 0, false));
        assert!(!can_mid_transfer_reconnect(
            &connect,
            RECONNECT_MAX,
            0,
            false
        ));
    }

    #[test]
    fn non_retryable_and_disk_errors_not_reconnectable() {
        let resume = download_error(
            FailureCategory::Resume,
            "Server rejected resume".into(),
            false,
        );
        let disk = download_error(FailureCategory::Disk, "Could not write".into(), false);
        assert!(!can_mid_transfer_reconnect(&resume, 0, 10, true));
        assert!(!can_mid_transfer_reconnect(&disk, 0, 10, true));
        assert!(!is_reconnectable_error(&resume));
        assert!(!is_reconnectable_error(&disk));
    }

    #[test]
    fn ranges_usable_for_reconnect_rules() {
        let stall = crate::download::body::stall_error(std::time::Duration::from_secs(30));
        let clean_eof = crate::download::body::lengthless_eof_error(10);
        assert!(ranges_usable_for_reconnect(0, false, &stall));
        assert!(ranges_usable_for_reconnect(0, true, &stall));
        assert!(ranges_usable_for_reconnect(10, true, &stall));
        assert!(ranges_usable_for_reconnect(10, false, &stall));
        assert!(!ranges_usable_for_reconnect(10, false, &clean_eof));
    }

    #[test]
    fn disk_flush_failure_is_not_reconnectable() {
        let disk = download_error(
            FailureCategory::Disk,
            "Could not write download data: disk full".into(),
            false,
        );
        assert!(!is_reconnectable_error(&disk));
        assert!(!can_mid_transfer_reconnect(&disk, 0, 100, true));
        assert_eq!(disk.category, FailureCategory::Disk);
        assert!(!disk.retryable);
    }

    #[tokio::test]
    async fn refresh_reconnect_offset_version_gate() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-reconnect-offset-{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let part = dir.join("f.bin.part");
        tokio::fs::write(&part, vec![0u8; 77]).await.unwrap();

        assert_eq!(refresh_reconnect_offset(0, 10, &part, true).await, 77);
        assert_eq!(refresh_reconnect_offset(0, 10, &part, false).await, 10);
        assert_eq!(refresh_reconnect_offset(1, 42, &part, true).await, 42);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn prepare_reconnect_bumps_count_and_refreshes_offset() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-reconnect-prep-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let part = dir.join("f.bin.part");
        tokio::fs::write(&part, vec![1u8; 64]).await.unwrap();

        let control = AtomicU8::new(CONTROL_CONTINUE);
        let patches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let patches_cb = patches.clone();
        let on_progress: TransferEventCallback = Arc::new(move |u: TransferEvent| {
            patches_cb.lock().unwrap().push(u);
        });

        let mut cumulative = 3u32;
        let err = download_error(
            FailureCategory::Network,
            "Download incomplete (64 of 200 bytes).".into(),
            true,
        );
        let action = prepare_reconnect(
            &err,
            0,
            None,
            64,
            true,
            0,
            true,
            &part,
            &control,
            &on_progress,
            &mut cumulative,
        )
        .await;

        match action {
            ReconnectAction::Retry { offset } => {
                assert_eq!(offset, 64); // disk oracle
            }
            ReconnectAction::Control(_) => panic!("expected Retry, got Control"),
            ReconnectAction::GiveUp => panic!("expected Retry, got GiveUp"),
        }
        assert_eq!(cumulative, 4);
        let held = patches.lock().unwrap();
        assert_eq!(held.len(), 1);
        let TransferEvent::Tick(tick) = &held[0] else {
            panic!("expected Tick, got {:?}", held[0]);
        };
        assert_eq!(tick.reconnect_count, Some(4));
        assert_eq!(tick.downloaded_bytes, Some(64));
        assert_eq!(tick.state_hint, Some(ProgressHint::Starting));

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    struct AlwaysDiscard;

    #[async_trait::async_trait]
    impl IdentityCommit for AlwaysDiscard {
        async fn commit(&self, _job: &mut Job, _c: CommitIdentity) -> Result<(), String> {
            Ok(())
        }

        async fn output_discarded(&self, _job_id: &str) -> bool {
            true
        }
    }

    struct DiscardAfterNote {
        discard: std::sync::atomic::AtomicBool,
        cleared: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl IdentityCommit for DiscardAfterNote {
        async fn commit(&self, _job: &mut Job, _c: CommitIdentity) -> Result<(), String> {
            Ok(())
        }

        async fn output_discarded(&self, _job_id: &str) -> bool {
            self.discard.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn note_produced_file(&self, _job_id: &str, _path: PathBuf) {
            self.discard
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        async fn clear_produced_file(&self, _job_id: &str) {
            self.cleared
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn discarded_completion_does_not_rename_part() {
        let dir =
            std::env::temp_dir().join(format!("rusticdl-discard-final-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let temp = dir.join("file.bin.part");
        let target = dir.join("file.bin");
        std::fs::write(&temp, b"done").unwrap();

        let moved =
            move_to_final_path_unless_discarded(&AlwaysDiscard, "job-1", &temp, &target, true)
                .await
                .unwrap();
        assert!(moved.is_none());
        assert!(
            temp.exists(),
            "discarded completion must leave .part in place"
        );
        assert!(
            !target.exists(),
            "discarded completion must not create the final file"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn discarded_after_rename_clears_produced_file() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-discard-after-rename-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let temp = dir.join("file.bin.part");
        let target = dir.join("file.bin");
        std::fs::write(&temp, b"done").unwrap();

        let committer = DiscardAfterNote {
            discard: std::sync::atomic::AtomicBool::new(false),
            cleared: std::sync::atomic::AtomicBool::new(false),
        };
        let moved = move_to_final_path_unless_discarded(&committer, "job-1", &temp, &target, true)
            .await
            .unwrap();
        assert!(moved.is_none());
        assert!(!temp.exists(), "rename already consumed the .part");
        assert!(
            !target.exists(),
            "post-rename discard must delete the finished file"
        );
        assert!(
            committer.cleared.load(std::sync::atomic::Ordering::SeqCst),
            "must forget the produced path so finalize cannot delete a later job at that name"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disposition_rename_does_not_replace_another_part_or_follow_a_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-disposition-adopt-{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let ours = dir.join("download.bin.part");
        tokio::fs::write(&ours, b"ours").await.unwrap();
        let other_part = dir.join("Report.pdf.part");
        tokio::fs::write(&other_part, b"other").await.unwrap();
        let other_target = dir.join("Report.pdf");
        let occupied = vec![other_target.clone(), other_part.clone()];

        let case_variant = dir.join("report.pdf.part");
        let replaced = adopt_renamed_partial(
            &ours,
            &case_variant,
            &dir.join("download.bin"),
            &dir.join("report.pdf"),
            4,
            &occupied,
        )
        .await;
        // macOS APFS (and Windows) are case-insensitive, so `report.pdf.part`
        // is the other part. The guard must refuse before renaming.
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        let kept_partial = if case_insensitive {
            assert!(
                !replaced,
                "case-insensitive volume must refuse a case-variant of another .part"
            );
            &ours
        } else {
            assert!(
                replaced,
                "case-sensitive volume keeps byte-wise distinct case variants"
            );
            &case_variant
        };
        assert_eq!(tokio::fs::read(kept_partial).await.unwrap(), b"ours");
        if case_insensitive {
            assert_eq!(
                tokio::fs::read(&case_variant).await.unwrap(),
                b"other",
                "case-variant path must still be the other part"
            );
        } else {
            assert!(tokio::fs::symlink_metadata(&ours).await.is_err());
            tokio::fs::write(&ours, b"ours").await.unwrap();
        }
        assert_eq!(tokio::fs::read(&other_part).await.unwrap(), b"other");

        let exact = adopt_renamed_partial(
            &ours,
            &other_part,
            &dir.join("download.bin"),
            &other_target,
            0,
            &occupied,
        )
        .await;
        assert!(!exact);
        assert_eq!(tokio::fs::read(&other_part).await.unwrap(), b"other");
        assert_eq!(tokio::fs::read(&ours).await.unwrap(), b"ours");

        #[cfg(unix)]
        {
            let outside = dir.join("outside-target");
            let link = dir.join("link.bin.part");
            tokio::fs::symlink(&outside, &link).await.unwrap();
            let followed = adopt_renamed_partial(
                &ours,
                &link,
                &dir.join("download.bin"),
                &dir.join("link.bin"),
                0,
                &[],
            )
            .await;
            assert!(!followed, "a dangling symlink is not an empty destination");
            assert!(
                tokio::fs::symlink_metadata(&link)
                    .await
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "adopt must leave the symlink in place"
            );
            assert_eq!(tokio::fs::read(&ours).await.unwrap(), b"ours");
            assert!(
                tokio::fs::symlink_metadata(&outside).await.is_err(),
                "adopt must not create the symlink target"
            );
        }

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// `case_insensitive` is the volume fold passed to `paths_equal_for_volume`.
    /// Production passes `cfg!(any(windows, target_os = "macos"))`. Tests can
    /// pass `true` on Linux to show a missing fold lets the rename through.
    async fn reserved_absent_case_variant_adopt(case_insensitive: bool) {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-disposition-reserved-{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let ours = dir.join("download.bin.part");
        tokio::fs::write(&ours, b"ours").await.unwrap();
        let reserved = dir.join("Report.pdf.part");
        let case_variant = dir.join("report.pdf.part");
        assert!(
            tokio::fs::symlink_metadata(&reserved).await.is_err(),
            "reserved {} must be absent from disk",
            reserved.display()
        );
        let occupied = vec![reserved.clone()];
        let replaced = adopt_renamed_partial_with(
            &ours,
            &case_variant,
            &dir.join("download.bin"),
            &dir.join("report.pdf"),
            0,
            &occupied,
            case_insensitive,
        )
        .await;
        if case_insensitive {
            assert!(
                !replaced,
                "folded occupied list must refuse {}",
                case_variant.display()
            );
            assert_eq!(
                tokio::fs::read(dir.join("download.bin.part"))
                    .await
                    .unwrap(),
                b"ours"
            );
            assert!(tokio::fs::symlink_metadata(dir.join("report.pdf.part"))
                .await
                .is_err());
            assert!(tokio::fs::symlink_metadata(dir.join("Report.pdf.part"))
                .await
                .is_err());
        } else {
            assert!(
                replaced,
                "case-sensitive volume keeps {} distinct from {}",
                case_variant.display(),
                reserved.display()
            );
            assert_eq!(
                tokio::fs::read(dir.join("report.pdf.part")).await.unwrap(),
                b"ours"
            );
            assert!(tokio::fs::symlink_metadata(dir.join("download.bin.part"))
                .await
                .is_err());
            assert!(tokio::fs::symlink_metadata(dir.join("Report.pdf.part"))
                .await
                .is_err());
        }
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn reserved_case_variant_absent_from_disk_follows_volume_case_fold() {
        reserved_absent_case_variant_adopt(cfg!(any(windows, target_os = "macos"))).await;
    }

    /// Calls the production wrapper, whose fold flag is
    /// `cfg!(any(windows, target_os = "macos"))`. Reverting that flag to
    /// `cfg!(windows)` changes this test on macOS.
    #[tokio::test]
    async fn reserved_case_variant_absent_from_disk_uses_production_wrapper() {
        let dir = std::env::temp_dir().join(format!(
            "rusticdl-disposition-wrapper-{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let ours = dir.join("download.bin.part");
        tokio::fs::write(&ours, b"ours").await.unwrap();
        let reserved = dir.join("Report.pdf.part");
        assert!(
            tokio::fs::symlink_metadata(&reserved).await.is_err(),
            "reserved {} must be absent from disk",
            reserved.display()
        );
        let occupied = vec![reserved];
        let replaced = adopt_renamed_partial(
            &ours,
            &dir.join("report.pdf.part"),
            &dir.join("download.bin"),
            &dir.join("report.pdf"),
            0,
            &occupied,
        )
        .await;
        if cfg!(any(windows, target_os = "macos")) {
            assert!(
                !replaced,
                "production fold must refuse {}",
                dir.join("report.pdf.part").display()
            );
            assert_eq!(
                tokio::fs::read(dir.join("download.bin.part"))
                    .await
                    .unwrap(),
                b"ours"
            );
            assert!(tokio::fs::symlink_metadata(dir.join("report.pdf.part"))
                .await
                .is_err());
            assert!(tokio::fs::symlink_metadata(dir.join("Report.pdf.part"))
                .await
                .is_err());
        } else {
            assert!(
                replaced,
                "case-sensitive volume renames onto {}",
                dir.join("report.pdf.part").display()
            );
            assert_eq!(
                tokio::fs::read(dir.join("report.pdf.part")).await.unwrap(),
                b"ours"
            );
            assert!(tokio::fs::symlink_metadata(dir.join("download.bin.part"))
                .await
                .is_err());
            assert!(tokio::fs::symlink_metadata(dir.join("Report.pdf.part"))
                .await
                .is_err());
        }
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
