//! Regression tests for the review of the GET-first engine. Each asserts the
//! exact bytes on disk and the exact requests the server saw.

use super::*;
use crate::download::engine::{spawn_engine, EngineCommand, EngineEvent};
use crate::download::fetch::send_following_redirects;
use crate::download::handoff::OriginHandoffAuth;
use crate::download::job::JobState;
use crate::download::segment::{Segment, SegmentMap};

const SIGNED: &str = "/file.bin?sig=1";
const LM1: &str = "Mon, 01 Jan 2024 00:00:00 GMT";
const LM2: &str = "Tue, 02 Jan 2024 00:00:00 GMT";

fn other_version(body: &[u8]) -> Arc<Vec<u8>> {
    Arc::new(body.iter().map(|b| b ^ 0x5a).collect())
}

fn workers(n: u32) -> EngineRuntimeConfig {
    EngineRuntimeConfig {
        multi_max_segments: n,
        ..config()
    }
}

fn counter() -> impl Fn() -> usize + Send + Sync {
    let n = AtomicUsize::new(0);
    move || n.fetch_add(1, Ordering::SeqCst)
}

fn hits(srv: &Server, path: &str) -> usize {
    srv.seen().iter().filter(|r| r.path == path).count()
}

fn assert_requests(srv: &Server, want: usize) {
    let seen: Vec<String> = srv
        .seen()
        .iter()
        .map(|r| {
            format!(
                "{}{} {:?}",
                if r.head { "HEAD " } else { "" },
                r.path,
                r.range
            )
        })
        .collect();
    assert_eq!(seen.len(), want, "{seen:#?}");
}

fn assert_bytes(path: &std::path::Path, want: &[u8]) {
    let got = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(sha256_hex(&got), sha256_hex(want), "{}", path.display());
}

/// A resumed job over explicit segment lengths. `done[i]` bytes of segment
/// `i` are on disk.
fn resumed_with(fx: &Fixture, url: String, body: &[u8], lens: &[usize], done: &[usize]) -> Job {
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
    std::fs::write(fx.temp(), part).unwrap();
    let map = SegmentMap {
        total_bytes: body.len() as u64,
        segment_count: segments.len() as u32,
        segments,
        preallocated: true,
    };
    let mut job = fx.job(url);
    job.total_bytes = body.len() as u64;
    job.validators.expected_size = Some(body.len() as u64);
    job.transfer_format_version = 1;
    job.resume_supported = true;
    job.downloaded_bytes = map.written_sum();
    job.segment_map = Some(map);
    job
}

// ---- H1 ----

/// A slow disk widens the gap between choosing a name and creating its file.
struct SlowStore;

impl crate::download::engine::JobStore for SlowStore {
    fn persist_jobs(&self, _jobs: &[Job]) -> Result<(), String> {
        std::thread::sleep(Duration::from_millis(15));
        Ok(())
    }
}

async fn same_name_jobs(n: usize, size: usize, multi: bool) {
    let fx = Fixture::new();
    let bodies: Vec<Arc<Vec<u8>>> = (0..n)
        .map(|i| Arc::new(payload(size).iter().map(|b| b ^ (i as u8 * 37)).collect()))
        .collect();
    let served = bodies.clone();
    let gate = Arc::new(AtomicUsize::new(0));
    let srv = server(bodies[0].clone(), move |r| {
        let i: usize = r.path[2..3].parse().unwrap();
        Reply::Serve(Serve {
            headers: "Content-Disposition: attachment; filename=\"same.bin\"\r\n".into(),
            body: Some(served[i].clone()),
            gate: r.range.is_none().then(|| (gate.clone(), n)),
            delay_ms: if r.range.is_none() { 10 * i as u64 } else { 0 },
            ..paced(16 * MIB)
        })
    })
    .await;
    let jobs: Vec<Job> = (0..n)
        .map(|i| {
            let name = format!("j{i}.bin");
            let mut job = Job::new(
                srv.url(&format!("/{name}?sig=1")),
                name.clone(),
                fx.dir.join(&name),
                fx.dir.join(format!("{name}.part")),
            );
            job.state = JobState::Queued;
            job
        })
        .collect();
    let cfg = EngineRuntimeConfig {
        max_concurrent: n as u32,
        auto_retry: 0,
        multi_connection_enabled: multi,
        multi_max_segments: 2,
        ..config()
    };
    let (handle, mut events) = spawn_engine(jobs, cfg, Arc::new(SlowStore));
    let done = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(EngineEvent::JobsChanged(jobs)) = events.recv().await {
                if jobs
                    .iter()
                    .all(|j| matches!(j.state, JobState::Completed | JobState::Failed))
                {
                    return jobs;
                }
            }
        }
    })
    .await
    .expect("jobs did not finish");
    handle.send(EngineCommand::Shutdown);
    for job in done.iter() {
        assert_eq!(job.state, JobState::Completed, "{:?}", job.error);
        let i: usize = job.url.split("/j").nth(1).unwrap()[..1].parse().unwrap();
        assert_bytes(&job.target_path, &bodies[i]);
    }
    let mut files: Vec<_> = std::fs::read_dir(&fx.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files.len(), n, "{files:?}");
    assert!(files.contains(&"same.bin".to_string()), "{files:?}");
    assert_requests(&srv, if multi { 2 * n } else { n });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_two_concurrent_jobs_same_disposition_name() {
    for _ in 0..3 {
        same_name_jobs(2, 2 * MIB, true).await;
        same_name_jobs(2, 512 * KIB, false).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_three_concurrent_jobs_same_disposition_name() {
    for _ in 0..3 {
        same_name_jobs(3, 2 * MIB, true).await;
        same_name_jobs(3, 512 * KIB, false).await;
    }
}

/// Holds commits back so two transfers overlap between check and create.
pub(super) struct SlowCommit(pub(super) Arc<dyn crate::download::progress::IdentityCommit>);

#[async_trait::async_trait]
impl crate::download::progress::IdentityCommit for SlowCommit {
    async fn commit(
        &self,
        job: &mut Job,
        c: crate::download::progress::CommitIdentity,
    ) -> Result<(), String> {
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.0.commit(job, c).await
    }
}

/// Without a shared engine lock, exclusive creation of the `.part` decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_independent_transfers_same_disposition_name() {
    let fx = Fixture::new();
    let a = payload(2 * MIB);
    let b = other_version(&a);
    let gate = Arc::new(AtomicUsize::new(0));
    let (a2, b2) = (a.clone(), b.clone());
    let srv = server(a.clone(), move |r| {
        Reply::Serve(Serve {
            headers: "Content-Disposition: attachment; filename=\"same.bin\"\r\n".into(),
            body: Some(if r.path.starts_with("/a") {
                a2.clone()
            } else {
                b2.clone()
            }),
            gate: r.range.is_none().then(|| (gate.clone(), 2)),
            ..paced(16 * MIB)
        })
    })
    .await;
    let other = Fixture::new();
    let job = |name: &str| {
        Job::new(
            srv.url(&format!("/{name}?sig=1")),
            name.into(),
            fx.dir.join(name),
            fx.dir.join(format!("{name}.part")),
        )
    };
    let slow = |f: &Fixture, name: &str| {
        let mut ctx = f.ctx(job(name), None, workers(2));
        ctx.committer = Arc::new(SlowCommit(ctx.committer.clone()));
        ctx
    };
    tokio::join!(
        complete(slow(&fx, "a.bin"), 20),
        complete(slow(&other, "b.bin"), 20),
    );
    let last = |f: &Fixture| f.progress.snapshots().last().unwrap().target_path.clone();
    assert_ne!(last(&fx), last(&other));
    assert_bytes(&last(&fx), &a);
    assert_bytes(&last(&other), &b);
    assert_requests(&srv, 4);
}

// ---- H2 ----

fn etag(tag: &str) -> String {
    format!("ETag: {tag}\r\n")
}

fn modified(date: &str) -> String {
    format!("Last-Modified: {date}\r\n")
}

fn store(job: &mut Job, header: &str) {
    let (name, value) = header.trim().split_once(": ").unwrap();
    if name == "ETag" {
        job.validators.etag = Some(value.into());
    } else {
        job.validators.last_modified = Some(value.into());
    }
}

fn versioned(headers: &str, body: &Arc<Vec<u8>>) -> Serve {
    Serve {
        headers: headers.into(),
        body: Some(body.clone()),
        ..Default::default()
    }
}

async fn assert_rejected(fx: &Fixture, ctx: TransferContext, part: &[u8]) {
    let err = run(ctx, 15).await.expect_err("mixed versions must fail");
    assert_eq!(err.category, FailureCategory::Resume, "{err:?}");
    assert!(!fx.target().exists());
    assert_bytes(&fx.temp(), part);
}

async fn resume_changed(old: String, new: String) {
    let v1 = payload(2 * MIB);
    let v2 = other_version(&v1);
    let srv = server(v2.clone(), move |_| Reply::Serve(versioned(&new, &v2))).await;
    let fx = Fixture::new();
    let mut job = fx.resumed(srv.url(SIGNED), &v1, 2, 1);
    store(&mut job, &old);
    let part = std::fs::read(fx.temp()).unwrap();
    assert_rejected(&fx, fx.ctx(job, None, workers(1)), &part).await;
    assert_requests(&srv, 1);
}

/// No stored identity: the first body sets it and the next one disagrees.
async fn segment_changed(old: String, new: String) {
    let v1 = payload(3 * MIB);
    let v2 = other_version(&v1);
    let a = v1.clone();
    let srv = server(v1.clone(), move |r| {
        Reply::Serve(if r.start() >= 2 * MIB {
            versioned(&new, &v2)
        } else {
            versioned(&old, &a)
        })
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url(SIGNED), &v1, 3, 1);
    let mut part = v1.to_vec();
    part[2 * MIB..].fill(0);
    assert_rejected(&fx, fx.ctx(job, None, workers(1)), &part).await;
    assert_requests(&srv, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_weak_etag_change_on_resume_is_rejected() {
    resume_changed(etag("W/\"a\""), etag("W/\"b\"")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_weak_etag_change_mid_transfer_is_rejected() {
    segment_changed(etag("W/\"a\""), etag("W/\"b\"")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_last_modified_change_on_resume_is_rejected() {
    resume_changed(modified(LM1), modified(LM2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_last_modified_change_mid_transfer_is_rejected() {
    segment_changed(modified(LM1), modified(LM2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_sibling_with_other_weak_etag_is_not_mixed() {
    let v1 = payload(2 * MIB);
    let v2 = other_version(&v1);
    let a = v1.clone();
    let srv = server(v1.clone(), move |r| {
        Reply::Serve(if r.range.is_some() {
            versioned(&etag("W/\"b\""), &v2)
        } else {
            versioned(&etag("W/\"a\""), &a)
        })
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url(SIGNED)), handoff(), workers(2)), 15).await;
    fx.assert_file(&v1);
    assert_requests(&srv, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_refresh_to_same_size_other_version_is_rejected() {
    for (old, new) in [
        (etag("W/\"a\""), etag("W/\"b\"")),
        (modified(LM1), modified(LM2)),
    ] {
        let v1 = payload(2 * MIB);
        let v2 = other_version(&v1);
        let a = v1.clone();
        let (minted, used) = (counter(), counter());
        let srv = server(v1.clone(), move |r| match r.path.as_str() {
            "/go?sig=1" => redirect(&format!("/cdn/{}", minted())),
            "/cdn/0" if used() == 0 => Reply::Serve(Serve {
                cut: Some(256 * KIB),
                ..versioned(&old, &a)
            }),
            "/cdn/0" => status("403 Forbidden"),
            _ => Reply::Serve(versioned(&new, &v2)),
        })
        .await;
        let fx = Fixture::new();
        let job = fx.resumed(srv.url("/go?sig=1"), &v1, 2, 1);
        let mut part = v1.to_vec();
        part[MIB + 256 * KIB..].fill(0);
        assert_rejected(&fx, fx.ctx(job, None, workers(1)), &part).await;
        assert_requests(&srv, 5);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_resumed_segment_at_offset_zero_sends_if_range() {
    let v1 = payload(2 * MIB);
    let v2 = other_version(&v1);
    // This server honors If-Range and omits validators from its answers.
    let srv = server(v2, |r| {
        Reply::Serve(Serve {
            ignore_range: r.header("if-range").is_some_and(|v| v != "\"b\""),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    let mut job = resumed_with(&fx, srv.url(SIGNED), &v1, &[MIB, MIB], &[0, MIB]);
    store(&mut job, &etag("\"a\""));
    let part = std::fs::read(fx.temp()).unwrap();
    assert_rejected(&fx, fx.ctx(job, None, workers(1)), &part).await;
    assert_requests(&srv, 1);
}

// ---- M3 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m3_request_quota_finishes_on_open_body() {
    let body = payload(6 * MIB);
    let n = counter();
    let refused = Arc::new(AtomicUsize::new(0));
    let srv = server(body.clone(), move |_| {
        if n() < 4 {
            // No body ends, and so asks again, before both refusals.
            Reply::Serve(Serve {
                hold: Some((refused.clone(), 2)),
                ..Default::default()
            })
        } else {
            // Both excess requests are in flight before either is refused.
            refused.fetch_add(1, Ordering::SeqCst);
            Reply::After((refused.clone(), 2), Box::new(status("403 Forbidden")))
        }
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url(SIGNED)), handoff(), workers(6)), 20).await;
    fx.assert_file(&body);
    assert_requests(&srv, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m3_late_refusal_still_finishes_on_open_body() {
    // The full body reaches the end of its segment before the refusal lands.
    let body = payload(3 * MIB);
    let srv = server(body.clone(), |r| {
        if r.start() >= 2 * MIB {
            Reply::Late(400, Box::new(status("403 Forbidden")))
        } else {
            serve()
        }
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url(SIGNED)), handoff(), workers(3)), 20).await;
    fx.assert_file(&body);
    assert_requests(&srv, 3);
}

// ---- M4 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_one_time_redirector_survives_head_probe() {
    let body = payload(512 * KIB);
    let first = once();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" if first() => redirect("/cdn/file.bin"),
        "/go" => status("403 Forbidden"),
        _ => serve(),
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/go")), None, config()), 15).await;
    fx.assert_file(&body);
    assert_eq!(hits(&srv, "/go"), 1);
    assert_requests(&srv, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_one_time_redirector_survives_range_probe() {
    let body = payload(2 * MIB);
    let first = once();
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go" if r.head => status("405 Method Not Allowed"),
        "/go" if first() => redirect("/cdn/file.bin"),
        "/go" => status("403 Forbidden"),
        _ => serve(),
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/go")), None, workers(2)), 15).await;
    fx.assert_file(&body);
    assert!(fx.went_multi());
    assert_eq!(hits(&srv, "/go"), 2);
    assert_requests(&srv, 4);
}

// ---- M5 ----

async fn steal_after_expiry(refusal: &'static str, delay: u64) {
    let body = payload(4 * MIB);
    let n = counter();
    let srv = server(body.clone(), move |r| {
        if n() >= 2 {
            return Reply::Late(delay, Box::new(status(refusal)));
        }
        if r.start() == MIB {
            serve()
        } else {
            Reply::Serve(paced(3 * MIB / 2))
        }
    })
    .await;
    let fx = Fixture::new();
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &[MIB, MIB, 2 * MIB], &[MIB]);
    complete(fx.ctx(job, None, workers(2)), 20).await;
    fx.assert_file(&body);
    assert_requests(&srv, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m5_refused_tail_steal_returns_to_open_connection() {
    steal_after_expiry("403 Forbidden", 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m5_late_gone_tail_steal_returns_to_open_connection() {
    steal_after_expiry("410 Gone", 1500).await;
}

// ---- M6 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m6_gap_before_first_byte_causes_no_splits() {
    let body = payload(4 * 768 * KIB);
    let srv = server(body.clone(), |r| {
        if r.start() == 768 * KIB {
            serve()
        } else {
            Reply::Serve(Serve {
                gap_ms: 700,
                ..paced(16 * MIB)
            })
        }
    })
    .await;
    let fx = Fixture::new();
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &[768 * KIB; 4], &[768 * KIB]);
    complete(fx.ctx(job, None, workers(3)), 20).await;
    fx.assert_file(&body);
    assert_requests(&srv, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m6_gap_on_every_response_causes_no_splits() {
    let body = payload(6 * 896 * KIB);
    let srv = server(body.clone(), |r| {
        Reply::Serve(Serve {
            gap_ms: if r.start() == 896 * KIB { 300 } else { 900 },
            ..paced(32 * MIB)
        })
    })
    .await;
    let fx = Fixture::new();
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &[896 * KIB; 6], &[896 * KIB]);
    complete(fx.ctx(job, None, workers(5)), 20).await;
    fx.assert_file(&body);
    assert_requests(&srv, 5);
}

// ---- M7 ----

async fn capped_with(code: &'static str) {
    let body = payload(7 * MIB);
    let active = Arc::new(AtomicUsize::new(0));
    let seen = active.clone();
    let refused = Arc::new(AtomicUsize::new(0));
    let counted = refused.clone();
    let srv = server_counted(body.clone(), active, move |r| {
        if seen.load(Ordering::SeqCst) >= 1 {
            counted.fetch_add(1, Ordering::SeqCst);
            return status(code);
        }
        Reply::Serve(Serve {
            hold: Some((counted.clone(), 4)),
            ..paced(8 * MIB)
        })
    })
    .await;
    let fx = Fixture::new();
    let job = resumed_with(
        &fx,
        srv.url(SIGNED),
        &body,
        &[MIB, 2 * MIB, 2 * MIB, 2 * MIB],
        &[MIB],
    );
    complete(fx.ctx(job, None, workers(3)), 25).await;
    fx.assert_file(&body);
    // Three segments served once each; two excess workers refused twice each.
    assert_eq!(refused.load(Ordering::SeqCst), 4);
    assert_requests(&srv, 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m7_connection_cap_with_500_retires_workers() {
    capped_with("500 Internal Server Error").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m7_connection_cap_with_509_retires_workers() {
    capped_with("509 Bandwidth Limit Exceeded").await;
}

// ---- M8 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m8_parallelism_recovers_after_brief_outage() {
    // Pieces too small to split, so every request is for a whole piece.
    let piece = 120 * KIB;
    let body = payload(7 * piece);
    let n = counter();
    // One connection gets through; the next four requests are dropped.
    let srv = server(body.clone(), move |_| match n() {
        1..=4 => Reply::Drop,
        _ => Reply::Serve(paced(piece)),
    })
    .await;
    let fx = Fixture::new();
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &[piece; 7], &[piece]);
    complete(fx.ctx(job, None, workers(3)), 20).await;
    fx.assert_file(&body);
    let peak = srv.peak.load(Ordering::SeqCst);
    assert_eq!(peak, 3, "parallelism did not recover");
    assert_requests(&srv, 10);
}

/// Every segment is taken by the time the retired worker may come back, so
/// it has to share the one still running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m8_parallelism_recovers_with_no_segment_left_queued() {
    let body = payload(4 * MIB);
    let n = counter();
    // The first segment ends while the second one's worker sits out.
    let srv = server(body.clone(), move |r| {
        if r.start() == MIB / 2 {
            Reply::Serve(paced(MIB))
        } else if n() < 2 {
            Reply::Drop
        } else {
            Reply::Serve(paced(MIB))
        }
    })
    .await;
    let fx = Fixture::new();
    let lens = [MIB / 2, MIB / 2, 3 * MIB];
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &lens, &[MIB / 2]);
    complete(fx.ctx(job, None, workers(2)), 20).await;
    fx.assert_file(&body);
    assert_eq!(
        srv.peak.load(Ordering::SeqCst),
        2,
        "parallelism did not recover"
    );
    assert_requests(&srv, 5);
}

// ---- M9 ----

async fn transient_start(at: usize, fault: fn() -> Reply) {
    let body = payload(4 * MIB);
    let n = counter();
    let srv = server(body.clone(), move |_| {
        if n() == at {
            fault()
        } else {
            Reply::Serve(paced(16 * MIB))
        }
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url(SIGNED)), None, config()), 15).await;
    fx.assert_file(&body);
    assert!(fx.went_multi(), "pinned to one connection");
    assert_requests(&srv, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9_transient_503_on_first_get_stays_parallel() {
    transient_start(0, || status("503 Service Unavailable")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9_transient_drop_on_first_get_stays_parallel() {
    transient_start(0, || Reply::Drop).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9_transient_429_on_sibling_stays_parallel() {
    transient_start(1, || status("429 Too Many Requests")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9_transient_drop_on_sibling_stays_parallel() {
    transient_start(1, || Reply::Drop).await;
}

// ---- M10 ----

async fn flaky_refresh(fault: fn() -> Reply) {
    let body = payload(2 * MIB);
    let (go, used) = (counter(), counter());
    let srv = server(body.clone(), move |r| match r.path.as_str() {
        "/go?sig=1" => match go() {
            0 => redirect("/cdn/0"),
            1 => fault(),
            _ => redirect("/cdn/1"),
        },
        "/cdn/0" if used() == 0 => Reply::Serve(Serve {
            cut: Some(256 * KIB),
            ..Default::default()
        }),
        "/cdn/0" => status("403 Forbidden"),
        _ => serve(),
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/go?sig=1"), &body, 2, 1);
    complete(fx.ctx(job, None, workers(1)), 15).await;
    fx.assert_file(&body);
    assert_requests(&srv, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m10_refresh_retries_transient_503() {
    flaky_refresh(|| status("503 Service Unavailable")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m10_refresh_retries_dropped_connection() {
    flaky_refresh(|| Reply::Drop).await;
}

// ---- M11 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m11_resume_asks_redirector_once() {
    let body = payload(5 * MIB);
    let srv = server(body.clone(), |r| {
        if r.path.starts_with("/go") {
            Reply::Late(50, Box::new(redirect("/cdn/file.bin")))
        } else {
            serve()
        }
    })
    .await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/go?sig=1"), &body, 5, 1);
    complete(fx.ctx(job, None, config()), 15).await;
    fx.assert_file(&body);
    assert_eq!(hits(&srv, "/go?sig=1"), 1);
    assert_requests(&srv, 5);
}

fn no_range_redirector(r: &Req) -> Reply {
    match r.path.as_str() {
        "/go?sig=1" if r.range.is_some() => status("400 Bad Request"),
        "/go?sig=1" => redirect("/cdn/file.bin"),
        _ => serve(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m11_resume_behind_redirector_rejecting_range() {
    let body = payload(5 * MIB);
    let srv = server(body.clone(), no_range_redirector).await;
    let fx = Fixture::new();
    let job = fx.resumed(srv.url("/go?sig=1"), &body, 5, 1);
    complete(fx.ctx(job, None, config()), 15).await;
    fx.assert_file(&body);
    assert_eq!(hits(&srv, "/go?sig=1"), 2);
    assert_requests(&srv, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m11_single_resume_behind_redirector_rejecting_range() {
    let body = payload(512 * KIB);
    let srv = server(body.clone(), no_range_redirector).await;
    let fx = Fixture::new();
    std::fs::write(fx.temp(), &body[..128 * KIB]).unwrap();
    let mut job = fx.job(srv.url("/go?sig=1"));
    job.downloaded_bytes = 128 * KIB as u64;
    job.resume_supported = true;
    complete(fx.ctx(job, None, single()), 15).await;
    fx.assert_file(&body);
    assert_requests(&srv, 3);
}

/// A fresh download already knows its URL does not redirect, so its segment
/// requests go out together.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_direct_download_requests_segments_together() {
    let body = payload(4 * MIB);
    let n = counter();
    let gate = Arc::new(AtomicUsize::new(0));
    let srv = server(body.clone(), move |_| {
        Reply::Serve(Serve {
            gate: (n() >= 2).then(|| (gate.clone(), 2)),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    // The gate gives up after 5 s when the requests come one at a time.
    complete(fx.ctx(fx.job(srv.url(SIGNED)), None, config()), 4).await;
    fx.assert_file(&body);
    assert_requests(&srv, 4);
}

// ---- M12 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m12_unknown_total_slices_continue_to_the_end() {
    let body = payload(600 * KIB);
    let srv = server(body.clone(), |r| {
        if r.head {
            return status("405 Method Not Allowed");
        }
        Reply::Serve(Serve {
            star_cap: Some(256 * KIB),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(srv.url("/file.bin")), None, config()), 15).await;
    fx.assert_file(&body);
    // HEAD, one probe, three slices, and the 416 that ends them.
    assert_requests(&srv, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m12_unknown_total_slices_honor_known_size() {
    let body = payload(512 * KIB);
    let srv = server(body.clone(), |_| {
        Reply::Serve(Serve {
            star_cap: Some(256 * KIB),
            ..Default::default()
        })
    })
    .await;
    let fx = Fixture::new();
    let mut job = fx.job(srv.url(SIGNED));
    job.total_bytes = body.len() as u64;
    complete(fx.ctx(job, None, single()), 15).await;
    fx.assert_file(&body);
    assert_requests(&srv, 2);
}

// ---- S2 ----

fn origin_auth(origin: &str, headers: &[(&str, &str)]) -> OriginHandoffAuth {
    OriginHandoffAuth {
        origin: origin.into(),
        headers: headers
            .iter()
            .map(|(name, value)| HandoffAuthHeader {
                name: (*name).into(),
                value: (*value).into(),
            })
            .collect(),
    }
}

fn cookies(srv: &Server) -> Vec<Option<String>> {
    srv.seen().iter().map(|r| r.header("cookie")).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s2_only_download_and_final_origin_get_auth() {
    let body = payload(2 * MIB);
    let last = server(body.clone(), |_| serve()).await;
    let to = last.url("/file.bin");
    let middle = server(body.clone(), move |_| redirect(&to)).await;
    let to = middle.url("/hop");
    let first = server(body.clone(), move |_| redirect(&to)).await;
    let auth = HandoffAuth {
        headers: Vec::new(),
        origin_auth: vec![
            origin_auth(&first.base, &[("Cookie", "a=1")]),
            // Older extensions listed the final origin, then the page's.
            origin_auth(&last.base, &[("Cookie", "c=3")]),
            origin_auth(&middle.base, &[("Cookie", "b=2")]),
        ],
        ..Default::default()
    };
    let fx = Fixture::new();
    complete(fx.ctx(fx.job(first.url("/go")), Some(auth), workers(2)), 15).await;
    fx.assert_file(&body);
    assert_eq!(cookies(&first), vec![Some("a=1".into())]);
    assert_eq!(cookies(&middle), vec![None]);
    assert_eq!(cookies(&last), vec![Some("c=3".into()); 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s2_strict_cookies_dropped_after_crossing_sites() {
    for (size, n) in [(256 * KIB, 1), (2 * MIB, 2)] {
        let body = payload(size);
        let home = Arc::new(Mutex::new(String::new()));
        let back = home.clone();
        let away = server(body.clone(), move |_| redirect(&back.lock().unwrap())).await;
        // `localhost` is another site than `127.0.0.1`.
        let to = away.url("/hop").replace("127.0.0.1", "localhost");
        // Answer on IPv6 too; Windows is slow to give up on a closed port.
        let v4 = away.base.trim_start_matches("http://").to_string();
        let v6 = v4.replace("127.0.0.1", "[::1]");
        let relay = TcpListener::bind(v6).await.ok().map(|listener| {
            tokio::spawn(async move {
                while let Ok((mut inbound, _)) = listener.accept().await {
                    let v4 = v4.clone();
                    tokio::spawn(async move {
                        if let Ok(mut outbound) = TcpStream::connect(v4).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                }
            })
        });
        let site = server(body.clone(), move |r| {
            if r.path == "/go" {
                redirect(&to)
            } else {
                serve()
            }
        })
        .await;
        *home.lock().unwrap() = site.url("/file.bin");
        let auth = HandoffAuth {
            headers: Vec::new(),
            origin_auth: vec![origin_auth(
                &site.base,
                &[
                    ("Cookie", "strict=1; lax=2"),
                    ("X-RusticDL-Strict-Cookies", "strict"),
                ],
            )],
            ..Default::default()
        };
        let fx = Fixture::new();
        complete(fx.ctx(fx.job(site.url("/go")), Some(auth), workers(2)), 15).await;
        fx.assert_file(&body);
        let mut want = vec![Some("strict=1; lax=2".to_string())];
        want.extend(vec![Some("lax=2".to_string()); n]);
        assert_eq!(cookies(&site), want);
        assert_eq!(cookies(&away), vec![None]);
        assert!(site
            .seen()
            .iter()
            .all(|r| r.header("x-rusticdl-strict-cookies").is_none()));
        if let Some(relay) = relay {
            relay.abort();
        }
    }
}

// ---- S3 ----

/// Follow a chain whose `https` hops are mapped onto the local server.
async fn chain(srv: &Server, start: &str) -> Result<Vec<u8>, DownloadError> {
    let client = crate::download::client::download_client().unwrap();
    let base = srv.base.clone();
    let (response, _) = send_following_redirects(start, &AtomicU8::new(0), |url| {
        let parsed = url::Url::parse(url).unwrap();
        let local = format!("{base}/{}{}", parsed.scheme(), parsed.path());
        let client = client.clone();
        async move { Ok(client.get(local).send().await.unwrap()) }
    })
    .await?;
    Ok(response.bytes().await.unwrap().to_vec())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_downgrade_after_any_https_hop_is_refused() {
    let body = payload(64 * KIB);
    let srv = server(body.clone(), |r| match r.path.as_str() {
        "/http/start" => redirect("https://secure.test/hop"),
        "/https/hop" => redirect("http://plain.test/file"),
        "/https/good" => redirect("/file"),
        _ => serve(),
    })
    .await;
    let err = chain(&srv, "https://secure.test/hop")
        .await
        .expect_err("downgrade followed");
    assert!(!err.retryable);
    assert_requests(&srv, 1);
    chain(&srv, "http://plain.test/start")
        .await
        .expect_err("downgrade followed");
    assert_eq!(hits(&srv, "/http/file"), 0);
    assert_requests(&srv, 3);
    let got = chain(&srv, "https://secure.test/good").await.unwrap();
    assert_eq!(sha256_hex(&got), sha256_hex(&body));
    assert_requests(&srv, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_https_job_never_fetches_http_target() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |_| serve()).await;
    let fx = Fixture::new();
    let job = fx.resumed("https://127.0.0.1:9/go".into(), &body, 2, 1);
    let part = std::fs::read(fx.temp()).unwrap();
    let mut ctx = fx.ctx(job, None, workers(1));
    ctx.preflight_done = true;
    ctx.resolved_url = srv.url("/file.bin");
    run(ctx, 15).await.expect_err("http target fetched");
    assert_bytes(&fx.temp(), &part);
    assert_requests(&srv, 0);
}

// ---- L1 ----

async fn shared_target_peak(fresh: bool) {
    let body = payload(3 * MIB);
    let target = server(body.clone(), |_| Reply::Serve(paced(12 * MIB))).await;
    let mut fronts = Vec::new();
    for _ in 0..2 {
        let to = target.url("/file.bin");
        fronts.push(server(body.clone(), move |_| redirect(&to)).await);
    }
    let budget = ConnectionBudget::new(32, 1);
    let fixtures = [Fixture::new(), Fixture::new()];
    let mut runs = Vec::new();
    for (fx, front) in fixtures.iter().zip(&fronts) {
        let url = front.url("/go?sig=1");
        let mut ctx = if fresh {
            fx.ctx(fx.job(url), None, single())
        } else {
            fx.ctx(fx.resumed(url, &body, 3, 1), None, workers(2))
        };
        ctx.conn_budget = budget.clone();
        runs.push(tokio::spawn(complete(ctx, 20)));
    }
    for run in runs {
        run.await.unwrap();
    }
    for fx in &fixtures {
        fx.assert_file(&body);
    }
    for front in &fronts {
        assert_requests(front, 1);
    }
    assert_requests(&target, if fresh { 2 } else { 4 });
    assert_eq!(target.peak.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l1_multi_budget_follows_redirect_target() {
    shared_target_peak(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l1_single_budget_follows_redirect_target() {
    shared_target_peak(true).await;
}

// ---- L2 ----

// APFS may allocate the gap, so only Linux is sure to report the hole.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l2_mid_file_hole_is_downloaded_again() {
    use std::os::unix::fs::FileExt;
    let body = payload(4 * MIB);
    let srv = server(body.clone(), |_| serve()).await;
    let fx = Fixture::new();
    let job = resumed_with(&fx, srv.url(SIGNED), &body, &[MIB; 4], &[MIB, MIB, MIB, 0]);
    // Segment 1 is a hole between two written segments.
    let file = std::fs::File::create(fx.temp()).unwrap();
    file.set_len(body.len() as u64).unwrap();
    file.write_all_at(&body[..MIB], 0).unwrap();
    file.write_all_at(&body[2 * MIB..3 * MIB], 2 * MIB as u64)
        .unwrap();
    drop(file);
    complete(fx.ctx(job, None, workers(1)), 15).await;
    fx.assert_file(&body);
    assert_requests(&srv, 2);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l2_stat_error_is_reported_before_any_request() {
    let body = payload(2 * MIB);
    let srv = server(body.clone(), |_| serve()).await;
    let fx = Fixture::new();
    let mut job = fx.resumed(srv.url(SIGNED), &body, 2, 1);
    let part = std::fs::read(fx.temp()).unwrap();
    // A path through a regular file fails with ENOTDIR.
    job.temp_path = fx.temp().join("inner.part");
    let err = run(fx.ctx(job, None, workers(1)), 15)
        .await
        .expect_err("stat error ignored");
    assert_eq!(err.category, FailureCategory::Disk);
    assert!(err.message.contains("inspect"), "{}", err.message);
    assert_bytes(&fx.temp(), &part);
    assert_requests(&srv, 0);
}

// ---- L4 ----

#[cfg(unix)]
#[test]
fn l4_bench_build_refuses_untrusted_directory() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let here = std::path::Path::new(file!());
    let here = if here.is_absolute() {
        here.to_path_buf()
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(here)
    };
    let repo = here.ancestors().nth(3).unwrap().to_path_buf();
    let script = repo.join("scripts/engine-bench/run.sh");
    let fx = Fixture::new();
    let bin = fx.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let log = fx.dir.join("calls");
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, format!("#!/bin/sh\npwd >> '{}'\n", log.display())).unwrap();
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let build = |out: Option<&std::path::Path>| {
        let mut cmd = Command::new("bash");
        cmd.arg(&script).arg("build").arg(&repo);
        if let Some(out) = out {
            cmd.arg(out);
        }
        cmd.env("PATH", &path)
            .env("TMPDIR", &fx.dir)
            .output()
            .unwrap()
    };
    let calls = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };

    // A planted lock file in a pre-created directory.
    let planted = fx.dir.join("planted");
    std::fs::create_dir(&planted).unwrap();
    std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(planted.join("Cargo.lock"), b"planted").unwrap();
    assert!(!build(Some(&planted)).status.success());
    assert_bytes(&planted.join("Cargo.lock"), b"planted");

    // An empty directory others can write to.
    let open = fx.dir.join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!build(Some(&open)).status.success());
    assert_eq!(calls().len(), 0);

    let lock = std::fs::read(repo.join("Cargo.lock")).unwrap();
    let fresh = fx.dir.join("fresh");
    assert!(build(Some(&fresh)).status.success());
    assert!(build(None).status.success());
    let calls = calls();
    assert_eq!(calls.len(), 2);
    for dir in &calls {
        assert_bytes(&dir.join("Cargo.lock"), &lock);
        let mode = std::fs::metadata(dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
