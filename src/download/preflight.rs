//! HEAD `Accept-Ranges: bytes` is not enough (many hosts lie).

use reqwest::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, ETAG, LAST_MODIFIED,
};
use reqwest::Client;
use std::sync::atomic::AtomicU8;

use super::fetch::{
    closed_slice_matches, control_outcome, parse_retry_after, redirect_target, send_probe,
    should_retry_status, sleep_interruptible, ProbeError, TransferRequestKind,
};
use super::filesystem::{parse_content_disposition_filename, parse_content_range};
use super::handoff::HandoffAuth;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightInfo {
    pub total_bytes: Option<u64>,
    pub filename: Option<String>,
    pub accept_ranges: Option<bool>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub final_url: String,
}

// v1 map missing/inconsistent: never invent Range / fetch a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreflightPlan {
    pub skip_range_probes: bool,
    pub prove_ranges: bool,
    pub multi_min_bytes: u64,
}

impl Default for PreflightPlan {
    fn default() -> Self {
        Self {
            skip_range_probes: false,
            prove_ranges: true,
            multi_min_bytes: 0,
        }
    }
}

/// How a probe sequence ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    Probed(PreflightInfo),
    /// A probe was answered with a redirect. Probes never follow one, because
    /// the target may be a one-time link that only the real GET may visit.
    /// The redirector may be one-time too, so its target is handed on.
    Redirected(Option<String>),
    /// Nothing usable came back, or the probe was interrupted.
    Unavailable,
}

/// True when `url` may be signed or tokenized. Such links are often single-use,
/// so the first request the engine sends them is the GET that downloads.
///
/// Signing schemes share no marker. Any query string counts, as do embedded
/// credentials and long opaque path segments.
pub(crate) fn looks_signed(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.query().is_some_and(|query| !query.is_empty())
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return true;
    }
    parsed
        .path_segments()
        .is_some_and(|mut segments| segments.any(looks_like_token))
}

fn looks_like_token(segment: &str) -> bool {
    // JWT and other dotted tokens: judge the whole segment when it is long.
    let stem = match segment.rsplit_once('.') {
        Some((stem, ext)) if ext.len() <= 5 => stem,
        _ => segment,
    };
    if stem.len() < 32 {
        return false;
    }
    let count = |pred: fn(&u8) -> bool| stem.bytes().filter(pred).count();
    let digits = count(u8::is_ascii_digit);
    let letters = count(u8::is_ascii_alphabetic);
    let separators = count(|b| matches!(b, b'-' | b'_' | b'.' | b'%' | b'+'));
    digits >= 4 && letters >= 4 && separators * 8 <= stem.len()
}

/// `Accept-Ranges: none` skips Range confirmation. Otherwise GET `bytes=0-0`
/// must be 206 with `Content-Range` exactly that byte. When size is known, at
/// or above `multi_min_bytes`, and greater than 1 byte, GET `bytes=1-1` must
/// also be 206 with `Content-Range` exactly that byte. Anything else disables
/// multi (single-stream can still start from zero).
#[cfg(test)]
pub async fn run_preflight(
    client: &Client,
    job_url: &str,
    start_url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
) -> Option<PreflightInfo> {
    run_preflight_planned(
        client,
        job_url,
        start_url,
        handoff_auth,
        control,
        PreflightPlan::default(),
    )
    .await
}

#[cfg(test)]
pub async fn run_preflight_planned(
    client: &Client,
    job_url: &str,
    start_url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
    plan: PreflightPlan,
) -> Option<PreflightInfo> {
    match probe_without_redirects(client, job_url, start_url, handoff_auth, control, plan).await {
        ProbeOutcome::Probed(info) => Some(info),
        ProbeOutcome::Redirected(_) | ProbeOutcome::Unavailable => None,
    }
}

#[cfg(test)]
pub(crate) async fn probe_without_redirects(
    client: &Client,
    job_url: &str,
    start_url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
    plan: PreflightPlan,
) -> ProbeOutcome {
    probe_tracked(client, job_url, start_url, handoff_auth, control, plan)
        .await
        .0
}

/// Also reports whether the size rests on HEAD alone, with no successful
/// answer to a Range probe.
pub(crate) async fn probe_tracked(
    client: &Client,
    job_url: &str,
    start_url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
    plan: PreflightPlan,
) -> (ProbeOutcome, bool) {
    let mut head_only = false;
    let outcome = probe_inner(
        client,
        job_url,
        start_url,
        handoff_auth,
        control,
        plan,
        &mut head_only,
    )
    .await;
    (outcome, head_only)
}

async fn probe_inner(
    client: &Client,
    job_url: &str,
    start_url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
    plan: PreflightPlan,
    head_only: &mut bool,
) -> ProbeOutcome {
    let probe = |kind| send_probe(client, kind, job_url, start_url, handoff_auth, control);
    let head_result = probe(TransferRequestKind::Head).await;

    if control_outcome(control).is_some() {
        return ProbeOutcome::Unavailable;
    }
    match &head_result {
        Ok(response) if response.status().is_redirection() => {
            return redirected(start_url, response)
        }
        // The host is slow to answer. A second probe would likely wait as
        // long again; the real GET has a longer budget and is authoritative.
        Err(ProbeError::TimedOut) => return ProbeOutcome::Unavailable,
        _ => {}
    }

    let mut total_bytes = None;
    let mut accept_ranges = None;
    let mut etag = None;
    let mut last_modified = None;
    let mut filename = None;
    let mut head_ok = false;
    let mut probe_ok = false;

    if let Ok(head_response) = head_result {
        let status = head_response.status();
        head_ok = status.is_success();
        if head_ok {
            total_bytes = content_length_header(head_response.headers());
            accept_ranges = parse_accept_ranges(head_response.headers());
            etag = header_string(head_response.headers(), ETAG);
            last_modified = header_string(head_response.headers(), LAST_MODIFIED);
            filename = head_response
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_disposition_filename);
        }
        drop(head_response);
    }

    *head_only = total_bytes.is_some();
    if plan.skip_range_probes {
        if !head_ok {
            return ProbeOutcome::Unavailable;
        }
    } else {
        let below_min = total_bytes.is_some_and(|n| n < plan.multi_min_bytes);
        let need_zero_probe = total_bytes.is_none()
            || (plan.prove_ranges && !below_min && accept_ranges != Some(false));

        if need_zero_probe {
            if let Ok(mut probe_response) = probe(TransferRequestKind::RangeProbe).await {
                if probe_response.status().is_redirection() {
                    return redirected(start_url, &probe_response);
                }
                let one_byte_206 = closed_slice_matches(&probe_response, 0, 0);
                if probe_response.status().is_success() {
                    probe_ok = true;
                    *head_only = false;
                }
                apply_zero_range_probe(
                    &probe_response,
                    &mut total_bytes,
                    &mut accept_ranges,
                    &mut etag,
                    &mut last_modified,
                    &mut filename,
                );
                if one_byte_206 {
                    drain_probe(&mut probe_response).await;
                }
                drop(probe_response);
            } else if !head_ok {
                return ProbeOutcome::Unavailable;
            }
        } else if !head_ok {
            return ProbeOutcome::Unavailable;
        }

        let below_min = total_bytes.is_some_and(|n| n < plan.multi_min_bytes);
        if plan.prove_ranges
            && !below_min
            && accept_ranges == Some(true)
            && total_bytes.is_some_and(|n| n > 1)
            && control_outcome(control).is_none()
        {
            if let Ok(mut mid_response) =
                probe(TransferRequestKind::GetClosed { start: 1, end: 1 }).await
            {
                if mid_response.status().is_redirection() {
                    return redirected(start_url, &mid_response);
                }
                if closed_slice_matches(&mid_response, 1, 1) {
                    drain_probe(&mut mid_response).await;
                } else {
                    accept_ranges = Some(false);
                }
                drop(mid_response);
            } else {
                accept_ranges = Some(false);
            }
        }
    }

    // Every probe was refused. The real GET may still be answered.
    if !head_ok && !probe_ok {
        return ProbeOutcome::Unavailable;
    }

    ProbeOutcome::Probed(PreflightInfo {
        total_bytes,
        filename,
        accept_ranges,
        etag,
        last_modified,
        final_url: start_url.to_string(),
    })
}

/// A missing or refused target is left for the real GET to report.
fn redirected(url: &str, response: &reqwest::Response) -> ProbeOutcome {
    ProbeOutcome::Redirected(redirect_target(url, response))
}

/// Drain the 1-byte body so HTTP/1.1 keep-alive returns the warm TCP/TLS
/// socket to the pool instead of tearing it down.
async fn drain_probe(response: &mut reqwest::Response) {
    let _ = tokio::time::timeout(DRAIN_TIMEOUT, response.chunk()).await;
}

const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn content_range_total(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    let (_, end, total) = parse_content_range(value)?;
    total.filter(|&total| total > end)
}

/// What a `Content-Range` check said about the size of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SizeCheck {
    Total(u64),
    /// A definite answer that names no total.
    NoTotal,
    /// No answer: interrupted, or still failing for a transient reason.
    Unanswered,
}

const SIZE_CHECK_RETRIES: u32 = 2;
const SIZE_CHECK_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Ask a `Content-Range` total to settle a disagreement between a HEAD length
/// and the length of the GET body. Only a 206 for the requested byte counts.
pub(crate) async fn confirm_total_with_range(
    client: &Client,
    job_url: &str,
    url: &str,
    handoff_auth: Option<&HandoffAuth>,
    control: &AtomicU8,
) -> SizeCheck {
    let mut attempt = 0;
    loop {
        let answer = send_probe(
            client,
            TransferRequestKind::RangeProbe,
            job_url,
            url,
            handoff_auth,
            control,
        )
        .await;
        if control_outcome(control).is_some() {
            return SizeCheck::Unanswered;
        }
        let retry_after = match answer {
            Ok(response) if should_retry_status(response.status()) => {
                parse_retry_after(response.headers()).unwrap_or_default()
            }
            Ok(response) => {
                if !closed_slice_matches(&response, 0, 0)
                    || super::body::reject_encoded_body(response.headers()).is_err()
                {
                    return SizeCheck::NoTotal;
                }
                return content_range_total(response.headers())
                    .map_or(SizeCheck::NoTotal, SizeCheck::Total);
            }
            Err(ProbeError::TimedOut) => return SizeCheck::Unanswered,
            Err(ProbeError::Failed) => std::time::Duration::ZERO,
        };
        attempt += 1;
        if attempt > SIZE_CHECK_RETRIES || retry_after > SIZE_CHECK_MAX_WAIT {
            return SizeCheck::Unanswered;
        }
        let delay = super::http::reconnect_backoff(attempt).max(retry_after);
        if sleep_interruptible(control, delay).await.is_some() {
            return SizeCheck::Unanswered;
        }
    }
}

/// Metadata read from the headers of the GET that is downloading the file.
pub(crate) fn info_from_response(
    headers: &reqwest::header::HeaderMap,
    total_bytes: Option<u64>,
    final_url: &str,
) -> PreflightInfo {
    PreflightInfo {
        total_bytes,
        filename: headers
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition_filename),
        accept_ranges: parse_accept_ranges(headers),
        etag: header_string(headers, ETAG),
        last_modified: header_string(headers, LAST_MODIFIED),
        final_url: final_url.to_string(),
    }
}

fn apply_zero_range_probe(
    probe_response: &reqwest::Response,
    total_bytes: &mut Option<u64>,
    accept_ranges: &mut Option<bool>,
    etag: &mut Option<String>,
    last_modified: &mut Option<String>,
    filename: &mut Option<String>,
) {
    let probe_status = probe_response.status();
    let one_byte_206 = closed_slice_matches(probe_response, 0, 0);
    if one_byte_206 {
        *accept_ranges = Some(true);
    } else if probe_status.is_success() {
        *accept_ranges = Some(false);
    } else if accept_ranges.is_none() {
        if let Some(ar) = parse_accept_ranges(probe_response.headers()) {
            *accept_ranges = Some(ar);
        }
    }

    let is_partial = probe_status == reqwest::StatusCode::PARTIAL_CONTENT;
    let range_total = probe_response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
        .and_then(|(_start, _end, total)| total)
        .filter(|&total| total > 0);
    if let (true, Some(total)) = (is_partial, content_range_total(probe_response.headers())) {
        // `Content-Range` describes the body a GET returns. A HEAD length that
        // disagrees described something else, so its validators go with it.
        if total_bytes.is_some_and(|head| head != total) {
            let headers = probe_response.headers();
            *etag = header_string(headers, ETAG);
            *last_modified = header_string(headers, LAST_MODIFIED);
        }
        *total_bytes = Some(total);
    } else if total_bytes.is_none() {
        *total_bytes = range_total;
        // A 206's Content-Length is the size of the slice, never of the file.
        if total_bytes.is_none() && probe_status.is_success() && !is_partial {
            *total_bytes = content_length_header(probe_response.headers());
        }
    }

    // Validators of a GET describe the bodies that follow better than HEAD's.
    let from_body = |known: &mut Option<String>, name| {
        let seen = header_string(probe_response.headers(), name);
        if known.is_none() || (one_byte_206 && seen.is_some()) {
            *known = seen;
        }
    };
    from_body(etag, ETAG);
    from_body(last_modified, LAST_MODIFIED);
    if filename.is_none() {
        *filename = probe_response
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition_filename);
    }
}

pub fn parse_accept_ranges(headers: &reqwest::header::HeaderMap) -> Option<bool> {
    let value = headers.get(ACCEPT_RANGES)?.to_str().ok()?;
    let lower = value.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split([',', ' '])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| *t == "bytes") {
        Some(true)
    } else if tokens.iter().any(|t| *t == "none") {
        Some(false)
    } else {
        None
    }
}

fn header_string(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn content_length_header(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::client::download_client;
    use crate::download::handoff::{HandoffAuth, HandoffAuthHeader};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    #[test]
    fn accept_ranges_bytes_true() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(ACCEPT_RANGES, "bytes".parse().unwrap());
        assert_eq!(parse_accept_ranges(&headers), Some(true));
    }

    #[test]
    fn accept_ranges_none_false() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(ACCEPT_RANGES, "none".parse().unwrap());
        assert_eq!(parse_accept_ranges(&headers), Some(false));
    }

    #[test]
    fn accept_ranges_absent_unknown() {
        let headers = reqwest::header::HeaderMap::new();
        assert_eq!(parse_accept_ranges(&headers), None);
    }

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

    fn range_206(total: u64, start: u64) -> String {
        format!(
            "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Range: bytes {start}-{start}/{total}\r\n\
Content-Length: 1\r\n\
\r\nx"
        )
    }

    #[tokio::test]
    async fn apply_preflight_handoff_sends_no_probe() {
        use crate::download::bandwidth::GlobalBandwidthLimiter;
        use crate::download::conn_budget::ConnectionBudget;
        use crate::download::context::TransferContext;
        use crate::download::engine::EngineRuntimeConfig;
        use crate::download::http::apply_preflight;
        use crate::download::job::Job;
        use crate::download::progress::{NoopIdentity, TransferEvent};
        use std::path::PathBuf;

        let redirect = "HTTP/1.1 302 Found\r\n\
Connection: close\r\n\
Location: /signed.bin?token=once\r\n\
Content-Length: 0\r\n\
\r\n"
            .to_string();
        let must_not_hit = "HTTP/1.1 401 Unauthorized\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![redirect, must_not_hit]).await;
        let start = format!("{base}/files/1/download");
        let control = Arc::new(AtomicU8::new(0));
        let on_progress = Arc::new(|_: TransferEvent| {});
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "canvas=1".into(),
            }],
            ..Default::default()
        };
        let job = Job::new(
            start.clone(),
            "file.bin".into(),
            PathBuf::from("C:\\dl\\file.bin"),
            PathBuf::from("C:\\dl\\file.bin.part"),
        );
        let mut ctx = TransferContext::from_runtime(
            job,
            control.clone(),
            on_progress,
            Some(auth),
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            Arc::new(NoopIdentity),
            &EngineRuntimeConfig::default(),
        );

        let info = apply_preflight(&mut ctx).await;
        assert!(
            info.is_none(),
            "handoff preflight must not consume the signed hop"
        );
        assert_eq!(ctx.resolved_url, start);
        tokio::time::timeout(std::time::Duration::from_millis(80), reqs.recv())
            .await
            .expect_err("neither hop may be probed; the transfer GET goes first");
    }

    #[tokio::test]
    async fn preflight_sends_cookie_handoff_same_origin() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 1024\r\n\
ETag: \"v1\"\r\n\
\r\n"
            .to_string();

        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(1024, 0), range_206(1024, 1)]).await;
        let url = format!("{base}/file.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "session=abc123".into(),
            }],
            ..Default::default()
        };

        let info = run_preflight(&client, &url, &url, Some(&auth), &control)
            .await
            .expect("preflight ok");

        assert_eq!(info.total_bytes, Some(1024));
        assert_eq!(info.accept_ranges, Some(true));
        assert_eq!(info.etag.as_deref(), Some("\"v1\""));
        assert_eq!(info.final_url, url);

        let recorded = reqs.recv().await.expect("request recorded");
        assert!(
            recorded
                .to_ascii_lowercase()
                .contains("cookie: session=abc123"),
            "expected Cookie handoff on preflight HEAD, got:\n{recorded}"
        );
        assert!(
            recorded.starts_with("HEAD "),
            "expected HEAD method: {recorded}"
        );
    }

    #[tokio::test]
    async fn preflight_strips_cookie_cross_origin() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 50\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(50, 0), range_206(50, 1)]).await;
        let request_url = format!("{base}/file.bin");
        let job_url = "http://cdn.example.com/file.bin";
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let auth = HandoffAuth {
            headers: vec![HandoffAuthHeader {
                name: "Cookie".into(),
                value: "session=secret".into(),
            }],
            ..Default::default()
        };

        let info = run_preflight(&client, job_url, &request_url, Some(&auth), &control)
            .await
            .expect("preflight ok");
        assert_eq!(info.total_bytes, Some(50));

        let recorded = reqs.recv().await.expect("request");
        assert!(
            !recorded.to_ascii_lowercase().contains("cookie:"),
            "cross-origin must strip Cookie:\n{recorded}"
        );
    }

    #[tokio::test]
    async fn preflight_never_follows_redirect() {
        let (base, mut reqs, _handle) = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let redirect = format!(
                "HTTP/1.1 302 Found\r\n\
Connection: close\r\n\
Location: {base}/final.bin\r\n\
Content-Length: 0\r\n\
\r\n"
            );
            let final_head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 4096\r\n\
ETag: \"final\"\r\n\
\r\n"
                .to_string();

            let (tx, rx) = mpsc::unbounded_channel::<String>();
            let handle = tokio::spawn(async move {
                let mut replies =
                    vec![redirect, final_head, range_206(4096, 0), range_206(4096, 1)].into_iter();
                for _ in 0..4 {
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
            (base, rx, handle)
        };

        let start = format!("{base}/start.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);

        let outcome = probe_without_redirects(
            &client,
            &start,
            &start,
            None,
            &control,
            PreflightPlan::default(),
        )
        .await;

        assert_eq!(
            outcome,
            ProbeOutcome::Redirected(Some(format!("{base}/final.bin")))
        );
        let first = reqs.recv().await.expect("HEAD");
        assert!(first.starts_with("HEAD /start.bin"), "{first}");
        tokio::time::timeout(std::time::Duration::from_millis(80), reqs.recv())
            .await
            .expect_err("a probe must not visit the redirect target");
    }

    #[test]
    fn signed_url_heuristic() {
        for url in [
            "https://b.s3.amazonaws.com/f.zip?X-Amz-Signature=abc",
            "https://example.com/dl?token=1",
            "https://user:pw@example.com/f.zip",
            "https://example.com/d/3f9a8c7b6e5d4c3b2a1908f7e6d5c4b3a2/f.zip",
            "https://example.com/dld/22caaf6f-a71b-4382-9e3b-51cf7f7cd8b1",
        ] {
            assert!(looks_signed(url), "{url}");
        }
        for url in [
            "https://example.com/files/ubuntu-24.04.1-desktop-amd64.iso",
            "https://example.com/some-very-long-article-slug-from-2024-edition",
            "http://127.0.0.1:8080/payload.bin",
        ] {
            assert!(!looks_signed(url), "{url}");
        }
    }

    #[tokio::test]
    async fn range_probe_sets_accept_ranges_when_head_unknown() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
\r\n"
            .to_string();
        let probe = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Range: bytes 0-0/8192\r\n\
Content-Length: 1\r\n\
ETag: \"probe\"\r\n\
\r\nx"
            .to_string();

        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, probe, range_206(8192, 1)]).await;
        let url = format!("{base}/blob.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);

        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight with range probe");

        assert_eq!(info.accept_ranges, Some(true));
        assert_eq!(info.total_bytes, Some(8192));
        assert_eq!(info.etag.as_deref(), Some("\"probe\""));

        let head_req = reqs.recv().await.expect("HEAD");
        assert!(
            head_req.starts_with("HEAD "),
            "first request should be HEAD:\n{head_req}"
        );
        let get_req = reqs.recv().await.expect("GET probe");
        assert!(
            get_req.starts_with("GET "),
            "second request should be GET:\n{get_req}"
        );
        assert!(
            get_req.to_ascii_lowercase().contains("range: bytes=0-0"),
            "expected Range 0-0 probe:\n{get_req}"
        );
    }

    #[tokio::test]
    async fn preflight_final_url_equals_start_when_no_redirect() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(10, 0), range_206(10, 1)]).await;
        let url = format!("{base}/x.bin");
        let client = download_client().unwrap();
        let control = Arc::new(AtomicU8::new(0));

        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");

        assert_eq!(info.final_url, url);
        assert_eq!(info.total_bytes, Some(10));
        control.store(1, Ordering::Relaxed);
        let aborted = run_preflight(&client, &url, &url, None, &control).await;
        assert!(aborted.is_none());
    }

    #[tokio::test]
    async fn head_transport_fail_still_tries_range_probe() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();

        let _handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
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
                drop(socket);
            }
            if let Ok((mut socket, _)) = listener.accept().await {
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
                let probe = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Range: bytes 0-0/2048\r\n\
Content-Length: 1\r\n\
Accept-Ranges: bytes\r\n\
\r\nx";
                let _ = socket.write_all(probe.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
            if let Ok((mut socket, _)) = listener.accept().await {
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
                let mid = range_206(2048, 1);
                let _ = socket.write_all(mid.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let url = format!("{base}/cdn.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);

        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("Range probe after HEAD transport fail");

        assert_eq!(info.total_bytes, Some(2048));
        assert_eq!(info.accept_ranges, Some(true));
        assert_eq!(info.final_url, url);

        let head_req = rx.recv().await.expect("HEAD");
        assert!(head_req.starts_with("HEAD "), "got: {head_req}");
        let get_req = rx.recv().await.expect("Range GET");
        assert!(get_req.starts_with("GET "), "got: {get_req}");
        assert!(get_req.to_ascii_lowercase().contains("range: bytes=0-0"));
    }

    #[tokio::test]
    async fn preflight_transport_fail_returns_none() {
        let url = "http://127.0.0.1:1/nope.bin";
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, url, url, None, &control).await;
        assert!(info.is_none(), "preflight must soft-fail, not panic");
    }

    #[tokio::test]
    async fn preflight_soft_fail_does_not_abort_transfer() {
        use crate::download::bandwidth::GlobalBandwidthLimiter;
        use crate::download::conn_budget::ConnectionBudget;
        use crate::download::context::TransferContext;
        use crate::download::engine::EngineRuntimeConfig;
        use crate::download::job::Job;
        use crate::download::progress::{NoopIdentity, TransferEvent};
        use crate::download::transfer::run_transfer;
        use std::path::PathBuf;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let body = b"hello-soft-fail";

        let _handle = tokio::spawn(async move {
            for _ in 0..4 {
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
                let req = String::from_utf8_lossy(&collected).to_string();
                if req.starts_with("HEAD ") {
                    drop(socket);
                    continue;
                }
                if req.to_ascii_lowercase().contains("range: bytes=0-0") {
                    drop(socket);
                    continue;
                }
                let reply = format!(
                    "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: {}\r\n\
Accept-Ranges: bytes\r\n\
\r\n",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(body).await;
                let _ = socket.shutdown().await;
            }
        });

        let dir = std::env::temp_dir().join(format!("rusticdl-pf-soft-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.bin");
        let temp = PathBuf::from(format!("{}.part", target.display()));
        let url = format!("{base}/file.bin");
        let job = Job::new(url, "out.bin".into(), target.clone(), temp.clone());

        let control = Arc::new(AtomicU8::new(0));
        let patches: Arc<Mutex<Vec<TransferEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let patches_cb = patches.clone();
        let on_progress = Arc::new(move |u: TransferEvent| {
            patches_cb.lock().unwrap().push(u);
        });

        let ctx = TransferContext::from_runtime(
            job,
            control,
            on_progress,
            None,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            Arc::new(NoopIdentity),
            &EngineRuntimeConfig::default(),
        );
        let outcome = run_transfer(ctx)
            .await
            .expect("transfer should succeed after preflight soft-fail");
        assert!(matches!(
            outcome,
            crate::download::job::DownloadOutcome::Completed
        ));

        let data = std::fs::read(&target).expect("final file");
        assert_eq!(data, body);

        let seen = patches.lock().unwrap();
        assert!(
            !seen.is_empty(),
            "download path should still publish progress"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn transfer_context_pins_resolved_url_from_preflight_info() {
        use crate::download::bandwidth::GlobalBandwidthLimiter;
        use crate::download::conn_budget::ConnectionBudget;
        use crate::download::context::TransferContext;
        use crate::download::engine::EngineRuntimeConfig;
        use crate::download::job::Job;
        use crate::download::progress::{NoopIdentity, TransferEvent};
        use std::path::PathBuf;

        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 99\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(99, 0), range_206(99, 1)]).await;
        let url = format!("{base}/pin.bin");
        let client = download_client().unwrap();
        let control = Arc::new(AtomicU8::new(0));
        let on_progress = Arc::new(|_: TransferEvent| {});

        let job = Job::new(
            url.clone(),
            "pin.bin".into(),
            PathBuf::from("C:\\dl\\pin.bin"),
            PathBuf::from("C:\\dl\\pin.bin.part"),
        );
        let mut ctx = TransferContext::from_runtime(
            job,
            control.clone(),
            on_progress,
            None,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            Arc::new(NoopIdentity),
            &EngineRuntimeConfig::default(),
        );
        assert_eq!(ctx.resolved_url, url);

        let info = run_preflight(&client, &ctx.job.url, &ctx.resolved_url, None, &ctx.control)
            .await
            .expect("preflight");
        ctx.resolved_url = info.final_url.clone();
        assert_eq!(ctx.resolved_url, url);
        assert_eq!(info.total_bytes, Some(99));
    }

    #[tokio::test]
    async fn claimed_ranges_but_zero_probe_200_disables_multi() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let ignored = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![head, ignored]).await;
        let url = format!("{base}/lie.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");
        assert_eq!(info.total_bytes, Some(10485760));
        assert_eq!(
            info.accept_ranges,
            Some(false),
            "200 on Range 0-0 must not qualify multi"
        );
        let _ = reqs.recv().await;
        let probe = reqs.recv().await.expect("zero probe");
        assert!(probe.to_ascii_lowercase().contains("range: bytes=0-0"));
    }

    #[tokio::test]
    async fn zero_probe_206_but_mid_probe_200_disables_multi() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let mid_ignored = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(10485760, 0), mid_ignored]).await;
        let url = format!("{base}/half-lie.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");
        assert_eq!(info.accept_ranges, Some(false));
        let _ = reqs.recv().await;
        let zero = reqs.recv().await.expect("zero");
        assert!(zero.to_ascii_lowercase().contains("range: bytes=0-0"));
        let mid = reqs.recv().await.expect("mid");
        assert!(mid.to_ascii_lowercase().contains("range: bytes=1-1"));
    }

    #[tokio::test]
    async fn confirmed_zero_and_mid_range_keeps_multi() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(10485760, 0), range_206(10485760, 1)]).await;
        let url = format!("{base}/real.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");
        assert_eq!(info.accept_ranges, Some(true));
        let _ = reqs.recv().await;
        let zero = reqs.recv().await.expect("zero");
        let mid = reqs.recv().await.expect("mid");
        assert!(zero.to_ascii_lowercase().contains("range: bytes=0-0"));
        assert!(mid.to_ascii_lowercase().contains("range: bytes=1-1"));
    }

    #[tokio::test]
    async fn skip_range_probes_sends_head_only() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![head]).await;
        let url = format!("{base}/resume.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight_planned(
            &client,
            &url,
            &url,
            None,
            &control,
            PreflightPlan {
                skip_range_probes: true,
                prove_ranges: false,
                multi_min_bytes: 1,
            },
        )
        .await
        .expect("preflight");
        assert_eq!(info.total_bytes, Some(10485760));
        assert_eq!(info.accept_ranges, Some(true));
        let recorded = reqs.recv().await.expect("HEAD");
        assert!(recorded.starts_with("HEAD "), "got {recorded}");
        let extra = tokio::time::timeout(std::time::Duration::from_millis(150), reqs.recv()).await;
        assert!(
            extra.is_err(),
            "resume-required must not GET a body, got {extra:?}"
        );
    }

    #[tokio::test]
    async fn below_min_after_head_skips_range_proof() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 64\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) = spawn_scripted_server(vec![head]).await;
        let url = format!("{base}/tiny.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight_planned(
            &client,
            &url,
            &url,
            None,
            &control,
            PreflightPlan {
                skip_range_probes: false,
                prove_ranges: true,
                multi_min_bytes: 5 * 1024 * 1024,
            },
        )
        .await
        .expect("preflight");
        assert_eq!(info.total_bytes, Some(64));
        assert_eq!(info.accept_ranges, Some(true));
        let recorded = reqs.recv().await.expect("HEAD");
        assert!(recorded.starts_with("HEAD "));
        let extra = tokio::time::timeout(std::time::Duration::from_millis(150), reqs.recv()).await;
        assert!(
            extra.is_err(),
            "size below min must not prove Range, got {extra:?}"
        );
    }

    #[tokio::test]
    async fn mid_probe_403_does_not_qualify_multi() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 10485760\r\n\
\r\n"
            .to_string();
        let forbidden = "HTTP/1.1 403 Forbidden\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n"
            .to_string();
        let (base, mut reqs, _handle) =
            spawn_scripted_server(vec![head, range_206(10485760, 0), forbidden]).await;
        let url = format!("{base}/403.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");
        assert_eq!(
            info.accept_ranges,
            Some(false),
            "1-1 must be 206 with Content-Range bytes 1-1; 403 does not qualify multi"
        );
        let _ = reqs.recv().await;
        let _ = reqs.recv().await;
        let mid = reqs.recv().await.expect("mid");
        assert!(mid.to_ascii_lowercase().contains("range: bytes=1-1"));
    }

    #[tokio::test]
    async fn zero_probe_206_with_whole_object_range_disables_multi() {
        let head = "HTTP/1.1 200 OK\r\n\
Connection: close\r\n\
Accept-Ranges: bytes\r\n\
Content-Length: 8192\r\n\
\r\n"
            .to_string();
        let probe = "HTTP/1.1 206 Partial Content\r\n\
Connection: close\r\n\
Content-Range: bytes 0-8191/8192\r\n\
Content-Length: 8192\r\n\
\r\n"
            .to_string();
        let (base, _reqs, _handle) = spawn_scripted_server(vec![head, probe]).await;
        let url = format!("{base}/whole.bin");
        let client = download_client().unwrap();
        let control = AtomicU8::new(0);
        let info = run_preflight(&client, &url, &url, None, &control)
            .await
            .expect("preflight");
        assert_eq!(info.accept_ranges, Some(false));
        assert_eq!(info.total_bytes, Some(8192));
    }
}
