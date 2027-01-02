//! Fixes for the retry target policy, the second request on resume, and
//! interrupted size checks.

use super::*;

const BUSY: &str = "503 Service Unavailable";
const RESUMED: &str = "1310720-2097151";

fn busy() -> Reply {
    status(BUSY)
}

fn paths(srv: &Server) -> Vec<String> {
    srv.seen().into_iter().map(|r| r.path).collect()
}

fn get(path: &str, range: &str) -> String {
    format!("GET {path} {range}")
}

/// A multi-segment job with one open segment, `1310720-2097151`.
fn one_open_segment(dir: &Dir, url: String, body: &[u8]) -> Job {
    dir.mapped(url, body, &[MIB, MIB], &[MIB, 256 * KIB])
}

// ---- Retry target: a dead mirror behind a reusable redirector ----

/// `/go` sends its first visitor to a mirror that drops every connection and
/// every later one to a working mirror.
async fn dead_mirror(body: Arc<Vec<u8>>) -> Server {
    let go = counter();
    server(body, move |r| {
        if r.path.starts_with("/go") {
            return redirect(if go() == 0 { "/bad/f.bin" } else { "/ok/f.bin" });
        }
        if r.path == "/bad/f.bin" {
            Reply::Drop
        } else {
            ok()
        }
    })
    .await
}

async fn left_dead_mirror(
    path: &str,
    auth: Option<HandoffAuth>,
    cfg: EngineRuntimeConfig,
    size: usize,
) -> Vec<String> {
    let body = payload(size);
    let srv = dead_mirror(body.clone()).await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), cfg);
    engine.add(srv.url(path), "out.bin", auth);
    engine.completed(10, &body).await;
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_first_get_leaves_dead_mirror() {
    let log = left_dead_mirror("/go?s=1", None, config(2), 2 * MIB).await;
    assert_eq!(
        log,
        [
            "GET /go?s=1",
            "GET /bad/f.bin",
            "GET /bad/f.bin",
            "GET /go?s=1",
            "GET /ok/f.bin",
            "GET /ok/f.bin 1048576-2097151",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_capture_leaves_dead_mirror() {
    let log = left_dead_mirror("/go", capture(), config(2), 256 * KIB).await;
    assert_eq!(
        log,
        [
            "GET /go",
            "GET /bad/f.bin",
            "GET /bad/f.bin",
            "GET /go",
            "GET /ok/f.bin",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_single_stream_leaves_dead_mirror() {
    let log = left_dead_mirror("/go?s=1", None, single(), 256 * KIB).await;
    assert_eq!(
        log,
        [
            "GET /go?s=1",
            "GET /bad/f.bin",
            "GET /bad/f.bin",
            "GET /go?s=1",
            "GET /ok/f.bin",
        ]
    );
}

/// HEAD spent the first redirect, so the GET starts at the dead mirror.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_probed_redirect_leaves_dead_mirror() {
    let log = left_dead_mirror("/go", None, single(), 256 * KIB).await;
    assert_eq!(
        log,
        [
            "HEAD /go",
            "GET /bad/f.bin",
            "GET /bad/f.bin",
            "GET /go",
            "GET /ok/f.bin",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_single_resume_leaves_dead_mirror() {
    let body = payload(512 * KIB);
    let srv = dead_mirror(body.clone()).await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/go?s=1"), &body, 128 * KIB);
    let mut engine = dir.engine(vec![job], single());
    engine.completed(10, &body).await;
    let want = [
        "/go?s=1",
        "/bad/f.bin",
        "/bad/f.bin",
        "/go?s=1",
        "/ok/f.bin",
    ];
    assert_eq!(srv.log(), want.map(|p| get(p, "131072-")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_multi_resume_leaves_dead_mirror() {
    let body = payload(2 * MIB);
    let srv = dead_mirror(body.clone()).await;
    let dir = Dir::new();
    let job = one_open_segment(&dir, srv.url("/go?s=1"), &body);
    let mut engine = dir.engine(vec![job], config(1));
    engine.completed(10, &body).await;
    let want = [
        "/go?s=1",
        "/bad/f.bin",
        "/bad/f.bin",
        "/go?s=1",
        "/ok/f.bin",
    ];
    assert_eq!(srv.log(), want.map(|p| get(p, RESUMED)));
}

/// A mirror on a closed port refuses the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_refused_connection_leaves_dead_mirror() {
    let body = payload(256 * KIB);
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = format!("http://{}/f.bin", closed.local_addr().unwrap());
    drop(closed);
    let go = counter();
    let srv = server(body.clone(), move |r| {
        if r.path == "/go?s=1" {
            return redirect(if go() == 0 { &dead } else { "/ok/f.bin" });
        }
        ok()
    })
    .await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), single());
    engine.add(srv.url("/go?s=1"), "out.bin", None);
    engine.completed(15, &body).await;
    assert_eq!(srv.log(), ["GET /go?s=1", "GET /go?s=1", "GET /ok/f.bin"]);
}

/// `/go` redirects once and its target drops the first four connections.
async fn one_time_four_drops(body: Arc<Vec<u8>>) -> Server {
    let (go, target) = (counter(), counter());
    server(body, move |r| match r.path.as_str() {
        "/go?s=1" if go() == 0 => redirect("/cdn/f.bin"),
        "/go?s=1" => status("410 Gone"),
        _ if target() < 4 => Reply::Drop,
        _ => ok(),
    })
    .await
}

const ASKED_ONCE_MORE: [&str; 7] = [
    "/go?s=1",
    "/cdn/f.bin",
    "/cdn/f.bin",
    "/go?s=1",
    "/cdn/f.bin",
    "/cdn/f.bin",
    "/cdn/f.bin",
];

/// The one-time redirector is asked once more, proves single-use, and the
/// target it gave is kept across the hand-over to the single-stream path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_one_time_redirector_is_asked_once_more_at_most() {
    let body = payload(256 * KIB);
    let srv = one_time_four_drops(body.clone()).await;
    download(srv.url("/go?s=1"), None, config(2), &body).await;
    assert_eq!(paths(&srv), ASKED_ONCE_MORE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_one_time_redirector_on_resume_is_asked_once_more_at_most() {
    let body = payload(2 * MIB);
    let srv = one_time_four_drops(body.clone()).await;
    let dir = Dir::new();
    let job = one_open_segment(&dir, srv.url("/go?s=1"), &body);
    resume(&dir, job, config(1), &body).await;
    assert_eq!(srv.log(), ASKED_ONCE_MORE.map(|p| get(p, RESUMED)));
}

// ---- Retry target: a kept target that expired ----

/// `/cdn/0` fails once and then refuses. `/go` mints a fresh target.
async fn expired_while_kept(body: Arc<Vec<u8>>, reusable: bool) -> Server {
    let (go, first) = (counter(), counter());
    server(body, move |r| match r.path.as_str() {
        "/go?s=1" => match go() {
            0 => redirect("/cdn/0"),
            n if reusable => redirect(&format!("/cdn/{n}")),
            _ => status("410 Gone"),
        },
        "/cdn/0" if first() == 0 => busy(),
        "/cdn/0" => status("403 Forbidden"),
        _ => ok(),
    })
    .await
}

const REMINTED: [&str; 5] = ["/go?s=1", "/cdn/0", "/cdn/0", "/go?s=1", "/cdn/1"];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_target_expired_asks_redirector() {
    let body = payload(2 * MIB);
    let srv = expired_while_kept(body.clone(), true).await;
    download(srv.url("/go?s=1"), None, config(2), &body).await;
    let mut want: Vec<String> = REMINTED.map(|p| format!("GET {p}")).into();
    want.push("GET /cdn/1 1048576-2097151".into());
    assert_eq!(srv.log(), want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_target_expired_on_single_stream_asks_redirector() {
    let body = payload(256 * KIB);
    let srv = expired_while_kept(body.clone(), true).await;
    download(srv.url("/go?s=1"), None, single(), &body).await;
    assert_eq!(paths(&srv), REMINTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_target_expired_on_resume_asks_redirector() {
    let body = payload(2 * MIB);
    let srv = expired_while_kept(body.clone(), true).await;
    let dir = Dir::new();
    let job = one_open_segment(&dir, srv.url("/go?s=1"), &body);
    resume(&dir, job, config(1), &body).await;
    assert_eq!(srv.log(), REMINTED.map(|p| get(p, RESUMED)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_target_refusal_stands_behind_one_time_redirector() {
    let body = payload(2 * MIB);
    let srv = expired_while_kept(body.clone(), false).await;
    let dir = Dir::new();
    let job = one_open_segment(&dir, srv.url("/go?s=1"), &body);
    let mut engine = dir.engine(vec![job], config(1));
    let job = engine.finished(10).await;
    assert_eq!(
        (job.state, job.error.as_deref()),
        (
            JobState::Failed,
            Some("Download failed with HTTP 403 Forbidden. Access denied — the link may require a browser session, cookies, or a fresh token.")
        )
    );
    assert_eq!(paths(&srv), REMINTED[..4]);
}

// ---- Retry target: the sibling request and the retry without Range ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_sibling_503_retries_redirect_target() {
    let body = payload(2 * MIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" if r.range.is_none() => ok(),
        "/go?s=1" if go() == 0 => redirect("/cdn/f.bin"),
        "/go?s=1" => status("410 Gone"),
        _ if target() == 0 => busy(),
        _ => ok(),
    })
    .await;
    download(srv.url("/go?s=1"), None, config(2), &body).await;
    let range = "1048576-2097151";
    assert_eq!(
        srv.log(),
        [
            "GET /go?s=1".to_string(),
            get("/go?s=1", range),
            get("/cdn/f.bin", range),
            get("/cdn/f.bin", range),
        ]
    );
}

/// `/go?s=1` rejects `Range`, and its first answer without one is `fault`.
async fn range_rejected_then(fault: &'static str, multi: bool) -> Vec<String> {
    let body = payload(2 * MIB);
    let plain = counter();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" if r.range.is_some() => status("400 Bad Request"),
        "/go?s=1" if plain() == 0 => status(fault),
        "/go?s=1" => redirect("/cdn/f.bin"),
        _ => ok(),
    })
    .await;
    let dir = Dir::new();
    if multi {
        let job = one_open_segment(&dir, srv.url("/go?s=1"), &body);
        resume(&dir, job, config(1), &body).await;
    } else {
        let job = dir.partial(srv.url("/go?s=1"), &body, MIB);
        resume(&dir, job, single(), &body).await;
    }
    srv.log()
}

fn rejected_then_log(range: &str) -> [String; 5] {
    [
        get("/go?s=1", range),
        "GET /go?s=1".into(),
        get("/go?s=1", range),
        "GET /go?s=1".into(),
        get("/cdn/f.bin", range),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_503_after_400_on_range_is_retried() {
    let log = range_rejected_then(BUSY, true).await;
    assert_eq!(log, rejected_then_log(RESUMED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_429_after_400_on_range_is_retried_single() {
    let log = range_rejected_then("429 Too Many Requests", false).await;
    assert_eq!(log, rejected_then_log("1048576-"));
}

// ---- Retry target: what the second request on resume learned ----

async fn overtaken(srv: &Server, path: &str, body: &[u8]) -> Vec<String> {
    let dir = Dir::new();
    let job = one_open_segment(&dir, srv.url(path), body);
    let mut engine = dir.engine(vec![job], config(1));
    engine.completed(12, body).await;
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_second_request_keeps_its_target_after_503() {
    let body = payload(2 * MIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" => match go() {
            0 => Reply::Hang,
            1 => redirect("/cdn/f.bin"),
            _ => status("410 Gone"),
        },
        _ if target() == 0 => busy(),
        _ => ok(),
    })
    .await;
    let want = ["/go?s=1", "/go?s=1", "/cdn/f.bin", "/cdn/f.bin"];
    assert_eq!(
        overtaken(&srv, "/go?s=1", &body).await,
        want.map(|p| get(p, RESUMED))
    );
}

/// The first request is refused after the second one spent the redirect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_refused_first_request_yields_to_second_target() {
    let body = payload(2 * MIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" => match go() {
            0 => Reply::Late(3500, Box::new(status("410 Gone"))),
            1 => redirect("/cdn/f.bin"),
            _ => status("410 Gone"),
        },
        _ if target() == 0 => busy(),
        _ => ok(),
    })
    .await;
    let want = ["/go?s=1", "/go?s=1", "/cdn/f.bin", "/cdn/f.bin"];
    assert_eq!(
        overtaken(&srv, "/go?s=1", &body).await,
        want.map(|p| get(p, RESUMED))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_503_on_second_request_is_retried() {
    let body = payload(2 * MIB);
    let n = counter();
    let srv = server(body.clone(), move |_| match n() {
        0 => Reply::Hang,
        1 => busy(),
        _ => ok(),
    })
    .await;
    assert_eq!(
        overtaken(&srv, "/f.bin?s=1", &body).await,
        vec![get("/f.bin?s=1", RESUMED); 3]
    );
}

// ---- M9: the second request goes out when the budget is full ----

fn defaults() -> EngineRuntimeConfig {
    let cfg = EngineRuntimeConfig::default();
    assert_eq!(
        (
            cfg.multi_max_segments,
            cfg.max_connections_per_host,
            cfg.multi_connection_enabled
        ),
        (8, 8, true)
    );
    cfg
}

/// Eight segments of 2 MiB, each with 768 KiB left, too little to split.
const DONE: usize = 2 * MIB - 768 * KIB;

fn default_map(dir: &Dir, url: String, body: &[u8]) -> Job {
    dir.mapped(url, body, &[2 * MIB; 8], &[DONE; 8])
}

fn default_segments(path: &str) -> Vec<String> {
    (0..8)
        .map(|i| {
            let start = i * 2 * MIB;
            format!("GET {path} {}-{}", start + DONE, start + 2 * MIB - 1)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_m9_unanswered_first_request_at_defaults_is_overtaken() {
    let body = payload(16 * MIB);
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
    let job = default_map(&dir, srv.url("/f.bin?s=1"), &body);
    let mut engine = dir.engine(vec![job], defaults());
    engine.completed(15, &body).await;
    let log = srv.log();
    assert_eq!(log[0], log[1]);
    let mut want = default_segments("/f.bin?s=1");
    want.push(log[0].clone());
    assert_eq!(sorted(log), sorted(want));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_m9_unanswered_redirect_target_at_defaults_is_overtaken() {
    let body = payload(16 * MIB);
    let srv = one_time_then_fault(body.clone(), || Reply::Hang).await;
    let dir = Dir::new();
    let job = default_map(&dir, srv.url("/go?s=1"), &body);
    let mut engine = dir.engine(vec![job], defaults());
    engine.completed(15, &body).await;
    let log = srv.log();
    assert_eq!(log[0].replace("/go?s=1", "/cdn/f.bin"), log[1]);
    assert_eq!(log[1], log[2]);
    let mut want = default_segments("/cdn/f.bin");
    want.push(log[1].clone());
    assert_eq!(sorted(log[1..].to_vec()), sorted(want));
}

/// The total budget is full as well as the host's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_m9_unanswered_first_request_with_full_total_budget_is_overtaken() {
    let body = payload(16 * MIB);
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
    let job = default_map(&dir, srv.url("/f.bin?s=1"), &body);
    let cfg = EngineRuntimeConfig {
        max_total_connections: 8,
        ..defaults()
    };
    let mut engine = dir.engine(vec![job], cfg);
    engine.completed(15, &body).await;
    let log = srv.log();
    assert_eq!(log[0], log[1]);
    let mut want = default_segments("/f.bin?s=1");
    want.push(log[0].clone());
    assert_eq!(sorted(log), sorted(want));
}

// ---- Size correction: only a definite answer replaces the stored size ----

const CHECK: &str = "GET /f.bin 0-0";

/// HEAD claims 600 KiB for a 512 KiB file. The first `faults` size checks
/// get `fault`.
async fn lying_with_faulty_check(
    body: Arc<Vec<u8>>,
    faults: usize,
    fault: fn() -> Reply,
) -> Server {
    let checks = counter();
    server(body, move |r| {
        if !r.head && r.is_probe() && checks() < faults {
            return fault();
        }
        Reply::Body(lying(600 * KIB))
    })
    .await
}

async fn interrupted_check(stop: fn(String) -> EngineCommand, state: JobState) {
    let body = payload(512 * KIB);
    let srv = lying_with_faulty_check(body.clone(), 1, || Reply::Hang).await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/f.bin"), &body, 128 * KIB);
    let id = job.id.clone();
    let mut engine = dir.engine(vec![job], config(2));
    srv.wait_for(2).await;
    engine.send(stop(id.clone()));
    let job = engine.until(10, |j| j.state == state).await;
    assert_eq!(
        (job.validators.expected_size, job.total_bytes),
        (Some(524288), 524288)
    );
    assert_sha(&job.temp_path, &body[..128 * KIB]);
    engine.forget();
    engine.send(if state == JobState::Paused {
        EngineCommand::Resume(id)
    } else {
        EngineCommand::Retry(id)
    });
    engine.completed(15, &body).await;
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            CHECK,
            "HEAD /f.bin",
            CHECK,
            "GET /f.bin 131072-"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_pause_during_size_check_keeps_stored_size() {
    interrupted_check(EngineCommand::Pause, JobState::Paused).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_cancel_during_size_check_keeps_stored_size() {
    interrupted_check(
        |id| EngineCommand::Cancel {
            id,
            delete_partial: false,
        },
        JobState::Canceled,
    )
    .await;
}

async fn unanswered_check(fault: fn() -> Reply) {
    let body = payload(512 * KIB);
    let srv = lying_with_faulty_check(body.clone(), usize::MAX, fault).await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/f.bin"), &body, 128 * KIB);
    let job = resume(&dir, job, config(2), &body).await;
    assert_eq!(job.validators.expected_size, Some(524288));
    assert_eq!(
        srv.log(),
        ["HEAD /f.bin", CHECK, CHECK, CHECK, "GET /f.bin 131072-"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_503_on_size_check_keeps_stored_size() {
    unanswered_check(busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_429_on_size_check_keeps_stored_size() {
    unanswered_check(|| status("429 Too Many Requests")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_drop_on_size_check_keeps_stored_size() {
    unanswered_check(|| Reply::Drop).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n2_503_on_multi_size_check_keeps_stored_size() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |r| {
        if !r.head && r.is_probe() {
            return busy();
        }
        Reply::Body(lying(3 * MIB))
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/f.bin"), &body, &[MIB, MIB], &[MIB]);
    let job = resume(&dir, job, config(1), &body).await;
    assert_eq!(job.validators.expected_size, Some(2097152));
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            CHECK,
            CHECK,
            CHECK,
            "GET /f.bin 1048576-2097151"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_one_503_on_fresh_size_check_is_retried() {
    let body = payload(512 * KIB);
    let srv = lying_with_faulty_check(body.clone(), 1, busy).await;
    download(srv.url("/f.bin"), None, small_files(), &body).await;
    assert_eq!(srv.log(), ["HEAD /f.bin", "GET /f.bin", CHECK, CHECK]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_unanswered_fresh_size_check_is_retryable() {
    let body = payload(512 * KIB);
    let srv = lying_with_faulty_check(body.clone(), 3, busy).await;
    let dir = Dir::new();
    let cfg = EngineRuntimeConfig {
        auto_retry: 1,
        ..small_files()
    };
    download_in(&dir, srv.url("/f.bin"), cfg, &body).await;
    let attempt = ["HEAD /f.bin", "GET /f.bin", CHECK];
    let mut want = attempt.to_vec();
    want.extend([CHECK, CHECK]);
    want.extend(attempt);
    assert_eq!(srv.log(), want);
}

async fn download_in(dir: &Dir, url: String, cfg: EngineRuntimeConfig, body: &[u8]) {
    let mut engine = dir.engine(Vec::new(), cfg);
    engine.add(url, "out.bin", None);
    engine.completed(20, body).await;
}

/// The ETag stays the same while HEAD claims another size on each attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_drifting_head_size_with_same_etag_is_corrected() {
    let body = payload(MIB);
    let (heads, gets) = (counter(), counter());
    let srv = server(body.clone(), move |r| {
        let claimed = if r.head && heads() > 0 {
            3 * MIB
        } else {
            2 * MIB
        };
        if !r.is_probe() && gets() == 0 {
            return status("404 Not Found");
        }
        Reply::Body(Body {
            head_len: Some(claimed),
            ..tagged()
        })
    })
    .await;
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), small_files());
    engine.add(srv.url("/f.bin"), "out.bin", None);
    let job = engine.finished(10).await;
    assert_eq!(job.validators.expected_size, Some(2097152));
    engine.forget();
    engine.send(EngineCommand::Retry(job.id));
    let job = engine.completed(15, &body).await;
    assert_eq!(job.validators.expected_size, Some(1048576));
    assert_eq!(
        srv.log(),
        [
            "HEAD /f.bin",
            "GET /f.bin",
            "HEAD /f.bin",
            "GET /f.bin",
            CHECK
        ]
    );
}

// ---- Cookies the browser was observed sending ----

#[derive(serde::Deserialize)]
struct ObservedCase {
    name: String,
    url: String,
    handoff: HandoffAuth,
    /// Redirects the servers answer with, as `[from, to]`.
    route: Vec<(String, String)>,
    engine: Vec<String>,
}

/// `scripts/observed-cookies.mjs` checks that the capture coordinator
/// produces exactly these payloads. Here the engine replays one of them.
async fn replay_observed(name: &str) {
    let fixture = include_str!("../../../../apps/extension/scripts/fixtures/observed-cookies.json");
    let body = payload(64 * KIB);
    let routes = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let handler = |prefix: &'static str| {
        let (routes, log) = (routes.clone(), log.clone());
        move |r: &Req| {
            let cookie = r.header("cookie").unwrap_or_else(|| "(none)".into());
            log.lock()
                .unwrap()
                .push(format!("{} cookie={cookie}", r.line()));
            let here = format!("{prefix}{}", r.path);
            let routes = routes.lock().unwrap();
            match routes.iter().find(|(from, _)| *from == here) {
                Some((_, to)) => redirect(to),
                None => ok(),
            }
        }
    };
    let site = server(body.clone(), handler("site")).await;
    let away = server(body.clone(), handler("away")).await;
    let away_base = away.base.replace("127.0.0.1", "localhost");
    let v4 = away.base.trim_start_matches("http://").to_string();
    let relay = TcpListener::bind(v4.replace("127.0.0.1", "[::1]"))
        .await
        .ok()
        .map(|listener| {
            tokio::spawn(async move {
                while let Ok((mut inbound, _)) = listener.accept().await {
                    let v4 = v4.clone();
                    tokio::spawn(async move {
                        if let Ok(mut outbound) = TcpStream::connect(v4).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                }
            })
        });
    let text = fixture
        .replace("{site}", &site.base)
        .replace("{away}", &away_base);
    let cases: Vec<ObservedCase> = serde_json::from_str(&text).unwrap();
    let case = cases.into_iter().find(|c| c.name == name).unwrap();
    *routes.lock().unwrap() = case
        .route
        .into_iter()
        .map(|(from, to)| {
            let from = from.replace(&site.base, "site").replace(&away_base, "away");
            (from, to)
        })
        .collect();
    download(case.url, Some(case.handoff), config(2), &body).await;
    assert_eq!(*log.lock().unwrap(), case.engine, "{name}");
    if let Some(relay) = relay {
        relay.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n5_crossing_the_browser_followed_keeps_strict_cookie() {
    replay_observed("r3_n5_seen_bounce_engine").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n5_entry_hop_the_browser_followed_keeps_strict_cookie() {
    replay_observed("r3_n5_seen_entry_engine").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n5_crossing_only_the_engine_follows_drops_strict_cookie() {
    replay_observed("r3_n5_unseen_crossing_engine").await;
    replay_observed("r3_n5_typed_url_engine").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_sec_l2_nameless_strict_cookie_dropped_after_crossing() {
    replay_observed("r3_sec_l2_nameless_engine").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_ext_observed_fixtures_send_exact_cookies() {
    for name in [
        "r3_sec_m1_incognito_engine",
        "r3_sec_l2_deleted_engine",
        "r3_sec_l3_iframe_engine",
    ] {
        replay_observed(name).await;
    }
}
