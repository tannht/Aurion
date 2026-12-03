//! Ambience: an 8-line feedback delay network (FDN) reverb.
//!
//! Householder feedback matrix, per-line one-pole damping and decay gains set
//! from the requested RT60. Delay lengths are mutually prime so the modes do not
//! pile up. All memory is allocated in [`Reverb::new`].

use crate::StereoProcessor;
use crate::util::{DelayLine, Smoother};

const LINES: usize = 8;
/// Line lengths in samples at 48 kHz and `size = 1`.
const BASE_LENGTHS: [usize; LINES] = [1031, 1327, 1523, 1801, 2053, 2311, 2633, 2917];
const MAX_PREDELAY_MS: f32 = 100.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReverbSettings {
    /// Wet/dry balance, 0 = dry only, 1 = wet only.
    pub mix: f32,
    /// Time for the tail to decay by 60 dB.
    pub decay_s: f32,
    /// Room size, 0..1 (scales the delay lengths).
    pub size: f32,
    /// Corner frequency of the high-frequency damping in the tail.
    pub damping_hz: f32,
    pub predelay_ms: f32,
}

impl Default for ReverbSettings {
    fn default() -> Self {
        Self {
            mix: 0.2,
            decay_s: 1.2,
            size: 0.6,
            damping_hz: 6000.0,
            predelay_ms: 12.0,
        }
    }
}

pub struct Reverb {
    sample_rate: f32,
    settings: ReverbSettings,
    lines: [DelayLine; LINES],
    feedback: [f32; LINES],
    damp_state: [f32; LINES],
    damp_coeff: f32,
    predelay: DelayLine,
    mix: Smoother,
}

impl Reverb {
    pub fn new(sample_rate: f32, settings: ReverbSettings) -> Self {
        let scale = sample_rate / 48_000.0;
        let lines = BASE_LENGTHS.map(|n| DelayLine::new((n as f32 * scale).ceil() as usize));
        let mut r = Self {
            sample_rate,
            settings,
            lines,
            feedback: [0.0; LINES],
            damp_state: [0.0; LINES],
            damp_coeff: 0.0,
            predelay: DelayLine::new((MAX_PREDELAY_MS * 0.001 * sample_rate).ceil() as usize),
            mix: Smoother::new(settings.mix.clamp(0.0, 1.0), sample_rate, 50.0),
        };
        r.set_settings(settings);
        r
    }

    pub fn set_settings(&mut self, s: ReverbSettings) {
        self.settings = s;
        self.mix.set_target(s.mix.clamp(0.0, 1.0));
        let scale = self.sample_rate / 48_000.0 * (0.25 + 0.75 * s.size.clamp(0.0, 1.0));
        let decay = s.decay_s.max(0.05);
        for (i, line) in self.lines.iter_mut().enumerate() {
            let len = ((BASE_LENGTHS[i] as f32 * scale) as usize).max(1);
            line.set_delay(len);
            let len = line.delay() as f32;
            // Gain per pass so that the loop loses 60 dB in `decay` seconds.
            self.feedback[i] = 10f32.powf(-3.0 * len / (decay * self.sample_rate));
        }
        let fc = s.damping_hz.clamp(500.0, self.sample_rate * 0.45);
        self.damp_coeff = (-2.0 * std::f32::consts::PI * fc / self.sample_rate).exp();
        self.predelay.set_delay(
            (s.predelay_ms.clamp(0.0, MAX_PREDELAY_MS) * 0.001 * self.sample_rate) as usize,
        );
    }

    pub fn settings(&self) -> &ReverbSettings {
        &self.settings
    }

    pub fn is_bypassed(&self) -> bool {
        self.mix.is_settled() && self.mix.current() == 0.0
    }
}

impl StereoProcessor for Reverb {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.is_bypassed() {
            return;
        }
        let c = self.damp_coeff;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let input = self.predelay.process(0.5 * (*l + *r));

            // Read the line outputs first (every line is at least one sample long).
            let mut out = [0.0f32; LINES];
            for (i, line) in self.lines.iter().enumerate() {
                out[i] = line.peek();
            }

            // Damping, decay, then Householder reflection: y = x - (2/N) Σx.
            let mut sum = 0.0;
            for i in 0..LINES {
                let s = &mut self.damp_state[i];
                *s = out[i] * (1.0 - c) + *s * c;
                if s.abs() < 1e-18 {
                    *s = 0.0;
                }
                sum += *s * self.feedback[i];
            }
            let reflect = sum * (2.0 / LINES as f32);
            for (i, line) in self.lines.iter_mut().enumerate() {
                let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
                let fb = self.damp_state[i] * self.feedback[i] - reflect;
                line.process(fb + sign * 0.35 * input);
            }

            let wet_l = 0.35 * (out[0] - out[2] + out[4] - out[6] + 0.5 * (out[1] + out[5]));
            let wet_r = 0.35 * (out[1] - out[3] + out[5] - out[7] + 0.5 * (out[2] + out[6]));
            let mix = self.mix.tick();
            *l += (wet_l - *l) * mix;
            *r += (wet_r - *r) * mix;
        }
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.reset();
        }
        self.predelay.reset();
        self.damp_state = [0.0; LINES];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn tail_energy(decay_s: f32) -> (f32, f32) {
        let settings = ReverbSettings {
            mix: 1.0,
            decay_s,
            ..Default::default()
        };
        let mut rev = Reverb::new(SR, settings);
        let n = (SR * 2.0) as usize;
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        l[0] = 1.0;
        r[0] = 1.0;
        rev.process(&mut l, &mut r);
        let e = |a: usize, b: usize| l[a..b].iter().chain(&r[a..b]).map(|x| x * x).sum::<f32>();
        let q = (SR * 0.25) as usize;
        (e(0, q), e(n - q, n))
    }

    #[test]
    fn impulse_produces_a_decaying_tail() {
        let (early, late) = tail_energy(0.8);
        assert!(early > 0.0);
        assert!(late < early * 1e-3, "early {early} late {late}");
    }

    #[test]
    fn longer_decay_keeps_more_energy() {
        let (_, late_short) = tail_energy(0.5);
        let (_, late_long) = tail_energy(3.0);
        assert!(late_long > late_short * 10.0);
    }

    #[test]
    fn zero_mix_is_bypass() {
        let mut rev = Reverb::new(
            SR,
            ReverbSettings {
                mix: 0.0,
                ..Default::default()
            },
        );
        let mut l = vec![0.25f32; 512];
        let mut r = l.clone();
        rev.process(&mut l, &mut r);
        assert!(l.iter().all(|&x| x == 0.25));
    }
}
