//! The complete Aurion processing chain.
//!
//! ```text
//! preamp → pitch → headphone correction → graphic EQ (10 or 31 bands)
//!        → bass + fidelity shelves → 3D virtualizer
//!        → stereo width → ambience → night mode → boost → limiter
//! ```
//!
//! Every stage ramps its parameters, and disabled stages fade out before being
//! bypassed, so [`Chain::apply`] can be called at any time from the audio thread.
//! Neither `apply` nor `process` allocates. Latency is constant
//! ([`Chain::latency_samples`]) whatever is enabled.

use crate::StereoProcessor;
use crate::biquad::FilterKind;
use crate::dynamics::{Compressor, CompressorSettings, Limiter};
use crate::eq::{Band, GRAPHIC_10_FREQS, GRAPHIC_31_FREQS, ParametricEq, THIRD_OCTAVE_Q};
use crate::pitch::PitchShifter;
use crate::reverb::{Reverb, ReverbSettings};
use crate::stereo::StereoWidth;
use crate::util::{Smoother, db_to_gain};
use crate::virtualizer::{HrirSet, Virtualizer, VirtualizerSettings};

/// Corner frequency of the bass shelf.
pub const BASS_SHELF_HZ: f32 = 90.0;
/// Corner frequency of the fidelity (treble/air) shelf.
pub const FIDELITY_SHELF_HZ: f32 = 6000.0;
/// FFT partition of the virtualizer (also its latency).
pub const VIRTUALIZER_PARTITION: usize = 128;
/// Most headphone-correction filters carried by [`ChainSettings`].
pub const MAX_CORRECTION_BANDS: usize = 20;
const LIMITER_LOOKAHEAD_MS: f32 = 1.5;
const LIMITER_RELEASE_MS: f32 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChainSettings {
    pub preamp_db: f32,
    /// Headphone correction (for example an AutoEq profile); only the first
    /// `correction_len` bands are used. Kept inline so settings stay `Copy` and
    /// can travel to the audio thread without allocating.
    pub correction: [Band; MAX_CORRECTION_BANDS],
    pub correction_len: usize,
    pub eq_enabled: bool,
    /// Use the 31-band EQ ([`eq_gains_31_db`](Self::eq_gains_31_db)) instead of the 10-band one.
    pub eq_31: bool,
    pub eq_gains_db: [f32; 10],
    pub eq_gains_31_db: [f32; 31],
    /// Low-shelf boost/cut at [`BASS_SHELF_HZ`].
    pub bass_db: f32,
    /// High-shelf boost/cut at [`FIDELITY_SHELF_HZ`].
    pub fidelity_db: f32,
    /// Pitch shift in semitones (0 = off, exact bypass).
    pub pitch_semitones: f32,
    pub virtualizer_enabled: bool,
    pub virtualizer: VirtualizerSettings,
    /// 0 = mono, 1 = unchanged, 2 = extra wide.
    pub width: f32,
    pub ambience_enabled: bool,
    pub ambience: ReverbSettings,
    pub night_mode: bool,
    pub night: CompressorSettings,
    /// Output gain before the limiter (volume boost), in dB.
    pub boost_db: f32,
    /// Limiter ceiling in dBFS.
    pub ceiling_db: f32,
}

impl Default for ChainSettings {
    fn default() -> Self {
        Self {
            preamp_db: 0.0,
            correction: [Band::default(); MAX_CORRECTION_BANDS],
            correction_len: 0,
            eq_enabled: false,
            eq_31: false,
            eq_gains_db: [0.0; 10],
            eq_gains_31_db: [0.0; 31],
            bass_db: 0.0,
            fidelity_db: 0.0,
            pitch_semitones: 0.0,
            virtualizer_enabled: false,
            virtualizer: VirtualizerSettings::default(),
            width: 1.0,
            ambience_enabled: false,
            ambience: ReverbSettings::default(),
            night_mode: false,
            night: CompressorSettings::night_mode(),
            boost_db: 0.0,
            ceiling_db: -0.3,
        }
    }
}

/// Smoothed gain stage.
struct Gain {
    gain: Smoother,
}

impl Gain {
    fn new(sample_rate: f32) -> Self {
        Self {
            gain: Smoother::new(1.0, sample_rate, 20.0),
        }
    }

    fn set_db(&mut self, db: f32) {
        self.gain.set_target(db_to_gain(db));
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.gain.is_settled() && self.gain.current() == 1.0 {
            return;
        }
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let g = self.gain.tick();
            *l *= g;
            *r *= g;
        }
    }
}

pub struct Chain {
    sample_rate: f32,
    settings: ChainSettings,
    preamp: Gain,
    pitch: PitchShifter,
    correction: ParametricEq,
    graphic: ParametricEq,
    graphic_31: ParametricEq,
    bass: ParametricEq,
    virtualizer: Virtualizer,
    width: StereoWidth,
    ambience: Reverb,
    night: Compressor,
    boost: Gain,
    limiter: Limiter,
}

impl Chain {
    /// Build the chain (allocates). Rebuild it when the sample rate or HRIR set changes.
    pub fn new(sample_rate: f32, hrirs: &HrirSet) -> Self {
        let settings = ChainSettings::default();
        let mut virt = settings.virtualizer;
        virt.intensity = 0.0;
        let mut chain = Self {
            sample_rate,
            settings,
            preamp: Gain::new(sample_rate),
            pitch: PitchShifter::new(sample_rate),
            correction: ParametricEq::new(sample_rate),
            graphic: ParametricEq::graphic_10(sample_rate),
            graphic_31: ParametricEq::graphic_31(sample_rate),
            bass: ParametricEq::new(sample_rate),
            virtualizer: Virtualizer::new(sample_rate, hrirs, virt, VIRTUALIZER_PARTITION),
            width: StereoWidth::new(sample_rate),
            ambience: Reverb::new(
                sample_rate,
                ReverbSettings {
                    mix: 0.0,
                    ..settings.ambience
                },
            ),
            night: Compressor::new(sample_rate, settings.night),
            boost: Gain::new(sample_rate),
            limiter: Limiter::new(
                sample_rate,
                settings.ceiling_db,
                LIMITER_LOOKAHEAD_MS,
                LIMITER_RELEASE_MS,
            ),
        };
        chain.bass.set_bands(&[
            Band::new(FilterKind::LowShelf, BASS_SHELF_HZ, 0.707, 0.0),
            Band::new(FilterKind::HighShelf, FIDELITY_SHELF_HZ, 0.707, 0.0),
        ]);
        chain.night.set_enabled(false);
        chain
    }

    pub fn settings(&self) -> &ChainSettings {
        &self.settings
    }

    /// Apply new settings; changes ramp in smoothly.
    pub fn apply(&mut self, s: &ChainSettings) {
        self.settings = *s;
        self.preamp.set_db(s.preamp_db);
        self.pitch.set_semitones(s.pitch_semitones);
        let n = s.correction_len.min(MAX_CORRECTION_BANDS);
        self.correction.set_bands(&s.correction[..n]);

        let mut bands = [Band::default(); 10];
        for (i, band) in bands.iter_mut().enumerate() {
            *band = Band::peaking(GRAPHIC_10_FREQS[i], crate::eq::OCTAVE_Q, s.eq_gains_db[i]);
            band.enabled = s.eq_enabled && !s.eq_31;
        }
        self.graphic.set_bands(&bands);
        let nyquist = self.sample_rate * 0.49;
        let mut bands = [Band::default(); 31];
        for (i, band) in bands.iter_mut().enumerate() {
            *band = Band::peaking(
                GRAPHIC_31_FREQS[i].min(nyquist),
                THIRD_OCTAVE_Q,
                s.eq_gains_31_db[i],
            );
            band.enabled = s.eq_enabled && s.eq_31;
        }
        self.graphic_31.set_bands(&bands);

        self.bass.set_band(
            0,
            Band::new(FilterKind::LowShelf, BASS_SHELF_HZ, 0.707, s.bass_db),
        );
        self.bass.set_band(
            1,
            Band::new(
                FilterKind::HighShelf,
                FIDELITY_SHELF_HZ,
                0.707,
                s.fidelity_db,
            ),
        );

        let mut virt = s.virtualizer;
        if !s.virtualizer_enabled {
            virt.intensity = 0.0;
        }
        self.virtualizer.set_settings(virt);

        self.width.set_width(s.width);

        let mut amb = s.ambience;
        if !s.ambience_enabled {
            amb.mix = 0.0;
        }
        self.ambience.set_settings(amb);

        self.night.set_settings(s.night);
        self.night.set_enabled(s.night_mode);
        self.boost.set_db(s.boost_db);
        self.limiter.set_ceiling_db(s.ceiling_db);
    }

    /// Gain reduction of the night-mode compressor and the limiter, in dB.
    pub fn gain_reduction_db(&self) -> (f32, f32) {
        (
            self.night.gain_reduction_db(),
            self.limiter.gain_reduction_db(),
        )
    }
}

impl StereoProcessor for Chain {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        let (left, right) = (&mut left[..n], &mut right[..n]);
        self.preamp.process(left, right);
        self.pitch.process(left, right);
        self.correction.process(left, right);
        self.graphic.process(left, right);
        self.graphic_31.process(left, right);
        self.bass.process(left, right);
        self.virtualizer.process(left, right);
        self.width.process(left, right);
        self.ambience.process(left, right);
        self.night.process(left, right);
        self.boost.process(left, right);
        self.limiter.process(left, right);
    }

    fn reset(&mut self) {
        self.pitch.reset();
        self.correction.reset();
        self.graphic.reset();
        self.graphic_31.reset();
        self.bass.reset();
        self.virtualizer.reset();
        self.ambience.reset();
        self.night.reset();
        self.limiter.reset();
    }

    fn latency_samples(&self) -> usize {
        self.virtualizer.latency_samples() + self.limiter.latency_samples()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::gain_to_db;

    const SR: f32 = 48_000.0;

    fn noise(n: usize, mut seed: u32, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * amp
            })
            .collect()
    }

    #[test]
    fn everything_enabled_stays_finite_and_under_ceiling() {
        let mut chain = Chain::new(SR, &HrirSet::spherical_head(SR));
        let mut s = ChainSettings {
            eq_enabled: true,
            bass_db: 8.0,
            fidelity_db: 6.0,
            pitch_semitones: -3.0,
            virtualizer_enabled: true,
            width: 1.4,
            ambience_enabled: true,
            night_mode: true,
            boost_db: 12.0,
            ..Default::default()
        };
        s.eq_gains_db = [6.0, 4.0, 2.0, 0.0, -2.0, 0.0, 2.0, 4.0, 6.0, 8.0];
        s.correction[0] = Band::peaking(3000.0, 2.0, -4.0);
        s.correction_len = 1;
        chain.apply(&s);

        let ceiling = db_to_gain(s.ceiling_db);
        let mut l = noise(96_000, 1, 0.9);
        let mut r = noise(96_000, 2, 0.9);
        for (a, b) in l.chunks_mut(256).zip(r.chunks_mut(256)) {
            chain.process(a, b);
        }
        assert!(
            l.iter()
                .chain(&r)
                .all(|x| x.is_finite() && x.abs() <= ceiling + 1e-6)
        );
    }

    #[test]
    fn thirty_one_band_eq_replaces_the_ten_band_one() {
        let mut chain = Chain::new(SR, &HrirSet::spherical_head(SR));
        let mut s = ChainSettings {
            eq_enabled: true,
            eq_31: true,
            ..Default::default()
        };
        s.eq_gains_db = [12.0; 10]; // ignored in 31-band mode
        s.eq_gains_31_db[17] = 6.0; // 1 kHz
        chain.apply(&s);
        let tone = |f: f32| -> Vec<f32> {
            (0..48_000)
                .map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / SR).sin() * 0.1)
                .collect()
        };
        let peak = |chain: &mut Chain, f: f32| {
            let mut l = tone(f);
            let mut r = l.clone();
            chain.process(&mut l, &mut r);
            l[24_000..].iter().fold(0.0f32, |m, x| m.max(x.abs()))
        };
        let at_1k = gain_to_db(peak(&mut chain, 1000.0) / 0.1);
        let at_100 = gain_to_db(peak(&mut chain, 100.0) / 0.1);
        assert!((at_1k - 6.0).abs() < 0.7, "{at_1k}");
        assert!(at_100.abs() < 0.5, "{at_100}");
    }

    #[test]
    fn default_chain_only_delays_the_signal() {
        let mut chain = Chain::new(SR, &HrirSet::spherical_head(SR));
        chain.apply(&ChainSettings::default());
        // Default chain runs the virtualizer's crossover (all-pass), so compare levels, not samples.
        let input = noise(48_000, 9, 0.25);
        let (mut l, mut r) = (input.clone(), input.clone());
        chain.process(&mut l, &mut r);
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let diff_db = gain_to_db(rms(&l[4800..])) - gain_to_db(rms(&input[4800..]));
        assert!(diff_db.abs() < 0.2, "{diff_db}");
        assert_eq!(chain.latency_samples(), VIRTUALIZER_PARTITION + 72);
    }
}
