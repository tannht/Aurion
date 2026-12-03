//! Binaural "3D" virtualizer for headphones.
//!
//! Aurion's own design, built from textbook techniques:
//!
//! ```text
//! L,R ─► LR4 crossover ─┬─ low  ──────────────────────────────► (direct, mono-safe bass)
//!                       └─ high ─┬─ L − (1−cos θ)·mid ─► front-left speaker  (HRIR ±30°)
//!                                ├─ R − (1−cos θ)·mid ─► front-right speaker
//!                                ├─ sin θ·mid, mid = (L+R)/2 ─► centre speaker (HRIR 0°)
//!                                └─ side = (L−R)/2 ─ delay ─ low-pass ─► rear pair (HRIR ±110°)
//! ```
//!
//! The centre speaker anchors centre-panned content (voices) in front instead of
//! leaving it as a phantom image between two HRIRs, which colours it. Side
//! content (L = −R) has no mid and passes through the front pair unchanged.
//!
//! Each virtual speaker is convolved with its HRIR pair and summed per ear. Bass
//! skips the HRIRs so it keeps its weight; the rear pair carries only the
//! decorrelated difference signal, which widens the image without smearing the
//! centre. `intensity` cross-fades between the dry signal and the virtualized one
//! (both paths share the same latency).

use crate::StereoProcessor;
use crate::biquad::{Biquad, Coefficients, FilterKind};
use crate::convolver::Convolver;
use crate::crossover::LinkwitzRiley;
use crate::hrtf::{self, Hrir};
use crate::util::{DelayLine, Smoother, db_to_gain};

/// HRIRs for the four virtual speakers.
#[derive(Clone, Debug)]
pub struct HrirSet {
    pub front_left: Hrir,
    pub front_right: Hrir,
    pub rear_left: Hrir,
    pub rear_right: Hrir,
    pub center: Hrir,
}

impl HrirSet {
    pub const FRONT_AZIMUTH_DEG: f32 = 30.0;
    pub const REAR_AZIMUTH_DEG: f32 = 110.0;

    /// Speakers at 0°, ±30° and ±110° (ITU-R BS.775 layout) from the spherical-head model.
    pub fn spherical_head(sample_rate: f32) -> Self {
        let len = ((sample_rate / 48_000.0) * 128.0).ceil() as usize;
        let h = |az| hrtf::spherical_head(sample_rate, az, len);
        Self {
            front_left: h(-Self::FRONT_AZIMUTH_DEG),
            front_right: h(Self::FRONT_AZIMUTH_DEG),
            rear_left: h(-Self::REAR_AZIMUTH_DEG),
            rear_right: h(Self::REAR_AZIMUTH_DEG),
            center: h(0.0),
        }
    }

    /// In processing order: FL, FR, RL, RR, C.
    fn speakers(&self) -> [&Hrir; 5] {
        [
            &self.front_left,
            &self.front_right,
            &self.rear_left,
            &self.rear_right,
            &self.center,
        ]
    }

    /// Scale factor that gives a centre-panned source unit energy at each ear.
    fn normalization(&self) -> f32 {
        let n = self.front_left.left.len().max(self.front_right.left.len());
        let energy: f32 = (0..n)
            .map(|i| {
                let s = self.front_left.left.get(i).unwrap_or(&0.0)
                    + self.front_right.left.get(i).unwrap_or(&0.0);
                s * s
            })
            .sum();
        if energy > 0.0 {
            energy.sqrt().recip()
        } else {
            1.0
        }
    }

    /// Scale factor that gives a source on the centre speaker unit energy at each ear,
    /// so moving a voice from the front pair to the centre keeps its level.
    fn center_normalization(&self) -> f32 {
        let energy: f32 = self.center.left.iter().map(|x| x * x).sum();
        if energy > 0.0 {
            energy.sqrt().recip()
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualizerSettings {
    /// 0 = untouched stereo, 1 = fully virtualized.
    pub intensity: f32,
    /// Level of the synthesized rear speakers.
    pub rear_level_db: f32,
    /// Content below this frequency bypasses the HRIRs.
    pub bass_crossover_hz: f32,
    /// How far the mid (L+R) signal is panned onto the centre speaker, 0..1
    /// (θ = amount·90° in an equal-power pan).
    pub center_amount: f32,
}

impl Default for VirtualizerSettings {
    fn default() -> Self {
        Self {
            intensity: 1.0,
            rear_level_db: -4.0,
            bass_crossover_hz: 120.0,
            // Modest: a 0° HRIR is nearly identical at both ears, so a strong
            // centre pulls voices back inside the head.
            center_amount: 0.4,
        }
    }
}

const REAR_DELAY_MS: [f32; 2] = [12.0, 17.0];
const REAR_LOWPASS_HZ: f64 = 6000.0;

pub struct Virtualizer {
    sample_rate: f32,
    block: usize,
    crossover: [LinkwitzRiley; 2],
    /// `[speaker * 2 + ear]` for speakers FL, FR, RL, RR, C and ears L, R.
    conv: Vec<Convolver>,
    rear_delay: [DelayLine; 2],
    rear_lowpass: [Biquad; 2],
    dry_delay: [DelayLine; 2],
    bass_delay: [DelayLine; 2],
    intensity: Smoother,
    rear_gain: Smoother,
    center: Smoother,
    low: [Vec<f32>; 2],
    high: [Vec<f32>; 2],
    source: Vec<f32>,
    tmp: Vec<f32>,
    wet: [Vec<f32>; 2],
    convolving: bool,
}

impl Virtualizer {
    /// `partition` is the FFT partition size; it is also the added latency.
    pub fn new(
        sample_rate: f32,
        hrirs: &HrirSet,
        settings: VirtualizerSettings,
        partition: usize,
    ) -> Self {
        let k = hrirs.normalization();
        let kc = hrirs.center_normalization();
        let conv = hrirs
            .speakers()
            .into_iter()
            .enumerate()
            .flat_map(|(i, h)| {
                let mut h = h.clone();
                h.scale(if i == 4 { kc } else { k });
                [
                    Convolver::new(&h.left, partition),
                    Convolver::new(&h.right, partition),
                ]
            })
            .collect();
        let rear_lp = Coefficients::design(
            FilterKind::LowPass,
            sample_rate as f64,
            REAR_LOWPASS_HZ,
            std::f64::consts::FRAC_1_SQRT_2,
            0.0,
        );
        let ms = |ms: f32| (ms * 0.001 * sample_rate).round() as usize;
        let scratch = || vec![0.0f32; partition];
        let mut v = Self {
            sample_rate,
            block: partition,
            crossover: [
                LinkwitzRiley::new(sample_rate, settings.bass_crossover_hz),
                LinkwitzRiley::new(sample_rate, settings.bass_crossover_hz),
            ],
            conv,
            rear_delay: REAR_DELAY_MS.map(|d| DelayLine::new(ms(d))),
            rear_lowpass: [Biquad::new(rear_lp); 2],
            dry_delay: [DelayLine::new(partition), DelayLine::new(partition)],
            bass_delay: [DelayLine::new(partition), DelayLine::new(partition)],
            intensity: Smoother::new(settings.intensity, sample_rate, 50.0),
            rear_gain: Smoother::new(db_to_gain(settings.rear_level_db), sample_rate, 50.0),
            center: Smoother::new(settings.center_amount.clamp(0.0, 1.0), sample_rate, 50.0),
            low: [scratch(), scratch()],
            high: [scratch(), scratch()],
            source: scratch(),
            tmp: scratch(),
            wet: [scratch(), scratch()],
            convolving: settings.intensity > 0.0,
        };
        v.set_settings(settings);
        v
    }

    pub fn set_settings(&mut self, s: VirtualizerSettings) {
        self.intensity.set_target(s.intensity.clamp(0.0, 1.0));
        self.rear_gain.set_target(db_to_gain(s.rear_level_db));
        self.center.set_target(s.center_amount.clamp(0.0, 1.0));
        for x in &mut self.crossover {
            x.set_frequency(self.sample_rate, s.bass_crossover_hz);
        }
    }

    fn process_chunk(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        for (ch, buf) in [&*left, &*right].into_iter().enumerate() {
            for (i, &x) in buf.iter().enumerate() {
                let (lo, hi) = self.crossover[ch].split(x);
                self.low[ch][i] = lo;
                self.high[ch][i] = hi;
            }
        }

        let active = !(self.intensity.is_settled() && self.intensity.current() == 0.0);
        if active && !self.convolving {
            for c in &mut self.conv {
                c.reset();
            }
        }
        self.convolving = active;

        // Chunks are at most one partition long, so per-chunk steps of a 50 ms ramp are inaudible.
        let rear = self.rear_gain.skip(n);
        // Equal-power pan of the mid between the front pair and the centre: the two
        // paths are nearly uncorrelated at the ear, so they add in power.
        let theta = self.center.skip(n) * std::f32::consts::FRAC_PI_2;
        let (keep, to_center) = (theta.cos(), theta.sin());
        if active {
            for w in &mut self.wet {
                w[..n].fill(0.0);
            }
            for speaker in 0..5 {
                match speaker {
                    0 | 1 => {
                        for i in 0..n {
                            let mid = 0.5 * (self.high[0][i] + self.high[1][i]);
                            self.source[i] = self.high[speaker][i] - (1.0 - keep) * mid;
                        }
                    }
                    4 => {
                        for i in 0..n {
                            self.source[i] = to_center * 0.5 * (self.high[0][i] + self.high[1][i]);
                        }
                    }
                    _ => {
                        let r = speaker - 2;
                        let sign = if r == 0 { 0.5 * rear } else { -0.5 * rear };
                        for i in 0..n {
                            let side = sign * (self.high[0][i] - self.high[1][i]);
                            let delayed = self.rear_delay[r].process(side);
                            self.source[i] = self.rear_lowpass[r].process_sample(delayed);
                        }
                    }
                }
                for ear in 0..2 {
                    self.conv[speaker * 2 + ear].process(&self.source[..n], &mut self.tmp[..n]);
                    for (w, t) in self.wet[ear][..n].iter_mut().zip(&self.tmp[..n]) {
                        *w += t;
                    }
                }
            }
        }

        for i in 0..n {
            let intensity = self.intensity.tick();
            for (ch, out) in [&mut *left, &mut *right].into_iter().enumerate() {
                let dry = self.dry_delay[ch].process(self.low[ch][i] + self.high[ch][i]);
                let bass = self.bass_delay[ch].process(self.low[ch][i]);
                out[i] = if active {
                    let wet = bass + self.wet[ch][i];
                    dry + (wet - dry) * intensity
                } else {
                    dry
                };
            }
        }
    }
}

impl StereoProcessor for Virtualizer {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        let mut start = 0;
        while start < n {
            let end = (start + self.block).min(n);
            self.process_chunk(&mut left[start..end], &mut right[start..end]);
            start = end;
        }
    }

    fn reset(&mut self) {
        for c in &mut self.conv {
            c.reset();
        }
        for x in &mut self.crossover {
            x.reset();
        }
        for d in self
            .rear_delay
            .iter_mut()
            .chain(&mut self.dry_delay)
            .chain(&mut self.bass_delay)
        {
            d.reset();
        }
        for b in &mut self.rear_lowpass {
            b.reset();
        }
    }

    fn latency_samples(&self) -> usize {
        self.block
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn noise(n: usize, mut seed: u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect()
    }

    fn energy(x: &[f32]) -> f32 {
        x.iter().map(|v| v * v).sum()
    }

    #[test]
    fn zero_intensity_is_delayed_allpass_of_input() {
        let settings = VirtualizerSettings {
            intensity: 0.0,
            ..Default::default()
        };
        let mut v = Virtualizer::new(SR, &HrirSet::spherical_head(SR), settings, 128);
        let input = noise(4096, 3);
        let (mut l, mut r) = (input.clone(), input.clone());
        v.process(&mut l, &mut r);

        let mut reference = LinkwitzRiley::new(SR, settings.bass_crossover_hz);
        let expected: Vec<f32> = input
            .iter()
            .map(|&x| {
                let (lo, hi) = reference.split(x);
                lo + hi
            })
            .collect();
        let lat = v.latency_samples();
        for i in lat..input.len() {
            assert!((l[i] - expected[i - lat]).abs() < 1e-5);
        }
    }

    #[test]
    fn right_only_source_is_louder_in_right_ear() {
        let mut v = Virtualizer::new(
            SR,
            &HrirSet::spherical_head(SR),
            VirtualizerSettings::default(),
            128,
        );
        let mut l = vec![0.0f32; 48_000];
        let mut r = noise(48_000, 11);
        v.process(&mut l, &mut r);
        assert!(
            energy(&r) > 1.5 * energy(&l),
            "R {} L {}",
            energy(&r),
            energy(&l)
        );
        assert!(energy(&l) > 0.0, "crossfeed must reach the far ear");
    }

    fn render(center_amount: f32, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let settings = VirtualizerSettings {
            center_amount,
            ..Default::default()
        };
        let mut v = Virtualizer::new(SR, &HrirSet::spherical_head(SR), settings, 128);
        let (mut l, mut r) = (l.to_vec(), r.to_vec());
        v.process(&mut l, &mut r);
        (l, r)
    }

    #[test]
    fn centre_speaker_keeps_the_level_of_a_centred_source() {
        let s = noise(48_000, 21);
        let (without, _) = render(0.0, &s, &s);
        for amount in [0.4, 1.0] {
            let (with, _) = render(amount, &s, &s);
            let db = 10.0 * (energy(&with) / energy(&without)).log10();
            assert!(db.abs() < 1.5, "centre {amount}: {db:+.2} dB");
        }
    }

    #[test]
    fn side_content_is_untouched_by_the_centre_speaker() {
        let s = noise(24_000, 9);
        let neg: Vec<f32> = s.iter().map(|x| -x).collect();
        let a = render(0.0, &s, &neg);
        let b = render(0.4, &s, &neg);
        for (x, y) in a.0.iter().chain(&a.1).zip(b.0.iter().chain(&b.1)) {
            assert!((x - y).abs() < 1e-6);
        }
    }

    #[test]
    fn output_is_finite_and_bounded() {
        let mut v = Virtualizer::new(
            SR,
            &HrirSet::spherical_head(SR),
            VirtualizerSettings::default(),
            64,
        );
        let mut l = noise(20_000, 5);
        let mut r = noise(20_000, 6);
        // Odd buffer sizes exercise chunking.
        for (a, b) in l.chunks_mut(333).zip(r.chunks_mut(333)) {
            v.process(a, b);
        }
        assert!(l.iter().chain(&r).all(|x| x.is_finite() && x.abs() < 4.0));
    }
}
