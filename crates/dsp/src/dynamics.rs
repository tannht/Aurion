//! Dynamics processors: a feed-forward compressor (night mode) and a look-ahead
//! brick-wall limiter used at the end of the chain.

use crate::StereoProcessor;
use crate::util::{Smoother, db_to_gain, gain_to_db, time_coeff};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detector {
    /// Instantaneous peak of both channels.
    Peak,
    /// Mean-square level over ~10 ms, closer to perceived loudness.
    Rms,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompressorSettings {
    pub threshold_db: f32,
    /// Compression ratio (≥ 1).
    pub ratio: f32,
    /// Width of the soft knee in dB (0 = hard knee).
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
    pub detector: Detector,
}

impl CompressorSettings {
    /// Gentle loudness levelling for late-night listening: loud passages are
    /// pulled down and quiet ones brought up by the make-up gain.
    pub fn night_mode() -> Self {
        Self {
            threshold_db: -30.0,
            ratio: 4.0,
            knee_db: 8.0,
            attack_ms: 5.0,
            release_ms: 250.0,
            makeup_db: 8.0,
            detector: Detector::Rms,
        }
    }

    /// Static gain change in dB (≤ 0) for an input level in dB.
    pub fn gain_reduction_db(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        let slope = 1.0 / self.ratio.max(1.0) - 1.0;
        let knee = self.knee_db.max(0.0);
        if 2.0 * over <= -knee {
            0.0
        } else if knee > 0.0 && 2.0 * over.abs() <= knee {
            slope * (over + knee * 0.5).powi(2) / (2.0 * knee)
        } else {
            slope * over
        }
    }
}

/// Stereo-linked feed-forward compressor with a smoothed on/off amount.
pub struct Compressor {
    sample_rate: f32,
    settings: CompressorSettings,
    attack: f32,
    release: f32,
    rms_coeff: f32,
    mean_sq: f32,
    reduction_db: f32,
    amount: Smoother,
}

impl Compressor {
    pub fn new(sample_rate: f32, settings: CompressorSettings) -> Self {
        let mut c = Self {
            sample_rate,
            settings,
            attack: 0.0,
            release: 0.0,
            rms_coeff: time_coeff(sample_rate, 10.0),
            mean_sq: 0.0,
            reduction_db: 0.0,
            amount: Smoother::new(1.0, sample_rate, 20.0),
        };
        c.set_settings(settings);
        c
    }

    pub fn set_settings(&mut self, settings: CompressorSettings) {
        self.settings = settings;
        self.attack = time_coeff(self.sample_rate, settings.attack_ms);
        self.release = time_coeff(self.sample_rate, settings.release_ms);
    }

    pub fn settings(&self) -> &CompressorSettings {
        &self.settings
    }

    /// Fade the effect in or out (bypass without clicks).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.amount.set_target(if enabled { 1.0 } else { 0.0 });
    }

    pub fn is_bypassed(&self) -> bool {
        self.amount.is_settled() && self.amount.current() == 0.0
    }

    /// Current gain reduction in dB (≤ 0), for metering.
    pub fn gain_reduction_db(&self) -> f32 {
        self.reduction_db
    }
}

impl StereoProcessor for Compressor {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.is_bypassed() {
            return;
        }
        let s = self.settings;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let level_db = match s.detector {
                Detector::Peak => gain_to_db(l.abs().max(r.abs())),
                Detector::Rms => {
                    let sq = 0.5 * (*l * *l + *r * *r);
                    self.mean_sq = sq + (self.mean_sq - sq) * self.rms_coeff;
                    10.0 * self.mean_sq.max(1e-20).log10()
                }
            };
            let target = s.gain_reduction_db(level_db);
            let coeff = if target < self.reduction_db {
                self.attack
            } else {
                self.release
            };
            self.reduction_db = target + (self.reduction_db - target) * coeff;

            let gain = db_to_gain(self.reduction_db + s.makeup_db);
            let amount = self.amount.tick();
            let g = 1.0 + (gain - 1.0) * amount;
            *l *= g;
            *r *= g;
        }
    }

    fn reset(&mut self) {
        self.mean_sq = 0.0;
        self.reduction_db = 0.0;
    }
}

/// Sliding-window minimum over the last `window` values (monotonic ring deque).
struct SlidingMin {
    idx: Vec<u64>,
    val: Vec<f32>,
    head: usize,
    len: usize,
    window: u64,
    t: u64,
}

impl SlidingMin {
    fn new(window: usize) -> Self {
        let cap = window + 1;
        Self {
            idx: vec![0; cap],
            val: vec![0.0; cap],
            head: 0,
            len: 0,
            window: window as u64,
            t: 0,
        }
    }

    #[inline]
    fn push(&mut self, v: f32) -> f32 {
        let cap = self.val.len();
        while self.len > 0 {
            let back = (self.head + self.len - 1) % cap;
            if self.val[back] >= v {
                self.len -= 1;
            } else {
                break;
            }
        }
        let slot = (self.head + self.len) % cap;
        self.idx[slot] = self.t;
        self.val[slot] = v;
        self.len += 1;
        while self.idx[self.head] + self.window <= self.t {
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        self.t += 1;
        self.val[self.head]
    }

    fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.t = 0;
    }
}

/// Look-ahead brick-wall peak limiter.
///
/// The output never exceeds the ceiling: the gain needed by each sample is held
/// for the look-ahead window and then averaged over the same window, so the gain
/// ramps down smoothly and reaches its target exactly when the peak leaves the
/// delay line. Release is a one-pole recovery.
pub struct Limiter {
    ceiling: f32,
    lookahead: usize,
    release: f32,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    delay_pos: usize,
    min_filter: SlidingMin,
    box_buf: Vec<f32>,
    box_pos: usize,
    box_sum: f64,
    gain: f32,
}

impl Limiter {
    /// `lookahead_ms` is clamped to at least one sample.
    pub fn new(sample_rate: f32, ceiling_db: f32, lookahead_ms: f32, release_ms: f32) -> Self {
        let lookahead = ((lookahead_ms * 0.001 * sample_rate).round() as usize).max(1);
        let window = lookahead + 1;
        Self {
            ceiling: db_to_gain(ceiling_db),
            lookahead,
            release: time_coeff(sample_rate, release_ms),
            delay_l: vec![0.0; lookahead],
            delay_r: vec![0.0; lookahead],
            delay_pos: 0,
            min_filter: SlidingMin::new(window),
            box_buf: vec![1.0; window],
            box_pos: 0,
            box_sum: window as f64,
            gain: 1.0,
        }
    }

    pub fn set_ceiling_db(&mut self, ceiling_db: f32) {
        self.ceiling = db_to_gain(ceiling_db);
    }

    /// Current gain reduction in dB (≤ 0), for metering.
    pub fn gain_reduction_db(&self) -> f32 {
        gain_to_db(self.gain)
    }
}

impl StereoProcessor for Limiter {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let ceiling = self.ceiling;
        let m = self.box_buf.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let peak = l.abs().max(r.abs());
            let required = if peak > ceiling { ceiling / peak } else { 1.0 };
            let held = self.min_filter.push(required);

            self.box_sum += (held - self.box_buf[self.box_pos]) as f64;
            self.box_buf[self.box_pos] = held;
            self.box_pos += 1;
            if self.box_pos == m {
                self.box_pos = 0;
                // Re-sum periodically so floating-point drift cannot accumulate.
                self.box_sum = self.box_buf.iter().map(|&v| v as f64).sum();
            }
            let avg = ((self.box_sum / m as f64) as f32).min(1.0);
            self.gain = if avg < self.gain {
                avg
            } else {
                avg + (self.gain - avg) * self.release
            };

            let dl = std::mem::replace(&mut self.delay_l[self.delay_pos], *l);
            let dr = std::mem::replace(&mut self.delay_r[self.delay_pos], *r);
            self.delay_pos = (self.delay_pos + 1) % self.lookahead;

            // The clamp only guards against rounding; the gain already satisfies the ceiling.
            *l = (dl * self.gain).clamp(-ceiling, ceiling);
            *r = (dr * self.gain).clamp(-ceiling, ceiling);
        }
    }

    fn reset(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.delay_pos = 0;
        self.min_filter.reset();
        self.box_buf.fill(1.0);
        self.box_pos = 0;
        self.box_sum = self.box_buf.len() as f64;
        self.gain = 1.0;
    }

    fn latency_samples(&self) -> usize {
        self.lookahead
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    #[test]
    fn static_curve() {
        let s = CompressorSettings {
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 0.0,
            ..CompressorSettings::night_mode()
        };
        assert_eq!(s.gain_reduction_db(-30.0), 0.0);
        assert!((s.gain_reduction_db(-8.0) - (-9.0)).abs() < 1e-5);
        // Soft knee is continuous at its edges.
        let k = CompressorSettings { knee_db: 10.0, ..s };
        assert!(k.gain_reduction_db(-25.0).abs() < 1e-6);
        assert!((k.gain_reduction_db(-15.0) - s.gain_reduction_db(-15.0)).abs() < 1e-5);
    }

    #[test]
    fn compressor_reduces_loud_signal() {
        let settings = CompressorSettings {
            makeup_db: 0.0,
            ..CompressorSettings::night_mode()
        };
        let mut c = Compressor::new(SR, settings);
        let mut l = vec![0.9f32; 48_000];
        let mut r = l.clone();
        c.process(&mut l, &mut r);
        // Level ≈ -0.9 dB, threshold -30, ratio 4 → about -21 dB of reduction.
        let out_db = gain_to_db(*l.last().unwrap());
        assert!(out_db < -18.0 && out_db > -26.0, "{out_db}");
    }

    #[test]
    fn disabled_compressor_is_transparent() {
        let mut c = Compressor::new(SR, CompressorSettings::night_mode());
        c.set_enabled(false);
        let mut l = vec![0.5f32; 48_000];
        let mut r = l.clone();
        c.process(&mut l, &mut r);
        assert!(c.is_bypassed());
        let mut l2 = vec![0.5f32; 64];
        let mut r2 = l2.clone();
        c.process(&mut l2, &mut r2);
        assert!(l2.iter().all(|&x| x == 0.5));
    }

    #[test]
    fn limiter_never_exceeds_ceiling() {
        let mut lim = Limiter::new(SR, -1.0, 1.5, 50.0);
        let ceiling = db_to_gain(-1.0);
        // Pseudo-random bursts with sharp transients up to +12 dB.
        let mut seed = 12345u32;
        let mut l: Vec<f32> = (0..96_000)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                let env = if (i / 3000) % 2 == 0 { 4.0 } else { 0.2 };
                noise * env
            })
            .collect();
        let mut r: Vec<f32> = l.iter().map(|x| -x * 0.7).collect();
        lim.process(&mut l, &mut r);
        let max = l.iter().chain(&r).fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(max <= ceiling + 1e-6, "{max} > {ceiling}");
    }

    #[test]
    fn limiter_passes_quiet_signal_delayed() {
        let mut lim = Limiter::new(SR, -0.3, 1.0, 50.0);
        let n = lim.latency_samples();
        let input: Vec<f32> = (0..1000).map(|i| 0.5 * (i as f32 * 0.01).sin()).collect();
        let mut l = input.clone();
        let mut r = input.clone();
        lim.process(&mut l, &mut r);
        for i in n..1000 {
            assert!((l[i] - input[i - n]).abs() < 1e-6);
        }
    }

    #[test]
    fn sliding_min_matches_naive() {
        let mut sm = SlidingMin::new(4);
        let data = [5.0, 3.0, 4.0, 6.0, 7.0, 8.0, 2.0, 9.0, 9.0, 9.0, 9.0, 1.0];
        for (i, &v) in data.iter().enumerate() {
            let got = sm.push(v);
            let lo = i.saturating_sub(3);
            let want = data[lo..=i].iter().cloned().fold(f32::MAX, f32::min);
            assert_eq!(got, want, "at {i}");
        }
    }
}
