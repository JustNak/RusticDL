//! Fixes for replacing connections and for open bodies that cover others.

use super::*;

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
                })),
                ..tagged()
            }
        } else {
            Body {
                trickle: Some((refused.clone(), 1)),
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

fn evicted_log(path: &str, sent: usize) -> Vec<String> {
    vec![
        format!("GET {path} 1048576-3145727"),
        format!("GET {path} 3145728-5242879"),
        format!("GET {path} {}-3145727", MIB + sent),
    ]
}

/// 512 KiB at once, then 32 KiB over 0.8 s.
fn collapse() -> Vec<(usize, u64)> {
    let mut steps = vec![(512 * KIB, 100)];
    steps.extend([(4 * KIB, 100); 8]);
    steps
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_trial_reconnect_keeps_open_body() {
    let log = evicted_after_expiry("/f.bin", collapse(), "403 Forbidden").await;
    assert_eq!(
        log,
        lines(&["HEAD /f.bin"], evicted_log("/f.bin", 544 * KIB))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h1_refused_trial_reconnect_on_signed_resume_keeps_open_body() {
    let log = evicted_after_expiry("/f.bin?s=1", collapse(), "410 Gone").await;
    assert_eq!(log, evicted_log("/f.bin?s=1", 544 * KIB));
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
                })),
                ..tagged()
            }
        } else {
            Body {
                trickle: Some((refused.clone(), 1)),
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
