//! Measured HRIRs from SOFA (AES69) files for the Aurion virtualizer.
//!
//! Free HRIR sets to try:
//! - MIT KEMAR: <https://sofacoustics.org/data/database/mit/>
//! - SADIE II (Apache-2.0): <https://www.york.ac.uk/sadie-project/database.html>
//!
//! Loading picks the four virtual-speaker directions used by
//! [`aurion_dsp::virtualizer::Virtualizer`], resamples them to the processing rate
//! (done by `sofar`), applies any separately stored interaural delays, trims the
//! shared leading silence (acoustic flight time) and caps the length so the
//! convolution cost stays bounded.

use std::fmt;
use std::path::Path;

use aurion_dsp::hrtf::Hrir;
use aurion_dsp::virtualizer::HrirSet;
use sofar::reader::{Filter, OpenOptions, Sofar};

/// Longest HRIR kept, in milliseconds (≈ 512 taps at 48 kHz).
pub const MAX_LENGTH_MS: f32 = 10.7;
/// Samples kept before the earliest onset so the attack is not clipped.
const ONSET_MARGIN: usize = 4;
/// Length of the fade-out applied when an HRIR is truncated.
const FADE_SAMPLES: usize = 32;

#[derive(Debug)]
pub enum SofaError {
    Read(sofar::reader::Error),
    /// The file has no measurement near the requested direction.
    NoMeasurement {
        azimuth_deg: f32,
    },
}

impl fmt::Display for SofaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(e) => write!(f, "cannot read SOFA file: {e}"),
            Self::NoMeasurement { azimuth_deg } => {
                write!(
                    f,
                    "SOFA file has no measurement near azimuth {azimuth_deg}°"
                )
            }
        }
    }
}

impl std::error::Error for SofaError {}

impl From<sofar::reader::Error> for SofaError {
    fn from(e: sofar::reader::Error) -> Self {
        Self::Read(e)
    }
}

/// An opened SOFA file, resampled to one processing rate.
pub struct SofaHrtf {
    sofa: Sofar,
    sample_rate: f32,
}

impl SofaHrtf {
    pub fn open(path: impl AsRef<Path>, sample_rate: f32) -> Result<Self, SofaError> {
        let sofa = OpenOptions::new()
            .sample_rate(sample_rate)
            .normalized(true)
            .open(path)?;
        Ok(Self { sofa, sample_rate })
    }

    pub fn from_bytes(bytes: &[u8], sample_rate: f32) -> Result<Self, SofaError> {
        let sofa = OpenOptions::new()
            .sample_rate(sample_rate)
            .normalized(true)
            .open_data(bytes)?;
        Ok(Self { sofa, sample_rate })
    }

    /// Number of directions measured in the file.
    pub fn measurements(&self) -> u32 {
        self.sofa.num_measurements()
    }

    /// HRIR for a source on the horizontal plane at `azimuth_deg`
    /// (0° = front, positive = to the right, like [`aurion_dsp::hrtf`]),
    /// with interaural delays already applied.
    pub fn hrir(&self, azimuth_deg: f32) -> Result<Hrir, SofaError> {
        // SOFA uses x = front, y = left, z = up.
        let az = azimuth_deg.to_radians();
        let mut filter = Filter::new(self.sofa.filter_len());
        self.sofa.filter(az.cos(), -az.sin(), 0.0, &mut filter);
        let silent = |x: &[f32]| x.iter().all(|&v| v == 0.0);
        if silent(&filter.left) && silent(&filter.right) {
            return Err(SofaError::NoMeasurement { azimuth_deg });
        }
        Ok(Hrir {
            left: delayed(&filter.left, filter.ldelay * self.sample_rate),
            right: delayed(&filter.right, filter.rdelay * self.sample_rate),
        })
    }

    /// HRIRs for the virtualizer's four speakers, trimmed and length-capped.
    pub fn speaker_set(&self) -> Result<HrirSet, SofaError> {
        let mut set = HrirSet {
            front_left: self.hrir(-HrirSet::FRONT_AZIMUTH_DEG)?,
            front_right: self.hrir(HrirSet::FRONT_AZIMUTH_DEG)?,
            rear_left: self.hrir(-HrirSet::REAR_AZIMUTH_DEG)?,
            rear_right: self.hrir(HrirSet::REAR_AZIMUTH_DEG)?,
            center: self.hrir(0.0)?,
        };
        let max_len = (MAX_LENGTH_MS * 0.001 * self.sample_rate).round() as usize;
        trim(&mut set, max_len);
        Ok(set)
    }
}

/// Load the virtualizer's speaker HRIRs from a SOFA file at `sample_rate`.
pub fn load_speaker_set(path: impl AsRef<Path>, sample_rate: f32) -> Result<HrirSet, SofaError> {
    SofaHrtf::open(path, sample_rate)?.speaker_set()
}

/// Delay `ir` by a fractional number of samples (linear split between two taps).
fn delayed(ir: &[f32], delay: f32) -> Vec<f32> {
    let delay = delay.max(0.0);
    let whole = delay.floor() as usize;
    let frac = delay - delay.floor();
    let mut out = vec![0.0; ir.len() + whole + 1];
    for (i, &x) in ir.iter().enumerate() {
        out[i + whole] += x * (1.0 - frac);
        out[i + whole + 1] += x * frac;
    }
    while out.len() > ir.len() && out.last() == Some(&0.0) {
        out.pop();
    }
    out
}

fn irs_mut(set: &mut HrirSet) -> [&mut Vec<f32>; 10] {
    let HrirSet {
        front_left,
        front_right,
        rear_left,
        rear_right,
        center,
    } = set;
    [
        &mut front_left.left,
        &mut front_left.right,
        &mut front_right.left,
        &mut front_right.right,
        &mut rear_left.left,
        &mut rear_left.right,
        &mut rear_right.left,
        &mut rear_right.right,
        &mut center.left,
        &mut center.right,
    ]
}

/// Remove the leading silence shared by all IRs (keeping their relative timing)
/// and cap their length with a short fade-out.
fn trim(set: &mut HrirSet, max_len: usize) {
    let mut irs = irs_mut(set);
    let peak = irs
        .iter()
        .flat_map(|ir| ir.iter())
        .fold(0.0f32, |m, x| m.max(x.abs()));
    if peak == 0.0 {
        return;
    }
    let threshold = peak * 1e-3;
    let onset = irs
        .iter()
        .filter_map(|ir| ir.iter().position(|x| x.abs() > threshold))
        .min()
        .unwrap_or(0);
    let start = onset.saturating_sub(ONSET_MARGIN);
    for ir in irs.iter_mut() {
        ir.drain(..start.min(ir.len()));
        if ir.len() > max_len {
            ir.truncate(max_len);
            let fade = FADE_SAMPLES.min(max_len);
            let n = ir.len();
            for (k, s) in ir[n - fade..].iter_mut().enumerate() {
                let t = (k + 1) as f32 / fade as f32;
                *s *= 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_delay_splits_energy() {
        let out = delayed(&[1.0, 0.0], 2.25);
        assert_eq!(out.len(), 4);
        assert!((out[2] - 0.75).abs() < 1e-6 && (out[3] - 0.25).abs() < 1e-6);
        assert_eq!(delayed(&[0.5, 0.25], 0.0), vec![0.5, 0.25]);
    }

    #[test]
    fn trim_keeps_relative_timing_and_caps_length() {
        let ir = |onset: usize| {
            let mut v = vec![0.0; 1000];
            v[onset] = 1.0;
            Hrir {
                left: v.clone(),
                right: v,
            }
        };
        let mut set = HrirSet {
            front_left: ir(100),
            front_right: ir(110),
            rear_left: ir(120),
            rear_right: ir(130),
            center: ir(105),
        };
        trim(&mut set, 64);
        let onset = |v: &[f32]| v.iter().position(|&x| x != 0.0).unwrap();
        assert_eq!(onset(&set.front_left.left), ONSET_MARGIN);
        assert_eq!(onset(&set.rear_right.left), ONSET_MARGIN + 30);
        assert!(irs_mut(&mut set).iter().all(|ir| ir.len() <= 64));
    }

    /// Runs against a real file when `AURION_TEST_SOFA` points to one, e.g.
    /// `AURION_TEST_SOFA=mit_kemar_normal_pinna.sofa cargo test -p aurion-sofa`.
    #[test]
    fn real_file_has_plausible_binaural_cues() {
        let Ok(path) = std::env::var("AURION_TEST_SOFA") else {
            eprintln!("AURION_TEST_SOFA not set; skipping");
            return;
        };
        let hrtf = SofaHrtf::open(&path, 48_000.0).expect("open SOFA file");
        assert!(hrtf.measurements() > 4);
        let set = hrtf.speaker_set().expect("speaker set");

        let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
        let onset = |x: &[f32]| {
            let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            x.iter().position(|v| v.abs() > 0.1 * peak).unwrap()
        };
        for (h, name) in [
            (&set.front_right, "front right"),
            (&set.rear_right, "rear right"),
        ] {
            assert!(
                energy(&h.right) > energy(&h.left),
                "{name}: near ear must be louder"
            );
            assert!(
                onset(&h.right) < onset(&h.left),
                "{name}: near ear must hear it first"
            );
        }
        for (h, name) in [
            (&set.front_left, "front left"),
            (&set.rear_left, "rear left"),
        ] {
            assert!(
                energy(&h.left) > energy(&h.right),
                "{name}: near ear must be louder"
            );
            assert!(
                onset(&h.left) < onset(&h.right),
                "{name}: near ear must hear it first"
            );
        }
        let max_len = (MAX_LENGTH_MS * 0.001 * 48_000.0).round() as usize;
        assert!(set.front_left.left.len() <= max_len);
    }
}
