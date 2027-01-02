//! Fixes for the GET-first start, probes and redirects.

use super::*;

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

/// Four drops outlast the first GET's own retries. The single-stream path
/// takes over and must stay on the target too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_h2_repeated_drops_stay_on_redirect_target() {
    let body = payload(256 * KIB);
    let (go, target) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?s=1" if go() == 0 => redirect("/cdn/f.bin"),
        "/go?s=1" => status("410 Gone"),
        _ if target() < 5 => Reply::Drop,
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
