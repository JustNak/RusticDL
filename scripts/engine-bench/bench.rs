// End-to-end download benchmark for the RusticDL engine.
//
// Each run starts a local HTTP/1.1 server that emulates one network condition
// and downloads through `spawn_engine` + `EngineCommand::Add` with the real
// `FileJobStore`. Every completed file is checked with SHA-256 outside the
// timed region. Built by `run.sh`; see that script for usage.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use engine::download::{
    spawn_engine, EngineCommand, EngineEvent, EngineRuntimeConfig, FileJobStore,
    FilenameConflictPolicy, HandoffAuth, HandoffAuthHeader, Job, JobState,
};

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fault {
    None,
    /// The first body response for segment 1 stops sending after 256 KiB.
    BodyStall,
    /// The first body request for segment 1 never gets response headers.
    HeaderStall,
    /// The first body response for segment 1 trickles at 48 KiB/s.
    SlowConnection,
    /// Each response is fast for its first `burst` bytes, then throttled.
    BurstThenThrottle,
    /// 206 responses are capped at 256 KiB.
    ShortRanges,
    /// `/go` redirects to a signed URL that expires after 1.5 s; bodies are
    /// cut after 1.5 MiB so the download has to reconnect past expiry.
    ExpiringRedirect,
    /// `/go` refuses probes and redirects; the job is paused and resumed.
    ResumeBehindRedirect,
    /// Only two concurrent bodies; extra ones get 403.
    Cap403,
    /// Only two concurrent bodies; extra connections are dropped.
    CapDrop,
    /// The URL works exactly once.
    OneTime,
    /// `/go` redirects to a URL that works exactly once.
    OneTimeRedirect,
    /// HEAD reports a wrong length.
    LyingHead,
    /// HEAD never answers; the job is paused after 300 ms.
    PauseDuringHead,
    /// Every connection slows 10x for good after 300 ms.
    LinkSlowdown,
}

#[derive(Clone, Debug)]
struct Scenario {
    name: &'static str,
    size: usize,
    /// Per-connection cap in bytes/s (0 = unlimited).
    rate: usize,
    /// Shared link cap in bytes/s (0 = unlimited).
    link: usize,
    rtt_ms: u64,
    handoff: bool,
    path: &'static str,
    segments: u32,
    multi: bool,
    jobs: usize,
    concurrency: u32,
    fault: Fault,
    timeout_s: u64,
    runs: usize,
}

fn base(name: &'static str) -> Scenario {
    Scenario {
        name,
        size: 32 * MIB,
        rate: 4 * MIB,
        link: 0,
        rtt_ms: 20,
        handoff: false,
        path: "/file.bin",
        segments: 8,
        multi: true,
        jobs: 1,
        concurrency: 3,
        fault: Fault::None,
        timeout_s: 60,
        runs: 5,
    }
}

fn scenarios() -> Vec<Scenario> {
    let signed = "/file.bin?X-Amz-Signature=abcdef0123456789&X-Amz-Expires=300";
    vec![
        Scenario {
            handoff: true,
            ..base("handoff-capped")
        },
        Scenario {
            handoff: true,
            segments: 16,
            size: 64 * MIB,
            ..base("handoff-capped-16")
        },
        Scenario {
            handoff: true,
            rtt_ms: 150,
            runs: 3,
            ..base("handoff-capped-rtt150")
        },
        Scenario {
            handoff: true,
            path: "/go",
            ..base("handoff-redirect-capped")
        },
        Scenario {
            path: signed,
            ..base("signed-capped")
        },
        Scenario {
            handoff: true,
            rate: 0,
            link: 32 * MIB,
            ..base("handoff-shared-link")
        },
        Scenario {
            ..base("desktop-capped")
        },
        Scenario {
            rate: 0,
            rtt_ms: 0,
            size: 256 * MIB,
            ..base("desktop-unthrottled")
        },
        Scenario {
            rate: 0,
            rtt_ms: 0,
            size: 256 * MIB,
            multi: false,
            ..base("single-unthrottled")
        },
        Scenario {
            fault: Fault::BodyStall,
            size: 16 * MIB,
            rate: 8 * MIB,
            timeout_s: 45,
            runs: 3,
            ..base("body-stall")
        },
        Scenario {
            fault: Fault::HeaderStall,
            size: 16 * MIB,
            rate: 8 * MIB,
            timeout_s: 45,
            runs: 3,
            ..base("header-stall")
        },
        Scenario {
            fault: Fault::SlowConnection,
            size: 16 * MIB,
            rate: 8 * MIB,
            runs: 3,
            ..base("slow-connection")
        },
        Scenario {
            fault: Fault::BurstThenThrottle,
            size: 32 * MIB,
            rate: 16 * MIB,
            timeout_s: 45,
            runs: 3,
            ..base("burst-then-throttle")
        },
        Scenario {
            fault: Fault::LinkSlowdown,
            size: 24 * MIB,
            rate: 4 * MIB,
            runs: 3,
            ..base("link-slowdown")
        },
        Scenario {
            fault: Fault::ShortRanges,
            size: 4 * MIB,
            rate: 0,
            rtt_ms: 5,
            multi: false,
            ..base("short-ranges-single")
        },
        Scenario {
            fault: Fault::ExpiringRedirect,
            path: "/go",
            size: 16 * MIB,
            rate: MIB,
            runs: 3,
            ..base("expiring-redirect")
        },
        Scenario {
            fault: Fault::ResumeBehindRedirect,
            path: "/go",
            size: 16 * MIB,
            rate: 2 * MIB,
            timeout_s: 40,
            runs: 3,
            ..base("resume-behind-redirect")
        },
        Scenario {
            fault: Fault::Cap403,
            size: 8 * MIB,
            rate: 4 * MIB,
            runs: 3,
            ..base("conn-cap-403")
        },
        Scenario {
            fault: Fault::CapDrop,
            size: 8 * MIB,
            rate: MIB / 2,
            timeout_s: 45,
            runs: 3,
            ..base("conn-cap-drop")
        },
        Scenario {
            fault: Fault::PauseDuringHead,
            size: MIB,
            runs: 3,
            ..base("pause-during-head")
        },
        Scenario {
            size: 64 * KIB,
            rate: 0,
            rtt_ms: 0,
            jobs: 64,
            concurrency: 16,
            ..base("many-small-files")
        },
        Scenario {
            size: 64 * KIB,
            rate: 0,
            rtt_ms: 100,
            handoff: true,
            jobs: 8,
            concurrency: 1,
            runs: 3,
            ..base("handoff-small-rtt100")
        },
        Scenario {
            fault: Fault::OneTime,
            path: signed,
            size: 8 * MIB,
            rate: 0,
            runs: 3,
            ..base("one-time-signed")
        },
        Scenario {
            fault: Fault::OneTime,
            handoff: true,
            size: 8 * MIB,
            rate: 0,
            runs: 3,
            ..base("one-time-handoff")
        },
        Scenario {
            fault: Fault::OneTimeRedirect,
            path: "/go",
            size: 8 * MIB,
            rate: 0,
            runs: 3,
            ..base("one-time-redirect")
        },
        Scenario {
            fault: Fault::LyingHead,
            size: 16 * MIB,
            rate: 8 * MIB,
            runs: 3,
            ..base("lying-head")
        },
    ]
}

struct Server {
    sc: Scenario,
    body: Arc<Vec<u8>>,
    requests: AtomicUsize,
    active: AtomicUsize,
    faulted: AtomicBool,
    used: AtomicBool,
    minted: Mutex<Vec<Instant>>,
    link_next: Mutex<Instant>,
    first_body: Mutex<Option<Instant>>,
}

struct Req {
    head: bool,
    path: String,
    range: Option<(usize, Option<usize>)>,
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
    Some(Req { head, path, range })
}

fn status(code: &str, extra: &str) -> String {
    format!("HTTP/1.1 {code}\r\n{extra}Content-Length: 0\r\n\r\n")
}

struct ActiveGuard(Arc<Server>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn hang(sock: &mut TcpStream) {
    let mut b = [0u8; 64];
    let _ = tokio::time::timeout(Duration::from_secs(120), sock.read(&mut b)).await;
}

async fn serve(srv: Arc<Server>, mut sock: TcpStream) {
    let _ = sock.set_nodelay(true);
    while let Some(req) = read_req(&mut sock).await {
        if !handle(&srv, &mut sock, req).await {
            return;
        }
    }
}

async fn handle(srv: &Arc<Server>, sock: &mut TcpStream, req: Req) -> bool {
    let sc = &srv.sc;
    srv.requests.fetch_add(1, Ordering::SeqCst);
    if sc.rtt_ms > 0 {
        tokio::time::sleep(Duration::from_millis(sc.rtt_ms)).await;
    }
    let total = srv.body.len();

    if req.path == "/go" {
        let probe = req.head || matches!(req.range, Some((a, Some(b))) if a == b);
        if sc.fault == Fault::ResumeBehindRedirect && probe {
            return sock
                .write_all(status("405 Method Not Allowed", "").as_bytes())
                .await
                .is_ok();
        }
        let id = {
            let mut m = srv.minted.lock().unwrap();
            m.push(Instant::now());
            m.len() - 1
        };
        let h = status(
            "302 Found",
            &format!("Location: /cdn/file.bin?token={id}\r\n"),
        );
        return sock.write_all(h.as_bytes()).await.is_ok();
    }

    if sc.fault == Fault::ExpiringRedirect {
        let id: usize = req.path.rsplit('=').next().unwrap().parse().unwrap();
        let age = srv.minted.lock().unwrap()[id].elapsed();
        if age > Duration::from_millis(1500) {
            return sock
                .write_all(status("403 Forbidden", "").as_bytes())
                .await
                .is_ok();
        }
    }
    if matches!(sc.fault, Fault::OneTime | Fault::OneTimeRedirect)
        && srv.used.swap(true, Ordering::SeqCst)
    {
        return sock
            .write_all(status("403 Forbidden", "").as_bytes())
            .await
            .is_ok();
    }

    let common = "Accept-Ranges: bytes\r\nETag: \"bench\"\r\n";
    if req.head {
        if sc.fault == Fault::PauseDuringHead {
            hang(sock).await;
            return false;
        }
        let len = if sc.fault == Fault::LyingHead {
            total + 3 * MIB
        } else {
            total
        };
        let h = format!("HTTP/1.1 200 OK\r\n{common}Content-Length: {len}\r\n\r\n");
        return sock.write_all(h.as_bytes()).await.is_ok();
    }

    if matches!(req.range, Some((s, _)) if s >= total) {
        let h = status(
            "416 Range Not Satisfiable",
            &format!("Content-Range: bytes */{total}\r\n"),
        );
        return sock.write_all(h.as_bytes()).await.is_ok();
    }
    let (start, mut end, partial) = match req.range {
        Some((s, e)) => (s, e.unwrap_or(total - 1).min(total - 1), true),
        None => (0, total - 1, false),
    };
    if sc.fault == Fault::ShortRanges && partial {
        end = end.min(start + 256 * KIB - 1);
    }
    let len = end - start + 1;
    let probe = len <= 1;

    let mut _guard = None;
    if !probe {
        let prev = srv.active.fetch_add(1, Ordering::SeqCst);
        _guard = Some(ActiveGuard(srv.clone()));
        if prev >= 2 {
            match sc.fault {
                Fault::Cap403 => {
                    return sock
                        .write_all(status("403 Forbidden", "").as_bytes())
                        .await
                        .is_ok()
                }
                Fault::CapDrop => return false,
                _ => {}
            }
        }
    }

    let seg1 = total / sc.segments as usize;
    let faulty = !probe
        && start == seg1
        && matches!(
            sc.fault,
            Fault::BodyStall | Fault::HeaderStall | Fault::SlowConnection
        )
        && !srv.faulted.swap(true, Ordering::SeqCst);
    if faulty && sc.fault == Fault::HeaderStall {
        hang(sock).await;
        return false;
    }

    let h = if partial {
        format!("HTTP/1.1 206 Partial Content\r\n{common}Content-Range: bytes {start}-{end}/{total}\r\nContent-Length: {len}\r\n\r\n")
    } else {
        format!("HTTP/1.1 200 OK\r\n{common}Content-Length: {len}\r\n\r\n")
    };
    if sock.write_all(h.as_bytes()).await.is_err() {
        return false;
    }

    let mut cut = usize::MAX;
    if sc.fault == Fault::ShortRanges && !partial {
        cut = 256 * KIB;
    }
    if sc.fault == Fault::ExpiringRedirect {
        cut = 3 * MIB / 2;
    }

    let mut rate = sc.rate;
    if faulty && sc.fault == Fault::SlowConnection {
        rate = 48 * KIB;
    }
    let data = &srv.body[start..=end];
    if probe || (rate == 0 && sc.link == 0 && cut == usize::MAX) {
        return sock.write_all(data).await.is_ok();
    }

    let origin = *srv
        .first_body
        .lock()
        .unwrap()
        .get_or_insert_with(Instant::now);
    let mut sent = 0usize;
    let mut clock = Instant::now();
    let mut clock_base = 0usize;
    while sent < len {
        if sent >= cut {
            return false;
        }
        if faulty && sc.fault == Fault::BodyStall && sent >= 256 * KIB {
            hang(sock).await;
            return false;
        }
        if sc.fault == Fault::BurstThenThrottle && sent >= MIB && rate != 64 * KIB {
            rate = 64 * KIB;
            clock = Instant::now();
            clock_base = sent;
        }
        if sc.fault == Fault::LinkSlowdown
            && rate == sc.rate
            && origin.elapsed() >= Duration::from_millis(300)
        {
            rate = sc.rate / 10;
            clock = Instant::now();
            clock_base = sent;
        }
        let pace = if rate > 0 { rate } else { sc.link };
        let chunk = (pace / 100).clamp(1024, 64 * KIB);
        let n = chunk.min(len - sent).min(cut - sent);
        if sock.write_all(&data[sent..sent + n]).await.is_err() {
            return false;
        }
        sent += n;
        let mut due = clock;
        if rate > 0 {
            due = clock + Duration::from_secs_f64((sent - clock_base) as f64 / rate as f64);
        }
        if sc.link > 0 {
            let mut next = srv.link_next.lock().unwrap();
            let now = Instant::now();
            let from = (*next).max(now - Duration::from_millis(20));
            *next = from + Duration::from_secs_f64(n as f64 / sc.link as f64);
            due = due.max(*next);
        }
        if due > Instant::now() + Duration::from_millis(2) {
            tokio::time::sleep_until(due.into()).await;
        }
    }
    true
}

fn payload(size: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(size + 8);
    while out.len() < size {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(size);
    out
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Outcome {
    secs: f64,
    ok: bool,
    note: String,
    requests: usize,
}

async fn run_once(sc: &Scenario, body: Arc<Vec<u8>>, expect: &str) -> Outcome {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = Arc::new(Server {
        sc: sc.clone(),
        body,
        requests: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        faulted: AtomicBool::new(false),
        used: AtomicBool::new(false),
        minted: Mutex::new(Vec::new()),
        link_next: Mutex::new(Instant::now()),
        first_body: Mutex::new(None),
    });
    let accept = {
        let srv = srv.clone();
        tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            while let Ok((sock, _)) = listener.accept().await {
                conns.spawn(serve(srv.clone(), sock));
            }
        })
    };

    let dir = std::env::temp_dir().join(format!("rusticdl-bench-{}", uuid::Uuid::new_v4()));
    let dl = dir.join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    let paths = engine::persistence::AppPaths {
        settings: dir.join("settings.json"),
        state: dir.join("state.json"),
        pending_whats_new: dir.join("pending.json"),
        root: dir.clone(),
    };
    let defaults = EngineRuntimeConfig::default();
    let cfg = EngineRuntimeConfig {
        auto_retry: 0,
        multi_max_segments: sc.segments,
        max_connections_per_host: defaults.max_connections_per_host.max(sc.segments),
        multi_connection_enabled: sc.multi,
        max_concurrent: sc.concurrency,
        ..defaults
    };

    let started = Instant::now();
    let (handle, mut events) = spawn_engine(Vec::new(), cfg, Arc::new(FileJobStore { paths }));
    let auth = sc.handoff.then(|| HandoffAuth {
        headers: vec![HandoffAuthHeader {
            name: "User-Agent".into(),
            value: "Mozilla/5.0 bench".into(),
        }],
        ..Default::default()
    });
    for i in 0..sc.jobs {
        let url = if sc.jobs > 1 {
            format!("http://{addr}/f{i}.bin")
        } else {
            format!("http://{addr}{}", sc.path)
        };
        handle.send(EngineCommand::Add {
            url,
            filename: Some(format!("out{i}.bin")),
            directory: dl.clone(),
            handoff_auth: auth.clone(),
            conflict: FilenameConflictPolicy::Uniquify,
            total_bytes: None,
            reply: None,
        });
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(sc.timeout_s);
    let mut done: Vec<Job> = Vec::new();
    let mut note = String::new();
    let mut phase = 0;
    let mut clock = started;
    let mut timed_out = false;
    let mut paused_ok = false;
    loop {
        let wait = if sc.fault == Fault::PauseDuringHead && phase == 0 {
            tokio::time::Instant::from_std(started + Duration::from_millis(300))
        } else {
            deadline
        };
        let ev = tokio::time::timeout_at(wait, events.recv()).await;
        let jobs = match ev {
            Ok(Some(EngineEvent::JobsChanged(j))) => j,
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) if sc.fault == Fault::PauseDuringHead && phase == 0 => {
                phase = 1;
                clock = Instant::now();
                handle.send(EngineCommand::PauseAll);
                continue;
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        };
        let mine: Vec<&Job> = jobs
            .iter()
            .filter(|j| j.filename.starts_with("out"))
            .collect();
        if sc.fault == Fault::PauseDuringHead {
            if phase == 1 && mine.first().is_some_and(|j| j.state == JobState::Paused) {
                paused_ok = true;
                break;
            }
            continue;
        }
        if sc.fault == Fault::ResumeBehindRedirect {
            if let Some(j) = mine.first() {
                if phase == 0 && j.downloaded_bytes > 2 * MIB as u64 {
                    phase = 1;
                    handle.send(EngineCommand::Pause(j.id.clone()));
                } else if phase == 1 && j.state == JobState::Paused {
                    phase = 2;
                    clock = Instant::now();
                    handle.send(EngineCommand::Resume(j.id.clone()));
                }
            }
        }
        if mine.len() == sc.jobs && mine.iter().all(|j| j.state.is_terminal()) {
            done = mine.into_iter().cloned().collect();
            break;
        }
    }
    let secs = clock.elapsed().as_secs_f64();
    handle.send(EngineCommand::PauseAll);
    handle.send(EngineCommand::Shutdown);
    accept.abort();

    let mut ok = paused_ok || (!timed_out && done.len() == sc.jobs);
    if timed_out {
        note = format!("timeout>{}s", sc.timeout_s);
    }
    for j in &done {
        if j.state != JobState::Completed {
            ok = false;
            note = j
                .error
                .clone()
                .unwrap_or_default()
                .chars()
                .take(70)
                .collect();
            break;
        }
        let got = sha(&std::fs::read(&j.target_path).unwrap_or_default());
        if got != expect {
            ok = false;
            note = "SHA256-MISMATCH".into();
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Outcome {
        secs,
        ok,
        note,
        requests: srv.requests.load(Ordering::SeqCst),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--list") {
        for s in scenarios() {
            println!("{}", s.name);
        }
        return;
    }
    let filter = args.first().cloned().unwrap_or_default();
    let runs_override: Option<usize> = args.get(1).and_then(|s| s.parse().ok());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        for sc in scenarios() {
            if !filter.is_empty() && !filter.split(',').any(|f| f == sc.name) {
                continue;
            }
            let body = Arc::new(payload(sc.size));
            let expect = sha(&body);
            let runs = runs_override.unwrap_or(sc.runs);
            for i in 0..runs {
                let o = run_once(&sc, body.clone(), &expect).await;
                println!(
                    "{}\t{}\t{:.4}\t{}\t{}\t{}",
                    sc.name,
                    i,
                    o.secs,
                    if o.ok { "ok" } else { "fail" },
                    o.requests,
                    o.note.replace(['\t', '\n'], " ")
                );
            }
        }
    });
    std::process::exit(0);
}
