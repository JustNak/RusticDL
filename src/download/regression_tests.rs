//! End-to-end regression tests. Each one downloads from a local HTTP server
//! through `run_transfer` and uses only the engine's long-standing surface.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::bandwidth::GlobalBandwidthLimiter;
use super::conn_budget::{host_key_for_budget, ConnectionBudget};
use super::context::TransferContext;
use super::engine::EngineRuntimeConfig;
use super::fetch::CONTROL_PAUSED;
use super::handoff::{HandoffAuth, HandoffAuthHeader};
use super::job::{DownloadError, DownloadOutcome, FailureCategory, Job, TransferMode};
use super::progress::{ProgressHint, TestProgress, TransferEvent};
use super::segment::{partition, SegmentState};
use super::transfer::run_transfer;
use super::verify::sha256_hex;

#[path = "review_tests.rs"]
mod review;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

#[derive(Clone, Debug)]
struct Req {
    head: bool,
    path: String,
    range: Option<(usize, Option<usize>)>,
    raw: String,
}

impl Req {
    fn header(&self, name: &str) -> Option<String> {
        self.raw.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    fn is_probe(&self) -> bool {
        self.head || matches!(self.range, Some((s, Some(e))) if s == e)
    }

    fn start(&self) -> usize {
        self.range.map_or(0, |(s, _)| s)
    }
}

enum Reply {
    /// Honest 200 or 206 for the requested range.
    Serve(Serve),
    Raw(String),
    /// `Reply` after a delay in milliseconds.
    Late(u64, Box<Reply>),
    /// `Reply` once this counter reaches the given value.
    After((Arc<AtomicUsize>, usize), Box<Reply>),
    Hang,
    Drop,
}

#[derive(Clone, Default)]
struct Serve {
    /// Extra header lines, each ending in `\r\n`.
    headers: String,
    head_len: Option<usize>,
    /// Cap 206 responses at this many bytes.
    cap: Option<usize>,
    /// Close the connection after this many body bytes.
    cut: Option<usize>,
    /// Stop sending, without closing, after this many body bytes.
    stall: Option<usize>,
    /// Bytes per second.
    rate: Option<usize>,
    /// After `.0` bytes, switch to `.1` bytes per second.
    throttle_after: Option<(usize, usize)>,
    /// Delay before the headers.
    delay_ms: u64,
    ignore_range: bool,
    /// Serve these bytes instead of the server's body.
    body: Option<Arc<Vec<u8>>>,
    /// Delay between the headers and the first body byte.
    gap_ms: u64,
    /// Answer every GET with a 206 whose total is `*`, capped at this size.
    star_cap: Option<usize>,
    /// Hold the headers until this many requests have arrived.
    gate: Option<(Arc<AtomicUsize>, usize)>,
    /// Hold the body until this counter reaches the given value.
    hold: Option<(Arc<AtomicUsize>, usize)>,
}

fn serve() -> Reply {
    Reply::Serve(Serve::default())
}

fn paced(rate: usize) -> Serve {
    Serve {
        rate: Some(rate),
        ..Default::default()
    }
}

fn status(code: &str) -> Reply {
    Reply::Raw(format!(
        "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    ))
}

fn redirect(to: &str) -> Reply {
    Reply::Raw(format!(
        "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n"
    ))
}

type Handler = Arc<dyn Fn(&Req) -> Reply + Send + Sync>;

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Req>>>,
    peak: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn seen(&self) -> Vec<Req> {
        self.seen.lock().unwrap().clone()
    }

    fn bodies(&self) -> Vec<Req> {
        self.seen().into_iter().filter(|r| !r.is_probe()).collect()
    }
}

fn payload(len: usize) -> Arc<Vec<u8>> {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    Arc::new(out)
}

async fn read_req(sock: &mut TcpStream) -> Option<Req> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut parts = text.split_whitespace();
    let head = parts.next()? == "HEAD";
    let path = parts.next()?.to_string();
    let mut range = None;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(spec) = lower.strip_prefix("range: bytes=") {
            let (a, b) = spec.trim().split_once('-')?;
            range = Some((a.parse().ok()?, b.parse().ok()));
        }
    }
    Some(Req {
        head,
        path,
        range,
        raw: text,
    })
}

async fn hang(sock: &mut TcpStream) {
    let mut b = [0u8; 16];
    let _ = tokio::time::timeout(Duration::from_secs(60), sock.read(&mut b)).await;
}

struct Active(Arc<AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn server(
    body: Arc<Vec<u8>>,
    handler: impl Fn(&Req) -> Reply + Send + Sync + 'static,
) -> Server {
    server_counted(body, Arc::default(), handler).await
}

/// `active` counts body responses in flight, excluding the one being decided.
async fn server_counted(
    body: Arc<Vec<u8>>,
    active: Arc<AtomicUsize>,
    handler: impl Fn(&Req) -> Reply + Send + Sync + 'static,
) -> Server {
    let handler: Handler = Arc::new(handler);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let peak = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Mutex::new(()));
    let (seen2, peak2) = (seen.clone(), peak.clone());
    let task = tokio::spawn(async move {
        let mut conns = tokio::task::JoinSet::new();
        while let Ok((mut sock, _)) = listener.accept().await {
            let (handler, body, seen, peak, active, gate) = (
                handler.clone(),
                body.clone(),
                seen2.clone(),
                peak2.clone(),
                active.clone(),
                gate.clone(),
            );
            conns.spawn(async move {
                let _ = sock.set_nodelay(true);
                let Some(req) = read_req(&mut sock).await else {
                    return;
                };
                seen.lock().unwrap().push(req.clone());
                let (reply, guard) = {
                    let _g = gate.lock().unwrap();
                    let reply = handler(&req);
                    let guard = (matches!(reply, Reply::Serve(_)) && !req.is_probe()).then(|| {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        Active(active.clone())
                    });
                    (reply, guard)
                };
                let reply = match reply {
                    Reply::Late(ms, reply) => {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        *reply
                    }
                    Reply::After((count, want), reply) => {
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while count.load(Ordering::SeqCst) < want && Instant::now() < deadline {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        *reply
                    }
                    other => other,
                };
                match reply {
                    Reply::Drop | Reply::Late(..) | Reply::After(..) => {}
                    Reply::Hang => hang(&mut sock).await,
                    Reply::Raw(text) => {
                        let _ = sock.write_all(text.as_bytes()).await;
                    }
                    Reply::Serve(spec) => respond(&mut sock, &req, &body, spec, guard).await,
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    Server {
        base,
        seen,
        peak,
        task,
    }
}

async fn respond(sock: &mut TcpStream, req: &Req, body: &[u8], spec: Serve, guard: Option<Active>) {
    let other = spec.body.clone();
    let body: &[u8] = other.as_deref().map_or(body, Vec::as_slice);
    let total = body.len();
    let extra = &spec.headers;
    if spec.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(spec.delay_ms)).await;
    }
    if let Some((arrived, want)) = &spec.gate {
        arrived.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while arrived.load(Ordering::SeqCst) < *want && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    if req.head {
        let len = spec.head_len.unwrap_or(total);
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}Content-Length: {len}\r\n\r\n"
        );
        let _ = sock.write_all(head.as_bytes()).await;
        return;
    }
    let (start, end, head) = match req.range.filter(|_| !spec.ignore_range) {
        _ if spec.star_cap.is_some() => {
            let s = req.start();
            if s >= total {
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = sock.write_all(head.as_bytes()).await;
                return;
            }
            let e = (s + spec.star_cap.unwrap_or(1) - 1).min(total - 1);
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\n{extra}Content-Range: bytes {s}-{e}/*\r\nContent-Length: {}\r\n\r\n",
                e - s + 1
            );
            (s, e, head)
        }
        Some((s, e)) => {
            let mut e = e.unwrap_or(total - 1).min(total - 1);
            if let Some(cap) = spec.cap {
                e = e.min(s + cap - 1);
            }
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}Content-Range: bytes {s}-{e}/{total}\r\nContent-Length: {}\r\n\r\n",
                e - s + 1
            );
            (s, e, head)
        }
        None => (
            0,
            total - 1,
            format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}Content-Length: {total}\r\n\r\n"
            ),
        ),
    };
    if sock.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if let Some((count, want)) = &spec.hold {
        let deadline = Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < *want && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if spec.gap_ms > 0 {
        tokio::time::sleep(Duration::from_millis(spec.gap_ms)).await;
    }
    let mut data = &body[start..=end];
    if req.is_probe() {
        let _ = sock.write_all(data).await;
        return;
    }
    if let Some(cut) = spec.cut {
        data = &data[..cut.min(data.len())];
    }
    if let Some(stall) = spec.stall {
        let _ = sock.write_all(&data[..stall.min(data.len())]).await;
        hang(sock).await;
        return;
    }
    if spec.rate.is_none() && spec.throttle_after.is_none() {
        // Release the slot before the last bytes so a client that has read
        // everything is never counted against its next request.
        let (front, last) = data.split_at(data.len() - 1);
        let _ = sock.write_all(front).await;
        drop(guard);
        let _ = sock.write_all(last).await;
        return;
    }
    let mut guard = guard;
    let mut sent = 0;
    let mut rate = spec.rate.unwrap_or(64 * MIB);
    let (mut clock, mut base) = (Instant::now(), 0);
    while sent < data.len() {
        if let Some((after, slow)) = spec.throttle_after {
            if sent >= after && rate != slow {
                rate = slow;
                clock = Instant::now();
                base = sent;
            }
        }
        let n = (rate / 50).clamp(1024, 64 * KIB).min(data.len() - sent);
        if sent + n == data.len() {
            guard = None;
        }
        if sock.write_all(&data[sent..sent + n]).await.is_err() {
            return;
        }
        sent += n;
        let due = clock + Duration::from_secs_f64((sent - base) as f64 / rate as f64);
        tokio::time::sleep_until(due.into()).await;
    }
    drop(guard);
}

struct Fixture {
    dir: PathBuf,
    progress: TestProgress,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn handoff() -> Option<HandoffAuth> {
    Some(HandoffAuth {
        headers: vec![HandoffAuthHeader {
            name: "User-Agent".into(),
            value: "Mozilla/5.0 test".into(),
        }],
        ..Default::default()
    })
}

fn config() -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        multi_min_bytes: MIB as u64,
        multi_max_segments: 4,
        multi_connection_enabled: true,
        ..Default::default()
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("rusticdl-reg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            progress: TestProgress::new(),
        }
    }

    fn target(&self) -> PathBuf {
        self.dir.join("out.bin")
    }

    fn temp(&self) -> PathBuf {
        self.dir.join("out.bin.part")
    }

    fn job(&self, url: String) -> Job {
        Job::new(url, "out.bin".into(), self.target(), self.temp())
    }

    /// A paused multi-segment job whose first `done` segments are complete.
    fn resumed(&self, url: String, body: &[u8], segments: u32, done: usize) -> Job {
        let mut map = partition(body.len() as u64, segments);
        map.preallocated = true;
        let mut part = vec![0u8; body.len()];
        for seg in map.segments.iter_mut().take(done) {
            let (s, e) = (seg.start as usize, seg.end as usize);
            part[s..=e].copy_from_slice(&body[s..=e]);
            seg.written = seg.length();
            seg.state = SegmentState::Completed;
        }
        std::fs::write(self.temp(), part).unwrap();
        let mut job = self.job(url);
        job.total_bytes = body.len() as u64;
        job.validators.expected_size = Some(body.len() as u64);
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.downloaded_bytes = map.written_sum();
        job.segment_map = Some(map);
        job
    }

    fn ctx(
        &self,
        job: Job,
        auth: Option<HandoffAuth>,
        cfg: EngineRuntimeConfig,
    ) -> TransferContext {
        TransferContext::from_runtime(
            job,
            Arc::new(AtomicU8::new(0)),
            self.progress.callback(),
            auth,
            GlobalBandwidthLimiter::new(None),
            ConnectionBudget::new(32, 8),
            self.progress.identity.clone(),
            &cfg,
        )
    }

    fn assert_file(&self, body: &[u8]) {
        let got = std::fs::read(self.target()).expect("final file");
        assert_eq!(sha256_hex(&got), sha256_hex(body), "file content differs");
    }

    fn went_multi(&self) -> bool {
        self.progress
            .snapshots()
            .iter()
            .any(|j| j.transfer_mode == Some(TransferMode::Multi))
    }
}

async fn run(ctx: TransferContext, secs: u64) -> Result<DownloadOutcome, DownloadError> {
    tokio::time::timeout(Duration::from_secs(secs), run_transfer(ctx))
        .await
        .unwrap_or_else(|_| panic!("transfer did not finish within {secs}s"))
}

async fn complete(ctx: TransferContext, secs: u64) {
    let outcome = run(ctx, secs).await.expect("transfer failed");
    assert!(matches!(outcome, DownloadOutcome::Completed), "{outcome:?}");
}

fn once() -> impl Fn() -> bool + Send + Sync {
    let used = AtomicUsize::new(0);
    move || used.fetch_add(1, Ordering::SeqCst) == 0
}

fn one_time() -> impl Fn(&Req) -> Reply + Send + Sync {
    let first = once();
    move |_| {
        if first() {
            serve()
        } else {
            status("403 Forbidden")
        }
    }
}

// ---- Probes and one-time links ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_time_signed_url_is_not_probed() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), one_time()).await;
    let fx = Fixture::new();
    let job = fx.job(srv.url("/file.bin?X-Amz-Signature=deadbeef&X-Amz-Expires=60"));
    complete(fx.ctx(job, None, config()), 20).await;
    fx.assert_file(&body);
    let seen = srv.seen();
    assert!(!seen[0].is_probe(), "first request was a probe: {seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_time_browser_capture_is_not_probed() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), one_time()).await;
    let fx = Fixture::new();
    complete(
        fx.ctx(fx.job(srv.url("/file.bin")), handoff(), config()),
        20,
    )
    .await;
    fx.assert_file(&body);
    assert!(srv.seen().iter().all(|r| !r.is_probe()), "{:?}", srv.seen());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_time_redirect_hop_is_not_probed() {
    let body = payload(4 * MIB);
    let (go, target) = (once(), one_time());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" if go() => redirect("/cdn/file.bin"),
        "/go" => status("403 Forbidden"),
        _ => target(r),
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/go")), None, config()), 20).await;
    fx.assert_file(&body);
    assert_eq!(srv.seen().iter().filter(|r| r.path == "/go").count(), 1);
    let hops: Vec<Req> = srv.seen().into_iter().filter(|r| r.path != "/go").collect();
    assert!(hops.iter().all(|r| !r.is_probe()), "{hops:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_probe_does_not_follow_redirect() {
    let body = payload(4 * MIB);
    let (go, target) = (once(), one_time());
    let srv = server(body.clone(), move |r| match (r.path.as_str(), r.head) {
        ("/go", true) => status("405 Method Not Allowed"),
        ("/go", false) if go() => redirect("/cdn/file.bin"),
        ("/go", false) => status("403 Forbidden"),
        _ => target(r),
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/go")), None, config()), 20).await;
    fx.assert_file(&body);
    // HEAD, one GET to `/go`, the downloading GET and one sibling.
    assert_eq!(srv.seen().len(), 4, "{:?}", srv.seen());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_capture_downloads_in_parallel() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), |_| Reply::Serve(paced(8 * MIB))).await;
    let fx = Fixture::new();
    let mut job = fx.job(srv.url("/file.bin"));
    // The extension reports the size it saw.
    job.total_bytes = body.len() as u64;
    complete(fx.ctx(job, handoff(), config()), 20).await;
    fx.assert_file(&body);
    assert!(fx.went_multi(), "capture stayed on one connection");
    let seen = srv.seen();
    assert!(seen[0].range.is_none() && !seen[0].head, "{seen:?}");
    assert_eq!(
        seen.iter().filter(|r| r.start() == 0).count(),
        1,
        "the first response must be reused: {seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirected_download_goes_parallel_and_keeps_disposition_name() {
    let body = payload(4 * MIB);
    let second = Arc::new(body.iter().map(|b| !b).collect::<Vec<u8>>());
    let served = second.clone();
    let gate = Arc::new(AtomicUsize::new(0));
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" => redirect("/cdn/blob"),
        "/go2" => redirect("/cdn/blob2"),
        path => Reply::Serve(Serve {
            headers: "Content-Disposition: attachment; filename=\"named.iso\"\r\n".into(),
            body: (path == "/cdn/blob2").then(|| served.clone()),
            gate: r.range.is_none().then(|| (gate.clone(), 2)),
            ..paced(32 * MIB)
        }),
    })
    .await;
    // Two downloads in one folder are offered the same name at once.
    let (fx, other) = (Fixture::new(), Fixture::new());
    let job = |path: &str, name: &str| {
        Job::new(
            srv.url(path),
            name.into(),
            fx.dir.join(name),
            fx.dir.join(format!("{name}.part")),
        )
    };
    let ctx = |f: &Fixture, job: Job| {
        let mut ctx = f.ctx(job, None, config());
        ctx.committer = Arc::new(review::SlowCommit(ctx.committer.clone()));
        ctx
    };
    tokio::join!(
        complete(ctx(&fx, job("/go", "go")), 20),
        complete(ctx(&other, job("/go2", "go2")), 20),
    );
    assert!(fx.went_multi() && other.went_multi());
    let last = |f: &Fixture| f.progress.snapshots().last().unwrap().target_path.clone();
    let (a, b) = (last(&fx), last(&other));
    assert_ne!(a, b);
    assert!(a == fx.dir.join("named.iso") || b == fx.dir.join("named.iso"));
    assert_eq!(sha256_hex(&std::fs::read(a).unwrap()), sha256_hex(&body));
    assert_eq!(sha256_hex(&std::fs::read(b).unwrap()), sha256_hex(&second));
    assert_eq!(std::fs::read_dir(&fx.dir).unwrap().count(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_probes_still_allow_parallel_download() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), |r| {
        if r.is_probe() {
            status("405 Method Not Allowed")
        } else {
            serve()
        }
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, config()), 15).await;
    fx.assert_file(&body);
    assert!(fx.went_multi(), "stayed on one connection");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capture_without_range_support_keeps_first_response() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), |_| {
        Reply::Serve(Serve {
            ignore_range: true,
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    complete(
        fx.ctx(fx.job(srv.url("/file.bin")), handoff(), config()),
        20,
    )
    .await;
    fx.assert_file(&body);
    assert!(!fx.went_multi());
    assert_eq!(srv.seen().iter().filter(|r| r.range.is_none()).count(), 1);
}

// ---- Lying HEAD ----

async fn lying_head(real: usize, claimed: usize, min: usize) {
    let body = payload(real);
    let srv = server(body.clone(), move |_| {
        Reply::Serve(Serve {
            head_len: Some(claimed),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    let cfg = EngineRuntimeConfig {
        multi_min_bytes: min as u64,
        ..config()
    };
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, cfg), 20).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_range_total_beats_oversized_head() {
    lying_head(4 * MIB, 6 * MIB, MIB).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_range_total_beats_undersized_head() {
    lying_head(4 * MIB, 3 * MIB, MIB).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_range_total_settles_small_lying_head() {
    lying_head(256 * KIB, 300 * KIB, 5 * MIB).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_range_total_beats_head_denying_ranges() {
    let body = payload(3 * MIB);
    let srv = server(body.clone(), |r| {
        if r.head {
            return Reply::Raw(format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: none\r\nContent-Length: {}\r\n\r\n",
                2 * MIB
            ));
        }
        serve()
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, config()), 15).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_slice_length_is_not_taken_as_file_size() {
    let body = payload(256 * KIB);
    let srv = server(body.clone(), |r| {
        if r.head {
            return status("405 Method Not Allowed");
        }
        if r.is_probe() {
            return Reply::Raw(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes 0-0/*\r\nContent-Length: 1\r\n\r\nx"
                    .into(),
            );
        }
        serve()
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, config()), 15).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_interrupts_a_hanging_probe() {
    let srv = server(payload(MIB), |_| Reply::Hang).await;
    let fx = Fixture::new();
    let ctx = fx.ctx(fx.job(srv.url("/file.bin")), None, config());
    let control = ctx.control.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        control.store(CONTROL_PAUSED, Ordering::Relaxed);
    });
    let outcome = run(ctx, 5).await.expect("pause");
    assert!(matches!(outcome, DownloadOutcome::Paused));
}

// ---- Redirects in multi-segment transfers ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_resume_follows_redirect() {
    let body = payload(4 * MIB);
    // Probes learn nothing, so only the segment requests can find the target.
    let srv = server(body.clone(), |r| match r.path.as_str() {
        "/go" if r.is_probe() => status("405 Method Not Allowed"),
        "/go" => redirect("/cdn/file.bin"),
        _ => serve(),
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/go"), &body, 4, 1);
    complete(fx.ctx(job, None, config()), 15).await;
    fx.assert_file(&body);
    let asked = srv.bodies().iter().filter(|r| r.path == "/go").count();
    assert_eq!(asked, 1, "{:?}", srv.seen());
}

async fn expiring(auth: Option<HandoffAuth>, multi: bool) {
    let body = payload(4 * MIB);
    let generation = Arc::new(AtomicUsize::new(0));
    let srv = server(body.clone(), move |r| {
        if r.path == "/go" {
            let id = generation.fetch_add(1, Ordering::SeqCst) + 1;
            return redirect(&format!("/cdn/{id}"));
        }
        let id: usize = r.path.trim_start_matches("/cdn/").parse().unwrap();
        if id != generation.load(Ordering::SeqCst) {
            return status("403 Forbidden");
        }
        if !r.is_probe() && r.start() == 0 {
            // Expire this link and cut the body so the client must come back.
            generation.fetch_add(1, Ordering::SeqCst);
            return Reply::Serve(Serve {
                cut: Some(512 * KIB),
                ..paced(8 * MIB)
            });
        }
        Reply::Serve(paced(8 * MIB))
    })
    .await;
    let fx = Fixture::new();
    let cfg = EngineRuntimeConfig {
        multi_connection_enabled: multi,
        ..config()
    };
    complete(fx.ctx(fx.job(srv.url("/go")), auth, cfg), 20).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_refreshes_expired_redirect_target() {
    expiring(None, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_refreshes_expired_redirect_target() {
    expiring(None, false).await;
}

// ---- Connection caps ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forbidden_excess_connections_retire() {
    let body = payload(6 * MIB);
    let active = Arc::new(AtomicUsize::new(0));
    let seen = active.clone();
    let srv = server_counted(body.clone(), active, move |r| {
        if !r.is_probe() && seen.load(Ordering::SeqCst) >= 2 {
            return status("403 Forbidden");
        }
        Reply::Serve(paced(8 * MIB))
    })
    .await;
    let fx = Fixture::new();
    // Resumed with bytes on disk, so falling back to one stream is not allowed.
    let job = fx.resumed(srv.url("/file.bin"), &body, 8, 1);
    let cfg = EngineRuntimeConfig {
        multi_max_segments: 8,
        ..config()
    };
    complete(fx.ctx(job, None, cfg), 25).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_excess_connections_retire() {
    let body = payload(6 * MIB);
    let active = Arc::new(AtomicUsize::new(0));
    let seen = active.clone();
    let drops = Arc::new(AtomicUsize::new(0));
    let counted = drops.clone();
    let srv = server_counted(body.clone(), active, move |r| {
        if !r.is_probe() && seen.load(Ordering::SeqCst) >= 1 {
            counted.fetch_add(1, Ordering::SeqCst);
            return Reply::Drop;
        }
        Reply::Serve(paced(3 * MIB / 2))
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/file.bin"), &body, 6, 1);
    let cfg = EngineRuntimeConfig {
        multi_max_segments: 6,
        ..config()
    };
    complete(fx.ctx(job, None, cfg), 25).await;
    fx.assert_file(&body);
    let drops = drops.load(Ordering::SeqCst);
    assert!(
        drops <= 10,
        "excess workers kept hammering the host: {drops} drops"
    );
}

// ---- Integrity ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segments_with_different_etags_are_not_mixed() {
    mixed_etags("").await;
    mixed_etags("W/").await;
}

async fn mixed_etags(prefix: &'static str) {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), move |r| {
        let tag = if r.start() >= 3 * MIB { "v2" } else { "v1" };
        Reply::Serve(Serve {
            headers: format!("ETag: {prefix}\"{tag}\"\r\n"),
            delay_ms: if tag == "v2" { 200 } else { 0 },
            ..paced(4 * MIB)
        })
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/file.bin"), &body, 4, 1);
    let err = run(fx.ctx(job, None, config()), 15)
        .await
        .expect_err("mixed versions must fail");
    assert_eq!(err.category, FailureCategory::Resume);
    assert!(!fx.target().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_refetches_bytes_missing_from_part_file() {
    let body = payload(4 * MIB);
    let srv = server(body.clone(), |_| serve()).await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/file.bin"), &body, 4, 2);
    std::fs::remove_file(fx.temp()).unwrap();
    complete(fx.ctx(job, None, config()), 15).await;
    fx.assert_file(&body);
}

// ---- Connection budget ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finished_transfer_does_not_wait_for_busy_budget() {
    let body = payload(8 * MIB);
    let srv = server(body.clone(), |_| {
        Reply::Serve(Serve {
            delay_ms: 300,
            ..paced(8 * MIB)
        })
    })
    .await;
    let fx = Fixture::new();
    let url = srv.url("/file.bin");
    // One large segment left, so the other workers queue as helpers.
    let job = fx.resumed(url.clone(), &body, 2, 1);
    let mut ctx = fx.ctx(job, None, config());
    let budget = ConnectionBudget::new(32, 1);
    ctx.conn_budget = budget.clone();
    let transfer = tokio::spawn(run(ctx, 8));
    while srv.bodies().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Another download queues for this host first and keeps what it gets.
    let host = host_key_for_budget(&url);
    let other = tokio::spawn(async move { budget.acquire(&host).await });
    let outcome = transfer
        .await
        .expect("transfer hung on the connection budget");
    assert!(
        matches!(outcome, Ok(DownloadOutcome::Completed)),
        "{outcome:?}"
    );
    other.abort();
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_respects_configured_connection_count() {
    let body = payload(8 * MIB);
    let srv = server(body.clone(), |_| Reply::Serve(paced(16 * MIB))).await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/file.bin"), &body, 8, 1);
    let cfg = EngineRuntimeConfig {
        multi_max_segments: 2,
        ..config()
    };
    complete(fx.ctx(job, None, cfg), 15).await;
    fx.assert_file(&body);
    let peak = srv.peak.load(Ordering::SeqCst);
    assert!(peak <= 2, "{peak} connections with a limit of 2");
}

// ---- Unhealthy connections ----

async fn faulty_first(spec: Option<Serve>, secs: u64) {
    let body = payload(4 * MIB);
    let first = once();
    let srv = server(body.clone(), move |r| {
        if !r.is_probe() && r.start() == MIB && first() {
            return spec.clone().map_or(Reply::Hang, Reply::Serve);
        }
        Reply::Serve(paced(4 * MIB))
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, config()), secs).await;
    fx.assert_file(&body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_segment_body_is_replaced() {
    let spec = Serve {
        stall: Some(128 * KIB),
        ..Default::default()
    };
    faulty_first(Some(spec), 15).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_segment_headers_are_replaced() {
    faulty_first(None, 15).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crawling_segment_is_rescued() {
    // 1 MiB at 40 KiB/s would take 25 s alone.
    faulty_first(Some(paced(40 * KIB)), 12).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_request_throttling_switches_to_chunks() {
    let body = payload(6 * MIB);
    let srv = server(body.clone(), |_| {
        Reply::Serve(Serve {
            throttle_after: Some((512 * KIB, 32 * KIB)),
            ..paced(16 * MIB)
        })
    })
    .await;
    let fx = Fixture::new();
    let cfg = EngineRuntimeConfig {
        multi_max_segments: 2,
        ..config()
    };
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, cfg), 15).await;
    fx.assert_file(&body);
}

// ---- Single stream ----

fn single() -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        multi_connection_enabled: false,
        ..config()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capped_206_slices_continue_without_backoff() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |r| {
        Reply::Serve(Serve {
            cap: Some(64 * KIB),
            cut: r.range.is_none().then_some(64 * KIB),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, single()), 20).await;
    fx.assert_file(&body);
    let reconnects = fx
        .progress
        .events()
        .iter()
        .filter_map(|e| match e {
            TransferEvent::Tick(t) => t.reconnect_count,
            _ => None,
        })
        .max()
        .unwrap_or(0);
    assert_eq!(reconnects, 1, "only the cut first body is a reconnect");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_steady_stream_reports_progress() {
    let body = payload(96 * KIB);
    let srv = server(body.clone(), |_| Reply::Serve(paced(64 * KIB))).await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, single()), 15).await;
    fx.assert_file(&body);
    let live = fx.progress.events().iter().any(|e| {
        matches!(e, TransferEvent::Tick(t)
            if t.state_hint == Some(ProgressHint::Downloading)
                && t.speed.unwrap_or(0) > 0
                && t.downloaded_bytes.unwrap_or(0) < body.len() as u64)
    });
    assert!(live, "no live progress from a steady 64 KiB/s stream");
}
