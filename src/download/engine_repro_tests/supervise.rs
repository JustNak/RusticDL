//! Fixes for replacing connections and for open bodies that cover others.

use super::*;

mod round3;

// ---- H1: an evicted body stays open until its replacement is served ----

/// Two segments of 2 MiB after a finished one. The first is delivered by
/// `steps`, the second trickles. Every later request gets `refusal`.
async fn evicted_after_expiry(
    path: &'static str,
    steps: Vec<(usize, u64)>,
    refusal: &'static str,
) -> Vec<String> {
    let body = payload(5 * MIB);
    let refused = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(AtomicUsize::new(0));
    let n = counter();
    let srv = server(body.clone(), move |r| {
        if r.is_probe() {
            return Reply::Body(tagged());
        }
        if n() >= 2 {
            refused.fetch_add(1, Ordering::SeqCst);
            return status(refusal);
        }
        Reply::Body(if r.start() == MIB {
            Body {
                script: Some(Box::new(Script {
                    steps: steps.clone(),
                    release: refused.clone(),
                    sent: sent.clone(),
                })),
                ..tagged()
            }
        } else {
            Body {
                trickle: Some((sent.clone(), 1)),
                ..tagged()
            }
        })
    })
    .await;
    let dir = Dir::new();
    let mut job = dir.mapped(srv.url(path), &body, &[MIB, 2 * MIB, 2 * MIB], &[MIB]);
    job.validators.etag = Some("\"v1\"".into());
    resume(&dir, job, config(2), &body).await;
    let mut log = srv.log();
    let at = log.iter().position(|l| l.starts_with("GET")).unwrap();
    let end = (at + 2).min(log.len());
    log[at..end].sort();
    log
}

/// Bytes delivered before the replacement was asked for. A slow machine can
/// let the supervisor decide between two scripted steps.
fn sent_before(log: &[String], steps: &[(usize, u64)]) -> usize {
    let all: usize = steps.iter().map(|s| s.0).sum();
    log.last()
        .and_then(|l| {
            l.rsplit(' ')
                .next()?
                .split('-')
                .next()?
                .parse::<usize>()
                .ok()
        })
        .and_then(|from| from.checked_sub(MIB))
        .filter(|sent| (steps[0].0..=all).contains(sent))
        .unwrap_or(all)
}

fn evicted_log(path: &str, sent: usize) -> Vec<String> {
    vec![
        format!("GET {path} 1048576-3145727"),
        format!("GET {path} 3145728-5242879"),
        format!("GET {path} {}-3145727", MIB + sent),
    ]
}

/// 512 KiB at once, then 12 KiB over 0.3 s.
fn collapse() -> Vec<(usize, u64)> {
    let mut steps = vec![(512 * KIB, 100)];
    steps.extend([(4 * KIB, 100); 3]);
    steps
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_trial_reconnect_keeps_open_body() {
    let log = evicted_after_expiry("/f.bin", collapse(), "403 Forbidden").await;
    assert_eq!(
        log,
        lines(
            &["HEAD /f.bin"],
            evicted_log("/f.bin", sent_before(&log, &collapse()))
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_trial_reconnect_on_signed_resume_keeps_open_body() {
    let log = evicted_after_expiry("/f.bin?s=1", collapse(), "410 Gone").await;
    let sent = sent_before(&log, &collapse());
    assert_eq!(log, evicted_log("/f.bin?s=1", sent));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_stall_replacement_keeps_open_body() {
    let log = evicted_after_expiry("/f.bin?s=1", vec![(256 * KIB, 0)], "403 Forbidden").await;
    assert_eq!(log, evicted_log("/f.bin?s=1", 256 * KIB));
}

/// The capture's first body pauses. It is the only response that carries
/// the rest of the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_replacement_of_capture_body_keeps_it() {
    let body = payload(4 * MIB);
    let refused = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(AtomicUsize::new(0));
    let n = counter();
    let srv = server(body.clone(), move |r| {
        if n() >= 2 {
            refused.fetch_add(1, Ordering::SeqCst);
            return status("403 Forbidden");
        }
        Reply::Body(if r.range.is_none() {
            Body {
                script: Some(Box::new(Script {
                    steps: vec![(MIB, 0)],
                    release: refused.clone(),
                    sent: sent.clone(),
                })),
                ..tagged()
            }
        } else {
            Body {
                trickle: Some((sent.clone(), 1)),
                ..tagged()
            }
        })
    })
    .await;
    download(srv.url("/f.bin"), capture(), config(2), &body).await;
    assert_eq!(
        srv.log(),
        [
            "GET /f.bin",
            "GET /f.bin 2097152-4194303",
            "GET /f.bin 1048576-2097151",
        ]
    );
}

// ---- M6: an open body waits for a definite answer ----

/// A capture of 3 MiB in three segments. The first two requests are served,
/// the third gets `fault`, and every later one 403.
async fn fault_then_refusal(fault: fn() -> Reply) -> Vec<String> {
    let body = payload(3 * MIB);
    let n = counter();
    let srv = server(body.clone(), move |_| match n() {
        0 | 1 => Reply::Body(tagged()),
        2 => fault(),
        _ => status("403 Forbidden"),
    })
    .await;
    download(srv.url("/f.bin"), capture(), config(3), &body).await;
    srv.log()
}

const ASKED_AGAIN: [&str; 4] = [
    "GET /f.bin",
    "GET /f.bin 1048576-2097151",
    "GET /f.bin 2097152-3145727",
    "GET /f.bin 2097152-3145727",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m6_503_before_refusal_finishes_on_open_body() {
    let log = fault_then_refusal(|| status("503 Service Unavailable")).await;
    assert_eq!(log, ASKED_AGAIN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m6_drop_before_refusal_finishes_on_open_body() {
    assert_eq!(fault_then_refusal(|| Reply::Drop).await, ASKED_AGAIN);
}

/// Another job holds five of the eight connections to the host, so five
/// workers of the capture queue for one. The link grants three requests, and
/// the capture finishes before the other job lets go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_m6_busy_budget_finishes_on_open_body() {
    let body = payload(8 * MIB);
    let other = payload(5 * MIB);
    let release = Arc::new(AtomicUsize::new(0));
    let held = release.clone();
    let moved_on = Arc::new(AtomicUsize::new(0));
    let siblings = moved_on.clone();
    let n = counter();
    let srv = server(body.clone(), move |r| {
        if r.path == "/other.bin?s=1" {
            return Reply::Body(Body {
                hold: Some((held.clone(), 1)),
                body: Some(other.clone()),
                ..tagged()
            });
        }
        match n() {
            0 => Reply::Body(tagged()),
            // Their connections stay taken until the first body moved on.
            1 | 2 => Reply::Body(Body {
                hold: Some((siblings.clone(), 1)),
                ..tagged()
            }),
            _ => status("403 Forbidden"),
        }
    })
    .await;
    let dir = Dir::new();
    let cfg = EngineRuntimeConfig {
        max_concurrent: 2,
        max_connections_per_host: 8,
        // A generous limit keeps the held connections from being replaced.
        speed_limit_kib: 1024 * 1024,
        ..config(8)
    };
    let mut engine = dir.engine(Vec::new(), cfg);
    engine.add(srv.url("/other.bin?s=1"), "other.bin", None);
    srv.wait_for(5).await;
    engine.add(srv.url("/f.bin"), "out.bin", capture());
    engine
        .until(15, |j| {
            j.filename == "out.bin"
                && (j.state.is_terminal() || j.downloaded_bytes > 2 * MIB as u64)
        })
        .await;
    moved_on.store(1, Ordering::SeqCst);
    let job = engine
        .until(20, |j| j.filename == "out.bin" && j.state.is_terminal())
        .await;
    assert_eq!(
        (job.state, job.error.as_deref()),
        (JobState::Completed, None)
    );
    assert_sha(&job.target_path, &body);
    release.store(1, Ordering::SeqCst);
    let log: Vec<String> = srv
        .log()
        .into_iter()
        .filter(|l| l.starts_with("GET /f.bin"))
        .collect();
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[..2], ["GET /f.bin", "GET /f.bin 1048576-2097151"]);
    assert!(segments("/f.bin", MIB, 8)[2..].contains(&log[2]), "{log:?}");
}

// ---- Low: a slow refusal of a stolen tail ----

/// The idle worker steals the tail of the running segment. The first refusal
/// comes only after the supervisor gave up on that request, the second only
/// after the open body stopped waiting for it.
async fn slow_refused_steal(refusal: &'static str) {
    let body = payload(5 * MIB);
    let n = counter();
    let stolen = Arc::new(AtomicUsize::new(0));
    let srv = server(body.clone(), move |r| {
        if n() >= 2 {
            let delay = if stolen.fetch_add(1, Ordering::SeqCst) == 0 {
                2200
            } else {
                4000
            };
            return Reply::Late(delay, Box::new(status(refusal)));
        }
        Reply::Body(if r.start() < 2 * MIB {
            tagged()
        } else {
            Body {
                trickle: Some((stolen.clone(), 2)),
                ..tagged()
            }
        })
    })
    .await;
    let dir = Dir::new();
    // Too little left of the first segment to set a pace for the second.
    let done = [MIB, MIB - 32 * KIB];
    let job = dir.mapped(srv.url("/f.bin?s=1"), &body, &[MIB, MIB, 3 * MIB], &done);
    resume(&dir, job, config(2), &body).await;
    let seen = srv.seen();
    let log = srv.log();
    assert_eq!(
        sorted(log[..2].to_vec()),
        [
            "GET /f.bin?s=1 2064384-2097151",
            "GET /f.bin?s=1 2097152-5242879"
        ]
    );
    let from = seen[2].start();
    assert!(from > 2 * MIB, "{log:?}");
    // Asked once, and once more after the supervisor gave up on it.
    let steal = format!("GET /f.bin?s=1 {from}-5242879");
    assert_eq!(log[2..], [steal.clone(), steal]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_slow_403_on_stolen_tail_returns_to_open_body() {
    slow_refused_steal("403 Forbidden").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_low_slow_410_on_stolen_tail_returns_to_open_body() {
    slow_refused_steal("410 Gone").await;
}
