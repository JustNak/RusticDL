use std::error::Error as StdError;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, IF_RANGE, RANGE, REFERER, RETRY_AFTER};
use reqwest::{Client, StatusCode, Version};
use tokio::time::sleep;

use super::client::referer_for_url;
use super::conn_budget::{host_key_for_budget, ConnectionBudget, ConnectionPermit};
use super::filesystem::parse_content_range;
use super::handoff::{chain_headers_for_request, is_allowed_handoff_header, HandoffAuth};
use super::job::{
    download_error, ContentValidators, DownloadError, DownloadOutcome, FailureCategory,
    WorkerControl,
};

pub(crate) const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const MAX_REDIRECTS: u32 = 10;

/// Shorter than the client `read_timeout` (180s) so a silent TCP/HTTP2 body
/// or header wait does not sit at 98% with a stale live speed.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const CONTROL_POLL: Duration = Duration::from_millis(200);
const HEADER_CONTROL_POLL: Duration = Duration::from_millis(50);

pub(crate) const CONTROL_CONTINUE: u8 = 0;
pub(crate) const CONTROL_PAUSED: u8 = 1;
pub(crate) const CONTROL_CANCELED: u8 = 2;

pub(crate) fn control_outcome(control: &AtomicU8) -> Option<DownloadOutcome> {
    match control.load(Ordering::Relaxed) {
        CONTROL_PAUSED => Some(DownloadOutcome::Paused),
        CONTROL_CANCELED => Some(DownloadOutcome::Canceled),
        _ => None,
    }
}

pub fn store_control(control: &AtomicU8, value: WorkerControl) {
    let raw = match value {
        WorkerControl::Continue => CONTROL_CONTINUE,
        WorkerControl::Paused => CONTROL_PAUSED,
        WorkerControl::Canceled => CONTROL_CANCELED,
    };
    control.store(raw, Ordering::Relaxed);
}

pub(crate) fn stall_error(idle: Duration) -> DownloadError {
    download_error(
        FailureCategory::Network,
        format!("Download stalled (no data for {}s).", idle.as_secs().max(1)),
        true,
    )
}

pub(crate) fn download_error_from_control(outcome: DownloadOutcome) -> DownloadError {
    download_error(
        FailureCategory::Internal,
        match outcome {
            DownloadOutcome::Paused => "Download paused.".into(),
            DownloadOutcome::Canceled => "Download canceled.".into(),
            DownloadOutcome::Completed => "Interrupted.".into(),
        },
        false,
    )
}

pub(crate) async fn sleep_interruptible(
    control: &AtomicU8,
    total: Duration,
) -> Option<DownloadOutcome> {
    let deadline = tokio::time::Instant::now() + total;
    loop {
        if let Some(outcome) = control_outcome(control) {
            return Some(outcome);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let slice = (deadline - now).min(CONTROL_POLL);
        sleep(slice).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    Open { start: u64 },
    Closed { start: u64, end: u64 },
}

impl RangeSpec {
    pub fn start(self) -> u64 {
        match self {
            Self::Open { start } | Self::Closed { start, .. } => start,
        }
    }
}

pub struct FetchRequest<'a> {
    pub client: &'a Client,
    pub job_url: &'a str,
    pub url: &'a str,
    pub range: RangeSpec,
    pub validators: &'a ContentValidators,
    pub handoff: Option<&'a HandoffAuth>,
    pub follow_redirects: bool,
    pub control: &'a AtomicU8,
    pub header_timeout: Duration,
}

const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

pub struct FetchOutcome {
    pub response: reqwest::Response,
    pub final_url: String,
    pub status: RangeStatus,
    pub retry_after: Option<Duration>,
}

/// Parse a numeric `Retry-After` delta-seconds header, capped to keep retries bounded.
pub(crate) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    if secs == 0 {
        return None;
    }
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeStatus {
    OkFromZero,
    Partial {
        start: u64,
        end: u64,
        total: Option<u64>,
    },
    FullEntityWhenRangeRequested,
    RangeNotSatisfiable {
        at: u64,
    },
    AuthDenied {
        status: StatusCode,
    },
    RedirectWhenPinned,
    Other {
        status: StatusCode,
        retryable: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TransferRequestKind {
    Get { existing_bytes: u64 },
    GetClosed { start: u64, end: u64 },
    Head,
    RangeProbe,
}

#[cfg(test)]
pub async fn fetch_range(req: FetchRequest<'_>) -> Result<FetchOutcome, DownloadError> {
    fetch_charged(req, None).await
}

/// The connection permit a request runs under. It moves to each new host
/// before that host is asked.
pub(crate) struct Charge<'a> {
    pub(crate) budget: &'a std::sync::Arc<ConnectionBudget>,
    pub(crate) permit: &'a mut Option<ConnectionPermit>,
}

impl Charge<'_> {
    async fn move_to(&mut self, url: &str, control: &AtomicU8) -> Result<(), DownloadError> {
        let host = host_key_for_budget(url);
        if self.permit.as_ref().is_none_or(|p| p.is_for(&host)) {
            return Ok(());
        }
        if let Some(permit) = self.permit.take() {
            let moved = self
                .budget
                .rebind(permit, &host, control)
                .await
                .map_err(download_error_from_control)?;
            *self.permit = Some(moved);
        }
        Ok(())
    }
}

/// [`fetch_range`], keeping `charge` on the host being asked.
pub(crate) async fn fetch_charged(
    req: FetchRequest<'_>,
    charge: Option<Charge<'_>>,
) -> Result<FetchOutcome, DownloadError> {
    if req.follow_redirects {
        return follow_charged(req, None, charge, None).await;
    }
    let mut charge = charge;
    refuse_downgrade(is_https(req.job_url), req.url)?;
    if let Some(charge) = charge.as_mut() {
        charge.move_to(req.url, req.control).await?;
    }
    let response = send_for(&req, req.url, req.range).await?;
    if response.status().is_redirection() {
        return Ok(FetchOutcome {
            response,
            final_url: req.url.to_string(),
            status: RangeStatus::RedirectWhenPinned,
            retry_after: None,
        });
    }
    Ok(outcome_for(response, req.url.to_string(), req.range))
}

/// Connection failures in a row at one redirect target before the redirector
/// is asked whether it has another.
const DROPS_BEFORE_REASK: u32 = 2;
/// How often one attempt may go back to its redirector.
const MAX_REASKS: u32 = 8;

/// The furthest redirect target a request reached. Unlike
/// [`FetchOutcome::final_url`] it survives a network error at that target.
/// Reused across the requests of one attempt, it also remembers what those
/// requests learned about the target and the redirector before it.
#[derive(Clone, Default)]
pub(crate) struct HopTrace(std::sync::Arc<std::sync::Mutex<Hops>>);

#[derive(Clone, Default)]
struct Hops {
    target: Option<String>,
    /// Redirects the latest request followed.
    followed: u32,
    /// The redirector to ask again. `None` is the job's URL.
    root: Option<String>,
    /// Target kept after a transient failure, until it serves.
    kept: Option<String>,
    /// Connection failures in a row at `kept`.
    drops: u32,
    reasks: u32,
    /// The redirector answered a second visit without redirecting.
    single_use: bool,
    reasked: bool,
    /// Since when the latest request waits for headers.
    asked_at: Option<tokio::time::Instant>,
}

impl HopTrace {
    fn with<R>(&self, f: impl FnOnce(&mut Hops) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// A trace whose chain starts at `root` instead of the job's URL.
    pub(crate) fn rooted_at(root: &str) -> Self {
        let trace = Self::default();
        trace.with(|hops| hops.root = Some(root.to_string()));
        trace
    }

    fn reached(&self, url: &str) {
        self.with(|hops| {
            hops.target = Some(url.to_string());
            hops.followed += 1;
        });
    }

    fn followed(&self) -> u32 {
        self.with(|hops| hops.followed)
    }

    /// The latest request already asked the redirector about this refusal.
    pub(crate) fn reasked(&self) -> bool {
        self.with(|hops| hops.reasked)
    }

    /// `None` while the latest request followed no redirect.
    pub(crate) fn target(&self) -> Option<String> {
        self.with(|hops| hops.target.clone())
    }
}

fn is_transient(result: &Result<FetchOutcome, DownloadError>) -> bool {
    match result {
        Ok(outcome) => matches!(
            outcome.status,
            RangeStatus::Other {
                retryable: true,
                ..
            }
        ),
        Err(error) => error.retryable && error.category == FailureCategory::Network,
    }
}

fn may_have_expired(result: &Result<FetchOutcome, DownloadError>) -> bool {
    matches!(
        result,
        Ok(FetchOutcome {
            status: RangeStatus::AuthDenied { .. }
                | RangeStatus::Other {
                    status: StatusCode::GONE | StatusCode::NOT_FOUND,
                    ..
                },
            ..
        })
    )
}

/// Ask the redirector once more. Only another redirect shows it is reusable.
async fn ask_again(
    req: &FetchRequest<'_>,
    root: &str,
    trace: &HopTrace,
) -> Result<Option<reqwest::Response>, DownloadError> {
    let allowed = trace.with(|hops| {
        hops.drops = 0;
        if hops.single_use || hops.reasks >= MAX_REASKS {
            return false;
        }
        hops.reasks += 1;
        true
    });
    if !allowed {
        return Ok(None);
    }
    let probe = FetchRequest {
        header_timeout: req.header_timeout.min(PREFLIGHT_TIMEOUT),
        ..*req
    };
    let answer = send_hop(&probe, root).await;
    if let Some(outcome) = control_outcome(req.control) {
        return Err(download_error_from_control(outcome));
    }
    match answer {
        Ok(response) if response.status().is_redirection() => {
            if redirect_target(root, &response).is_some() {
                return Ok(Some(response));
            }
            trace.with(|hops| hops.single_use = true);
            Ok(None)
        }
        Ok(response) if !should_retry_status(response.status()) => {
            trace.with(|hops| hops.single_use = true);
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Where this request starts. After repeated connection failures at a kept
/// target that may be the redirector, with its new redirect in hand.
async fn choose_start(
    req: &FetchRequest<'_>,
    redirect: Option<reqwest::Response>,
    trace: &HopTrace,
) -> Result<(String, String, Option<reqwest::Response>), DownloadError> {
    let (root, reask) = trace.with(|hops| {
        hops.target = None;
        hops.followed = 0;
        hops.asked_at = None;
        hops.reasked = false;
        if hops.kept.as_deref() != Some(req.url) {
            hops.kept = None;
            hops.drops = 0;
        }
        let root = hops.root.clone().unwrap_or_else(|| req.job_url.to_string());
        (root, hops.drops >= DROPS_BEFORE_REASK)
    });
    if redirect.is_none() && reask && req.url != root {
        if let Some(fresh) = ask_again(req, &root, trace).await? {
            return Ok((root.clone(), root, Some(fresh)));
        }
    }
    Ok((req.url.to_string(), root, redirect))
}

/// Apply the retry target policy to what `start` answered.
async fn settle(
    req: &FetchRequest<'_>,
    root: &str,
    mut charge: Option<Charge<'_>>,
    trace: &HopTrace,
    mut result: Result<FetchOutcome, DownloadError>,
) -> Result<FetchOutcome, DownloadError> {
    if control_outcome(req.control).is_some() {
        return result;
    }
    let expired = may_have_expired(&result)
        && trace.with(|hops| hops.followed == 0 && hops.kept.as_deref() == Some(req.url));
    if expired && req.url != root {
        trace.with(|hops| hops.reasked = true);
        if let Some(fresh) = ask_again(req, root, trace).await? {
            let again = FetchRequest { url: root, ..*req };
            result = follow_charged(again, Some(fresh), charge.take(), Some(trace)).await;
        }
    }
    let transient = is_transient(&result);
    let dropped = transient && result.is_err();
    let at = match &result {
        Ok(outcome) => outcome.final_url.clone(),
        Err(_) => trace.target().unwrap_or_else(|| req.url.to_string()),
    };
    trace.with(|hops| {
        if transient && at != root {
            if hops.kept.as_deref() != Some(at.as_str()) {
                hops.drops = 0;
            }
            hops.drops = if dropped { hops.drops + 1 } else { 0 };
            hops.kept = Some(at);
        } else {
            hops.kept = None;
            hops.drops = 0;
        }
    });
    result
}

/// Follow redirects from `req.url` and record each target in `trace`. With a
/// 3xx already received for `req.url`, that URL is not requested again.
pub(crate) async fn fetch_traced(
    req: FetchRequest<'_>,
    redirect: Option<reqwest::Response>,
    mut charge: Option<Charge<'_>>,
    trace: &HopTrace,
) -> Result<FetchOutcome, DownloadError> {
    let (start, root, redirect) = choose_start(&req, redirect, trace).await?;
    let first = FetchRequest { url: &start, ..req };
    let lent = charge.as_mut().map(|c| Charge {
        budget: c.budget,
        permit: &mut *c.permit,
    });
    let result = follow_charged(first, redirect, lent, Some(trace)).await;
    settle(&req, &root, charge, trace, result).await
}

/// [`fetch_traced`] for a request other connections wait on. When no answer
/// comes within `after`, the hop being waited on is asked a second time, on
/// the host's reserve outside the budget when no connection is spare. The
/// first 206 wins. If neither brings one, the request
/// that got further along the chain decides, and on the same hop the first
/// one does, so a slow one-time link loses nothing. A transient failure of the
/// second request is reported once the first had `after` more to answer.
pub(crate) async fn fetch_hedged(
    req: FetchRequest<'_>,
    charge: Charge<'_>,
    trace: &HopTrace,
    after: Duration,
) -> Result<FetchOutcome, DownloadError> {
    let again = FetchRequest { ..req };
    let (start, root, redirect) = choose_start(&req, None, trace).await?;
    let budget = charge.budget;
    let lent = Charge {
        budget,
        permit: &mut *charge.permit,
    };
    let first = FetchRequest { url: &start, ..req };
    let result = race(first, redirect, lent, trace, after).await;
    settle(&again, &root, Some(charge), trace, result).await
}

async fn race(
    req: FetchRequest<'_>,
    redirect: Option<reqwest::Response>,
    charge: Charge<'_>,
    trace: &HopTrace,
    after: Duration,
) -> Result<FetchOutcome, DownloadError> {
    let budget = charge.budget;
    let mut permit = charge.permit.take();
    let again = FetchRequest { ..req };
    let start = req.url.to_string();
    let origin = start.clone();
    let control = req.control;
    let usable = |result: &Result<FetchOutcome, DownloadError>| {
        matches!(
            result,
            Ok(FetchOutcome {
                status: RangeStatus::Partial { .. },
                ..
            })
        )
    };

    let mut spare = None;
    let spare_trace = HopTrace::default();
    let ahead = || spare_trace.followed() > trace.followed();
    let (result, won) = {
        let first = follow_charged(
            req,
            redirect,
            Some(Charge {
                budget,
                permit: &mut permit,
            }),
            Some(trace),
        );
        tokio::pin!(first);
        // Only time spent waiting for headers counts, not time queued for a
        // connection to the next host.
        let overdue = async {
            let mut wait = after;
            loop {
                sleep(wait).await;
                wait = match trace.with(|hops| hops.asked_at) {
                    Some(at) if at.elapsed() >= after => break,
                    Some(at) => after.saturating_sub(at.elapsed()),
                    None => after,
                };
            }
        };
        tokio::select! {
            biased;
            result = &mut first => (result, false),
            _ = overdue => {
                let hop = trace.target().unwrap_or(start);
                spare_trace.with(|hops| {
                    *hops = Hops {
                        target: trace.target(),
                        followed: trace.followed(),
                        ..Default::default()
                    }
                });
                spare = budget.acquire_overtaking(&host_key_for_budget(&hop)).await;
                if spare.is_none() {
                    (first.await, false)
                } else {
                    let second = follow_charged(
                        FetchRequest { url: &hop, ..again },
                        None,
                        Some(Charge {
                            budget,
                            permit: &mut spare,
                        }),
                        Some(&spare_trace),
                    );
                    tokio::pin!(second);
                    tokio::select! {
                        biased;
                        result = &mut first => {
                            if usable(&result) || control_outcome(control).is_some() {
                                (result, false)
                            } else {
                                match tokio::time::timeout(after, second).await {
                                    Ok(other) if usable(&other) || ahead() => (other, true),
                                    _ => (result, false),
                                }
                            }
                        }
                        other = &mut second => {
                            if usable(&other) {
                                (other, true)
                            } else {
                                let level = spare_trace.followed() >= trace.followed();
                                let waited = if level && is_transient(&other) {
                                    tokio::time::timeout(after, &mut first).await.ok()
                                } else {
                                    Some(first.await)
                                };
                                match waited {
                                    Some(result)
                                        if !ahead() || control_outcome(control).is_some() =>
                                    {
                                        (result, false)
                                    }
                                    _ => (other, true),
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    if won {
        let (target, followed) = spare_trace.with(|hops| (hops.target.clone(), hops.followed));
        trace.with(|hops| {
            hops.target = target;
            hops.followed = followed;
        });
    }
    if won && spare.as_ref().is_some_and(ConnectionPermit::is_reserve) {
        // The winner inherits the budgeted permit and frees the reserve.
        drop(spare);
        let at = trace.target().unwrap_or(origin);
        let host = host_key_for_budget(match &result {
            Ok(outcome) => &outcome.final_url,
            Err(_) => &at,
        });
        let kept = match permit {
            Some(permit) => budget.rebind(permit, &host, control).await,
            None => budget.acquire_interruptible(&host, control).await,
        };
        *charge.permit = Some(kept.map_err(download_error_from_control)?);
        return result;
    }
    *charge.permit = if won { spare } else { permit };
    result
}

fn outcome_for(response: reqwest::Response, final_url: String, range: RangeSpec) -> FetchOutcome {
    let status = classify_range_status(&response, range);
    let retry_after = parse_retry_after(response.headers());
    FetchOutcome {
        response,
        final_url,
        status,
        retry_after,
    }
}

async fn send_for(
    req: &FetchRequest<'_>,
    url: &str,
    range: RangeSpec,
) -> Result<reqwest::Response, DownloadError> {
    send_transfer_get(
        req.client,
        req.job_url,
        url,
        range,
        req.validators,
        req.handoff,
        req.control,
        req.header_timeout,
    )
    .await
}

/// One hop of a chain. Some redirectors reject Range, on any hop. Ask once
/// more without it, only to learn where they point.
async fn send_hop(req: &FetchRequest<'_>, url: &str) -> Result<reqwest::Response, DownloadError> {
    let response = send_for(req, url, req.range).await?;
    let sends_range = !matches!(req.range, RangeSpec::Open { start: 0 });
    if response.status() == StatusCode::BAD_REQUEST && sends_range {
        let plain = send_for(req, url, RangeSpec::Open { start: 0 }).await?;
        // A busy redirector has not said no.
        if plain.status().is_redirection() || should_retry_status(plain.status()) {
            return Ok(plain);
        }
    }
    Ok(response)
}

async fn follow_charged(
    req: FetchRequest<'_>,
    mut first: Option<reqwest::Response>,
    mut charge: Option<Charge<'_>>,
    trace: Option<&HopTrace>,
) -> Result<FetchOutcome, DownloadError> {
    let mut chain = Chain::new(req.url, is_https(req.job_url));
    refuse_downgrade(chain.secure, req.url)?;
    loop {
        if let Some(outcome) = control_outcome(req.control) {
            return Err(download_error_from_control(outcome));
        }
        let response = match first.take() {
            Some(response) => response,
            None => {
                // Going back to the original URL for a refresh keeps the
                // permit where the body will come from.
                if let Some(charge) = charge.as_mut() {
                    if chain.redirects > 0 || req.url != req.job_url {
                        charge.move_to(&chain.current, req.control).await?;
                    }
                }
                if let Some(trace) = trace {
                    trace.with(|hops| hops.asked_at = Some(tokio::time::Instant::now()));
                }
                let response = send_hop(&req, &chain.current).await;
                if let Some(trace) = trace {
                    trace.with(|hops| hops.asked_at = None);
                }
                response?
            }
        };
        if !chain.advance(&response)? {
            return Ok(outcome_for(response, chain.current, req.range));
        }
        if let Some(trace) = trace {
            trace.reached(&chain.current);
        }
    }
}

fn is_https(url: &str) -> bool {
    url.starts_with("https://") || url::Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

fn refuse_downgrade(secure: bool, url: &str) -> Result<(), DownloadError> {
    if secure && !is_https(url) {
        return Err(download_error(
            FailureCategory::Http,
            "Refused a redirect from HTTPS to an insecure HTTP address.".into(),
            false,
        ));
    }
    Ok(())
}

/// Where a 3xx points. `None` when it names no target that may be followed.
pub(crate) fn redirect_target(current: &str, response: &reqwest::Response) -> Option<String> {
    let next = next_hop(current, response).ok()?;
    refuse_downgrade(is_https(current), &next).ok()?;
    Some(next)
}

fn next_hop(current: &str, response: &reqwest::Response) -> Result<String, DownloadError> {
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            download_error(
                FailureCategory::Http,
                "Redirect missing Location header.".into(),
                false,
            )
        })?;
    resolve_redirect_location(current, location)
}

struct Chain {
    current: String,
    redirects: u32,
    /// Some hop so far used HTTPS.
    secure: bool,
}

impl Chain {
    fn new(start: &str, secure: bool) -> Self {
        Self {
            current: start.to_string(),
            redirects: 0,
            secure: secure || is_https(start),
        }
    }

    /// Move to the next hop. `false` when `response` is the final answer.
    fn advance(&mut self, response: &reqwest::Response) -> Result<bool, DownloadError> {
        if !response.status().is_redirection() {
            return Ok(false);
        }
        let next = next_hop(&self.current, response)?;
        refuse_downgrade(self.secure, &next)?;
        self.redirects += 1;
        if self.redirects > MAX_REDIRECTS {
            return Err(download_error(
                FailureCategory::Http,
                "Too many redirects.".into(),
                false,
            ));
        }
        self.secure |= is_https(&next);
        self.current = next;
        Ok(true)
    }
}

/// One request with no redirect following. Pause and Cancel interrupt it.
pub(crate) async fn send_probe(
    client: &Client,
    kind: TransferRequestKind,
    job_url: &str,
    url: &str,
    handoff: Option<&HandoffAuth>,
    control: &AtomicU8,
) -> Result<reqwest::Response, ProbeError> {
    if refuse_downgrade(is_https(job_url), url).is_err() {
        return Err(ProbeError::Failed);
    }
    let build = || build_transfer_request(client, kind, job_url, url, handoff);
    match send_with_header_stall(build(), control, PREFLIGHT_TIMEOUT).await {
        Ok(response) => Ok(response),
        Err(HeaderSendError::Reqwest(error))
            if should_try_http3(&error) && url.starts_with("https://") =>
        {
            send_with_header_stall(build().version(Version::HTTP_3), control, PREFLIGHT_TIMEOUT)
                .await
                .map_err(|error| match error {
                    HeaderSendError::Stalled => ProbeError::TimedOut,
                    _ => ProbeError::Failed,
                })
        }
        Err(HeaderSendError::Stalled) => Err(ProbeError::TimedOut),
        Err(HeaderSendError::Reqwest(error)) if error.is_timeout() => Err(ProbeError::TimedOut),
        Err(_) => Err(ProbeError::Failed),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeError {
    TimedOut,
    Failed,
}

#[cfg(test)]
pub async fn send_following_redirects<F, Fut>(
    start_url: &str,
    control: &AtomicU8,
    mut send_once: F,
) -> Result<(reqwest::Response, String), DownloadError>
where
    F: FnMut(&str) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, DownloadError>>,
{
    let mut chain = Chain::new(start_url, false);
    loop {
        if let Some(outcome) = control_outcome(control) {
            return Err(download_error_from_control(outcome));
        }
        let response = send_once(&chain.current).await?;
        if !chain.advance(&response)? {
            return Ok((response, chain.current));
        }
    }
}

pub(crate) fn build_transfer_request(
    client: &Client,
    kind: TransferRequestKind,
    job_url: &str,
    url: &str,
    handoff_auth: Option<&HandoffAuth>,
) -> reqwest::RequestBuilder {
    let mut request = match kind {
        TransferRequestKind::Get { .. }
        | TransferRequestKind::GetClosed { .. }
        | TransferRequestKind::RangeProbe => client.get(url),
        TransferRequestKind::Head => client.head(url),
    };
    request = request.header(ACCEPT_ENCODING, "identity");

    let mut has_referer = false;
    for header in chain_headers_for_request(job_url, url, handoff_auth) {
        if !is_allowed_handoff_header(&header.name) {
            continue;
        }
        if header.name.eq_ignore_ascii_case("referer") {
            has_referer = true;
        }
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(header.name.as_bytes()),
            reqwest::header::HeaderValue::from_str(&header.value),
        ) {
            request = request.header(name, value);
        }
    }

    if !has_referer {
        if let Some(referer) = referer_for_url(url) {
            request = request.header(REFERER, referer);
        }
    }

    match kind {
        TransferRequestKind::Get { existing_bytes } if existing_bytes > 0 => {
            request = request.header(RANGE, format!("bytes={existing_bytes}-"));
        }
        TransferRequestKind::GetClosed { start, end } => {
            request = request.header(RANGE, format!("bytes={start}-{end}"));
        }
        TransferRequestKind::RangeProbe => {
            request = request.header(RANGE, "bytes=0-0");
        }
        _ => {}
    }

    request
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_download_request(
    client: &Client,
    job_url: &str,
    url: &str,
    existing_bytes: u64,
    validators: &ContentValidators,
    handoff_auth: Option<&HandoffAuth>,
) -> reqwest::RequestBuilder {
    apply_if_range(
        build_transfer_request(
            client,
            TransferRequestKind::Get { existing_bytes },
            job_url,
            url,
            handoff_auth,
        ),
        existing_bytes > 0,
        validators,
    )
}

pub(crate) fn resolve_redirect_location(
    current: &str,
    location: &str,
) -> Result<String, DownloadError> {
    match url::Url::parse(location) {
        Ok(absolute) => Ok(absolute.to_string()),
        Err(_) => {
            let base = url::Url::parse(current).map_err(|error| {
                download_error(
                    FailureCategory::Http,
                    format!("Invalid URL during redirect: {error}"),
                    false,
                )
            })?;
            base.join(location).map(|u| u.to_string()).map_err(|error| {
                download_error(
                    FailureCategory::Http,
                    format!("Invalid redirect target: {error}"),
                    false,
                )
            })
        }
    }
}

pub(crate) fn should_retry_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::MISDIRECTED_REQUEST
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    ) || status.is_server_error()
}

/// Strong ETags are usable for If-Range. Weak form is `W/"…"` (RFC 7232).
pub(crate) fn is_strong_etag(etag: &str) -> bool {
    let t = etag.trim();
    !t.is_empty() && !t.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("W/"))
}

/// If-Range value selection (normative):
/// - strong ETag → prefer it
/// - weak ETag only → prefer Last-Modified if present, else bare Range (`None`)
/// - Last-Modified (no strong ETag) → use it
/// - none → bare Range
pub(crate) fn if_range_header_value(validators: &ContentValidators) -> Option<&str> {
    if let Some(etag) = validators.etag.as_deref() {
        let etag = etag.trim();
        if is_strong_etag(etag) {
            return Some(etag);
        }
    }
    validators
        .last_modified
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// True when both ETags are present and name different versions. Weak and
/// strong forms of one tag are the same version.
pub(crate) fn etags_differ(a: Option<&str>, b: Option<&str>) -> bool {
    fn opaque(tag: &str) -> &str {
        let tag = tag.trim();
        let tag = if is_strong_etag(tag) {
            tag
        } else {
            tag.get(2..).unwrap_or(tag).trim()
        };
        tag.trim_matches('"')
    }
    match (present(a), present(b)) {
        (Some(a), Some(b)) => opaque(a) != opaque(b),
        _ => false,
    }
}

pub(crate) fn last_modified_differs(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((present(a), present(b)), (Some(a), Some(b)) if a != b)
}

pub(crate) fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// Size mismatch when both stored expected_size and a numeric Content-Range total are known.
pub(crate) fn content_range_size_mismatch(
    content_range_total: Option<u64>,
    expected_size: Option<u64>,
) -> Option<(u64, u64)> {
    match (content_range_total, expected_size) {
        (Some(total), Some(expected)) if total != expected => Some((total, expected)),
        _ => None,
    }
}

pub fn format_reqwest_error(error: &reqwest::Error) -> String {
    let chain = format_error_chain(error);
    if looks_like_tls_interference(&chain) {
        format!(
            "{chain}. Hint: TLS handshake failed — possible router web filter (e.g. ASUS AiProtection), \
antivirus HTTPS scan, or blocked domain. Browsers may still work via HTTP/3/QUIC; try allowlisting \
the host or copy the browser's final download URL."
        )
    } else {
        chain
    }
}

fn apply_if_range(
    mut request: reqwest::RequestBuilder,
    ranged: bool,
    validators: &ContentValidators,
) -> reqwest::RequestBuilder {
    if ranged {
        if let Some(if_range) = if_range_header_value(validators) {
            if let Ok(value) = reqwest::header::HeaderValue::from_str(if_range) {
                request = request.header(IF_RANGE, value);
            }
        }
    }
    request
}

fn range_kind(range: RangeSpec) -> TransferRequestKind {
    match range {
        RangeSpec::Open { start } => TransferRequestKind::Get {
            existing_bytes: start,
        },
        RangeSpec::Closed { start, end } => TransferRequestKind::GetClosed { start, end },
    }
}

enum HeaderSendError {
    Reqwest(reqwest::Error),
    Stalled,
    Control(DownloadOutcome),
}

async fn send_with_header_stall(
    builder: reqwest::RequestBuilder,
    control: &AtomicU8,
    header_timeout: Duration,
) -> Result<reqwest::Response, HeaderSendError> {
    if let Some(outcome) = control_outcome(control) {
        return Err(HeaderSendError::Control(outcome));
    }
    let send = builder.send();
    tokio::pin!(send);
    let deadline = tokio::time::Instant::now() + header_timeout;
    loop {
        if let Some(outcome) = control_outcome(control) {
            return Err(HeaderSendError::Control(outcome));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(HeaderSendError::Stalled);
        }
        let slice = (deadline - now).min(HEADER_CONTROL_POLL);
        tokio::select! {
            biased;
            result = send.as_mut() => {
                return result.map_err(HeaderSendError::Reqwest);
            }
            _ = sleep(slice) => {}
        }
    }
}

fn map_header_send_error(error: HeaderSendError, header_timeout: Duration) -> DownloadError {
    match error {
        HeaderSendError::Reqwest(error) => connect_error_tcp(&error),
        HeaderSendError::Stalled => stall_error(header_timeout),
        HeaderSendError::Control(outcome) => download_error_from_control(outcome),
    }
}

async fn send_transfer_get(
    client: &Client,
    job_url: &str,
    url: &str,
    range: RangeSpec,
    validators: &ContentValidators,
    handoff: Option<&HandoffAuth>,
    control: &AtomicU8,
    header_timeout: Duration,
) -> Result<reqwest::Response, DownloadError> {
    // A closed range from byte 0 is a segment like any other.
    let ranged = !matches!(range, RangeSpec::Open { start: 0 });
    let primary = send_with_header_stall(
        apply_if_range(
            build_transfer_request(client, range_kind(range), job_url, url, handoff),
            ranged,
            validators,
        ),
        control,
        header_timeout,
    )
    .await;

    match primary {
        Ok(response) => Ok(response),
        Err(HeaderSendError::Control(outcome)) => Err(download_error_from_control(outcome)),
        Err(HeaderSendError::Stalled) => Err(stall_error(header_timeout)),
        Err(HeaderSendError::Reqwest(error))
            if should_try_http3(&error) && url.starts_with("https://") =>
        {
            match send_with_header_stall(
                apply_if_range(
                    build_transfer_request(client, range_kind(range), job_url, url, handoff),
                    ranged,
                    validators,
                )
                .version(Version::HTTP_3),
                control,
                header_timeout,
            )
            .await
            {
                Ok(response) => Ok(response),
                Err(HeaderSendError::Reqwest(http3_error)) => {
                    Err(connect_error_tcp_and_h3(&error, &http3_error))
                }
                Err(other) => Err(map_header_send_error(other, header_timeout)),
            }
        }
        Err(HeaderSendError::Reqwest(error)) => Err(connect_error_tcp(&error)),
    }
}

fn classify_range_status(response: &reqwest::Response, range: RangeSpec) -> RangeStatus {
    let requested_start = range.start();
    let closed_end = match range {
        RangeSpec::Closed { end, .. } => Some(end),
        RangeSpec::Open { .. } => None,
    };
    let status = response.status();
    if status.is_redirection() {
        return RangeStatus::RedirectWhenPinned;
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE && requested_start > 0 {
        return RangeStatus::RangeNotSatisfiable {
            at: requested_start,
        };
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return RangeStatus::AuthDenied { status };
    }
    // A closed segment (including segment 0) is only a slice when the server
    // answers 206. HTTP 200 is the whole entity — do not treat it as this slice.
    if status == StatusCode::OK && (requested_start > 0 || closed_end.is_some()) {
        return RangeStatus::FullEntityWhenRangeRequested;
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Some((start, end, total)) = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range)
        {
            return RangeStatus::Partial { start, end, total };
        }
        // 206 without Content-Range is fail-closed for every closed segment,
        // including offset 0. An open GET from 0 may still be a full entity.
        if closed_end.is_some() || requested_start > 0 {
            return RangeStatus::Other {
                status,
                retryable: false,
            };
        }
        return RangeStatus::OkFromZero;
    }
    if status.is_success() && requested_start == 0 && closed_end.is_none() {
        return RangeStatus::OkFromZero;
    }
    RangeStatus::Other {
        status,
        retryable: should_retry_status(status),
    }
}

pub(crate) fn should_try_http3(error: &reqwest::Error) -> bool {
    should_try_http3_decision(
        error.is_timeout(),
        error.is_connect(),
        error.is_request(),
        &format_error_chain(error),
    )
}

fn should_try_http3_decision(
    is_timeout: bool,
    is_connect: bool,
    is_request: bool,
    chain: &str,
) -> bool {
    if is_timeout {
        return false;
    }
    should_try_http3_flags(is_connect, is_request, chain)
}

fn should_try_http3_flags(is_connect: bool, is_request: bool, chain: &str) -> bool {
    is_connect || is_request || looks_like_tls_failure_text(chain)
}

fn looks_like_tls_failure_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("tls")
        || text.contains("ssl")
        || text.contains("certificate")
        || text.contains("handshake")
        || text.contains("corrupt message")
        || text.contains("invalidcontenttype")
        || text.contains("invalid content type")
        || text.contains("sec_e_invalid_token")
        || text.contains("frame size")
        || text.contains("corrupted frame")
}

fn format_error_chain(error: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let top = error.to_string();
    parts.push(top);

    let mut source = error.source();
    while let Some(err) = source {
        let text = err.to_string();
        if parts.iter().all(|p| p != &text) {
            parts.push(text);
        }
        source = err.source();
    }

    if parts.len() == 1 {
        return parts.remove(0);
    }

    let root_path = parts[1..].join(" → ");
    format!("{} ({})", parts[0], root_path)
}

fn looks_like_tls_interference(chain: &str) -> bool {
    let lower = chain.to_ascii_lowercase();
    lower.contains("corrupt message")
        || lower.contains("invalidcontenttype")
        || lower.contains("invalid content type")
        || lower.contains("sec_e_invalid_token")
        || lower.contains("token supplied to the function is invalid")
        || lower.contains("frame size")
        || lower.contains("corrupted frame")
        || lower.contains("certificate")
        || (lower.contains("tls")
            && (lower.contains("fail") || lower.contains("error") || lower.contains("handshake")))
        || (lower.contains("ssl")
            && (lower.contains("fail") || lower.contains("error") || lower.contains("handshake")))
}

/// Transport failures that should keep a download alive on a weak link.
/// Flag checks miss some hyper/rustls resets; the message is the backup.
pub(crate) fn reqwest_failure_is_retryable(error: &reqwest::Error) -> bool {
    error.is_timeout()
        || error.is_connect()
        || error.is_request()
        || error.is_body()
        || error.is_decode()
        || transport_text_is_transient(&format_error_chain(error))
}

pub(crate) fn transport_text_is_transient(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "connection reset",
        "connection aborted",
        "broken pipe",
        "unexpected eof",
        "unexpected end of file",
        "incomplete message",
        "early eof",
        "bytes remaining",
        "timed out",
        "temporarily unavailable",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "stream closed",
        "goaway",
        "reset by peer",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn connect_error_tcp(error: &reqwest::Error) -> DownloadError {
    download_error(
        FailureCategory::Network,
        format!("Could not connect: {}", format_reqwest_error(error)),
        reqwest_failure_is_retryable(error),
    )
}

pub(crate) const RANGE_IGNORED_MESSAGE: &str =
    "Server ignored Range on a multi-segment resume. Use Restart.";

pub(crate) fn classify_segment_status(
    status: &RangeStatus,
    range_start: u64,
    range_end: u64,
    expected_size: Option<u64>,
) -> Result<(), DownloadError> {
    match status {
        RangeStatus::RedirectWhenPinned => Err(download_error(
            FailureCategory::Network,
            "Unexpected redirect on segment request.".into(),
            true,
        )),
        RangeStatus::AuthDenied { status } => Err(download_error(
            FailureCategory::Http,
            format!(
                "Download failed with HTTP {status}. Access denied — the link may require a browser session, cookies, or a fresh token."
            ),
            false,
        )),
        RangeStatus::RangeNotSatisfiable { at } => Err(download_error(
            FailureCategory::Resume,
            format!(
                "Server rejected resume at {at} bytes. Use Restart to download from zero."
            ),
            false,
        )),
        RangeStatus::FullEntityWhenRangeRequested => Err(download_error(
            FailureCategory::Resume,
            RANGE_IGNORED_MESSAGE.into(),
            false,
        )),
        RangeStatus::Other { status, retryable } => {
            if *status == StatusCode::PARTIAL_CONTENT {
                return Err(missing_content_range_error());
            }
            Err(download_error(
                FailureCategory::Http,
                format!("Download failed with HTTP {status}."),
                *retryable,
            ))
        }
        RangeStatus::Partial { start, end, total } => {
            // A shorter 206 is a prefix of this slice. Some servers cap a
            // Range response; the caller resumes the remainder. A different
            // start, or an end past this slice, would overlap the next segment.
            let prefix = *start == range_start && *end >= range_start && *end <= range_end;
            if !prefix {
                return Err(download_error(
                    FailureCategory::Resume,
                    format!(
                        "Unexpected resume range (got {start}-{end}, expected {range_start}-{range_end}). Use Restart."
                    ),
                    false,
                ));
            }
            if let Some((remote, expected)) = content_range_size_mismatch(*total, expected_size) {
                return Err(download_error(
                    FailureCategory::Resume,
                    format!(
                        "Remote size changed ({remote} bytes vs expected {expected}). Use Restart."
                    ),
                    false,
                ));
            }
            Ok(())
        }
        RangeStatus::OkFromZero => Err(download_error(
            FailureCategory::Resume,
            RANGE_IGNORED_MESSAGE.into(),
            false,
        )),
    }
}

/// 206 whose `Content-Range` is exactly this closed slice. HTTP 200, a missing
/// header, and a different span all fail — including a request for byte 0.
pub(crate) fn closed_slice_matches(response: &reqwest::Response, start: u64, end: u64) -> bool {
    let status = classify_range_status(response, RangeSpec::Closed { start, end });
    classify_segment_status(&status, start, end, None).is_ok()
}

pub(crate) fn missing_content_range_error() -> DownloadError {
    download_error(
        FailureCategory::Http,
        "Missing or invalid Content-Range on partial response. Use Restart.".into(),
        true,
    )
}

fn connect_error_tcp_and_h3(tcp: &reqwest::Error, http3: &reqwest::Error) -> DownloadError {
    let tcp_detail = format_reqwest_error(tcp);
    let h3_detail = format_reqwest_error(http3);
    let retryable = reqwest_failure_is_retryable(tcp) || reqwest_failure_is_retryable(http3);
    let message = if tcp_detail == h3_detail {
        format!("Could not connect (TCP + HTTP/3): {tcp_detail}")
    } else {
        format!("Could not connect. TCP/HTTPS: {tcp_detail} | HTTP/3 (QUIC): {h3_detail}")
    };
    download_error(FailureCategory::Network, message, retryable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::client::download_client;
    use crate::download::handoff::{HandoffAuth, HandoffAuthHeader};
    use reqwest::header::{IF_RANGE, RANGE};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, oneshot};

    async fn spawn_scripted_server(
        replies: Vec<String>,
    ) -> (
        String,
        mpsc::UnboundedReceiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::unbounded_channel::<String>();

        let handle = tokio::spawn(async move {
            let mut replies = replies.into_iter();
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
                    if collected.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    if collected.len() > 16_384 {
                        break;
                    }
                }
                let request_text = String::from_utf8_lossy(&collected).to_string();
                let _ = tx.send(request_text);

                let Some(reply) = replies.next() else {
                    break;
                };
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), rx, handle)
    }

    fn fetch_req<'a>(
        client: &'a Client,
        url: &'a str,
        range: RangeSpec,
        validators: &'a ContentValidators,
        handoff: Option<&'a HandoffAuth>,
        follow_redirects: bool,
        control: &'a AtomicU8,
    ) -> FetchRequest<'a> {
        FetchRequest {
            client,
            job_url: url,
            url,
            range,
            validators,
            handoff,
            follow_redirects,
            control,
            header_timeout: STALL_TIMEOUT,
        }
    }

    #[test]
    fn tls_interference_hint_matches_known_patterns() {
        assert!(looks_like_tls_interference(
            "error sending request (received corrupt message of type InvalidContentType)"
        ));
        assert!(looks_like_tls_interference(
            "The token supplied to the function is invalid (os error -2146893048)"
        ));
        assert!(!looks_like_tls_interference("connection refused"));
    }

    #[test]
    fn http3_fallback_triggers_on_connect_request_and_tls_not_timeout() {
        assert!(should_try_http3_flags(true, false, "connection refused"));
        assert!(should_try_http3_flags(false, true, "connection refused"));
        assert!(should_try_http3_flags(
            false,
            false,
            "error sending request (received corrupt message of type InvalidContentType)"
        ));
        assert!(should_try_http3_flags(
            false,
            false,
            "TLS handshake failure"
        ));
        assert!(!should_try_http3_flags(false, false, "connection refused"));
        assert!(!should_try_http3_decision(
            true,
            true,
            true,
            "TLS handshake failure"
        ));
        assert!(looks_like_tls_failure_text(
            "error sending request (received corrupt message of type InvalidContentType)"
        ));
        assert!(looks_like_tls_failure_text("TLS handshake failure"));
        assert!(!looks_like_tls_failure_text("connection refused"));
    }

    #[test]
    fn is_strong_etag_rejects_weak() {
        assert!(is_strong_etag("\"abc123\""));
        assert!(is_strong_etag("\"cdn-opaque-v2\""));
        assert!(!is_strong_etag("W/\"abc123\""));
        assert!(!is_strong_etag("w/\"weak\""));
        assert!(!is_strong_etag(""));
        assert!(!is_strong_etag("   "));
    }

    #[test]
    fn if_range_prefers_strong_etag_over_last_modified() {
        let v = ContentValidators {
            etag: Some("\"strong-1\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
            expected_size: Some(1_048_576),
        };
        assert_eq!(if_range_header_value(&v), Some("\"strong-1\""));
    }

    #[test]
    fn if_range_weak_etag_falls_back_to_last_modified() {
        let v = ContentValidators {
            etag: Some("W/\"5f4dcc3b\"".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            expected_size: Some(999),
        };
        assert_eq!(
            if_range_header_value(&v),
            Some("Mon, 01 Jan 2024 00:00:00 GMT")
        );
    }

    #[test]
    fn if_range_weak_etag_only_uses_bare_range() {
        let v = ContentValidators {
            etag: Some("W/\"only-weak\"".into()),
            last_modified: None,
            expected_size: Some(100),
        };
        assert_eq!(if_range_header_value(&v), None);
    }

    #[test]
    fn if_range_last_modified_only() {
        let v = ContentValidators {
            etag: None,
            last_modified: Some("Tue, 15 Nov 1994 12:45:26 GMT".into()),
            expected_size: None,
        };
        assert_eq!(
            if_range_header_value(&v),
            Some("Tue, 15 Nov 1994 12:45:26 GMT")
        );
    }

    #[test]
    fn if_range_none_when_empty_validators() {
        assert_eq!(if_range_header_value(&ContentValidators::default()), None);
    }

    #[test]
    fn content_range_size_mismatch_numeric_only() {
        assert_eq!(
            content_range_size_mismatch(Some(1000), Some(2000)),
            Some((1000, 2000))
        );
        assert_eq!(content_range_size_mismatch(Some(1000), Some(1000)), None);
        assert_eq!(content_range_size_mismatch(None, Some(1000)), None);
        assert_eq!(content_range_size_mismatch(Some(1000), None), None);
    }

    #[test]
    fn cdn_like_206_star_total_and_strong_etag_selection() {
        let (start, end, total) = parse_content_range("bytes 0-0/*").unwrap();
        assert_eq!((start, end, total), (0, 0, None));
        assert!(content_range_size_mismatch(total, Some(5_000_000)).is_none());

        let v = ContentValidators {
            etag: Some("\"cf-etag-abc\"".into()),
            last_modified: Some("Wed, 12 Aug 2026 08:00:00 GMT".into()),
            expected_size: Some(5_000_000),
        };
        assert_eq!(if_range_header_value(&v), Some("\"cf-etag-abc\""));

        let (start, end, total) = parse_content_range("bytes 1000-4999/5000").unwrap();
        assert_eq!(start, 1000);
        assert_eq!(end, 4999);
        assert_eq!(total, Some(5000));
        assert!(content_range_size_mismatch(total, Some(5000)).is_none());
        assert_eq!(
            content_range_size_mismatch(total, Some(4096)),
            Some((5000, 4096))
        );
    }

    #[test]
    fn cdn_like_weak_etag_with_accept_ranges() {
        let v = ContentValidators {
            etag: Some("W/\"1a2b3c\"".into()),
            last_modified: None,
            expected_size: Some(2_048_576),
        };
        assert!(!is_strong_etag(v.etag.as_deref().unwrap()));
        assert_eq!(if_range_header_value(&v), None);

        let mut with_lm = v.clone();
        with_lm.last_modified = Some("Sun, 06 Nov 1994 08:49:37 GMT".into());
        assert_eq!(
            if_range_header_value(&with_lm),
            Some("Sun, 06 Nov 1994 08:49:37 GMT")
        );
    }

    #[test]
    fn build_download_request_attaches_range_and_strong_if_range() {
        let client = download_client().expect("client");
        let url = "https://cdn.example.com/file.bin";
        let strong = ContentValidators {
            etag: Some("\"strong-etag\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
            expected_size: Some(4096),
        };
        let req = build_download_request(&client, url, url, 512, &strong, None)
            .build()
            .expect("build");
        assert_eq!(
            req.headers().get(RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes=512-")
        );
        assert_eq!(
            req.headers().get(IF_RANGE).and_then(|v| v.to_str().ok()),
            Some("\"strong-etag\"")
        );
    }

    #[test]
    fn build_download_request_weak_only_omits_if_range() {
        let client = download_client().expect("client");
        let url = "https://cdn.example.com/file.bin";
        let weak_only = ContentValidators {
            etag: Some("W/\"weak\"".into()),
            last_modified: None,
            expected_size: Some(100),
        };
        let req = build_download_request(&client, url, url, 100, &weak_only, None)
            .build()
            .expect("build");
        assert_eq!(
            req.headers().get(RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes=100-")
        );
        assert!(req.headers().get(IF_RANGE).is_none());
    }

    #[test]
    fn build_download_request_no_range_when_offset_zero() {
        let client = download_client().expect("client");
        let url = "https://cdn.example.com/file.bin";
        let strong = ContentValidators {
            etag: Some("\"x\"".into()),
            last_modified: None,
            expected_size: None,
        };
        let req = build_download_request(&client, url, url, 0, &strong, None)
            .build()
            .expect("build");
        assert!(req.headers().get(RANGE).is_none());
        assert!(req.headers().get(IF_RANGE).is_none());
    }

    #[test]
    fn reconnect_reget_attaches_range_if_range_on_pinned_url() {
        let client = download_client().expect("client");
        let job_url = "https://origin.example.com/dl/token";
        let pinned = "https://cdn.example.com/file.bin?sig=1";
        let validators = ContentValidators {
            etag: Some("\"resume-etag\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
            expected_size: Some(10_000),
        };
        let offset = 4096u64;
        let req = build_download_request(&client, job_url, pinned, offset, &validators, None)
            .build()
            .expect("build");
        assert_eq!(req.url().as_str(), pinned);
        assert_eq!(
            req.headers().get(RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes=4096-")
        );
        assert_eq!(
            req.headers().get(IF_RANGE).and_then(|v| v.to_str().ok()),
            Some("\"resume-etag\"")
        );
    }

    #[tokio::test]
    async fn fetch_range_classifies_206_alignment() {
        let body = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Range: bytes 100-199/200\r\n\
Content-Length: 100\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Open { start: 100 },
            &validators,
            None,
            true,
            &control,
        ))
        .await
        .expect("fetch");
        assert_eq!(
            outcome.status,
            RangeStatus::Partial {
                start: 100,
                end: 199,
                total: Some(200),
            }
        );
    }

    #[tokio::test]
    async fn fetch_range_206_start_mismatch_is_still_partial() {
        let body = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Range: bytes 50-199/200\r\n\
Content-Length: 150\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Open { start: 100 },
            &validators,
            None,
            true,
            &control,
        ))
        .await
        .expect("fetch");
        match outcome.status {
            RangeStatus::Partial { start, .. } => assert_eq!(start, 50),
            other => panic!("expected Partial, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_range_206_missing_content_range_at_offset() {
        let body = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Length: 10\r\n\
\r\nxxxxxxxxxx"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Open { start: 10 },
            &validators,
            None,
            true,
            &control,
        ))
        .await
        .expect("fetch");
        assert_eq!(
            outcome.status,
            RangeStatus::Other {
                status: StatusCode::PARTIAL_CONTENT,
                retryable: false,
            }
        );
    }

    #[tokio::test]
    async fn fetch_range_200_on_nonzero_range_is_full_entity() {
        let body = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 4\r\n\
\r\nabcd"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Open { start: 8 },
            &validators,
            None,
            true,
            &control,
        ))
        .await
        .expect("fetch");
        assert_eq!(outcome.status, RangeStatus::FullEntityWhenRangeRequested);
    }

    #[tokio::test]
    async fn fetch_range_closed_200_at_zero_is_not_a_slice() {
        let body = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 4\r\n\
\r\nabcd"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Closed { start: 0, end: 1 },
            &validators,
            None,
            false,
            &control,
        ))
        .await
        .expect("fetch");
        assert_eq!(outcome.status, RangeStatus::FullEntityWhenRangeRequested);
        let error = classify_segment_status(&outcome.status, 0, 1, None).unwrap_err();
        assert!(!error.retryable);
        assert_eq!(error.category, FailureCategory::Resume);
    }

    #[tokio::test]
    async fn fetch_range_closed_206_without_content_range_is_not_a_slice() {
        let body = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Length: 2\r\n\
\r\nab"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Closed { start: 0, end: 1 },
            &validators,
            None,
            false,
            &control,
        ))
        .await
        .expect("fetch");
        assert!(
            !matches!(
                outcome.status,
                RangeStatus::OkFromZero | RangeStatus::Partial { .. }
            ),
            "segment 0 must not accept 206 without Content-Range: {:?}",
            outcome.status
        );
        assert!(classify_segment_status(&outcome.status, 0, 1, None).is_err());
    }

    #[test]
    fn segment_partial_must_match_start_and_end() {
        let status = RangeStatus::Partial {
            start: 0,
            end: 99,
            total: Some(200),
        };
        assert!(classify_segment_status(&status, 0, 99, Some(200)).is_ok());
        let error = classify_segment_status(&status, 0, 49, Some(200)).unwrap_err();
        assert_eq!(error.category, FailureCategory::Resume);
        assert!(!error.retryable);
        let prefix = RangeStatus::Partial {
            start: 0,
            end: 49,
            total: Some(200),
        };
        assert!(
            classify_segment_status(&prefix, 0, 99, Some(200)).is_ok(),
            "a shorter 206 is a prefix of the requested slice"
        );
    }

    #[test]
    fn transport_text_treats_resets_as_transient() {
        assert!(transport_text_is_transient("connection reset by peer"));
        assert!(transport_text_is_transient(
            "error decoding response body: unexpected EOF"
        ));
        assert!(transport_text_is_transient("incomplete message"));
        assert!(!transport_text_is_transient("HTTP 404 not found"));
        assert!(!transport_text_is_transient("certificate verify failed"));
    }

    #[tokio::test]
    async fn fetch_range_pinned_redirect_does_not_follow() {
        let redirect = "HTTP/1.1 302 Found\r\n\
Connection: close\r\n\
Location: /other.bin\r\n\
Content-Length: 0\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![redirect]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let outcome = fetch_range(fetch_req(
            &client,
            &url,
            RangeSpec::Closed { start: 0, end: 9 },
            &validators,
            None,
            false,
            &control,
        ))
        .await
        .expect("fetch");
        assert_eq!(outcome.status, RangeStatus::RedirectWhenPinned);
        assert_eq!(outcome.final_url, url);
    }

    #[tokio::test]
    async fn handoff_cookie_follows_same_origin_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let redirect = format!(
            "HTTP/1.1 302 Found\r\n\
Connection: close\r\n\
Location: {base}/final.bin\r\n\
Content-Length: 0\r\n\
\r\n"
        );
        let final_body = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 4\r\n\
\r\nabcd"
            .to_string();

        let _handle = tokio::spawn(async move {
            let mut replies = vec![redirect, final_body].into_iter();
            for _ in 0..2 {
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
                    if collected.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&collected).to_string());
                if let Some(reply) = replies.next() {
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
                let _ = socket.shutdown().await;
            }
        });

        let start = format!("{base}/start.bin");
        let expected_final = format!("{base}/final.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "sid=abc123".into(),
            }],
            ..Default::default()
        };
        let outcome = fetch_range(FetchRequest {
            client: &client,
            job_url: &start,
            url: &start,
            range: RangeSpec::Open { start: 0 },
            validators: &validators,
            handoff: Some(&auth),
            follow_redirects: true,
            control: &control,
            header_timeout: STALL_TIMEOUT,
        })
        .await
        .expect("fetch");
        assert_eq!(outcome.final_url, expected_final);
        assert_eq!(outcome.status, RangeStatus::OkFromZero);

        let first = rx.recv().await.expect("first hop");
        let second = rx.recv().await.expect("second hop");
        assert!(
            first.to_ascii_lowercase().contains("cookie: sid=abc123"),
            "same-origin first hop must keep Cookie:\n{first}"
        );
        assert!(
            second.to_ascii_lowercase().contains("cookie: sid=abc123"),
            "same-origin redirect hop must keep Cookie:\n{second}"
        );
    }

    #[tokio::test]
    async fn handoff_cookie_stripped_on_cross_origin_request() {
        let body = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 1\r\n\
\r\nx"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "sid=secret".into(),
            }],
            ..Default::default()
        };
        let job_url = "http://cdn.example.com/file.bin";
        let _ = fetch_range(FetchRequest {
            client: &client,
            job_url,
            url: &url,
            range: RangeSpec::Open { start: 0 },
            validators: &validators,
            handoff: Some(&auth),
            follow_redirects: true,
            control: &control,
            header_timeout: STALL_TIMEOUT,
        })
        .await
        .expect("fetch");
        let recorded = reqs.recv().await.expect("request");
        assert!(
            !recorded.to_ascii_lowercase().contains("cookie:"),
            "cross-origin must strip Cookie:\n{recorded}"
        );
    }

    #[tokio::test]
    async fn origin_auth_cookie_sent_on_matching_cross_origin_hop() {
        let body = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 1\r\n\
\r\nx"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![body]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let validators = ContentValidators::default();
        let drive_origin = url::Url::parse(&url)
            .unwrap()
            .origin()
            .ascii_serialization();
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "canvas=secret".into(),
            }],
            origin_auth: vec![crate::download::handoff::OriginHandoffAuth {
                origin: drive_origin,
                headers: vec![HandoffAuthHeader {
                    name: "Cookie".into(),
                    value: "SID=drive".into(),
                }],
            }],
            ..Default::default()
        };
        let job_url = "http://school.instructure.com/files/1/download";
        let _ = fetch_range(FetchRequest {
            client: &client,
            job_url,
            url: &url,
            range: RangeSpec::Open { start: 0 },
            validators: &validators,
            handoff: Some(&auth),
            follow_redirects: true,
            control: &control,
            header_timeout: STALL_TIMEOUT,
        })
        .await
        .expect("fetch");
        let recorded = reqs.recv().await.expect("request");
        let lower = recorded.to_ascii_lowercase();
        assert!(
            lower.contains("cookie: sid=drive"),
            "matching originAuth must send Drive cookie:\n{recorded}"
        );
        assert!(
            !lower.contains("canvas=secret"),
            "Canvas cookie must not leak to Drive origin:\n{recorded}"
        );
    }

    async fn spawn_accept_hold() -> (String, oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 8192];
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
            let _ = release_rx.await;
            drop(socket);
        });
        (format!("http://{addr}/file.bin"), release_tx)
    }

    #[tokio::test]
    async fn fetch_range_silent_headers_is_retryable_stall() {
        let (url, hold) = spawn_accept_hold().await;
        let client = download_client().unwrap();
        let control = AtomicU8::new(CONTROL_CONTINUE);
        let validators = ContentValidators::default();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            fetch_range(FetchRequest {
                client: &client,
                job_url: &url,
                url: &url,
                range: RangeSpec::Open { start: 0 },
                validators: &validators,
                handoff: None,
                follow_redirects: true,
                control: &control,
                header_timeout: Duration::from_millis(80),
            }),
        )
        .await
        .expect("header stall should fire well before 2s");
        let err = match result {
            Err(err) => err,
            Ok(_) => panic!("silent headers must stall, not hang"),
        };
        assert_eq!(err.category, FailureCategory::Network);
        assert!(err.retryable);
        assert!(err.message.contains("Download stalled"));
        drop(hold);
    }

    #[tokio::test]
    async fn fetch_range_pause_during_header_wait_returns_promptly() {
        let (url, hold) = spawn_accept_hold().await;
        let client = download_client().unwrap();
        let control = Arc::new(AtomicU8::new(CONTROL_CONTINUE));
        let validators = ContentValidators::default();
        let control_fetch = control.clone();
        let url_fetch = url.clone();
        let fetch = tokio::spawn(async move {
            fetch_range(FetchRequest {
                client: &client,
                job_url: &url_fetch,
                url: &url_fetch,
                range: RangeSpec::Open { start: 0 },
                validators: &validators,
                handoff: None,
                follow_redirects: true,
                control: control_fetch.as_ref(),
                header_timeout: Duration::from_secs(30),
            })
            .await
        });
        sleep(Duration::from_millis(30)).await;
        control.store(CONTROL_PAUSED, Ordering::Relaxed);
        let result = tokio::time::timeout(Duration::from_secs(1), fetch)
            .await
            .expect("pause must interrupt header wait")
            .expect("join");
        let err = match result {
            Err(err) => err,
            Ok(_) => panic!("paused fetch returns an error the caller maps to Paused"),
        };
        assert_eq!(err.category, FailureCategory::Internal);
        assert!(!err.retryable);
        assert!(err.message.contains("paused"));
        drop(hold);
    }

    #[tokio::test]
    async fn sleep_interruptible_respects_cancel() {
        let control = Arc::new(AtomicU8::new(CONTROL_CONTINUE));
        let control_sleep = control.clone();
        let sleeper = tokio::spawn(async move {
            sleep_interruptible(control_sleep.as_ref(), Duration::from_secs(30)).await
        });
        sleep(Duration::from_millis(20)).await;
        control.store(CONTROL_CANCELED, Ordering::Relaxed);
        let outcome = sleeper.await.expect("join");
        assert_eq!(outcome, Some(DownloadOutcome::Canceled));
    }

    #[tokio::test]
    async fn sleep_interruptible_respects_pause() {
        let control = Arc::new(AtomicU8::new(CONTROL_CONTINUE));
        let control_sleep = control.clone();
        let sleeper = tokio::spawn(async move {
            sleep_interruptible(control_sleep.as_ref(), Duration::from_secs(30)).await
        });
        sleep(Duration::from_millis(20)).await;
        control.store(CONTROL_PAUSED, Ordering::Relaxed);
        let outcome = sleeper.await.expect("join");
        assert_eq!(outcome, Some(DownloadOutcome::Paused));
    }

    #[tokio::test]
    async fn sleep_interruptible_completes_without_control() {
        let control = AtomicU8::new(CONTROL_CONTINUE);
        let outcome = sleep_interruptible(&control, Duration::from_millis(30)).await;
        assert!(outcome.is_none());
    }

    #[test]
    fn parse_retry_after_handles_valid_zero_cap_and_non_numeric() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(parse_retry_after(&headers), None);

        headers.insert(RETRY_AFTER, "5".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(5)));

        headers.insert(RETRY_AFTER, "9999".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(MAX_RETRY_AFTER));

        headers.insert(RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), None);

        headers.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(parse_retry_after(&headers), None);
    }
}
