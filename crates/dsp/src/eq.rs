//! Multi-band parametric equalizer with click-free gain and frequency ramps.
//!
//! The same type serves the 10-band graphic EQ ([`ParametricEq::graphic_10`]) and
//! headphone correction curves (AutoEq parametric presets, see [`ParametricEq::set_bands`]).

use crate::StereoProcessor;
use crate::biquad::{Biquad, Coefficients, FilterKind};
use crate::util::Smoother;

/// Maximum number of bands per equalizer (no allocation happens after construction).
pub const MAX_BANDS: usize = 32;

/// Centre frequencies of the 10-band graphic equalizer (octave spacing).
pub const GRAPHIC_10_FREQS: [f32; 10] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Centre frequencies of the 31-band graphic equalizer (ISO 1/3-octave nominal).
pub const GRAPHIC_31_FREQS: [f32; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];

/// Q giving a one-third-octave bandwidth.
pub const THIRD_OCTAVE_Q: f32 = 4.318;

/// Q giving a one-octave bandwidth.
pub const OCTAVE_Q: f32 = std::f32::consts::SQRT_2;

/// Samples between coefficient updates while a band is ramping.
const RAMP_BLOCK: usize = 32;
const RAMP_MS: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub kind: FilterKind,
    pub freq_hz: f32,
    pub q: f32,
    pub gain_db: f32,
    pub enabled: bool,
}

impl Band {
    pub fn new(kind: FilterKind, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        Self {
            kind,
            freq_hz,
            q,
            gain_db,
            enabled: true,
        }
    }

    pub fn peaking(freq_hz: f32, q: f32, gain_db: f32) -> Self {
        Self::new(FilterKind::Peaking, freq_hz, q, gain_db)
    }

    /// The gain this band actually applies (disabled gain bands ramp to 0 dB).
    fn effective_gain(&self) -> f32 {
        if self.enabled { self.gain_db } else { 0.0 }
    }
}

impl Default for Band {
    fn default() -> Self {
        Self {
            kind: FilterKind::Peaking,
            freq_hz: 1000.0,
            q: OCTAVE_Q,
            gain_db: 0.0,
            enabled: false,
        }
    }
}

#[derive(Clone)]
struct BandState {
    band: Band,
    gain: Smoother,
    log2_freq: Smoother,
    filters: [Biquad; 2],
    active: bool,
    dirty: bool,
}

impl BandState {
    fn new(sample_rate: f32) -> Self {
        let band = Band::default();
        Self {
            band,
            gain: Smoother::new(0.0, sample_rate, RAMP_MS),
            log2_freq: Smoother::new(band.freq_hz.log2(), sample_rate, RAMP_MS),
            filters: [Biquad::default(); 2],
            active: false,
            dirty: true,
        }
    }

    fn set(&mut self, band: Band) {
        let kind_changed = band.kind != self.band.kind;
        let q_changed = band.q != self.band.q;
        self.band = band;
        self.gain.set_target(band.effective_gain());
        self.log2_freq.set_target(band.freq_hz.max(1.0).log2());
        if kind_changed {
            // A filter type cannot be interpolated: jump and restart the state.
            self.log2_freq.set_immediate(band.freq_hz.max(1.0).log2());
            self.gain.set_immediate(band.effective_gain());
            for f in &mut self.filters {
                f.reset();
            }
        }
        if kind_changed || q_changed {
            self.dirty = true;
        }
        self.dirty |= !self.gain.is_settled() || !self.log2_freq.is_settled();
    }

    fn update(&mut self, sample_rate: f32, len: usize) {
        let ramping = !self.gain.is_settled() || !self.log2_freq.is_settled();
        if !ramping && !self.dirty {
            return;
        }
        let gain = self.gain.skip(len);
        let freq = self.log2_freq.skip(len).exp2();
        let coeffs = Coefficients::design(
            self.band.kind,
            sample_rate as f64,
            freq as f64,
            self.band.q as f64,
            gain as f64,
        );
        for f in &mut self.filters {
            f.set_coefficients(coeffs);
        }
        self.dirty = !self.gain.is_settled() || !self.log2_freq.is_settled();

        let was_active = self.active;
        self.active = if self.band.kind.uses_gain() {
            !(self.gain.is_settled() && gain == 0.0)
        } else {
            self.band.enabled
        };
        if self.active && !was_active {
            for f in &mut self.filters {
                f.reset();
            }
        }
    }
}

/// Stereo parametric equalizer with up to [`MAX_BANDS`] bands.
pub struct ParametricEq {
    sample_rate: f32,
    bands: Vec<BandState>,
    count: usize,
}

impl ParametricEq {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sample_rate,
            bands: (0..MAX_BANDS)
                .map(|_| BandState::new(sample_rate))
                .collect(),
            count: 0,
        }
    }

    /// A 10-band octave graphic equalizer, all bands at 0 dB.
    pub fn graphic_10(sample_rate: f32) -> Self {
        let mut eq = Self::new(sample_rate);
        let bands = GRAPHIC_10_FREQS.map(|f| Band::peaking(f, OCTAVE_Q, 0.0));
        eq.set_bands(&bands);
        eq
    }

    /// A 31-band third-octave graphic equalizer, all bands at 0 dB.
    pub fn graphic_31(sample_rate: f32) -> Self {
        let mut eq = Self::new(sample_rate);
        let nyquist = sample_rate * 0.49;
        let bands = GRAPHIC_31_FREQS.map(|f| Band::peaking(f.min(nyquist), THIRD_OCTAVE_Q, 0.0));
        eq.set_bands(&bands);
        eq
    }

    pub fn band_count(&self) -> usize {
        self.count
    }

    pub fn band(&self, index: usize) -> Option<&Band> {
        self.bands[..self.count].get(index).map(|b| &b.band)
    }

    /// Replace the whole band list (extra bands beyond [`MAX_BANDS`] are ignored).
    /// Bands that keep their kind ramp smoothly to the new settings.
    pub fn set_bands(&mut self, bands: &[Band]) {
        let n = bands.len().min(MAX_BANDS);
        for (state, band) in self.bands.iter_mut().zip(&bands[..n]) {
            state.set(*band);
        }
        // Bands that are no longer used fade out before being bypassed.
        for state in &mut self.bands[n..self.count.max(n)] {
            let mut b = state.band;
            b.enabled = false;
            state.set(b);
        }
        self.count = self.count.max(n);
        self.trim();
    }

    /// Update one band. Returns `false` if `index` is out of range.
    pub fn set_band(&mut self, index: usize, band: Band) -> bool {
        if index >= MAX_BANDS {
            return false;
        }
        self.bands[index].set(band);
        self.count = self.count.max(index + 1);
        true
    }

    /// Set only the gains of the first `gains.len()` bands (graphic EQ sliders).
    pub fn set_gains(&mut self, gains: &[f32]) {
        for (state, &g) in self.bands[..self.count].iter_mut().zip(gains) {
            let mut b = state.band;
            b.gain_db = g;
            state.set(b);
        }
    }

    /// Drop trailing bands that are disabled and fully faded out.
    fn trim(&mut self) {
        while self.count > 0 {
            let s = &self.bands[self.count - 1];
            if s.band.enabled || s.active || !s.gain.is_settled() {
                break;
            }
            self.count -= 1;
        }
    }

    /// Magnitude response of the target settings in dB (for drawing the EQ curve).
    pub fn response_db(&self, freq: f32) -> f32 {
        response_db(
            self.bands[..self.count].iter().map(|s| &s.band),
            freq,
            self.sample_rate,
        )
    }
}

/// Combined magnitude response in dB of `bands` at `freq`.
pub fn response_db<'a>(
    bands: impl IntoIterator<Item = &'a Band>,
    freq: f32,
    sample_rate: f32,
) -> f32 {
    bands
        .into_iter()
        .filter(|b| b.enabled)
        .map(|b| {
            Coefficients::design(
                b.kind,
                sample_rate as f64,
                b.freq_hz as f64,
                b.q as f64,
                b.gain_db as f64,
            )
            .magnitude_db(freq as f64, sample_rate as f64) as f32
        })
        .sum()
}

/// Highest boost of `bands` across the audible range, in dB (≥ 0).
///
/// Use its negation as pre-amp to keep an EQ from clipping. Not realtime-safe in
/// spirit (it evaluates many responses); call it from the control thread.
pub fn peak_gain_db(bands: &[Band], sample_rate: f32) -> f32 {
    const POINTS: usize = 256;
    let (lo, hi) = (20f32.log2(), 20_000f32.min(sample_rate * 0.49).log2());
    (0..POINTS)
        .map(|i| (lo + (hi - lo) * i as f32 / (POINTS - 1) as f32).exp2())
        .map(|f| response_db(bands, f, sample_rate))
        .fold(0.0, f32::max)
}

impl StereoProcessor for ParametricEq {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        let mut start = 0;
        while start < n {
            let end = (start + RAMP_BLOCK).min(n);
            for state in &mut self.bands[..self.count] {
                state.update(self.sample_rate, end - start);
                if state.active {
                    state.filters[0].process(&mut left[start..end]);
                    state.filters[1].process(&mut right[start..end]);
                }
            }
            start = end;
        }
        self.trim();
    }

    fn reset(&mut self) {
        for state in &mut self.bands {
            for f in &mut state.filters {
                f.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    const SR: f32 = 48_000.0;

    fn sine_gain(eq: &mut ParametricEq, freq: f32) -> f32 {
        let n = 48_000;
        let mut l: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * freq * i as f32 / SR).sin())
            .collect();
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        l[n / 2..].iter().fold(0.0f32, |m, x| m.max(x.abs()))
    }

    #[test]
    fn flat_graphic_eq_is_transparent() {
        let mut eq = ParametricEq::graphic_10(SR);
        let mut l: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.37).sin()).collect();
        let orig = l.clone();
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        assert_eq!(l, orig);
    }

    #[test]
    fn graphic_band_boost_is_applied() {
        let mut eq = ParametricEq::graphic_10(SR);
        let mut gains = [0.0; 10];
        gains[5] = 6.0; // 1 kHz
        eq.set_gains(&gains);
        let g = sine_gain(&mut eq, 1000.0);
        let expected = 10f32.powf(eq.response_db(1000.0) / 20.0);
        assert!((g - expected).abs() < 0.01, "{g} vs {expected}");
        assert!(eq.response_db(1000.0) > 5.5);
    }

    #[test]
    fn gain_changes_ramp_without_jumps() {
        let mut eq = ParametricEq::new(SR);
        eq.set_bands(&[Band::peaking(100.0, 1.0, 0.0)]);
        let mut l = vec![0.5f32; 4800];
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        eq.set_band(0, Band::peaking(100.0, 1.0, 12.0));
        let mut l = vec![0.5f32; 4800];
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        let max_step = l
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 0.01, "step {max_step}");
    }

    #[test]
    fn removed_bands_fade_out_and_are_trimmed() {
        let mut eq = ParametricEq::new(SR);
        eq.set_bands(&[
            Band::peaking(100.0, 1.0, 3.0),
            Band::peaking(5000.0, 1.0, -3.0),
        ]);
        eq.set_bands(&[Band::peaking(100.0, 1.0, 3.0)]);
        let mut l = vec![0.0f32; 48_000];
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        assert_eq!(eq.band_count(), 1);
    }

    #[test]
    fn peak_gain_reports_maximum_boost() {
        let bands = [
            Band::peaking(1000.0, 1.0, 6.0),
            Band::peaking(8000.0, 1.0, -4.0),
        ];
        let p = peak_gain_db(&bands, SR);
        assert!((p - 6.0).abs() < 0.1, "{p}");
        assert_eq!(peak_gain_db(&[Band::peaking(1000.0, 1.0, -6.0)], SR), 0.0);
    }
}
