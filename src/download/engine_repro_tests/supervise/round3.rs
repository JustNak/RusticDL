//! Open bodies stay open until their replacement has a definite answer.

use super::*;

const BUSY: &str = "503 Service Unavailable";
const LIMITED: &str = "429 Too Many Requests";
const DENIED: &str = "403 Forbidden";
const GONE: &str = "410 Gone";
const TAIL: &str = "GET /f.bin 2097152-3145727";

fn later(code: &str, secs: u32) -> Reply {
    raw(
        &format!(
            "HTTP/1.1 {code}\r\nConnection: close\r\nRetry-After: {secs}\r\nContent-Length: 0\r\n\r\n"
        ),
        b"",
    )
}

fn late(ms: u64, reply: Reply) -> Reply {
    Reply::Late(ms, Box::new(reply))
}

fn flag() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

/// Trickles until `count` reaches `want`.
fn trickling(count: &Arc<AtomicUsize>, want: usize) -> Reply {
    Reply::Body(Body {
        trickle: Some((count.clone(), want)),
        ..tagged()
    })
}

/// A generous limit turns supervision off, so a trickling response is never
/// taken for a slow one.
fn unsupervised(workers: u32) -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        speed_limit_kib: 1024 * 1024,
        ..config(workers)
    }
}

fn capture_log(path: &str, tail: usize) -> Vec<String> {
    let mut log = segments(path, MIB, 3);
    log[0] = format!("GET {path}");
    let last = log[2].clone();
    log.extend(std::iter::repeat_n(last, tail - 1));
    log
}

// ---- A response that carries later segments ----

/// The two open responses of a capture. Both flow until `seen` reaches
/// `want`. The second stays open until the first was sent in full, so its
/// worker is not free to ask for anything else.
fn open_pair(seen: &Arc<AtomicUsize>, want: usize) -> impl Fn(&Req) -> Reply + Send + Sync {
    let (seen, sent) = (seen.clone(), flag());
    move |r| {
        if r.range.is_some() {
            return trickling(&sent, 1);
        }
        Reply::Body(Body {
            trickle: Some((seen.clone(), want)),
            script: Some(Box::new(Script {
                steps: Vec::new(),
                release: Arc::new(AtomicUsize::new(1)),
                sent: sent.clone(),
            })),
            ..tagged()
        })
    }
}

/// A capture of 3 MiB in three segments. The first two responses keep
/// flowing while the third segment gets `faults` faults. Every later request
/// is refused.
async fn faults_while_flowing(faults: usize, fault: fn() -> Reply) -> Vec<String> {
    let body = payload(3 * MIB);
    let seen = flag();
    let pair = open_pair(&seen, faults);
    let srv = server(body.clone(), move |r| {
        if r.start() < 2 * MIB {
            return pair(r);
        }
        if seen.fetch_add(1, Ordering::SeqCst) < faults {
            fault()
        } else {
            status(DENIED)
        }
    })
    .await;
    download(srv.url("/f.bin"), capture(), unsupervised(3), &body).await;
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_two_503s_then_refusal_finish_on_open_body() {
    let log = faults_while_flowing(2, || status(BUSY)).await;
    assert_eq!(log, capture_log("/f.bin", 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_two_429s_then_refusal_finish_on_open_body() {
    let log = faults_while_flowing(2, || status(LIMITED)).await;
    assert_eq!(log, capture_log("/f.bin", 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_two_drops_then_refusal_finish_on_open_body() {
    let log = faults_while_flowing(2, || Reply::Drop).await;
    assert_eq!(log, capture_log("/f.bin", 2));
}

/// The same at default settings, for all six segments without a response.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_n3_outage_at_defaults_finishes_on_open_body() {
    let body = payload(8 * MIB);
    let seen = flag();
    let pair = open_pair(&seen, 12);
    let per: Vec<_> = (0..8).map(|_| counter()).collect();
    let srv = server(body.clone(), move |r| {
        let i = r.start() / MIB;
        if i < 2 {
            return pair(r);
        }
        seen.fetch_add(1, Ordering::SeqCst);
        status(if per[i]() < 2 { BUSY } else { DENIED })
    })
    .await;
    let cfg = EngineRuntimeConfig {
        auto_retry: 0,
        speed_limit_kib: 1024 * 1024,
        ..Default::default()
    };
    download(srv.url("/f.bin"), capture(), cfg, &body).await;
    let all = segments("/f.bin", MIB, 8);
    let mut want = vec!["GET /f.bin".to_string(), all[1].clone()];
    for line in &all[2..] {
        want.extend([line.clone(), line.clone()]);
    }
    assert_eq!(sorted(srv.log()), sorted(want));
}

/// The first two responses of a 3 MiB capture end at once. The third segment
/// gets `first`, then 403.
async fn waits_too_long(first: fn() -> Reply) -> Vec<String> {
    let body = payload(3 * MIB);
    let n = counter();
    let srv = server(body.clone(), move |r| match r.start() {
        s if s < 2 * MIB => Reply::Body(tagged()),
        _ if n() == 0 => first(),
        _ => status(DENIED),
    })
    .await;
    download(srv.url("/f.bin"), capture(), config(3), &body).await;
    srv.log()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_retry_after_longer_than_the_wait_keeps_open_body() {
    let log = waits_too_long(|| later(BUSY, 5)).await;
    assert_eq!(log, ["GET /f.bin", "GET /f.bin 1048576-2097151", TAIL]);
}

/// `/go` redirects once. Asked again, it takes 6 s to refuse.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_slow_refresh_keeps_open_body() {
    let body = payload(3 * MIB);
    let go = counter();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" if go() == 0 => redirect("/cdn"),
        "/go" => late(6000, status(DENIED)),
        _ if r.start() < 2 * MIB => Reply::Body(tagged()),
        _ => status(DENIED),
    })
    .await;
    download(srv.url("/go"), capture(), config(3), &body).await;
    let mut want = lines(&["GET /go"], capture_log("/cdn", 1));
    want.push("GET /go 2097152-3145727".into());
    assert_eq!(srv.log(), want);
}

/// A second segment waits behind the slow refresh of the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_queue_behind_slow_refresh_keeps_open_body() {
    let body = payload(4 * MIB);
    let go = counter();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" if go() == 0 => redirect("/cdn"),
        "/go" => late(6000, status(DENIED)),
        _ if r.start() < 2 * MIB => Reply::Body(tagged()),
        _ if r.start() == 2 * MIB => status(DENIED),
        _ => late(300, status(DENIED)),
    })
    .await;
    download(srv.url("/go"), capture(), config(4), &body).await;
    let all = segments("/cdn", MIB, 4);
    let mut want = lines(&["GET /go", "GET /cdn"], all[1..].to_vec());
    want.push("GET /go 2097152-3145727".into());
    assert_eq!(sorted(srv.log()), sorted(want));
}

/// The idle worker steals the tail of a trickling segment. `answer` replies
/// to each request for that tail; the segment flows on once `release` of
/// them arrived.
async fn stolen_tail(
    path: &str,
    release: usize,
    answer: impl Fn(&Req, usize) -> Reply + Send + Sync + 'static,
) -> (Vec<String>, usize) {
    let body = payload(5 * MIB);
    let stolen = flag();
    let srv = server(body.clone(), move |r| {
        if r.start() > 2 * MIB {
            return answer(r, stolen.fetch_add(1, Ordering::SeqCst));
        }
        if r.path.starts_with("/go") {
            return redirect("/cdn");
        }
        if r.start() < 2 * MIB {
            Reply::Body(tagged())
        } else {
            trickling(&stolen, release)
        }
    })
    .await;
    let dir = Dir::new();
    let done = [MIB, MIB - 32 * KIB];
    let job = dir.mapped(srv.url(path), &body, &[MIB, MIB, 3 * MIB], &done);
    resume(&dir, job, config(2), &body).await;
    let seen = srv.seen();
    let from = seen.iter().map(Req::start).find(|&s| s > 2 * MIB);
    let from = from.unwrap_or_else(|| panic!("nothing stolen: {:?}", srv.log()));
    let tail = srv
        .log()
        .into_iter()
        .filter(|l| l.contains(&format!(" {from}-")))
        .collect();
    (tail, from)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_two_503s_on_stolen_tail_return_to_open_body() {
    let (tail, from) = stolen_tail("/f.bin?s=1", 2, |_, n| {
        status(if n < 2 { BUSY } else { DENIED })
    })
    .await;
    let steal = format!("GET /f.bin?s=1 {from}-5242879");
    assert_eq!(tail, [steal.clone(), steal]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n3_slow_refresh_of_stolen_tail_returns_to_open_body() {
    let (tail, from) = stolen_tail("/go?s=1", 2, |r, _| {
        if r.path == "/go?s=1" {
            late(6000, status(DENIED))
        } else {
            status(DENIED)
        }
    })
    .await;
    assert_eq!(
        tail,
        [
            format!("GET /cdn {from}-5242879"),
            format!("GET /go?s=1 {from}-5242879"),
        ]
    );
}

// ---- A response set aside to be replaced ----

const KEPT_AT: &str = "1245184-3145727";

/// The first of two segments stalls after 192 KiB. `answer` replies to each
/// request that tries to replace it. With `hush` the other segment goes
/// quiet then, so the supervisor leaves those requests alone.
async fn replaced(
    hush: bool,
    answer: impl Fn(usize) -> Reply + Send + Sync + 'static,
) -> Vec<String> {
    let body = payload(5 * MIB);
    let (asked, sent, done) = (flag(), flag(), flag());
    let (a, d) = (asked.clone(), done.clone());
    let srv = server(body.clone(), move |r| {
        if r.start() == MIB + 192 * KIB {
            return answer(a.fetch_add(1, Ordering::SeqCst));
        }
        if r.start() == MIB {
            return Reply::Body(Body {
                script: Some(Box::new(Script {
                    steps: vec![(192 * KIB, 0)],
                    release: a.clone(),
                    sent: sent.clone(),
                })),
                ..tagged()
            });
        }
        Reply::Body(Body {
            trickle: Some((if hush { d.clone() } else { sent.clone() }, 1)),
            hush: hush.then(|| a.clone()),
            ..tagged()
        })
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(
        srv.url("/f.bin?s=1"),
        &body,
        &[MIB, 2 * MIB, 2 * MIB],
        &[MIB],
    );
    let mut engine = dir.engine(vec![job], config(2));
    // Only the stalled segment can bring this many bytes.
    let job = engine
        .until(20, |j| {
            j.state.is_terminal() || j.downloaded_bytes >= (3 * MIB) as u64
        })
        .await;
    assert_eq!(job.error.as_deref(), None);
    done.store(1, Ordering::SeqCst);
    if !job.state.is_terminal() {
        engine.completed(20, &body).await;
    } else {
        assert_sha(&job.target_path, &body);
    }
    srv.log()
        .into_iter()
        .filter(|l| l.ends_with(KEPT_AT))
        .collect()
}
fn replacements(n: usize) -> Vec<String> {
    vec![format!("GET /f.bin?s=1 {KEPT_AT}"); n]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_outlasts_503_before_refusal() {
    let log = replaced(false, |n| status(if n == 0 { BUSY } else { DENIED })).await;
    assert_eq!(log, replacements(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_outlasts_drop_before_refusal() {
    let log = replaced(false, |n| if n == 0 { Reply::Drop } else { status(GONE) }).await;
    assert_eq!(log, replacements(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_outlasts_repeated_429() {
    let log = replaced(false, |n| status(if n < 2 { LIMITED } else { DENIED })).await;
    assert_eq!(log, replacements(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_outlasts_long_retry_after() {
    let log = replaced(false, |n| {
        if n == 0 {
            later(BUSY, 30)
        } else {
            status(DENIED)
        }
    })
    .await;
    assert_eq!(log, replacements(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_waits_for_late_refusal() {
    let log = replaced(true, |_| late(2500, status(DENIED))).await;
    assert_eq!(log, replacements(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_kept_body_carries_on_when_replacement_stays_silent() {
    let log = replaced(true, |n| if n == 0 { Reply::Hang } else { status(DENIED) }).await;
    assert_eq!(log, replacements(1));
}

// ---- Takeover in file order ----

/// The last segment of a capture never answers. The one before it is in a
/// long backoff, and asking for it again is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n4_takeover_does_not_skip_earlier_segment_in_backoff() {
    let body = payload(4 * MIB);
    let seen = flag();
    let n = counter();
    let srv = server(body.clone(), move |r| match r.start() / MIB {
        0 => Reply::Body(Body {
            hold: Some((seen.clone(), 2)),
            ..tagged()
        }),
        1 => Reply::Body(tagged()),
        2 if n() == 0 => {
            seen.fetch_add(1, Ordering::SeqCst);
            later(BUSY, 5)
        }
        3 => {
            seen.fetch_add(1, Ordering::SeqCst);
            Reply::Hang
        }
        _ => status(GONE),
    })
    .await;
    download(srv.url("/f.bin"), capture(), config(4), &body).await;
    let mut want = segments("/f.bin", MIB, 4);
    want[0] = "GET /f.bin".into();
    assert_eq!(sorted(srv.log()), sorted(want));
}
