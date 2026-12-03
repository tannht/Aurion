//! Second-order IIR filters (Robert Bristow-Johnson's "Audio EQ Cookbook" designs).
//!
//! Coefficients and state are kept in `f64` so that low-frequency shelves stay
//! numerically stable; samples are `f32`.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    Peaking,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
    BandPass,
    Notch,
    AllPass,
}

impl FilterKind {
    /// Whether the filter has a gain parameter and becomes the identity at 0 dB.
    pub fn uses_gain(self) -> bool {
        matches!(self, Self::Peaking | Self::LowShelf | Self::HighShelf)
    }
}

/// Normalized biquad coefficients (`a0 == 1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Default for Coefficients {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Coefficients {
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Design a filter. `freq` is clamped into the valid range for `sample_rate`,
    /// `q` to a sane minimum. `gain_db` is ignored by kinds without gain.
    pub fn design(kind: FilterKind, sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let freq = freq.clamp(1.0, sample_rate * 0.499);
        let q = q.max(0.01);
        let w0 = 2.0 * PI * freq / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a = 10f64.powf(gain_db / 40.0);
        let sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cos + sqrt_a_alpha),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - sqrt_a_alpha),
                (a + 1.0) + (a - 1.0) * cos + sqrt_a_alpha,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - sqrt_a_alpha,
            ),
            FilterKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cos + sqrt_a_alpha),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - sqrt_a_alpha),
                (a + 1.0) - (a - 1.0) * cos + sqrt_a_alpha,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - sqrt_a_alpha,
            ),
            FilterKind::LowPass => (
                (1.0 - cos) * 0.5,
                1.0 - cos,
                (1.0 - cos) * 0.5,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::HighPass => (
                (1.0 + cos) * 0.5,
                -(1.0 + cos),
                (1.0 + cos) * 0.5,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::AllPass => (
                1.0 - alpha,
                -2.0 * cos,
                1.0 + alpha,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
        };

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// Magnitude response (linear) at `freq`.
    pub fn magnitude(&self, freq: f64, sample_rate: f64) -> f64 {
        let w = 2.0 * PI * freq / sample_rate;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = -(self.b1 * s1 + self.b2 * s2);
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = -(self.a1 * s1 + self.a2 * s2);
        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
    }

    /// Magnitude response in dB at `freq`.
    pub fn magnitude_db(&self, freq: f64, sample_rate: f64) -> f64 {
        20.0 * self.magnitude(freq, sample_rate).max(1e-12).log10()
    }
}

/// A single biquad section in transposed direct form II.
#[derive(Clone, Copy, Debug, Default)]
pub struct Biquad {
    coeffs: Coefficients,
    s1: f64,
    s2: f64,
}

impl Biquad {
    pub fn new(coeffs: Coefficients) -> Self {
        Self {
            coeffs,
            s1: 0.0,
            s2: 0.0,
        }
    }

    /// Replace the coefficients while keeping the state (smooth for small changes).
    pub fn set_coefficients(&mut self, coeffs: Coefficients) {
        self.coeffs = coeffs;
    }

    pub fn coefficients(&self) -> &Coefficients {
        &self.coeffs
    }

    pub fn reset(&mut self) {
        self.s1 = 0.0;
        self.s2 = 0.0;
    }

    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let c = &self.coeffs;
        let x = x as f64;
        let y = c.b0 * x + self.s1;
        self.s1 = c.b1 * x - c.a1 * y + self.s2;
        self.s2 = c.b2 * x - c.a2 * y;
        y as f32
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        for s in buf {
            *s = self.process_sample(*s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    #[test]
    fn peaking_hits_gain_at_center() {
        for gain in [-12.0, -3.0, 6.0, 12.0] {
            let c = Coefficients::design(FilterKind::Peaking, SR, 1000.0, 1.0, gain);
            assert!((c.magnitude_db(1000.0, SR) - gain).abs() < 1e-6);
            assert!(c.magnitude_db(20.0, SR).abs() < 0.1);
            assert!(c.magnitude_db(20_000.0, SR).abs() < 0.2);
        }
    }

    #[test]
    fn zero_gain_is_identity() {
        for kind in [
            FilterKind::Peaking,
            FilterKind::LowShelf,
            FilterKind::HighShelf,
        ] {
            let c = Coefficients::design(kind, SR, 300.0, 0.707, 0.0);
            for f in [20.0, 300.0, 5000.0, 20_000.0] {
                assert!(c.magnitude_db(f, SR).abs() < 1e-9, "{kind:?} at {f}");
            }
        }
    }

    #[test]
    fn shelves_reach_gain_far_from_corner() {
        let low = Coefficients::design(FilterKind::LowShelf, SR, 200.0, 0.707, 6.0);
        assert!((low.magnitude_db(10.0, SR) - 6.0).abs() < 0.05);
        assert!(low.magnitude_db(10_000.0, SR).abs() < 0.05);
        let high = Coefficients::design(FilterKind::HighShelf, SR, 4000.0, 0.707, -6.0);
        assert!((high.magnitude_db(20_000.0, SR) + 6.0).abs() < 0.1);
        assert!(high.magnitude_db(50.0, SR).abs() < 0.05);
    }

    #[test]
    fn butterworth_lowpass_is_minus_3db_at_cutoff() {
        let c = Coefficients::design(
            FilterKind::LowPass,
            SR,
            1000.0,
            std::f64::consts::FRAC_1_SQRT_2,
            0.0,
        );
        assert!((c.magnitude_db(1000.0, SR) + 3.0103).abs() < 0.01);
        assert!(c.magnitude_db(10.0, SR).abs() < 1e-3);
    }

    #[test]
    fn allpass_is_flat() {
        let c = Coefficients::design(FilterKind::AllPass, SR, 700.0, 0.9, 0.0);
        for f in [30.0, 700.0, 9000.0] {
            assert!(c.magnitude_db(f, SR).abs() < 1e-9);
        }
    }

    #[test]
    fn time_domain_matches_frequency_response() {
        // Steady-state sine through a peaking filter should be scaled by its magnitude.
        let c = Coefficients::design(FilterKind::Peaking, SR, 1000.0, 2.0, 9.0);
        let mut bq = Biquad::new(c);
        let n = 48_000;
        let mut peak = 0.0f32;
        for i in 0..n {
            let x = (2.0 * PI * 1000.0 * i as f64 / SR).sin() as f32;
            let y = bq.process_sample(x);
            if i > n / 2 {
                peak = peak.max(y.abs());
            }
        }
        let expected = c.magnitude(1000.0, SR) as f32;
        assert!((peak - expected).abs() < 1e-3, "{peak} vs {expected}");
    }
}
