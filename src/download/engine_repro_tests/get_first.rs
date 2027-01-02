//! Fixes for the GET-first start, probes and redirects.

use super::*;

mod round3;

// ---- H2: the first GET retries the redirect target ----

/// `/go` redirects once. The target fails once with `fault`.
async fn one_time_then_fault(body: Arc<Vec<u8>>, fault: fn() -> Reply) -> Server {
    let (go, target) = (counter(), counter());
    server(body, move |r| {
        if r.path.starts_with("/go") {
            if r.is_probe() {
                return status("405 Method Not Allowed");
            }
            return if go() == 0 {
                redirect("/cdn/f.bin")
            } else {
                status("410 Gone")
            };
        }
        if target() == 0 {
            fault()
        } else {
            ok()
        }
    })
    .await
}

async fn retried_at_target(
    path: &str,
    auth: Option<HandoffAuth>,
    fault: fn() -> Reply,
) -> Vec<String> {
    let body = payload(2 * MIB);
    let srv = one_time_then_fault(body.clone(), fault).await;
    // The exact log below shows the transfer went multi-segment.
    download(srv.url(path), auth, config(2), &body).await;
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_first_get_503_retries_redirect_target() {
    let log = retried_at_target("/go?s=1", None, || status("503 Service Unavailable")).await;
    assert_eq!(
        log,
        [
            "GET /go?s=1",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_first_get_drop_retries_redirect_target() {
    let log = retried_at_target("/go?s=1", None, || Reply::Drop).await;
    assert_eq!(
        log,
        [
            "GET /go?s=1",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_capture_429_retries_redirect_target() {
    let log = retried_at_target("/go", capture(), || status("429 Too Many Requests")).await;
    assert_eq!(
        log,
        [
            "GET /go",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_refused_probes_then_503_retries_redirect_target() {
    let log = retried_at_target("/go", None, || status("503 Service Unavailable")).await;
    assert_eq!(
        log,
        [
            "HEAD /go",
            "GET /go 0-0",
            "GET /go",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_small_file_503_retries_redirect_target() {
    let body = payload(MIB);
    let srv = one_time_then_fault(body.clone(), || status("503 Service Unavailable")).await;
    download(srv.url("/go?s=1"), None, config(2), &body).await;
    assert_eq!(
        srv.log(),
        ["GET /go?s=1", "GET /cdn/f.bin", "GET /cdn/f.bin"]
    );
}

/// Four failures outlast the first GET's own retries. The single-stream path
/// takes over and must stay on the target too. Retryable statuses never send
/// a retry back to the redirector; `r3_n1_*` covers repeated drops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_repeated_drops_stay_on_redirect_target() {
    let body = payload(256 * KIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" if go() == 0 => redirect("/cdn/f.bin"),
        "/go?s=1" => status("410 Gone"),
        _ if target() < 5 => status("503 Service Unavailable"),
        _ => ok(),
    })
    .await;
    download(srv.url("/go?s=1"), None, config(2), &body).await;
    assert_eq!(
        srv.log(),
        lines(&["GET /go?s=1"], vec!["GET /cdn/f.bin".to_string(); 6])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_single_stream_drop_retries_redirect_target() {
    let body = payload(256 * KIB);
    let srv = one_time_then_fault(body.clone(), || Reply::Drop).await;
    download(srv.url("/go?s=1"), None, single(), &body).await;
    assert_eq!(
        srv.log(),
        ["GET /go?s=1", "GET /cdn/f.bin", "GET /cdn/f.bin"]
    );
}

// ---- M3: resolving the route on resume retries the redirect target ----

async fn resumed_fault(fault: fn() -> Reply) -> Vec<String> {
    let body = payload(2 * MIB);
    let srv = one_time_then_fault(body.clone(), fault).await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[MIB, MIB], &[MIB, 256 * KIB]);
    resume(&dir, job, config(1), &body).await;
    srv.log()
}

const RESUMED_AT_TARGET: [&str; 3] = [
    "GET /go?s=1 1310720-2097151",
    "GET /cdn/f.bin 1310720-2097151",
    "GET /cdn/f.bin 1310720-2097151",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_resume_503_retries_redirect_target() {
    let log = resumed_fault(|| status("503 Service Unavailable")).await;
    assert_eq!(log, RESUMED_AT_TARGET);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_resume_drop_retries_redirect_target() {
    assert_eq!(resumed_fault(|| Reply::Drop).await, RESUMED_AT_TARGET);
}

/// With several workers, the next one in line asks the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_next_worker_retries_redirect_target() {
    let body = payload(4 * MIB);
    let srv = one_time_then_fault(body.clone(), || status("503 Service Unavailable")).await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[MIB; 4], &[MIB]);
    resume(&dir, job, config(3), &body).await;
    let paths: Vec<String> = srv.seen().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/go?s=1",
            "/cdn/f.bin",
            "/cdn/f.bin",
            "/cdn/f.bin",
            "/cdn/f.bin"
        ]
    );
    let log = srv.log();
    let first = log[0].replace("/go?s=1", "/cdn/f.bin");
    assert_eq!(log[1], first);
    let mut want = segments("/cdn/f.bin", MIB, 4).split_off(1);
    want.push(first);
    assert_eq!(sorted(log[1..].to_vec()), sorted(want));
}

/// A probed URL that starts redirecting: the same retry rule applies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_later_redirect_503_retries_redirect_target() {
    let body = payload(2 * MIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/f.bin" if r.head => ok(),
        "/f.bin" if go() == 0 => redirect("/cdn/f.bin"),
        "/f.bin" => status("410 Gone"),
        _ if target() == 0 => status("503 Service Unavailable"),
        _ => ok(),
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/f.bin"), &body, &[MIB, MIB], &[MIB]);
    resume(&dir, job, config(1), &body).await;
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin 1048576-2097151",
            "GET /cdn/f.bin 1048576-2097151",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

// ---- M4: a 400 on Range is retried without it on every hop ----

fn range_rejecting_middle(r: &Req) -> Reply {
    match r.path.as_str() {
        "/go" | "/go?s=1" => redirect("/mid"),
        "/mid" if r.range.is_some() => status("400 Bad Request"),
        "/mid" => redirect("/cdn/f.bin"),
        _ => ok(),
    }
}

async fn second_hop_400(path: &str, multi: bool) -> Vec<String> {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), range_rejecting_middle).await;
    let dir = Dir::new();
    if multi {
        let job = dir.mapped(srv.url(path), &body, &[MIB, MIB], &[MIB]);
        resume(&dir, job, config(1), &body).await;
    } else {
        let job = dir.partial(srv.url(path), &body, MIB);
        resume(&dir, job, single(), &body).await;
    }
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m4_multi_resume_behind_second_hop_rejecting_range() {
    assert_eq!(
        second_hop_400("/go", true).await,
        [
            "HEAD /go",
            "GET /mid 1048576-2097151",
            "GET /mid",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m4_signed_multi_resume_behind_second_hop_rejecting_range() {
    assert_eq!(
        second_hop_400("/go?s=1", true).await,
        [
            "GET /go?s=1 1048576-2097151",
            "GET /mid 1048576-2097151",
            "GET /mid",
            "GET /cdn/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m4_single_resume_behind_second_hop_rejecting_range() {
    assert_eq!(
        second_hop_400("/go", false).await,
        [
            "HEAD /go",
            "GET /mid 1048576-",
            "GET /mid",
            "GET /cdn/f.bin 1048576-",
        ]
    );
    assert_eq!(
        second_hop_400("/go?s=1", false).await,
        [
            "GET /go?s=1 1048576-",
            "GET /mid 1048576-",
            "GET /mid",
            "GET /cdn/f.bin 1048576-",
        ]
    );
}

// ---- M5: one worker resolves the hops after a redirected probe ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m5_resume_asks_second_hop_once() {
    let body = payload(4 * MIB);
    let mid = counter();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" => redirect("/mid/2"),
        "/mid/2" if mid() == 0 => Reply::Late(100, Box::new(redirect("/cdn/f.bin"))),
        "/mid/2" => status("410 Gone"),
        _ => ok(),
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go"), &body, &[MIB; 4], &[MIB]);
    resume(&dir, job, config(3), &body).await;
    let paths: Vec<String> = srv.seen().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        ["/go", "/mid/2", "/cdn/f.bin", "/cdn/f.bin", "/cdn/f.bin"]
    );
    let log = srv.log();
    assert_eq!(log[0], "HEAD /go");
    assert_eq!(log[1].replace("/mid/2", "/cdn/f.bin"), log[2]);
    assert_eq!(
        sorted(log[2..].to_vec()),
        sorted(segments("/cdn/f.bin", MIB, 4).split_off(1))
    );
}

// ---- M7: a wrong HEAD size stays corrected across attempts ----

fn lying(claimed: usize) -> Body {
    Body {
        head_len: Some(claimed),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m7_lying_head_multi_resume_keeps_corrected_size() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |_| Reply::Body(lying(3 * MIB))).await;
    let dir = Dir::new();
    let mut job = dir.mapped(srv.url("/f.bin"), &body, &[MIB, MIB], &[MIB]);
    job.state = JobState::Paused;
    let id = job.id.clone();
    let mut engine = dir.engine(vec![job], config(1));
    engine.send(EngineCommand::Resume(id));
    let job = engine.completed(20, &body).await;
    assert_eq!(job.validators.expected_size, Some(2097152));
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin 0-0",
            "GET /f.bin 1048576-2097151"
        ]
    );
}

/// An earlier build already stored HEAD's wrong size over the map's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m7_lying_head_multi_retry_repairs_stored_size() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |_| Reply::Body(lying(3 * MIB))).await;
    let dir = Dir::new();
    let mut job = dir.mapped(srv.url("/f.bin"), &body, &[MIB, MIB], &[MIB]);
    job.state = JobState::Failed;
    job.total_bytes = (3 * MIB) as u64;
    job.validators.expected_size = Some((3 * MIB) as u64);
    let id = job.id.clone();
    let mut engine = dir.engine(vec![job], config(1));
    engine.send(EngineCommand::Retry(id));
    engine.completed(20, &body).await;
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin 0-0",
            "GET /f.bin 1048576-2097151"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m7_lying_head_single_resume_keeps_corrected_size() {
    let body = payload(512 * KIB);
    let srv = server(body.clone(), |_| Reply::Body(lying(600 * KIB))).await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/f.bin"), &body, 128 * KIB);
    resume(&dir, job, config(2), &body).await;
    assert_eq!(
        srv.log(),
        ["HEAD /f.bin", "GET /f.bin 0-0", "GET /f.bin 131072-"]
    );
}

fn small_files() -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        multi_min_bytes: (4 * MIB) as u64,
        ..config(2)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m7_lying_head_corrected_after_pause_before_get() {
    let body = payload(MIB);
    let gets = counter();
    let srv = server(body.clone(), move |r| {
        if !r.is_probe() && gets() == 0 {
            return Reply::Hang;
        }
        Reply::Body(lying(2 * MIB))
    })
    .await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), small_files());
    engine.add(srv.url("/f.bin"), "out.bin", None);
    srv.wait_for(2).await;
    let job = engine.until(10, |j| j.total_bytes == 2097152).await;
    engine.send(EngineCommand::Pause(job.id.clone()));
    engine.until(10, |j| j.state == JobState::Paused).await;
    engine.forget();
    engine.send(EngineCommand::Resume(job.id));
    engine.completed(20, &body).await;
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin",
            "HEAD /f.bin",
            "GET /f.bin",
            "GET /f.bin 0-0",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m7_lying_head_corrected_on_retry_after_404() {
    let body = payload(MIB);
    let gets = counter();
    let srv = server(body.clone(), move |r| {
        if !r.is_probe() && gets() == 0 {
            return status("404 Not Found");
        }
        Reply::Body(lying(2 * MIB))
    })
    .await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), small_files());
    engine.add(srv.url("/f.bin"), "out.bin", None);
    let job = engine.finished(10).await;
    assert_eq!(
        job.error.as_deref(),
        Some(
            "Download failed with HTTP 404 Not Found. File not found — the link may have expired."
        )
    );
    engine.forget();
    engine.send(EngineCommand::Retry(job.id));
    engine.completed(20, &body).await;
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin",
            "HEAD /f.bin",
            "GET /f.bin",
            "GET /f.bin 0-0",
        ]
    );
}

// ---- M9: an unanswered first request does not hold up a resume ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m9_unanswered_first_request_on_signed_resume_is_overtaken() {
    let body = payload(3 * MIB);
    let n = counter();
    let srv = server(
        body.clone(),
        move |_| {
            if n() == 0 {
                Reply::Hang
            } else {
                ok()
            }
        },
    )
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/f.bin?s=1"), &body, &[MIB; 3], &[MIB]);
    let mut engine = dir.engine(vec![job], config(2));
    engine.completed(12, &body).await;
    let log = srv.log();
    assert_eq!(log[0], log[1]);
    let mut want = segments("/f.bin?s=1", MIB, 3).split_off(1);
    want.push(log[0].clone());
    assert_eq!(sorted(log), sorted(want));
}

/// The second request goes to the hop that hangs, and the redirector that
/// led there is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m9_unanswered_redirect_target_is_overtaken_there() {
    let body = payload(2 * MIB);
    let srv = one_time_then_fault(body.clone(), || Reply::Hang).await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[MIB, MIB], &[MIB, 256 * KIB]);
    let mut engine = dir.engine(vec![job], config(2));
    engine.completed(12, &body).await;
    assert_eq!(srv.log(), RESUMED_AT_TARGET);
}

// ---- Lows ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_content_range_ending_at_u64_max_does_not_overflow() {
    let body = payload(64 * KIB);
    let data = body.clone();
    let srv = server(body.clone(), move |_| {
        raw(
            &format!(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes 0-18446744073709551615/*\r\nContent-Length: {}\r\n\r\n",
                data.len()
            ),
            &data,
        )
    })
    .await;
    download(srv.url("/f.bin?s=1"), None, single(), &body).await;
    assert_eq!(srv.log(), ["GET /f.bin?s=1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_tiny_chunked_star_slice_keeps_partial() {
    let body = payload(1058816);
    let srv = server(body.clone(), |r| {
        Reply::Body(Body {
            star: true,
            chunked: true,
            cap: (r.start() == 512 * KIB).then_some(10 * KIB),
            ..Default::default()
        })
    })
    .await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/f.bin?s=1"), &body, 512 * KIB);
    resume(&dir, job, single(), &body).await;
    assert_eq!(
        srv.log(),
        ["GET /f.bin?s=1 524288-", "GET /f.bin?s=1 534528-"]
    );
}

const TOTAL_CHANGED: &str = "Remote size changed (3145728 bytes vs expected 2097152). Use Restart.";

/// The first attempt stores an ETag and no size. The second goes
/// multi-segment, and one segment then reports another total.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_total_change_after_star_probe_is_rejected() {
    let body = payload(2 * MIB);
    let grown = payload(3 * MIB);
    let phase = Arc::new(AtomicUsize::new(0));
    let now = phase.clone();
    let srv = server(body.clone(), move |r| {
        if now.load(Ordering::SeqCst) == 0 {
            if r.head {
                return raw(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: \"v1\"\r\n\r\n",
                    b"",
                );
            }
            if r.is_probe() {
                return raw(
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"v1\"\r\nContent-Range: bytes 0-0/*\r\nContent-Length: 1\r\n\r\nx",
                    b"",
                );
            }
            return status("404 Not Found");
        }
        if r.start() == MIB {
            return Reply::Body(Body {
                body: Some(grown.clone()),
                delay_ms: 300,
                ..tagged()
            });
        }
        Reply::Body(tagged())
    })
    .await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), config(2));
    engine.add(srv.url("/f.bin"), "out.bin", None);
    let job = engine.finished(10).await;
    assert_eq!(job.validators.etag.as_deref(), Some("\"v1\""));
    assert_eq!(job.validators.expected_size, None);
    phase.store(1, Ordering::SeqCst);
    engine.forget();
    engine.send(EngineCommand::Retry(job.id));
    let job = engine.finished(20).await;
    assert_eq!(
        (job.state, job.error.as_deref()),
        (JobState::Failed, Some(TOTAL_CHANGED))
    );
    assert_eq!(
        srv.log_sorted_from(6),
        [
            "HEAD /f.bin",
            "GET /f.bin 0-0",
            "GET /f.bin",
            "HEAD /f.bin",
            "GET /f.bin 0-0",
            "GET /f.bin 1-1",
            "GET /f.bin 0-1048575",
            "GET /f.bin 1048576-2097151",
        ]
    );
    let mut part = body[..MIB].to_vec();
    part.resize(2 * MIB, 0);
    assert_sha(&job.temp_path, &part);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_total_change_without_expected_size_is_rejected() {
    let body = payload(2 * MIB);
    let grown = payload(3 * MIB);
    let srv = server(body.clone(), move |r| {
        Reply::Body(Body {
            body: (!r.head).then(|| grown.clone()),
            ..tagged()
        })
    })
    .await;
    let dir = Dir::new();
    let mut job = dir.mapped(srv.url("/f.bin"), &body, &[MIB, MIB], &[MIB]);
    job.validators.etag = Some("\"v1\"".into());
    job.validators.expected_size = None;
    let part = std::fs::read(&job.temp_path).unwrap();
    let mut engine = dir.engine(vec![job], config(1));
    let job = engine.finished(20).await;
    assert_eq!(
        (job.state, job.error.as_deref()),
        (JobState::Failed, Some(TOTAL_CHANGED))
    );
    assert_eq!(srv.log(), ["HEAD /f.bin", "GET /f.bin 1048576-2097151"]);
    assert_sha(&job.temp_path, &part);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_lying_head_corrected_by_206_to_plain_get() {
    let body = payload(MIB);
    let srv = server(body.clone(), |_| {
        Reply::Body(Body {
            always_partial: true,
            ..lying(2 * MIB)
        })
    })
    .await;
    download(srv.url("/f.bin"), None, small_files(), &body).await;
    assert_eq!(srv.log(), ["HEAD /f.bin", "GET /f.bin"]);
}

// ---- Handoff payloads built by the extension ----

#[derive(serde::Deserialize)]
struct HandoffCase {
    name: String,
    path: String,
    handoff: HandoffAuth,
    /// Each path on the site, and whether it bounces through another site.
    route: Vec<(String, Option<String>)>,
    engine: Vec<String>,
}

/// `scripts/test-capture-security.mjs` checks that the extension produces
/// exactly these payloads. Here the engine replays them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_ext_handoff_fixtures_send_exact_cookies() {
    let fixture = include_str!("../../../apps/extension/scripts/fixtures/handoff-auth.json");
    let count = serde_json::from_str::<Vec<serde_json::Value>>(fixture)
        .unwrap()
        .len();
    assert!(count > 0);
    for index in 0..count {
        let body = payload(64 * KIB);
        let home = Arc::new(Mutex::new(String::new()));
        let back = home.clone();
        let away = server(body.clone(), move |_| redirect(&back.lock().unwrap())).await;
        // `localhost` is another site than `127.0.0.1`.
        let away_base = away.base.replace("127.0.0.1", "localhost");
        let v4 = away.base.trim_start_matches("http://").to_string();
        // Answer on IPv6 too; Windows is slow to give up on a closed port.
        let relay = TcpListener::bind(v4.replace("127.0.0.1", "[::1]"))
            .await
            .ok()
            .map(|listener| {
                tokio::spawn(async move {
                    while let Ok((mut inbound, _)) = listener.accept().await {
                        let v4 = v4.clone();
                        tokio::spawn(async move {
                            if let Ok(mut outbound) = TcpStream::connect(v4).await {
                                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound)
                                    .await;
                            }
                        });
                    }
                })
            });
        let bounce = Arc::new(Mutex::new(Vec::<String>::new()));
        let (bounces, to) = (bounce.clone(), format!("{away_base}/hop"));
        let site = server(body.clone(), move |r| {
            if bounces.lock().unwrap().contains(&r.path) {
                redirect(&to)
            } else {
                ok()
            }
        })
        .await;
        let text = fixture
            .replace("{site}", &site.base)
            .replace("{away}", &away_base);
        let mut cases: Vec<HandoffCase> = serde_json::from_str(&text).unwrap();
        let case = cases.swap_remove(index);
        *bounce.lock().unwrap() = case
            .route
            .iter()
            .filter(|(_, hop)| hop.is_some())
            .map(|(path, _)| path.clone())
            .collect();
        *home.lock().unwrap() = site.url(&case.route.last().unwrap().0);
        download(site.url(&case.path), Some(case.handoff), config(2), &body).await;
        let seen: Vec<String> = site
            .seen()
            .iter()
            .map(|r| {
                let cookie = r.header("cookie").unwrap_or_else(|| "(none)".into());
                format!("{} cookie={cookie}", r.line())
            })
            .collect();
        assert_eq!(seen, case.engine, "{}", case.name);
        if let Some(relay) = relay {
            relay.abort();
        }
    }
}
