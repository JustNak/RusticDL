#[derive(Debug, Clone)]
pub struct EtaSmoother {
    ema_bps: Option<f64>,
    shown_eta: Option<u64>,
}

impl Default for EtaSmoother {
    fn default() -> Self {
        Self::new()
    }
}

impl EtaSmoother {
    const ALPHA: f64 = 0.22;
    const DISPLAY_ALPHA: f64 = 0.28;
    const RAISE_RATIO: f64 = 1.35;
    const RAISE_FLOOR_SECS: u64 = 8;

    pub fn new() -> Self {
        Self {
            ema_bps: None,
            shown_eta: None,
        }
    }

    pub fn observe(&mut self, instant_bps: u64, remaining: u64) -> (u64, u64) {
        let speed = self.push_speed(instant_bps);
        if remaining == 0 || speed == 0 {
            if remaining == 0 {
                self.shown_eta = Some(0);
            }
            return (speed, self.shown_eta.unwrap_or(0));
        }
        let raw = remaining / speed;
        let eta = self.stabilize(raw);
        (speed, eta)
    }

    pub fn last_speed(&self) -> Option<u64> {
        self.ema_bps.map(|s| s.round() as u64)
    }

    pub fn last_eta(&self) -> Option<u64> {
        self.shown_eta
    }

    /// Drop the displayed rate so the next real sample starts clean.
    ///
    /// A confirmed stall uses this. Leaving the old EMA in place lets another
    /// segment republish it on the next progress tick.
    pub fn clear(&mut self) {
        self.ema_bps = None;
        self.shown_eta = None;
    }

    fn push_speed(&mut self, instant_bps: u64) -> u64 {
        if instant_bps == 0 {
            return self.ema_bps.map(|s| s.round() as u64).unwrap_or(0);
        }
        let sample = instant_bps as f64;
        let ema = match self.ema_bps {
            None => sample,
            Some(prev) => Self::ALPHA * sample + (1.0 - Self::ALPHA) * prev,
        };
        self.ema_bps = Some(ema);
        ema.round().max(1.0) as u64
    }

    fn stabilize(&mut self, raw: u64) -> u64 {
        let shown = match self.shown_eta {
            None | Some(0) => raw,
            Some(prev) => {
                if raw > prev
                    && raw <= prev.saturating_add(Self::RAISE_FLOOR_SECS)
                    && (raw as f64) <= (prev as f64) * Self::RAISE_RATIO
                {
                    prev
                } else {
                    let blended = (prev as f64) * (1.0 - Self::DISPLAY_ALPHA)
                        + (raw as f64) * Self::DISPLAY_ALPHA;
                    blended.round() as u64
                }
            }
        };
        self.shown_eta = Some(shown);
        shown
    }
}

/// Rate to publish for one progress window.
///
/// An empty window leaves speed and ETA unset. It does not feed the smoother
/// a zero and does not refresh the displayed ETA. The job keeps the last
/// rate until a real sample, or until a confirmed stall publishes zero.
pub fn sample_live_speed(
    smoother: &mut EtaSmoother,
    raw_bps: u64,
    remaining: u64,
) -> (Option<u64>, Option<u64>) {
    if raw_bps == 0 {
        return (None, None);
    }
    let (speed, eta) = smoother.observe(raw_bps, remaining);
    (Some(speed), Some(eta))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_eta_secs(speed_bps: u64, remaining: u64) -> u64 {
        if speed_bps == 0 || remaining == 0 {
            0
        } else {
            remaining / speed_bps
        }
    }

    #[test]
    fn first_sample_uses_raw_estimate() {
        let mut s = EtaSmoother::new();
        let (speed, eta) = s.observe(1_000, 10_000);
        assert_eq!(speed, 1_000);
        assert_eq!(eta, 10);
    }

    #[test]
    fn zero_speed_without_history_is_unknown() {
        let mut s = EtaSmoother::new();
        assert_eq!(s.observe(0, 10_000), (0, 0));
    }

    #[test]
    fn remaining_zero_is_done() {
        let mut s = EtaSmoother::new();
        s.observe(1_000, 10_000);
        let (_, eta) = s.observe(1_000, 0);
        assert_eq!(eta, 0);
    }

    #[test]
    fn single_empty_window_does_not_collapse_ema() {
        let mut s = EtaSmoother::new();
        s.observe(2_000, 20_000);
        let (speed, eta) = s.observe(0, 18_000);
        assert!(speed > 0, "EMA should survive one empty window");
        assert!(eta > 0);
    }

    #[test]
    fn empty_window_leaves_speed_and_eta_unset() {
        let mut smoother = EtaSmoother::new();
        let (first_speed, first_eta) = sample_live_speed(&mut smoother, 109_000, 1_000_000);
        assert_eq!(first_speed, Some(109_000));
        assert_eq!(first_eta, Some(9));
        // A remaining this large would move the displayed ETA if observe(0) ran.
        let (speed, eta) = sample_live_speed(&mut smoother, 0, 10_000_000);
        assert_eq!(speed, None);
        assert_eq!(eta, None);
        assert_eq!(smoother.last_speed(), Some(109_000));
        assert_eq!(smoother.last_eta(), Some(9));
    }

    #[test]
    fn empty_window_without_history_omits_speed() {
        let mut smoother = EtaSmoother::new();
        let (speed, eta) = sample_live_speed(&mut smoother, 0, 900_000);
        assert_eq!(speed, None);
        assert_eq!(eta, None);
    }

    #[test]
    fn oscillating_speed_does_not_track_raw_spikes() {
        let mut s = EtaSmoother::new();
        let remaining = 100_000_000u64; // 100 MB
        let mut last = 0u64;
        for speed in [10_000_000u64, 2_000_000, 12_000_000, 1_500_000, 11_000_000] {
            let (_, eta) = s.observe(speed, remaining);
            last = eta;
        }
        let raw_low = raw_eta_secs(1_500_000, remaining);
        let raw_high = raw_eta_secs(12_000_000, remaining);
        assert!(
            last > raw_high && last < raw_low,
            "smoothed {last} should be between raw high {raw_high} and raw low {raw_low}"
        );
    }

    #[test]
    fn small_upward_noise_does_not_raise_display() {
        let mut s = EtaSmoother::new();
        let (_, first) = s.observe(10_000_000, 100_000_000);
        assert_eq!(first, 10);
        let (_, second) = s.observe(2_424_241, 100_000_000);
        assert_eq!(
            second, first,
            "sub-threshold raise should hold the previous ETA"
        );
    }

    #[test]
    fn large_slowdown_does_raise_display() {
        let mut s = EtaSmoother::new();
        s.observe(10_000_000, 100_000_000); // 10s
        let mut eta = 0;
        for _ in 0..8 {
            eta = s.observe(2_000_000, 90_000_000).1;
        }
        assert!(eta > 15, "sustained slowdown should lift ETA, got {eta}");
    }
}
