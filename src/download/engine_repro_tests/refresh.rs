//! Fixes for refreshing expired redirect targets.

use super::*;

mod round3;

/// `/go?s=1` mints `/cdn/0`, `/cdn/1`, ... The first target serves two
/// requests, each later one serves one, and then they answer `expired`.
fn expiring(
    expired: &'static str,
    serve: impl Fn(usize, &Req) -> Reply + Send + Sync + 'static,
) -> impl Fn(&Req) -> Reply + Send + Sync + 'static {
    let minted = counter();
    let used: Vec<_> = (0..32).map(|_| counter()).collect();
    move |r| {
        if r.path == "/go?s=1" {
            return redirect(&format!("/cdn/{}", minted()));
        }
        let id: usize = r.path.trim_start_matches("/cdn/").parse().unwrap();
        let n = used[id]();
        if n >= if id == 0 { 2 } else { 1 } {
            return status(expired);
        }
        serve(n, r)
    }
}

fn cut(at: usize) -> Reply {
    Reply::Body(Body {
        cut: Some(at),
        ..Default::default()
    })
}

// ---- M3: a refresh retries the target it was given ----

async fn refresh_fault(fault: fn() -> Reply) -> Vec<String> {
    let body = payload(2 * MIB);
    let (go, first, second) = (counter(), counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" => match go() {
            n @ 0..=1 => redirect(&format!("/cdn/{n}")),
            _ => status("410 Gone"),
        },
        "/cdn/0" if first() == 0 => cut(256 * KIB),
        "/cdn/0" => status("403 Forbidden"),
        _ if second() == 0 => fault(),
        _ => ok(),
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[MIB, MIB], &[MIB]);
    resume(&dir, job, config(1), &body).await;
    srv.log()
}

const REFRESHED_AT_TARGET: [&str; 6] = [
    "GET /go?s=1 1048576-2097151",
    "GET /cdn/0 1048576-2097151",
    "GET /cdn/0 1310720-2097151",
    "GET /go?s=1 1310720-2097151",
    "GET /cdn/1 1310720-2097151",
    "GET /cdn/1 1310720-2097151",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_refresh_503_retries_redirect_target() {
    let log = refresh_fault(|| status("503 Service Unavailable")).await;
    assert_eq!(log, REFRESHED_AT_TARGET);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_refresh_drop_retries_redirect_target() {
    assert_eq!(refresh_fault(|| Reply::Drop).await, REFRESHED_AT_TARGET);
}

/// A target reached after a transient failure on resume can still be
/// refreshed when it expires later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m3_target_kept_after_503_can_still_be_refreshed() {
    let body = payload(2 * MIB);
    let (go, first) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" => redirect(&format!("/cdn/{}", go())),
        "/cdn/0" => match first() {
            0 => status("503 Service Unavailable"),
            1 => cut(256 * KIB),
            _ => status("403 Forbidden"),
        },
        _ => ok(),
    })
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[MIB, MIB], &[MIB]);
    resume(&dir, job, config(1), &body).await;
    assert_eq!(
        srv.log(),
        [
            "GET /go?s=1 1048576-2097151",
            "GET /cdn/0 1048576-2097151",
            "GET /cdn/0 1048576-2097151",
            "GET /cdn/0 1310720-2097151",
            "GET /go?s=1 1310720-2097151",
            "GET /cdn/1 1310720-2097151",
        ]
    );
}

// ---- M10: a target that expires within a second is refreshed ----

/// Two segments of 120 KiB, too small to split. Whichever is asked first
/// keeps streaming until the other one has been refreshed.
async fn quick_expiry(expired: &'static str, lives: usize) -> (Vec<String>, usize) {
    let piece = 120 * KIB;
    let body = payload(3 * piece);
    let done = Arc::new(AtomicUsize::new(0));
    let leader = Arc::new(AtomicUsize::new(0));
    let lead = leader.clone();
    let srv = server(
        body.clone(),
        expiring(expired, move |n, r| {
            let id: usize = r.path.trim_start_matches("/cdn/").parse().unwrap();
            if id == 0 && n == 0 {
                lead.store(r.start(), Ordering::SeqCst);
                return Reply::Body(Body {
                    trickle: Some((done.clone(), 1)),
                    ..Default::default()
                });
            }
            if id >= lives {
                done.fetch_add(1, Ordering::SeqCst);
                return ok();
            }
            // A short slice, so the next request follows without a backoff.
            Reply::Body(Body {
                cap: Some(16 * KIB),
                delay_ms: 50,
                ..Default::default()
            })
        }),
    )
    .await;
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), &body, &[piece; 3], &[piece]);
    // A generous limit keeps slow connections from being replaced.
    let cfg = EngineRuntimeConfig {
        speed_limit_kib: 1024 * 1024,
        ..config(2)
    };
    resume(&dir, job, cfg, &body).await;
    (srv.log(), leader.load(Ordering::SeqCst))
}

fn quick_expiry_log(leader: usize, lives: usize) -> Vec<String> {
    let piece = 120 * KIB;
    let other = if leader == piece { 2 * piece } else { piece };
    let ask =
        |path: &str, from: usize, seg: usize| format!("GET {path} {from}-{}", seg + piece - 1);
    let mut want = vec![
        ask("/go?s=1", leader, leader),
        ask("/cdn/0", leader, leader),
        ask("/cdn/0", other, other),
    ];
    for id in 0..lives {
        let from = other + (id + 1) * 16 * KIB;
        want.push(ask(&format!("/cdn/{id}"), from, other));
        want.push(ask("/go?s=1", from, other));
        want.push(ask(&format!("/cdn/{}", id + 1), from, other));
    }
    want
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m10_target_expiring_within_a_second_is_refreshed() {
    let (log, leader) = quick_expiry("403 Forbidden", 1).await;
    assert_eq!(log, quick_expiry_log(leader, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_m10_second_quick_expiry_with_410_is_refreshed() {
    let (log, leader) = quick_expiry("410 Gone", 2).await;
    assert_eq!(log, quick_expiry_log(leader, 2));
}
