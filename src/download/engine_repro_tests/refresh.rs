//! Fixes for refreshing expired redirect targets.

use super::*;

/// `/go?s=1` mints `/cdn/0`, `/cdn/1`, ... The first target serves two
/// requests, each later one serves one, and then they answer `expired`.
fn expiring(
    expired: &'static str,
    serve: impl Fn(usize, &Req) -> Reply + Send + Sync + 'static,
) -> impl Fn(&Req) -> Reply + Send + Sync + 'static {
    let minted = counter();
    let used: Vec<_> = (0..8).map(|_| counter()).collect();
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
