//! The retry target policy applied to refreshed targets.

use super::*;

const AT: &str = "1310720-2097151";

/// `/cdn/0` serves once and expires. `/go` mints `mints` targets in all.
async fn refreshing(
    mints: usize,
    later: impl Fn(&str, usize) -> Reply + Send + Sync + 'static,
) -> (Server, Arc<Vec<u8>>) {
    let body = payload(2 * MIB);
    let (go, first, rest) = (counter(), counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" => match go() {
            n if n < mints => redirect(&format!("/cdn/{n}")),
            _ => status("403 Forbidden"),
        },
        "/cdn/0" if first() == 0 => cut(256 * KIB),
        "/cdn/0" => status("403 Forbidden"),
        path => later(path, rest()),
    })
    .await;
    (srv, body)
}

async fn refreshed(srv: &Server, body: &[u8]) -> Vec<String> {
    let dir = Dir::new();
    let job = dir.mapped(srv.url("/go?s=1"), body, &[MIB, MIB], &[MIB]);
    resume(&dir, job, config(1), body).await;
    srv.log()
}

fn expected(tail: &[&str]) -> Vec<String> {
    let mut log: Vec<String> = REFRESHED_AT_TARGET[..4]
        .iter()
        .map(|l| l.to_string())
        .collect();
    log.extend(tail.iter().map(|p| format!("GET {p} {AT}")));
    log
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_refreshed_target_outlasts_five_503s() {
    let (srv, body) = refreshing(2, |_, n| {
        if n < 5 {
            status("503 Service Unavailable")
        } else {
            ok()
        }
    })
    .await;
    assert_eq!(refreshed(&srv, &body).await, expected(&["/cdn/1"; 6]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_n1_refresh_leaves_dead_mirror() {
    let (srv, body) = refreshing(
        8,
        |path, _| {
            if path == "/cdn/1" {
                Reply::Drop
            } else {
                ok()
            }
        },
    )
    .await;
    assert_eq!(
        refreshed(&srv, &body).await,
        expected(&["/cdn/1", "/cdn/1", "/go?s=1", "/cdn/2"])
    );
}

/// The single-stream refresh must not ask a redirector the retry policy
/// just found to be single-use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_low_single_stream_asks_single_use_redirector_once() {
    let body = payload(256 * KIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" if go() == 0 => redirect("/cdn/0"),
        "/go?s=1" => status("410 Gone"),
        _ if target() == 0 => status("503 Service Unavailable"),
        _ => status("403 Forbidden"),
    })
    .await;
    let dir = Dir::new();
    let job = dir.partial(srv.url("/go?s=1"), &body, 64 * KIB);
    let mut engine = dir.engine(vec![job], single());
    let job = engine.finished(10).await;
    assert_eq!(
        (job.state, job.error.as_deref()),
        (
            JobState::Failed,
            Some("Download failed with HTTP 403 Forbidden. Access denied — the link may require a browser session, cookies, or a fresh token.")
        )
    );
    assert_eq!(
        srv.log(),
        [
            "GET /go?s=1 65536-",
            "GET /cdn/0 65536-",
            "GET /cdn/0 65536-",
            "GET /go?s=1 65536-",
        ]
    );
}
