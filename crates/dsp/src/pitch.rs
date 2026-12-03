//! Pitch shifter: moves everything up or down by a number of semitones without
//! changing speed.
//!
//! Time-domain "rotating tape head" design: the signal goes into a short delay
//! line read by two taps whose delay sweeps at a rate set by the pitch ratio.
//! The taps are half a window apart and cross-faded with sin² weights (which
//! sum to 1), so each tap is silent at the moment it jumps back. Cheap, no
//! fixed latency.
//!
//! When a tap jumps, its new read position is nudged (by up to [`SEARCH_MS`])
//! to where the waveform best matches what the other tap is playing, as in
//! WSOLA: the two taps then cross-fade in phase instead of partly cancelling,
//! which removes most of the flutter. Both channels share one alignment,
//! found on L+R, so the stereo image stays put.
//!
//! At 0 semitones the shifter fades out and then passes audio through untouched.

use crate::StereoProcessor;
use crate::util::Smoother;

/// Length of one tap's sweep. Longer = smoother but more smeared transients.
const WINDOW_MS: f32 = 40.0;
const FADE_MS: f32 = 25.0;
/// How far a jumping tap may be moved to line up with the other one.
const SEARCH_MS: f32 = 10.0;
/// Length of the waveform compared when aligning.
const MATCH_MS: f32 = 6.0;
/// Range of [`PitchShifter::set_semitones`].
pub const MAX_SEMITONES: f32 = 12.0;

pub struct PitchShifter {
    buf: [Vec<f32>; 2],
    mask: usize,
    write: usize,
    window: f32,
    phase: f32,
    /// Extra delay of each tap, chosen when it jumps (samples).
    offset: [f32; 2],
    search: usize,
    match_len: usize,
    /// Step of the alignment search, so its cost (about 70k multiply-adds per
    /// jump) stays the same at any sample rate.
    stride: usize,
    ratio: f32,
    /// 0 = dry, 1 = shifted.
    mix: Smoother,
}

impl PitchShifter {
    pub fn new(sample_rate: f32) -> Self {
        let window = (WINDOW_MS * 0.001 * sample_rate).max(16.0);
        let search = (SEARCH_MS * 0.001 * sample_rate) as usize;
        let match_len = ((MATCH_MS * 0.001 * sample_rate) as usize).max(8);
        let len = (window as usize + search + match_len + 4).next_power_of_two();
        Self {
            buf: [vec![0.0; len], vec![0.0; len]],
            mask: len - 1,
            write: 0,
            window,
            phase: 0.0,
            offset: [0.0; 2],
            search,
            match_len,
            stride: ((sample_rate / 48_000.0).round() as usize).max(1),
            ratio: 1.0,
            mix: Smoother::new(0.0, sample_rate, FADE_MS),
        }
    }

    pub fn set_semitones(&mut self, semitones: f32) {
        let st = if semitones.is_finite() {
            semitones.clamp(-MAX_SEMITONES, MAX_SEMITONES)
        } else {
            0.0
        };
        if st == 0.0 {
            // Keep the last ratio while fading out, so the tail stays at that pitch.
            self.mix.set_target(0.0);
        } else {
            self.ratio = (st / 12.0).exp2();
            self.mix.set_target(1.0);
        }
    }

    /// Mono (L+R) sample `delay` whole samples before the newest one.
    fn mono(&self, delay: usize) -> f32 {
        let i = (self.write + self.mask + 1 - delay) & self.mask;
        self.buf[0][i] + self.buf[1][i]
    }

    /// Offset in `0..=search` that best lines up a tap at `delay` with the other
    /// tap at `other` (normalized cross-correlation over the last `match_len`
    /// samples behind each read point; offsets every `stride`, samples every
    /// `2 * stride`).
    fn align(&self, delay: f32, other: f32) -> f32 {
        let (d, o) = (delay as usize, other as usize);
        let (mut best, mut best_score) = (0, f32::MIN);
        for off in (0..=self.search).step_by(self.stride) {
            let (mut dot, mut energy) = (0.0f32, 0.0f32);
            for m in (0..self.match_len).step_by(2 * self.stride) {
                let a = self.mono(d + off + m);
                dot += a * self.mono(o + m);
                energy += a * a;
            }
            let score = dot / energy.max(1e-12).sqrt();
            if score > best_score {
                best_score = score;
                best = off;
            }
        }
        best as f32
    }

    /// Sample of channel `ch` from `delay` samples before the newest one.
    fn read(&self, ch: usize, delay: f32) -> f32 {
        let pos = self.write as f32 + (self.mask + 1) as f32 - delay;
        let i = pos.floor();
        let frac = pos - i;
        let i = i as usize;
        let a = self.buf[ch][i & self.mask];
        let b = self.buf[ch][(i + 1) & self.mask];
        a + (b - a) * frac
    }
}

impl StereoProcessor for PitchShifter {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let bypass = self.mix.is_settled() && self.mix.current() == 0.0;
        let step = (1.0 - self.ratio) / self.window;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            // Always record, so turning the effect on starts from fresh audio.
            self.buf[0][self.write] = *l;
            self.buf[1][self.write] = *r;
            if !bypass {
                let m = self.mix.tick();
                let p2 = (self.phase + 0.5).fract();
                let (d1, d2) = (
                    self.phase * self.window + self.offset[0],
                    p2 * self.window + self.offset[1],
                );
                let w1 = (std::f32::consts::PI * self.phase).sin().powi(2);
                let w2 = 1.0 - w1;
                let wet_l = self.read(0, d1) * w1 + self.read(0, d2) * w2;
                let wet_r = self.read(1, d1) * w1 + self.read(1, d2) * w2;
                *l += (wet_l - *l) * m;
                *r += (wet_r - *r) * m;
                let next = (self.phase + step).rem_euclid(1.0);
                let next2 = (next + 0.5).fract();
                // A tap wrapped when its phase moved against the step direction.
                let wrapped = |old: f32, new: f32| if step > 0.0 { new < old } else { new > old };
                if wrapped(self.phase, next) {
                    self.offset[0] = self.align(next * self.window, d2);
                } else if wrapped(p2, next2) {
                    self.offset[1] = self.align(next2 * self.window, d1);
                }
                self.phase = next;
            }
            self.write = (self.write + 1) & self.mask;
        }
    }

    fn reset(&mut self) {
        for b in &mut self.buf {
            b.fill(0.0);
        }
        self.phase = 0.0;
        self.offset = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    const SR: f32 = 48_000.0;

    fn sine(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f32 / SR).sin() * 0.5)
            .collect()
    }

    /// Frequency estimate from upward zero crossings.
    fn freq_of(x: &[f32]) -> f32 {
        let crossings = x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f32 * SR / x.len() as f32
    }

    /// Envelope ripple in dB: max/min of the 10 ms RMS over the settled second half.
    fn ripple_db(st: f32, input: &[f32]) -> f32 {
        let mut p = PitchShifter::new(SR);
        p.set_semitones(st);
        let (mut l, mut r) = (input.to_vec(), input.to_vec());
        p.process(&mut l, &mut r);
        let w = (SR * 0.01) as usize;
        let rms: Vec<f32> = l[l.len() / 2..]
            .chunks_exact(w)
            .map(|c| (c.iter().map(|x| x * x).sum::<f32>() / w as f32).sqrt())
            .collect();
        let (lo, hi) = rms
            .iter()
            .fold((f32::MAX, 0.0f32), |(a, b), &x| (a.min(x), b.max(x)));
        20.0 * (hi / lo.max(1e-9)).log10()
    }

    fn two_tone(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / SR;
                0.3 * (2.0 * PI * 330.0 * t).sin() + 0.2 * (2.0 * PI * 1247.0 * t).sin()
            })
            .collect()
    }

    /// Without alignment the cross-fade partly cancels: about 2 dB of ripple on a
    /// sine and 4.5 dB on two tones at these settings.
    #[test]
    fn aligned_taps_keep_the_envelope_steady() {
        for st in [2.0, 7.0, -5.0] {
            let sine = ripple_db(st, &sine(440.0, 96_000));
            let two = ripple_db(st, &two_tone(96_000));
            assert!(
                sine < 0.8 && two < 1.5,
                "{st:+} st: sine {sine:.2} dB, two-tone {two:.2} dB"
            );
        }
    }

    #[test]
    fn alignment_search_cost_does_not_grow_with_sample_rate() {
        let at = |sr: f32| {
            let p = PitchShifter::new(sr);
            p.search.div_ceil(p.stride) * p.match_len.div_ceil(2 * p.stride)
        };
        assert!(
            at(192_000.0) <= at(48_000.0) + 200,
            "{} vs {}",
            at(192_000.0),
            at(48_000.0)
        );
    }

    #[test]
    fn zero_semitones_is_exact_bypass() {
        let mut p = PitchShifter::new(SR);
        p.set_semitones(0.0);
        let input = sine(440.0, 4800);
        let (mut l, mut r) = (input.clone(), input.clone());
        p.process(&mut l, &mut r);
        assert_eq!(l, input);
        assert_eq!(r, input);
    }

    #[test]
    fn shifts_up_and_down() {
        for (st, expected) in [
            (12.0, 880.0),
            (-12.0, 220.0),
            (2.0, 440.0 * 2f32.powf(2.0 / 12.0)),
        ] {
            let mut p = PitchShifter::new(SR);
            p.set_semitones(st);
            let input = sine(440.0, 48_000);
            let (mut l, mut r) = (input.clone(), input.clone());
            p.process(&mut l, &mut r);
            let f = freq_of(&l[24_000..]);
            assert!(
                (f / expected - 1.0).abs() < 0.03,
                "{st} st: {f} Hz, want {expected}"
            );
            assert!(l.iter().all(|x| x.is_finite() && x.abs() <= 0.5 + 1e-4));
        }
    }

    #[test]
    fn returns_to_bypass_after_fading_out() {
        let mut p = PitchShifter::new(SR);
        p.set_semitones(5.0);
        let mut l = sine(300.0, 9600);
        let mut r = l.clone();
        p.process(&mut l, &mut r);
        p.set_semitones(0.0);
        let mut l = sine(300.0, 48_000);
        let mut r = l.clone();
        p.process(&mut l, &mut r);
        let input = sine(300.0, 4800);
        let (mut l, mut r) = (input.clone(), input.clone());
        p.process(&mut l, &mut r);
        assert_eq!(l, input);
    }
}
