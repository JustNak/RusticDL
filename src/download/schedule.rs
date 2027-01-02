//! Connection health and work-splitting policy for multi-segment transfers.
//!
//! Workers record progress in a [`ConnMonitor`]. One supervisor per transfer
//! samples every monitor on a fixed tick and decides which connections to
//! replace. Decisions compare a connection with its peers, so a link that
//! slows down or drops for everyone is left to the ordinary stall timeout.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use tokio::sync::Notify;

pub(crate) const TICK_MS: u64 = 100;
const BUCKET_MS: u64 = 50;

const BODY_STALL_MS: u64 = 1500;
const HEADER_STALL_MS: u64 = 2000;
const MAX_STALL_EVICTIONS: u32 = 4;
const MAX_EVICTIONS_PER_TRANSFER: u32 = 24;

const OUTLIER_MIN_AGE_MS: u64 = 1000;
const OUTLIER_RATIO: f64 = 8.0;
const OUTLIER_MIN_PEER_BPS: f64 = 128.0 * 1024.0;
const OUTLIER_MIN_ETA_S: f64 = 1.0;
const MAX_OUTLIER_EVICTIONS: u32 = 2;

const COLLAPSE_MIN_BURST: u64 = 256 * 1024;
const COLLAPSE_RATIO: f64 = 6.0;
const COLLAPSE_HOLD_MS: u64 = 600;
const COLLAPSE_MIN_ETA_S: f64 = 1.0;
const MAX_COLLAPSE_TRIALS: u32 = 2;
const TRIAL_TIMEOUT_MS: u64 = 5000;
const MAX_CHUNK_EVICTIONS: u32 = 32;
pub(crate) const MIN_CHUNK: u64 = 256 * 1024;
const MAX_CHUNK: u64 = 64 * 1024 * 1024;

/// Smallest piece a slow tail may be split into.
pub(crate) const MIN_TAIL_PIECE: u64 = 64 * 1024;
const MIN_TAIL_ETA_S: f64 = 0.4;

const PHASE_IDLE: u8 = 0;
const PHASE_HEADERS: u8 = 1;
const PHASE_BODY: u8 = 2;

pub(crate) const EVICT_NONE: u8 = 0;
pub(crate) const EVICT_STALL: u8 = 1;
pub(crate) const EVICT_OUTLIER: u8 = 2;
pub(crate) const EVICT_COLLAPSE: u8 = 3;

/// Shared clock for one transfer, in milliseconds since it started.
#[derive(Clone, Copy)]
pub(crate) struct Clock(Instant);

impl Default for Clock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock {
    pub(crate) fn now_ms(&self) -> u64 {
        // Offset so that 0 can mean "never".
        self.0.elapsed().as_millis() as u64 + 1
    }
}

/// What a worker publishes about the connection serving one segment.
#[derive(Default)]
pub(crate) struct ConnMonitor {
    phase: AtomicU8,
    /// Epoch in the high bits, bumped for every new request so the supervisor
    /// resets its samples, and the eviction reason for that epoch in the low
    /// byte. One word, so a verdict can only land on the request it judged.
    epoch: AtomicU64,
    since_ms: AtomicU64,
    /// When the first body byte arrived; 0 until then.
    first_byte_ms: AtomicU64,
    last_byte_ms: AtomicU64,
    bytes: AtomicU64,
    /// Bytes received in the current and the best 50 ms bucket.
    bucket: AtomicU64,
    bucket_bytes: AtomicU64,
    best_bucket: AtomicU64,
    /// Offset in this response where fast delivery last happened.
    burst_end: AtomicU64,
    /// Bytes read before this time were buffered earlier and say nothing
    /// about the connection's speed.
    unmeasured: AtomicU64,
    /// Smoothed bytes/s of this connection; 0 while unknown.
    rate: AtomicU64,
    evicted: Notify,
    /// An open body takes this segment over. Unlike a verdict it outlives
    /// the request it was raised for.
    recalled: AtomicBool,
    recall: Notify,
    /// State that survives across requests for the same segment.
    history: Mutex<History>,
    sample: Mutex<Sample>,
}

#[derive(Default, Clone, Copy)]
struct History {
    stall_evictions: u32,
    outlier_evictions: u32,
    /// Collapse rate seen before a trial reconnect.
    trial_floor: Option<f64>,
    trial_burst: u64,
    trials_failed: bool,
}

#[derive(Default, Clone, Copy)]
struct Sample {
    epoch: u64,
    last_bytes: u64,
    last_ms: u64,
    rate: f64,
    /// The sampling window has been moved to the first byte.
    started: bool,
    peak: f64,
    burst: u64,
    window_ms: u64,
    window_bytes: u64,
    collapsed_since: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl ConnMonitor {
    fn reset(&self, phase: u8, now: u64) {
        let next = (self.epoch() + 1) << 8;
        self.epoch.store(next, Ordering::SeqCst);
        self.first_byte_ms.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        self.bucket.store(0, Ordering::Relaxed);
        self.bucket_bytes.store(0, Ordering::Relaxed);
        self.best_bucket.store(0, Ordering::Relaxed);
        self.burst_end.store(0, Ordering::Relaxed);
        self.unmeasured.store(0, Ordering::Relaxed);
        self.rate.store(0, Ordering::Relaxed);
        self.since_ms.store(now, Ordering::Relaxed);
        self.last_byte_ms.store(now, Ordering::Relaxed);
        self.phase.store(phase, Ordering::SeqCst);
    }

    pub(crate) fn begin_request(&self, now: u64) {
        self.reset(PHASE_HEADERS, now);
    }

    pub(crate) fn begin_body(&self, now: u64) {
        self.reset(PHASE_BODY, now);
    }

    /// A response that sat open before anyone read it.
    pub(crate) fn begin_buffered_body(&self, now: u64) {
        self.reset(PHASE_BODY, now);
        self.unmeasured.store(now + 150, Ordering::Relaxed);
    }

    pub(crate) fn idle(&self) {
        self.phase.store(PHASE_IDLE, Ordering::SeqCst);
        self.rate.store(0, Ordering::Relaxed);
    }

    pub(crate) fn forget(&self) {
        self.idle();
        *lock(&self.history) = History::default();
    }

    /// Only the owning worker calls this.
    pub(crate) fn on_bytes(&self, n: u64, now: u64) {
        if self.bytes.load(Ordering::Relaxed) == 0 {
            self.first_byte_ms.store(now, Ordering::Relaxed);
        }
        let total = self.bytes.fetch_add(n, Ordering::Relaxed) + n;
        self.last_byte_ms.store(now, Ordering::Relaxed);
        if now < self.unmeasured.load(Ordering::Relaxed) {
            return;
        }
        let bucket = now / BUCKET_MS;
        if self.bucket.load(Ordering::Relaxed) != bucket {
            self.bucket.store(bucket, Ordering::Relaxed);
            self.bucket_bytes.store(0, Ordering::Relaxed);
        }
        let in_bucket = self.bucket_bytes.fetch_add(n, Ordering::Relaxed) + n;
        let best = self
            .best_bucket
            .fetch_max(in_bucket, Ordering::Relaxed)
            .max(in_bucket);
        if in_bucket * 4 >= best {
            self.burst_end.store(total, Ordering::Relaxed);
        }
    }

    /// Close out a response. A trial whose response ended before the
    /// supervisor judged it is judged here.
    pub(crate) fn end_body(&self, sup: &Supervisor, now: u64) {
        // Same lock order as `Supervisor::tick`.
        let mut st = lock(&sup.inner);
        let mut history = lock(&self.history);
        if let Some(floor) = history.trial_floor.take() {
            let age = now.saturating_sub(self.body_start()).max(1);
            let avg = self.bytes.load(Ordering::Relaxed) as f64 * 1000.0 / age as f64;
            if st.chunking == Chunking::Trial {
                if avg >= floor * 3.0 {
                    enable_chunking(&sup.chunk, &mut st, history.trial_burst);
                } else {
                    st.chunking = Chunking::Off;
                }
            }
        }
        self.idle();
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst) >> 8
    }

    pub(crate) fn should_evict(&self) -> bool {
        self.reason() != EVICT_NONE
    }

    pub(crate) fn reason(&self) -> u8 {
        (self.epoch.load(Ordering::SeqCst) & 0xff) as u8
    }

    /// When this response started delivering, or when its headers arrived.
    fn body_start(&self) -> u64 {
        match self.first_byte_ms.load(Ordering::Relaxed) {
            0 => self.since_ms.load(Ordering::Relaxed),
            first => first,
        }
    }

    /// Milliseconds between the headers and the first body byte.
    pub(crate) fn first_byte_gap(&self) -> u64 {
        self.body_start()
            .saturating_sub(self.since_ms.load(Ordering::Relaxed))
    }

    /// This response has delivered at least one byte.
    pub(crate) fn has_data(&self) -> bool {
        self.is_streaming() && self.bytes.load(Ordering::Relaxed) > 0
    }

    /// This response delivered bytes after `since`.
    pub(crate) fn delivered_after(&self, since: u64) -> bool {
        self.has_data() && self.last_byte_ms.load(Ordering::Relaxed) > since
    }

    pub(crate) fn rate(&self) -> f64 {
        self.rate.load(Ordering::Relaxed) as f64
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == PHASE_BODY
    }

    pub(crate) fn is_connecting(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == PHASE_HEADERS
    }

    fn request_eviction(&self, epoch: u64, reason: u8) {
        if self.epoch() != epoch {
            return;
        }
        #[cfg(test)]
        tests::between_check_and_store(self);
        let verdict = (epoch << 8) | u64::from(reason);
        if self
            .epoch
            .compare_exchange(epoch << 8, verdict, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.evicted.notify_waiters();
        }
    }

    /// Ask the owner to give up this segment before it has an answer.
    pub(crate) fn recall(&self) {
        if !self.recalled.swap(true, Ordering::SeqCst) {
            self.recall.notify_waiters();
        }
    }

    pub(crate) fn is_recalled(&self) -> bool {
        self.recalled.load(Ordering::SeqCst)
    }

    pub(crate) fn clear_recall(&self) {
        self.recalled.store(false, Ordering::SeqCst);
    }

    /// Resolves once the owner is asked to give up this segment.
    pub(crate) async fn recalled(&self) {
        loop {
            let mut notified = std::pin::pin!(self.recall.notified());
            notified.as_mut().enable();
            if self.is_recalled() {
                return;
            }
            notified.await;
        }
    }

    /// Resolves once the supervisor gives up on the pending request.
    pub(crate) async fn eviction(&self) {
        loop {
            let mut notified = std::pin::pin!(self.evicted.notified());
            notified.as_mut().enable();
            if self.should_evict() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Chunking {
    #[default]
    Off,
    Trial,
    On(u64),
    Disabled,
}

/// Transfer-wide supervisor state.
#[derive(Default)]
pub(crate) struct Supervisor {
    inner: Mutex<SupervisorState>,
    chunk: AtomicU64,
    peer_rate: AtomicU64,
    ttfb_ms: AtomicU64,
    gap_ms: AtomicU64,
}

#[derive(Default)]
struct SupervisorState {
    evictions: u32,
    chunking: Chunking,
    trials: u32,
    trial_started: u64,
    chunk_evictions: u32,
    /// (time, cumulative bytes) over the last few seconds.
    progress: Vec<(u64, u64)>,
    cumulative: u64,
    last_total: Option<u64>,
}

pub(crate) struct Observed<'a> {
    pub(crate) monitor: &'a ConnMonitor,
    pub(crate) remaining: u64,
}

fn backoff(base: u64, n: u32) -> u64 {
    base.saturating_mul(1 << n.min(5))
}

impl Supervisor {
    pub(crate) fn note_ttfb(&self, ms: u64) {
        let ms = ms.max(1);
        let prev = self.ttfb_ms.load(Ordering::Relaxed);
        let next = if prev == 0 { ms } else { (prev * 3 + ms) / 4 };
        self.ttfb_ms.store(next.max(1), Ordering::Relaxed);
    }

    /// Time a host holds back the body after sending headers.
    pub(crate) fn note_gap(&self, ms: u64) {
        let ms = ms.max(1);
        let prev = self.gap_ms.load(Ordering::Relaxed);
        let next = if prev == 0 { ms } else { (prev + ms) / 2 };
        self.gap_ms.store(next.max(1), Ordering::Relaxed);
    }

    /// Cost of a new request: headers plus the wait for the first byte.
    pub(crate) fn ttfb_s(&self) -> f64 {
        let ms = self.ttfb_ms.load(Ordering::Relaxed) + self.gap_ms.load(Ordering::Relaxed);
        ms as f64 / 1000.0
    }

    /// Typical rate of one healthy connection in this transfer.
    pub(crate) fn peer_rate(&self) -> f64 {
        self.peer_rate.load(Ordering::Relaxed) as f64
    }

    pub(crate) fn note_rate(&self, rate: f64) {
        if rate <= 0.0 {
            return;
        }
        let prev = self.peer_rate();
        let next = if prev <= 0.0 {
            rate
        } else {
            prev * 0.7 + rate * 0.3
        };
        self.peer_rate.store(next as u64, Ordering::Relaxed);
    }

    /// Request size cap once per-request throttling has been confirmed.
    pub(crate) fn chunk_cap(&self) -> Option<u64> {
        match self.chunk.load(Ordering::Relaxed) {
            0 => None,
            n => Some(n),
        }
    }

    /// Turn chunking off, for example when the host starts rate limiting.
    pub(crate) fn disable_chunking(&self) {
        lock(&self.inner).chunking = Chunking::Disabled;
        self.chunk.store(0, Ordering::Relaxed);
    }

    pub(crate) fn tick(&self, now: u64, total: u64, conns: &[Observed<'_>]) {
        let mut st = lock(&self.inner);
        if let Some(prev) = st.last_total {
            st.cumulative += total.saturating_sub(prev);
        }
        st.last_total = Some(total);
        let cumulative = st.cumulative;
        st.progress.push((now, cumulative));
        st.progress
            .retain(|(t, _)| now.saturating_sub(*t) <= 40_000);
        if st.chunking == Chunking::Trial && now.saturating_sub(st.trial_started) > TRIAL_TIMEOUT_MS
        {
            st.chunking = Chunking::Off;
        }

        let mut views = Vec::with_capacity(conns.len());
        for conn in conns {
            views.push(sample(conn.monitor, now));
        }

        // Reference rate: the upper quartile of live connections, or the
        // remembered rate of connections that already finished.
        let mut rates: Vec<f64> = views
            .iter()
            .filter(|v| v.phase == PHASE_BODY && v.age >= 300 && v.sample.rate > 0.0)
            .map(|v| v.sample.rate)
            .collect();
        rates.sort_by(f64::total_cmp);
        let live_ref = rates.get(rates.len() * 3 / 4).copied().unwrap_or(0.0);
        if rates.len() >= 2 {
            self.note_rate(rates[rates.len() / 2]);
        }
        let reference = live_ref.max(self.peer_rate());

        for (conn, view) in conns.iter().zip(&views) {
            let m = conn.monitor;
            if view.phase == PHASE_IDLE || m.should_evict() || conn.remaining == 0 {
                continue;
            }
            let mut history = lock(&m.history);
            let can_evict = history.stall_evictions < MAX_STALL_EVICTIONS
                && st.evictions < MAX_EVICTIONS_PER_TRANSFER;

            if view.phase == PHASE_HEADERS {
                let ttfb = self.ttfb_ms.load(Ordering::Relaxed);
                let limit = backoff(HEADER_STALL_MS.max(ttfb * 8), history.stall_evictions);
                if can_evict && view.age >= limit && peers_progressed(&st, view.since) {
                    history.stall_evictions += 1;
                    st.evictions += 1;
                    m.request_eviction(view.sample.epoch, EVICT_STALL);
                }
                continue;
            }

            let idle = now.saturating_sub(view.last_byte);
            let usual = if view.bytes == 0 {
                BODY_STALL_MS.max(self.gap_ms.load(Ordering::Relaxed) * 3)
            } else {
                BODY_STALL_MS
            };
            let limit = backoff(usual, history.stall_evictions);
            if can_evict && idle >= limit && peers_progressed(&st, view.last_byte) {
                history.stall_evictions += 1;
                st.evictions += 1;
                m.request_eviction(view.sample.epoch, EVICT_STALL);
                continue;
            }

            let s = view.sample;
            if s.rate <= 0.0 {
                continue;
            }
            let eta = conn.remaining as f64 / s.rate;

            // Did a fresh request bring the burst back?
            if let Some(floor) = history.trial_floor {
                if st.chunking != Chunking::Trial {
                    history.trial_floor = None;
                } else if view.age >= 200 || view.bytes >= history.trial_burst {
                    let avg = view.bytes as f64 * 1000.0 / view.age.max(1) as f64;
                    if avg >= floor * 3.0 {
                        history.trial_floor = None;
                        if st.chunking == Chunking::Trial {
                            enable_chunking(&self.chunk, &mut st, history.trial_burst);
                        }
                    } else if view.age >= 1000 {
                        history.trial_floor = None;
                        if st.chunking == Chunking::Trial {
                            st.chunking = if st.trials >= MAX_COLLAPSE_TRIALS {
                                Chunking::Disabled
                            } else {
                                Chunking::Off
                            };
                        }
                        history.trials_failed = true;
                        continue;
                    }
                }
            }

            let collapsed = s.collapsed_since > 0
                && now.saturating_sub(s.collapsed_since) >= COLLAPSE_HOLD_MS
                && s.burst >= COLLAPSE_MIN_BURST
                && eta >= COLLAPSE_MIN_ETA_S;
            if collapsed {
                match st.chunking {
                    Chunking::Off if st.trials < MAX_COLLAPSE_TRIALS && !history.trials_failed => {
                        st.trials += 1;
                        st.trial_started = now;
                        st.chunking = Chunking::Trial;
                        history.trial_floor = Some(s.rate);
                        history.trial_burst = s.burst;
                        m.request_eviction(view.sample.epoch, EVICT_COLLAPSE);
                        continue;
                    }
                    Chunking::On(chunk) if st.chunk_evictions < MAX_CHUNK_EVICTIONS => {
                        // Responses opened before the cap, or a burst that got
                        // shorter than it. Follow a shorter burst down.
                        st.chunk_evictions += 1;
                        let next = chunk_for(s.burst).min(chunk);
                        st.chunking = Chunking::On(next);
                        self.chunk.store(next, Ordering::Relaxed);
                        m.request_eviction(view.sample.epoch, EVICT_COLLAPSE);
                        continue;
                    }
                    _ => {}
                }
            }

            // While a collapse trial is pending or due, let it decide.
            if s.collapsed_since > 0
                && s.burst >= COLLAPSE_MIN_BURST
                && (st.chunking == Chunking::Trial
                    || (st.chunking == Chunking::Off && !history.trials_failed))
                && now.saturating_sub(s.collapsed_since) < 2000
            {
                continue;
            }
            if view.age >= backoff(OUTLIER_MIN_AGE_MS, history.outlier_evictions)
                && history.outlier_evictions < MAX_OUTLIER_EVICTIONS
                && st.evictions < MAX_EVICTIONS_PER_TRANSFER
                && reference >= OUTLIER_MIN_PEER_BPS
                && s.rate * OUTLIER_RATIO < reference
                && eta >= OUTLIER_MIN_ETA_S
            {
                // A remembered rate alone is not proof that peers are faster
                // now when other live connections are just as slow.
                let others_slow = rates.len() >= 2 && s.rate * OUTLIER_RATIO >= live_ref;
                if !others_slow {
                    history.outlier_evictions += 1;
                    st.evictions += 1;
                    m.request_eviction(view.sample.epoch, EVICT_OUTLIER);
                }
            }
        }
    }
}

fn chunk_for(burst: u64) -> u64 {
    (burst.clamp(MIN_CHUNK, MAX_CHUNK) / 65536) * 65536
}

fn enable_chunking(cell: &AtomicU64, st: &mut SupervisorState, burst: u64) {
    let chunk = chunk_for(burst);
    st.chunking = Chunking::On(chunk);
    cell.store(chunk, Ordering::Relaxed);
}

/// True when other connections delivered data after `since`.
fn peers_progressed(st: &SupervisorState, since: u64) -> bool {
    // Start one tick late so bytes this connection delivered just before it
    // went quiet are not counted as peer progress.
    let Some((_, base)) = st.progress.iter().find(|(t, _)| *t > since + TICK_MS) else {
        return false;
    };
    st.cumulative.saturating_sub(*base) >= 16 * 1024
}

struct View {
    phase: u8,
    since: u64,
    age: u64,
    last_byte: u64,
    bytes: u64,
    sample: Sample,
}

fn sample(m: &ConnMonitor, now: u64) -> View {
    let phase = m.phase.load(Ordering::SeqCst);
    let epoch = m.epoch();
    let since = m.since_ms.load(Ordering::Relaxed);
    let bytes = m.bytes.load(Ordering::Relaxed);
    let first = m.first_byte_ms.load(Ordering::Relaxed);
    let last_byte = m.last_byte_ms.load(Ordering::Relaxed);
    let mut s = lock(&m.sample);
    if s.epoch != epoch {
        *s = Sample {
            epoch,
            last_ms: since,
            window_ms: since,
            ..Default::default()
        };
    }
    // Nothing is known about a connection's speed before its first byte.
    let measuring = phase == PHASE_BODY && bytes > 0;
    let since = if measuring { first.max(since) } else { since };
    if measuring && !s.started {
        s.started = true;
        s.last_ms = since;
        s.window_ms = since;
    }
    let dt = now.saturating_sub(s.last_ms);
    if measuring && dt >= TICK_MS / 2 {
        let delta = bytes.saturating_sub(s.last_bytes);
        let inst = delta as f64 * 1000.0 / dt as f64;
        s.rate = if s.last_ms == since {
            inst
        } else {
            s.rate * 0.6 + inst * 0.4
        };
        s.last_bytes = bytes;
        s.last_ms = now;

        // Collapse is judged on 300 ms windows so bursty delivery is ignored.
        let bucket_rate = m.best_bucket.load(Ordering::Relaxed) as f64 * 1000.0 / BUCKET_MS as f64;
        // A single bucket overstates the rate; halve it before comparing.
        s.peak = s.peak.max(bucket_rate / 2.0);
        let span = now.saturating_sub(s.window_ms);
        if span >= 300 {
            let window = bytes.saturating_sub(s.window_bytes) as f64 * 1000.0 / span as f64;
            if s.window_ms >= m.unmeasured.load(Ordering::Relaxed) {
                s.peak = s.peak.max(window);
            }
            if window * COLLAPSE_RATIO < s.peak {
                if s.collapsed_since == 0 {
                    s.collapsed_since = s.window_ms;
                    s.burst = m.burst_end.load(Ordering::Relaxed);
                }
            } else {
                s.collapsed_since = 0;
            }
            s.window_ms = now;
            s.window_bytes = bytes;
        }
        if now.saturating_sub(since) >= 200 && m.epoch() == epoch {
            m.rate.store(s.rate.max(1.0) as u64, Ordering::Relaxed);
        }
    }
    View {
        phase,
        since,
        age: now.saturating_sub(since),
        last_byte,
        bytes,
        sample: *s,
    }
}

/// How many bytes the current owner keeps when `remaining` is split with a
/// thief expected to run at `thief` bytes/s. `None` declines the split.
/// Without both rates, large remainders are halved as before.
pub(crate) fn split_keep(
    remaining: u64,
    victim: f64,
    thief: f64,
    setup_s: f64,
    classic_min: u64,
) -> Option<u64> {
    if victim <= 0.0 || thief <= 0.0 {
        return (remaining >= classic_min).then_some(remaining / 2);
    }
    let eta = remaining as f64 / victim;
    let setup = setup_s.max(0.02);
    if remaining < classic_min {
        // Small tails are only worth another request when they are slow.
        if remaining < 2 * MIN_TAIL_PIECE || eta < MIN_TAIL_ETA_S.max(setup * 4.0) {
            return None;
        }
    } else if eta < setup * 2.0 {
        return None;
    }
    // Both sides should finish together: keep/victim = setup + (rem-keep)/thief.
    let keep = (remaining as f64 + thief * setup) * victim / (victim + thief);
    let floor = min_piece(remaining, classic_min);
    Some((keep as u64).clamp(floor, remaining - floor))
}

/// Smallest share either side of a rate-aware split may get.
pub(crate) fn min_piece(remaining: u64, classic_min: u64) -> u64 {
    if remaining >= classic_min {
        (classic_min / 8).max(MIN_TAIL_PIECE)
    } else {
        MIN_TAIL_PIECE / 2
    }
}

/// Whether a claimed remainder could still become worth stealing.
pub(crate) fn worth_waiting(remaining: u64, victim: f64, setup_s: f64, classic_min: u64) -> bool {
    if remaining >= classic_min {
        return true;
    }
    remaining >= 2 * MIN_TAIL_PIECE
        && (victim <= 0.0
            || remaining as f64 / victim >= MIN_TAIL_ETA_S.max(setup_s.max(0.02) * 4.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_without_rates_halves() {
        assert_eq!(split_keep(4 << 20, 0.0, 0.0, 0.0, 1 << 20), Some(2 << 20));
        assert_eq!(split_keep(512 << 10, 0.0, 0.0, 0.0, 1 << 20), None);
    }

    #[test]
    fn split_gives_slow_victim_less() {
        let keep = split_keep(8 << 20, 100_000.0, 10_000_000.0, 0.05, 1 << 20).unwrap();
        assert!(keep < 1 << 20, "{keep}");
    }

    #[test]
    fn small_tail_splits_only_when_slow() {
        assert!(split_keep(512 << 10, 50_000.0, 5_000_000.0, 0.02, 1 << 20).is_some());
        assert!(split_keep(512 << 10, 50_000_000.0, 50_000_000.0, 0.02, 1 << 20).is_none());
    }

    fn run(sup: &Supervisor, conns: &[(ConnMonitor, u64)], from: u64, to: u64, total: &mut u64) {
        let mut now = from;
        while now <= to {
            for (m, per_tick) in conns {
                if *per_tick > 0 {
                    m.on_bytes(*per_tick, now);
                    *total += per_tick;
                }
            }
            let obs: Vec<_> = conns
                .iter()
                .map(|(monitor, _)| Observed {
                    monitor,
                    remaining: 100 << 20,
                })
                .collect();
            sup.tick(now, *total, &obs);
            now += TICK_MS;
        }
    }

    fn pair(a: u64, b: u64) -> Vec<(ConnMonitor, u64)> {
        let conns = vec![(ConnMonitor::default(), a), (ConnMonitor::default(), b)];
        for (m, _) in &conns {
            m.begin_body(1);
        }
        conns
    }

    #[test]
    fn stalled_connection_is_evicted_only_if_peers_progress() {
        let sup = Supervisor::default();
        let conns = pair(0, 100_000);
        let mut total = 0;
        run(&sup, &conns, 100, 2500, &mut total);
        assert_eq!(conns[0].0.reason(), EVICT_STALL);
        assert_eq!(conns[1].0.reason(), EVICT_NONE);

        let sup = Supervisor::default();
        let conns = pair(0, 0);
        run(&sup, &conns, 100, 10_000, &mut total);
        assert_eq!(conns[0].0.reason(), EVICT_NONE);
    }

    #[test]
    fn chunking_needs_a_confirmed_burst() {
        let sup = Supervisor::default();
        let mut conns = pair(100_000, 0);
        conns.truncate(1);
        let mut total = 0;
        run(&sup, &conns, 100, 1000, &mut total);
        conns[0].1 = 2_000;
        run(&sup, &conns, 1100, 3000, &mut total);
        assert_eq!(conns[0].0.reason(), EVICT_COLLAPSE);
        assert_eq!(sup.chunk_cap(), None);
        conns[0].0.begin_body(3000);
        conns[0].1 = 100_000;
        run(&sup, &conns, 3100, 3400, &mut total);
        assert!(sup.chunk_cap().is_some());
    }

    #[test]
    fn link_wide_slowdown_does_not_enable_chunking() {
        let sup = Supervisor::default();
        let mut conns = pair(100_000, 0);
        conns.truncate(1);
        let mut total = 0;
        run(&sup, &conns, 100, 1000, &mut total);
        conns[0].1 = 2_000;
        run(&sup, &conns, 1100, 3000, &mut total);
        assert_eq!(conns[0].0.reason(), EVICT_COLLAPSE);
        conns[0].0.begin_body(3000);
        run(&sup, &conns, 3100, 6000, &mut total);
        assert_eq!(sup.chunk_cap(), None);
    }

    thread_local! {
        static RACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// The owning worker starts its next request inside the window.
    pub(super) fn between_check_and_store(m: &ConnMonitor) {
        if RACE.with(|r| r.replace(false)) {
            m.begin_request(2);
        }
    }

    #[test]
    fn l3_stale_eviction_never_hits_next_request() {
        let m = ConnMonitor::default();
        m.begin_request(1);
        let epoch = m.epoch();
        RACE.with(|r| r.set(true));
        m.request_eviction(epoch, EVICT_STALL);
        between_check_and_store(&m);
        assert!(!m.should_evict());
        assert_eq!(m.reason(), EVICT_NONE);
        let epoch = m.epoch();
        m.request_eviction(epoch, EVICT_OUTLIER);
        assert!(m.should_evict());
        assert_eq!(m.reason(), EVICT_OUTLIER);
    }

    #[test]
    fn no_rate_before_the_first_byte() {
        let sup = Supervisor::default();
        let mut conns = pair(0, 0);
        let mut total = 0;
        run(&sup, &conns, 100, 800, &mut total);
        assert_eq!(conns[0].0.rate(), 0.0);
        conns[0].1 = 100_000;
        run(&sup, &conns, 900, 1000, &mut total);
        assert_eq!(conns[0].0.rate(), 0.0);
        run(&sup, &conns, 1100, 1200, &mut total);
        assert!(conns[0].0.rate() > 900_000.0, "{}", conns[0].0.rate());
    }
}
