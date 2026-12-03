//! User-facing settings: what the UI shows and what presets store.
//!
//! Every effect has an on/off switch and an amount, so turning an effect off and
//! on again restores its last amount. Missing fields in stored JSON fall back to
//! their defaults, which keeps old preset files loadable after new settings are
//! added. Values are clamped to safe ranges by [`Settings::sanitized`].

use std::path::PathBuf;

use aurion_dsp::ChainSettings;
use aurion_dsp::biquad::FilterKind;
use aurion_dsp::chain::BASS_SHELF_HZ;
use aurion_dsp::eq::{Band, GRAPHIC_10_FREQS, OCTAVE_Q, peak_gain_db};
use aurion_dsp::virtualizer::HrirSet;
use serde::{Deserialize, Serialize};

/// Range of the graphic EQ sliders and the bass control, in dB.
pub const GAIN_RANGE_DB: f32 = 12.0;
/// Highest volume boost, in dB.
pub const MAX_BOOST_DB: f32 = 12.0;
/// Rate used for the automatic pre-amp estimate; the result barely depends on it.
const PREAMP_ESTIMATE_RATE: f32 = 48_000.0;

/// Where the 3D virtualizer gets its head-related impulse responses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HrirChoice {
    /// Built-in spherical-head model (no file needed).
    #[default]
    SphericalHead,
    /// Measured HRIRs from a SOFA file.
    Sofa { path: PathBuf },
}

impl HrirChoice {
    /// Build the virtualizer's speaker HRIRs at `sample_rate`.
    pub fn load(&self, sample_rate: f32) -> Result<HrirSet, String> {
        match self {
            Self::SphericalHead => Ok(HrirSet::spherical_head(sample_rate)),
            Self::Sofa { path } => aurion_sofa::load_speaker_set(path, sample_rate)
                .map_err(|e| format!("{}: {e}", path.display())),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::SphericalHead => "spherical-head model".into(),
            Self::Sofa { path } => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    /// Gains of the 10 octave bands ([`GRAPHIC_10_FREQS`]), in dB.
    pub gains_db: [f32; 10],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            gains_db: [4.0, 3.0, 1.0, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0],
        }
    }
}

/// An effect with a switch and one amount.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Level {
    pub enabled: bool,
    pub amount: f32,
}

impl Level {
    const fn new(amount: f32) -> Self {
        Self {
            enabled: false,
            amount,
        }
    }

    fn effective(&self, off: f32) -> f32 {
        if self.enabled { self.amount } else { off }
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::new(0.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurroundSettings {
    pub enabled: bool,
    /// 0 = dry stereo, 1 = fully virtualized.
    pub intensity: f32,
    pub hrir: HrirChoice,
}

impl Default for SurroundSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 1.0,
            hrir: HrirChoice::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmbienceSettings {
    pub enabled: bool,
    /// Wet/dry balance, 0..1.
    pub mix: f32,
    pub decay_s: f32,
    /// Room size, 0..1.
    pub size: f32,
}

impl Default for AmbienceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mix: 0.18,
            decay_s: 1.2,
            size: 0.6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Master switch. When off the engine releases the system audio entirely.
    pub enabled: bool,
    pub eq: EqSettings,
    /// Low-shelf gain in dB.
    pub bass: Level,
    pub surround: SurroundSettings,
    /// Stereo width: 0 = mono, 1 = unchanged, 2 = extra wide.
    pub width: Level,
    pub ambience: AmbienceSettings,
    pub night_mode: bool,
    /// Volume boost in dB before the limiter.
    pub boost: Level,
    /// Limiter ceiling in dBFS.
    pub ceiling_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            eq: EqSettings::default(),
            bass: Level::new(6.0),
            surround: SurroundSettings::default(),
            width: Level::new(1.5),
            ambience: AmbienceSettings::default(),
            night_mode: false,
            boost: Level::new(6.0),
            ceiling_db: -0.3,
        }
    }
}

fn clamp(x: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if x.is_finite() {
        x.clamp(lo, hi)
    } else {
        fallback
    }
}

impl Settings {
    /// A copy with every value forced into its valid range (NaN becomes the default).
    pub fn sanitized(&self) -> Self {
        let d = Self::default();
        let mut s = self.clone();
        for (g, dg) in s.eq.gains_db.iter_mut().zip(d.eq.gains_db) {
            *g = clamp(*g, -GAIN_RANGE_DB, GAIN_RANGE_DB, dg);
        }
        s.bass.amount = clamp(s.bass.amount, -GAIN_RANGE_DB, GAIN_RANGE_DB, d.bass.amount);
        s.surround.intensity = clamp(s.surround.intensity, 0.0, 1.0, d.surround.intensity);
        s.width.amount = clamp(s.width.amount, 0.0, 2.0, d.width.amount);
        s.ambience.mix = clamp(s.ambience.mix, 0.0, 1.0, d.ambience.mix);
        s.ambience.decay_s = clamp(s.ambience.decay_s, 0.1, 10.0, d.ambience.decay_s);
        s.ambience.size = clamp(s.ambience.size, 0.0, 1.0, d.ambience.size);
        s.boost.amount = clamp(s.boost.amount, 0.0, MAX_BOOST_DB, d.boost.amount);
        s.ceiling_db = clamp(s.ceiling_db, -12.0, 0.0, d.ceiling_db);
        s
    }

    /// Whether going from `self` to `next` needs the audio backend rebuilt
    /// (anything else is applied live).
    pub fn needs_restart(&self, next: &Settings) -> bool {
        self.enabled != next.enabled || self.surround.hrir != next.surround.hrir
    }

    /// The DSP chain parameters, including an automatic pre-amp that keeps EQ and
    /// bass boosts from driving the limiter.
    pub fn chain_settings(&self) -> ChainSettings {
        let s = self.sanitized();
        let mut c = ChainSettings {
            eq_enabled: s.eq.enabled,
            eq_gains_db: s.eq.gains_db,
            bass_db: s.bass.effective(0.0),
            virtualizer_enabled: s.surround.enabled,
            width: s.width.effective(1.0),
            ambience_enabled: s.ambience.enabled,
            night_mode: s.night_mode,
            boost_db: s.boost.effective(0.0),
            ceiling_db: s.ceiling_db,
            ..ChainSettings::default()
        };
        c.virtualizer.intensity = s.surround.intensity;
        c.ambience.mix = s.ambience.mix;
        c.ambience.decay_s = s.ambience.decay_s;
        c.ambience.size = s.ambience.size;

        let mut bands = Vec::with_capacity(11);
        if s.eq.enabled {
            bands.extend(
                GRAPHIC_10_FREQS
                    .iter()
                    .zip(s.eq.gains_db)
                    .map(|(&f, g)| Band::peaking(f, OCTAVE_Q, g)),
            );
        }
        if c.bass_db != 0.0 {
            bands.push(Band::new(
                FilterKind::LowShelf,
                BASS_SHELF_HZ,
                0.707,
                c.bass_db,
            ));
        }
        c.preamp_db = -peak_gain_db(&bands, PREAMP_ESTIMATE_RATE);
        c
    }

    /// One-line summary of the effects (for terminal tools).
    pub fn summary(&self) -> String {
        if !self.enabled {
            return "OFF".into();
        }
        let on = |b: bool| if b { "ON " } else { "off" };
        format!(
            "EQ {}  Bass {} ({:+.0} dB)  3D {} ({:.0}%)  Wide {}  Ambience {} ({:.0}%)  Night {}  Boost {} ({:+.0} dB)",
            on(self.eq.enabled),
            on(self.bass.enabled),
            self.bass.amount,
            on(self.surround.enabled),
            self.surround.intensity * 100.0,
            on(self.width.enabled),
            on(self.ambience.enabled),
            self.ambience.mix * 100.0,
            on(self.night_mode),
            on(self.boost.enabled),
            self.boost.amount,
        )
    }

    /// Turn on the effects named in a comma-separated list
    /// (`eq,bass,3d,wide,ambience,night,boost`).
    pub fn enable_effects(&mut self, list: &str) -> Result<(), String> {
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match name {
                "eq" => self.eq.enabled = true,
                "bass" => self.bass.enabled = true,
                "3d" => self.surround.enabled = true,
                "wide" => self.width.enabled = true,
                "ambience" => self.ambience.enabled = true,
                "night" => self.night_mode = true,
                "boost" => self.boost.enabled = true,
                other => {
                    return Err(format!(
                        "unknown effect '{other}' (use eq,bass,3d,wide,ambience,night,boost)"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_audibly_neutral() {
        let c = Settings::default().chain_settings();
        assert!(!c.eq_enabled && !c.virtualizer_enabled && !c.ambience_enabled && !c.night_mode);
        assert_eq!(
            (c.bass_db, c.boost_db, c.width, c.preamp_db),
            (0.0, 0.0, 1.0, 0.0)
        );
    }

    #[test]
    fn effects_switch_but_keep_their_amount() {
        let mut s = Settings::default();
        s.bass.amount = 4.0;
        assert_eq!(s.chain_settings().bass_db, 0.0);
        s.bass.enabled = true;
        assert_eq!(s.chain_settings().bass_db, 4.0);
        s.width.enabled = true;
        assert_eq!(s.chain_settings().width, 1.5);
    }

    #[test]
    fn preamp_compensates_boosts() {
        let mut s = Settings::default();
        s.enable_effects("eq,bass").unwrap();
        assert!(s.chain_settings().preamp_db < -5.0);
        s.bass.amount = -6.0;
        s.eq.enabled = false;
        assert_eq!(s.chain_settings().preamp_db, 0.0);
    }

    #[test]
    fn sanitizing_clamps_and_replaces_nan() {
        let mut s = Settings::default();
        s.eq.gains_db[0] = 40.0;
        s.boost.amount = f32::NAN;
        s.surround.intensity = -1.0;
        let c = s.sanitized();
        assert_eq!(c.eq.gains_db[0], GAIN_RANGE_DB);
        assert_eq!(c.boost.amount, Settings::default().boost.amount);
        assert_eq!(c.surround.intensity, 0.0);
    }

    #[test]
    fn json_roundtrip_and_missing_fields_default() {
        let mut s = Settings::default();
        s.surround.hrir = HrirChoice::Sofa {
            path: "/tmp/kemar.sofa".into(),
        };
        s.night_mode = true;
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);

        let partial: Settings = serde_json::from_str(r#"{"night_mode": true}"#).unwrap();
        assert!(partial.night_mode);
        assert_eq!(partial.bass, Settings::default().bass);
    }

    #[test]
    fn restart_only_for_structural_changes() {
        let a = Settings::default();
        let mut b = a.clone();
        b.surround.enabled = true;
        b.eq.gains_db[3] = 5.0;
        assert!(!a.needs_restart(&b));
        b.surround.hrir = HrirChoice::Sofa {
            path: "x.sofa".into(),
        };
        assert!(a.needs_restart(&b));
        let off = Settings {
            enabled: false,
            ..a.clone()
        };
        assert!(a.needs_restart(&off));
    }

    #[test]
    fn effect_list_parsing() {
        let mut s = Settings::default();
        s.enable_effects("3d, night").unwrap();
        assert!(s.surround.enabled && s.night_mode && !s.eq.enabled);
        assert!(s.enable_effects("nope").is_err());
    }
}
