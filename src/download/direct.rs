//! GET-first start for links that must not be probed.
//!
//! Browser captures, signed URLs, and redirect targets can be single-use. The
//! first request is the GET that downloads the file, and its response is kept
//! open. Only then does one sibling `Range` request test for range support.
//! A matching 206 upgrades the transfer to multi-segment and both open
//! responses become segment bodies. Anything else leaves the kept response to
//! the single-stream path, so a refused second request costs nothing.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;

use super::body::reject_encoded_body;
use super::client::{download_client, download_client_for_slot};
use super::conn_budget::{host_key_for_budget, ConnectionPermit};
use super::context::TransferContext;
use super::fetch::{
    classify_segment_status, control_outcome, etags_differ, fetch_traced, last_modified_differs,
    sleep_interruptible, Charge, FetchOutcome, FetchRequest, HopTrace, RangeSpec, RangeStatus,
    STALL_TIMEOUT,
};
use super::filesystem::metadata_len;
use super::job::{ContentValidators, DownloadError, FailureCategory};
use super::preflight::{info_from_response, PreflightInfo};
use super::progress::CommitIdentity;
use super::resume::{resume_oracle, ResumeOracle};
use super::segment::partition;

const SIBLING_WAIT_MIN: Duration = Duration::from_millis(1500);
const SIBLING_WAIT_MAX: Duration = Duration::from_secs(5);
/// Retries of a transient failure before the single-stream path takes over.
const FIRST_RETRIES: u32 = 3;
const SIBLING_RETRIES: u32 = 1;

/// An open response and the connection permit it occupies.
pub(crate) struct OpenBody {
    pub(crate) permit: ConnectionPermit,
    pub(crate) result: Result<FetchOutcome, DownloadError>,
}

/// An open response that will feed the segment starting at `start`.
pub(crate) struct PrimedSegment {
    pub(crate) start: u64,
    /// Last byte this response carries.
    pub(crate) end: u64,
    pub(crate) permit: Option<ConnectionPermit>,
    pub(crate) outcome: FetchOutcome,
}

#[derive(Default)]
struct Stash {
    single: Option<OpenBody>,
    segments: Vec<PrimedSegment>,
}

/// Per-attempt state shared between planning and the transfer loops.
#[derive(Clone, Default)]
pub struct DirectStart {
    /// Probes were skipped or inconclusive; learn from the real GET.
    pub(crate) wanted: bool,
    /// The kept response belongs to the single-stream path.
    pub(crate) keep_single: bool,
    /// Size this attempt learned from HEAD alone, with no `Content-Range`.
    pub(crate) head_only_size: Option<u64>,
    /// What this attempt learned about its redirects.
    pub(crate) trace: HopTrace,
    stash: Arc<Mutex<Stash>>,
}

impl DirectStart {
    fn with<R>(&self, f: impl FnOnce(&mut Stash) -> R) -> R {
        f(&mut self.stash.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub(crate) fn take_single(&self) -> Option<OpenBody> {
        self.with(|stash| stash.single.take())
    }

    pub(crate) fn take_segments(&self) -> Vec<PrimedSegment> {
        self.with(|stash| std::mem::take(&mut stash.segments))
    }

    pub(crate) fn release(&self) {
        self.with(|stash| *stash = Stash::default());
    }
}

/// True when the two responses describe different versions of the file.
fn versions_differ(a: (Option<&str>, Option<&str>), b: (Option<&str>, Option<&str>)) -> bool {
    etags_differ(a.0, b.0) || last_modified_differs(a.1, b.1)
}

/// Backoff before asking again, when this failure looks transient and quick.
fn transient_delay(
    result: &Result<FetchOutcome, DownloadError>,
    attempt: u32,
    waited: Duration,
) -> Option<Duration> {
    let retry_after = match result {
        Err(error)
            if error.retryable
                && error.category == FailureCategory::Network
                && waited < SIBLING_WAIT_MAX =>
        {
            None
        }
        Ok(FetchOutcome {
            status: RangeStatus::Other {
                retryable: true, ..
            },
            retry_after,
            ..
        }) => *retry_after,
        _ => return None,
    };
    let delay = super::http::reconnect_backoff(attempt).max(retry_after.unwrap_or_default());
    (delay <= SIBLING_WAIT_MAX).then_some(delay)
}

/// Length of the whole file when this response carries all of it from byte 0.
fn whole_entity_len(outcome: &FetchOutcome) -> Option<u64> {
    match outcome.status {
        RangeStatus::OkFromZero if outcome.response.status() == StatusCode::OK => {
            outcome.response.content_length().filter(|&n| n > 0)
        }
        RangeStatus::Partial {
            start: 0,
            end,
            total: Some(total),
        } if total > 0 && end.checked_add(1) == Some(total) => Some(total),
        _ => None,
    }
}

/// Open the downloading GET and decide whether to go multi-segment.
/// `None` means the single-stream path owns whatever was learned.
pub(crate) async fn open(ctx: &mut TransferContext) -> Option<PreflightInfo> {
    if !ctx.direct.wanted
        || !ctx.multi_connection_enabled
        || ctx.job.rejected_partial
        || !matches!(resume_oracle(&ctx.job), ResumeOracle::FreshSingle)
        || metadata_len(&ctx.job.temp_path).await.unwrap_or(0) > 0
    {
        return None;
    }
    let client = download_client().ok()?;
    let host = host_key_for_budget(&ctx.resolved_url);
    let permit = ctx
        .conn_budget
        .acquire_interruptible(&host, &ctx.control)
        .await
        .ok()?;

    let mut held = Some(permit);
    let mut attempt = 0;
    let (result, ttfb) = loop {
        let started = Instant::now();
        let trace = ctx.direct.trace.clone();
        let result = fetch_traced(
            FetchRequest {
                client: &client,
                job_url: &ctx.job.url,
                url: &ctx.resolved_url,
                range: RangeSpec::Open { start: 0 },
                validators: &ctx.job.validators,
                handoff: ctx.handoff_auth.as_ref(),
                follow_redirects: true,
                control: &ctx.control,
                header_timeout: STALL_TIMEOUT,
            },
            None,
            Some(Charge {
                budget: &ctx.conn_budget,
                permit: &mut held,
            }),
            &trace,
        )
        .await;
        let ttfb = started.elapsed();
        // The redirector may work only once. Retries start at its target.
        if let Some(target) = trace.target() {
            ctx.resolved_url = target;
        }
        attempt += 1;
        if attempt > FIRST_RETRIES {
            break (result, ttfb);
        }
        let Some(delay) = transient_delay(&result, attempt, ttfb) else {
            break (result, ttfb);
        };
        drop(result);
        if sleep_interruptible(&ctx.control, delay).await.is_some() {
            return None;
        }
    };
    let permit = held?;

    let keep = |ctx: &mut TransferContext, permit, result| {
        ctx.direct.keep_single = true;
        ctx.direct
            .with(|stash| stash.single = Some(OpenBody { permit, result }));
    };

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            keep(ctx, permit, Err(error));
            return None;
        }
    };
    let usable = matches!(
        outcome.status,
        RangeStatus::OkFromZero | RangeStatus::Partial { start: 0, .. }
    ) && reject_encoded_body(outcome.response.headers()).is_ok();
    if !usable {
        keep(ctx, permit, Ok(outcome));
        return None;
    }

    let total = whole_entity_len(&outcome);
    let mut info = info_from_response(outcome.response.headers(), total, &outcome.final_url);
    let Some(total) = total.filter(|&n| may_upgrade(ctx, &info, n)) else {
        keep(ctx, permit, Ok(outcome));
        return Some(info);
    };

    match open_sibling(ctx, &info, total, ttfb).await {
        Some(sibling) => {
            if control_outcome(&ctx.control).is_some() {
                return None;
            }
            // Whichever response named the version, every later one must match.
            let seen = info_from_response(sibling.outcome.response.headers(), None, "");
            info.etag = info.etag.or(seen.etag);
            info.last_modified = info.last_modified.or(seen.last_modified);
            info.accept_ranges = Some(true);
            adopt_for_multi(ctx, &info, total).await;
            let first = PrimedSegment {
                start: 0,
                end: total - 1,
                permit: Some(permit),
                outcome,
            };
            ctx.direct
                .with(|stash| stash.segments = vec![first, sibling]);
        }
        None => {
            info.accept_ranges = Some(false);
            keep(ctx, permit, Ok(outcome));
        }
    }
    Some(info)
}

fn may_upgrade(ctx: &TransferContext, info: &PreflightInfo, total: u64) -> bool {
    let job = &ctx.job;
    let stored = job
        .validators
        .expected_size
        .filter(|&n| n > 0)
        .or((job.total_bytes > 0).then_some(job.total_bytes));
    // A stored size or identity that disagrees is the single-stream path's call.
    stored.is_none_or(|n| n == total)
        && !versions_differ(
            (
                job.validators.etag.as_deref(),
                job.validators.last_modified.as_deref(),
            ),
            (info.etag.as_deref(), info.last_modified.as_deref()),
        )
        && total >= ctx.multi_min_bytes
        && info.accept_ranges != Some(false)
        && partition(total, ctx.multi_max_segments).segments.len() >= 2
}

async fn open_sibling(
    ctx: &TransferContext,
    info: &PreflightInfo,
    total: u64,
    ttfb: Duration,
) -> Option<PrimedSegment> {
    let map = partition(total, ctx.multi_max_segments);
    let segment = map.segments.get(1)?;
    let (start, end) = (segment.start, segment.end);
    let host = host_key_for_budget(&info.final_url);
    // Never queue for a second connection while holding the first.
    let permit = ctx.conn_budget.try_acquire(&host).await?;
    let client = download_client_for_slot(1).ok()?;
    let validators = ContentValidators {
        etag: info.etag.clone(),
        last_modified: info.last_modified.clone(),
        expected_size: Some(total),
    };
    // Some hosts queue extra connections instead of refusing them.
    let wait = (ttfb * 4).clamp(SIBLING_WAIT_MIN, SIBLING_WAIT_MAX);
    let mut attempt = 0;
    let trace = HopTrace::rooted_at(&info.final_url);
    let mut url = info.final_url.clone();
    let outcome = loop {
        let asked = Instant::now();
        let result = tokio::time::timeout(
            wait,
            fetch_traced(
                FetchRequest {
                    client: &client,
                    job_url: &ctx.job.url,
                    url: &url,
                    range: RangeSpec::Closed { start, end },
                    validators: &validators,
                    handoff: ctx.handoff_auth.as_ref(),
                    follow_redirects: true,
                    control: &ctx.control,
                    header_timeout: wait,
                },
                None,
                None,
                &trace,
            ),
        )
        .await
        .ok()?;
        if let Some(target) = trace.target() {
            url = target;
        }
        attempt += 1;
        match transient_delay(&result, attempt, asked.elapsed()) {
            Some(delay) if attempt <= SIBLING_RETRIES && delay <= wait => {
                drop(result);
                if sleep_interruptible(&ctx.control, delay).await.is_some() {
                    return None;
                }
            }
            _ => break result.ok()?,
        }
    };

    let RangeStatus::Partial {
        end: got_end,
        total: Some(got_total),
        ..
    } = outcome.status
    else {
        return None;
    };
    let headers = outcome.response.headers();
    let sibling = info_from_response(headers, Some(got_total), &outcome.final_url);
    let same_entity = got_total == total
        && classify_segment_status(&outcome.status, start, end, Some(total)).is_ok()
        && reject_encoded_body(headers).is_ok()
        && !versions_differ(
            (info.etag.as_deref(), info.last_modified.as_deref()),
            (sibling.etag.as_deref(), sibling.last_modified.as_deref()),
        );
    same_entity.then_some(PrimedSegment {
        start,
        end: got_end,
        permit: Some(permit),
        outcome,
    })
}

async fn adopt_for_multi(ctx: &mut TransferContext, info: &PreflightInfo, total: u64) {
    let identity = CommitIdentity {
        total_bytes: Some(total),
        resume_supported: Some(true),
        validators: Some(ContentValidators {
            etag: info.etag.clone(),
            last_modified: info.last_modified.clone(),
            expected_size: Some(total),
        }),
        ..Default::default()
    };
    super::http::adopt_paths_for_fresh(ctx, info.filename.clone(), &info.final_url).await;
    ctx.resolved_url = info.final_url.clone();
    // The GET that just answered settled where this URL leads.
    ctx.direct.wanted = false;
    let _ = ctx.committer.commit(&mut ctx.job, identity).await;
}
