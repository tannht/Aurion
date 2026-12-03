//! Linkwitz-Riley 4th-order (24 dB/oct) crossover.
//!
//! Each side is two cascaded Butterworth sections. The low and high outputs sum
//! to an all-pass response, so splitting and re-summing keeps the spectrum flat.

use crate::biquad::{Biquad, Coefficients, FilterKind};

const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

#[derive(Clone, Debug)]
pub struct LinkwitzRiley {
    low: [Biquad; 2],
    high: [Biquad; 2],
}

impl LinkwitzRiley {
    pub fn new(sample_rate: f32, freq_hz: f32) -> Self {
        let mut x = Self {
            low: [Biquad::default(); 2],
            high: [Biquad::default(); 2],
        };
        x.set_frequency(sample_rate, freq_hz);
        x
    }

    pub fn set_frequency(&mut self, sample_rate: f32, freq_hz: f32) {
        let (sr, f) = (sample_rate as f64, freq_hz as f64);
        let lp = Coefficients::design(FilterKind::LowPass, sr, f, BUTTERWORTH_Q, 0.0);
        let hp = Coefficients::design(FilterKind::HighPass, sr, f, BUTTERWORTH_Q, 0.0);
        for b in &mut self.low {
            b.set_coefficients(lp);
        }
        for b in &mut self.high {
            b.set_coefficients(hp);
        }
    }

    /// Split one sample into `(low, high)`.
    #[inline]
    pub fn split(&mut self, x: f32) -> (f32, f32) {
        let lo = self.low[0].process_sample(x);
        let lo = self.low[1].process_sample(lo);
        let hi = self.high[0].process_sample(x);
        let hi = self.high[1].process_sample(hi);
        (lo, hi)
    }

    pub fn reset(&mut self) {
        for b in self.low.iter_mut().chain(&mut self.high) {
            b.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn bands_sum_to_flat_magnitude() {
        let sr = 48_000.0;
        for freq in [40.0f32, 120.0, 300.0, 2000.0] {
            let mut x = LinkwitzRiley::new(sr, 120.0);
            let n = 48_000;
            let (mut e_in, mut e_out) = (0.0f64, 0.0f64);
            for i in 0..n {
                let s = (2.0 * PI * freq * i as f32 / sr).sin();
                let (lo, hi) = x.split(s);
                if i >= n / 2 {
                    e_in += (s * s) as f64;
                    e_out += ((lo + hi) * (lo + hi)) as f64;
                }
            }
            let ratio = (e_out / e_in).sqrt();
            assert!((ratio - 1.0).abs() < 1e-3, "{freq} Hz: {ratio}");
        }
    }

    #[test]
    fn each_band_is_minus_6db_at_crossover() {
        let sr = 48_000.0;
        let lp = Coefficients::design(FilterKind::LowPass, sr, 120.0, BUTTERWORTH_Q, 0.0);
        let db = 2.0 * lp.magnitude_db(120.0, sr);
        assert!((db + 6.02).abs() < 0.01);
    }
}
