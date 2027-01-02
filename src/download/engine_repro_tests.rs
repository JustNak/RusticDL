//! Regression tests that drive the whole engine: `spawn_engine` with the real
//! `FileJobStore`, against local HTTP servers. Each asserts the exact requests
//! the server saw, the exact error, or the SHA-256 of the file on disk.

// Shared by every group of cases below; not each group uses every helper.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;

use super::engine::EngineRuntimeConfig;
use super::engine::{spawn_engine, EngineCommand, EngineEvent, EngineHandle, FileJobStore};
use super::filesystem::FilenameConflictPolicy;
use super::handoff::{HandoffAuth, HandoffAuthHeader};
use super::job::{Job, JobState};
use super::segment::{Segment, SegmentMap, SegmentState};
use super::verify::sha256_hex;
use crate::persistence::AppPaths;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;
const ETAG: &str = "ETag: \"v1\"\r\n";

// ---- Server ----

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

    /// `GET /path 100-199`, `GET /path 100-`, `GET /path` or `HEAD /path`.
    fn line(&self) -> String {
        let method = if self.head { "HEAD" } else { "GET" };
        match self.range {
            Some((s, Some(e))) => format!("{method} {} {s}-{e}", self.path),
            Some((s, None)) => format!("{method} {} {s}-", self.path),
            None => format!("{method} {}", self.path),
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Reply {
    Body(Body),
    Raw(Vec<u8>),
    Late(u64, Box<Reply>),
    Hang,
    Drop,
}

#[derive(Clone, Default)]
struct Body {
    /// Extra header lines, each ending in `\r\n`.
    headers: String,
    /// Content-Length claimed by HEAD.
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
    slow_after: Option<(usize, usize)>,
    /// After `.0` bytes, wait `.1` milliseconds.
    hiccup: Option<(usize, u64)>,
    /// Wait this many milliseconds before the headers.
    delay_ms: u64,
    /// Hold the headers until the counter reaches the given value.
    gate: Option<(Arc<AtomicUsize>, usize)>,
    /// Hold the body until the counter reaches the given value.
    hold: Option<(Arc<AtomicUsize>, usize)>,
    /// Trickle slowly until the counter reaches the given value.
    trickle: Option<(Arc<AtomicUsize>, usize)>,
    /// Stop trickling, without closing, once this counter is set.
    hush: Option<Arc<AtomicUsize>>,
    /// Deliver the start of the body as scripted.
    script: Option<Box<Script>>,
    /// Answer with a 206 whose total is `*`.
    star: bool,
    /// Frame the body as chunked.
    chunked: bool,
    /// Answer a plain GET with a 206 of the whole file.
    always_partial: bool,
    body: Option<Arc<Vec<u8>>>,
}

#[derive(Clone)]
struct Script {
    /// Bytes to send, each followed by a pause in milliseconds.
    steps: Vec<(usize, u64)>,
    /// The rest follows once this is set.
    release: Arc<AtomicUsize>,
    /// Set once the rest has been sent.
    sent: Arc<AtomicUsize>,
}

fn ok() -> Reply {
    Reply::Body(Body::default())
}

fn tagged() -> Body {
    Body {
        headers: ETAG.into(),
        ..Default::default()
    }
}

fn paced(rate: usize) -> Body {
    Body {
        rate: Some(rate),
        ..tagged()
    }
}

fn status(code: &str) -> Reply {
    Reply::Raw(
        format!("HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").into_bytes(),
    )
}

fn redirect(to: &str) -> Reply {
    Reply::Raw(
        format!(
            "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes(),
    )
}

fn counter() -> impl Fn() -> usize + Send + Sync {
    let n = AtomicUsize::new(0);
    move || n.fetch_add(1, Ordering::SeqCst)
}

fn payload(len: usize) -> Arc<Vec<u8>> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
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

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Req>>>,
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

    fn log(&self) -> Vec<String> {
        self.seen().iter().map(Req::line).collect()
    }

    /// The log with requests from index `ordered` on sorted, for requests
    /// that several workers send at once.
    fn log_sorted_from(&self, ordered: usize) -> Vec<String> {
        let mut log = self.log();
        let at = ordered.min(log.len());
        log[at..].sort();
        log
    }

    async fn wait_for(&self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.seen.lock().unwrap().len() < count {
            assert!(Instant::now() < deadline, "only saw {:?}", self.log());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

async fn server(
    body: Arc<Vec<u8>>,
    handler: impl Fn(&Req) -> Reply + Send + Sync + 'static,
) -> Server {
    let handler = Arc::new(handler);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let task = tokio::spawn(async move {
        let mut conns = tokio::task::JoinSet::new();
        while let Ok((mut sock, _)) = listener.accept().await {
            let (handler, body, log) = (handler.clone(), body.clone(), log.clone());
            conns.spawn(async move {
                let _ = sock.set_nodelay(true);
                let Some(req) = read_req(&mut sock).await else {
                    return;
                };
                // Decide under the lock so the log order is the decision order.
                let reply = {
                    let mut log = log.lock().unwrap();
                    log.push(req.clone());
                    handler(&req)
                };
                let reply = match reply {
                    Reply::Late(ms, inner) => {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        *inner
                    }
                    other => other,
                };
                match reply {
                    Reply::Late(..) => {}
                    Reply::Drop => {}
                    Reply::Hang => hang(&mut sock).await,
                    Reply::Raw(bytes) => {
                        let _ = sock.write_all(&bytes).await;
                    }
                    Reply::Body(spec) => respond(&mut sock, &req, &body, spec).await,
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    Server { base, seen, task }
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
    let raw = String::from_utf8_lossy(&buf).to_string();
    let mut parts = raw.split_whitespace();
    let head = parts.next()? == "HEAD";
    let path = parts.next()?.to_string();
    let mut req = Req {
        head,
        path,
        range: None,
        raw,
    };
    if let Some(value) = req.header("range") {
        let (a, b) = value.strip_prefix("bytes=")?.split_once('-')?;
        req.range = Some((a.parse().ok()?, b.parse().ok()));
    }
    Some(req)
}

async fn hang(sock: &mut TcpStream) {
    let mut b = [0u8; 16];
    let _ = tokio::time::timeout(Duration::from_secs(60), sock.read(&mut b)).await;
}

async fn wait_count(gate: &Option<(Arc<AtomicUsize>, usize)>) {
    if let Some((count, want)) = gate {
        let deadline = Instant::now() + Duration::from_secs(8);
        while count.load(Ordering::SeqCst) < *want && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

async fn respond(sock: &mut TcpStream, req: &Req, body: &[u8], spec: Body) {
    let other = spec.body.clone();
    let body: &[u8] = other.as_deref().map_or(body, Vec::as_slice);
    let total = body.len();
    let extra = &spec.headers;
    if spec.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(spec.delay_ms)).await;
    }
    wait_count(&spec.gate).await;
    if req.head {
        let len = spec.head_len.unwrap_or(total);
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}Content-Length: {len}\r\n\r\n"
        );
        let _ = sock.write_all(head.as_bytes()).await;
        return;
    }
    let range = if spec.star || spec.always_partial {
        Some(req.range.unwrap_or((0, None)))
    } else {
        req.range
    };
    let (start, end, mut head) = match range {
        Some((s, e)) => {
            if s >= total {
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = sock.write_all(head.as_bytes()).await;
                return;
            }
            let mut e = e.unwrap_or(total - 1).min(total - 1);
            if let Some(cap) = spec.cap {
                e = e.min(s + cap - 1);
            }
            let of = if spec.star {
                "*".to_string()
            } else {
                total.to_string()
            };
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}Content-Range: bytes {s}-{e}/{of}\r\n"
            );
            (s, e, head)
        }
        None => (
            0,
            total - 1,
            format!("HTTP/1.1 200 OK\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}"),
        ),
    };
    let mut data = &body[start..=end];
    if spec.chunked {
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
    } else {
        head.push_str(&format!("Content-Length: {}\r\n\r\n", data.len()));
    }
    if sock.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if req.is_probe() {
        let _ = sock.write_all(data).await;
        return;
    }
    wait_count(&spec.hold).await;
    if spec.chunked {
        let mut framed = format!("{:x}\r\n", data.len()).into_bytes();
        framed.extend_from_slice(data);
        framed.extend_from_slice(b"\r\n0\r\n\r\n");
        let _ = sock.write_all(&framed).await;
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
    if let Some((count, want)) = &spec.trickle {
        let deadline = Instant::now() + Duration::from_secs(15);
        // Lasts the whole wait, so a slow machine never runs out.
        let n = (data.len() / 800).clamp(1, KIB);
        while count.load(Ordering::SeqCst) < *want && Instant::now() < deadline {
            let hushed = spec
                .hush
                .as_ref()
                .is_some_and(|h| h.load(Ordering::SeqCst) > 0);
            if data.len() > n && !hushed {
                if sock.write_all(&data[..n]).await.is_err() {
                    return;
                }
                data = &data[n..];
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    if let Some(script) = &spec.script {
        for &(n, ms) in &script.steps {
            if sock.write_all(&data[..n]).await.is_err() {
                return;
            }
            data = &data[n..];
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        wait_count(&Some((script.release.clone(), 1))).await;
        // Leave the engine time to act on the answer that opened this.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = sock.write_all(data).await;
        script.sent.store(1, Ordering::SeqCst);
        return;
    }
    if let Some((after, ms)) = spec.hiccup {
        let _ = sock.write_all(&data[..after]).await;
        tokio::time::sleep(Duration::from_millis(ms)).await;
        data = &data[after..];
    }
    if spec.rate.is_none() && spec.slow_after.is_none() {
        let _ = sock.write_all(data).await;
        return;
    }
    let mut sent = 0;
    let mut rate = spec.rate.unwrap_or(64 * MIB);
    let (mut clock, mut base) = (Instant::now(), 0);
    while sent < data.len() {
        let mut limit = data.len();
        if let Some((after, slow)) = spec.slow_after {
            if sent >= after && rate != slow {
                rate = slow;
                clock = Instant::now();
                base = sent;
            } else if sent < after {
                limit = after;
            }
        }
        let n = (rate / 50).clamp(1024, 64 * KIB).min(limit - sent);
        if sock.write_all(&data[sent..sent + n]).await.is_err() {
            return;
        }
        sent += n;
        let due = clock + Duration::from_secs_f64((sent - base) as f64 / rate as f64);
        tokio::time::sleep_until(due.into()).await;
    }
}

// ---- Engine ----

fn config(workers: u32) -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        auto_retry: 0,
        multi_min_bytes: MIB as u64,
        multi_max_segments: workers,
        multi_connection_enabled: true,
        ..Default::default()
    }
}

fn single() -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        multi_connection_enabled: false,
        ..config(1)
    }
}

fn capture() -> Option<HandoffAuth> {
    Some(HandoffAuth {
        headers: vec![HandoffAuthHeader {
            name: "User-Agent".into(),
            value: "Mozilla/5.0 test".into(),
        }],
        ..Default::default()
    })
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("rusticdl-repro-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn job(&self, url: String) -> Job {
        Job::new(
            url,
            "out.bin".into(),
            self.0.join("out.bin"),
            self.0.join("out.bin.part"),
        )
    }

    /// A queued single-stream job with the first `done` bytes on disk.
    fn partial(&self, url: String, body: &[u8], done: usize) -> Job {
        let mut job = self.job(url);
        std::fs::write(&job.temp_path, &body[..done]).unwrap();
        job.downloaded_bytes = done as u64;
        job.total_bytes = body.len() as u64;
        job.validators.expected_size = Some(body.len() as u64);
        job.resume_supported = true;
        job
    }

    /// A queued multi-segment job over explicit segment lengths, with
    /// `done[i]` bytes of segment `i` on disk.
    fn mapped(&self, url: String, body: &[u8], lens: &[usize], done: &[usize]) -> Job {
        let mut part = vec![0u8; body.len()];
        let mut segments = Vec::new();
        let mut start = 0;
        for (i, &len) in lens.iter().enumerate() {
            let written = done.get(i).copied().unwrap_or(0);
            part[start..start + written].copy_from_slice(&body[start..start + written]);
            segments.push(Segment {
                index: i as u32,
                start: start as u64,
                end: (start + len - 1) as u64,
                written: written as u64,
                state: if written == len {
                    SegmentState::Completed
                } else {
                    SegmentState::Pending
                },
            });
            start += len;
        }
        assert_eq!(start, body.len());
        let mut job = self.job(url);
        std::fs::write(&job.temp_path, part).unwrap();
        let map = SegmentMap {
            total_bytes: body.len() as u64,
            segment_count: segments.len() as u32,
            segments,
            preallocated: true,
        };
        job.total_bytes = body.len() as u64;
        job.validators.expected_size = Some(body.len() as u64);
        job.transfer_format_version = 1;
        job.resume_supported = true;
        job.downloaded_bytes = map.written_sum();
        job.segment_map = Some(map);
        job
    }

    fn engine(&self, jobs: Vec<Job>, cfg: EngineRuntimeConfig) -> Engine {
        let paths = AppPaths {
            settings: self.0.join("settings.json"),
            state: self.0.join("state.json"),
            pending_whats_new: self.0.join("pending.json"),
            root: self.0.clone(),
        };
        let (handle, events) = spawn_engine(jobs, cfg, Arc::new(FileJobStore { paths }));
        Engine {
            handle,
            events,
            dir: self.0.clone(),
        }
    }
}

struct Engine {
    handle: EngineHandle,
    events: UnboundedReceiver<EngineEvent>,
    dir: PathBuf,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.handle.send(EngineCommand::PauseAll);
        self.handle.send(EngineCommand::Shutdown);
    }
}

impl Engine {
    fn add(&self, url: String, name: &str, auth: Option<HandoffAuth>) {
        self.handle.send(EngineCommand::Add {
            url,
            filename: Some(name.into()),
            directory: self.dir.clone(),
            handoff_auth: auth,
            conflict: FilenameConflictPolicy::Uniquify,
            total_bytes: None,
            reply: None,
        });
    }

    fn send(&self, cmd: EngineCommand) {
        self.handle.send(cmd);
    }

    async fn until(&mut self, secs: u64, pred: impl Fn(&Job) -> bool) -> Job {
        let mut last = None;
        let found = tokio::time::timeout(Duration::from_secs(secs), async {
            while let Some(event) = self.events.recv().await {
                if let EngineEvent::JobsChanged(jobs) = event {
                    if let Some(job) = jobs.iter().find(|j| pred(j)) {
                        return Some(job.clone());
                    }
                    last = jobs.first().cloned();
                }
            }
            None
        })
        .await;
        match found {
            Ok(Some(job)) => job,
            _ => panic!("no matching job within {secs}s; last seen {last:?}"),
        }
    }

    /// Forget events already delivered, so the next wait sees a new attempt.
    fn forget(&mut self) {
        while self.events.try_recv().is_ok() {}
    }

    async fn finished(&mut self, secs: u64) -> Job {
        self.until(secs, |j| j.state.is_terminal()).await
    }

    /// Wait for the job to complete and compare the file's SHA-256.
    async fn completed(&mut self, secs: u64, body: &[u8]) -> Job {
        let job = self.finished(secs).await;
        assert_eq!(
            (job.state, job.error.as_deref()),
            (JobState::Completed, None)
        );
        assert_sha(&job.target_path, body);
        job
    }
}

fn assert_sha(path: &std::path::Path, want: &[u8]) {
    let got = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(sha256_hex(&got), sha256_hex(want), "{}", path.display());
}

async fn download(
    url: String,
    auth: Option<HandoffAuth>,
    cfg: EngineRuntimeConfig,
    body: &[u8],
) -> Job {
    let dir = Dir::new();
    let mut engine = dir.engine(Vec::new(), cfg);
    engine.add(url, "out.bin", auth);
    engine.completed(20, body).await
}

async fn resume(dir: &Dir, job: Job, cfg: EngineRuntimeConfig, body: &[u8]) -> Job {
    let mut engine = dir.engine(vec![job], cfg);
    engine.completed(20, body).await
}

fn raw(head: &str, body: &[u8]) -> Reply {
    let mut out = head.as_bytes().to_vec();
    out.extend_from_slice(body);
    Reply::Raw(out)
}

/// `GET /path start-end` for each of `count` equal segments of `len` bytes.
fn segments(path: &str, len: usize, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| format!("GET {path} {}-{}", i * len, (i + 1) * len - 1))
        .collect()
}

fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

fn lines(head: &[&str], tail: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = head.iter().map(|s| s.to_string()).collect();
    out.extend(tail);
    out
}

mod get_first;
mod refresh;
mod supervise;
