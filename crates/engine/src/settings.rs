//! User-facing settings: what the UI shows and what presets store.
//!
//! Every effect has an on/off switch and an amount, so turning an effect off and
//! on again restores its last amount. Missing fields in stored JSON fall back to
//! their defaults, which keeps old preset files loadable after new settings are
//! added. Values are clamped to safe ranges by [`Settings::sanitized`].

use std::path::PathBuf;

use aurion_autoeq::{Filter, FilterType};
use aurion_dsp::ChainSettings;
use aurion_dsp::biquad::FilterKind;
use aurion_dsp::chain::{BASS_SHELF_HZ, FIDELITY_SHELF_HZ, MAX_CORRECTION_BANDS};
use aurion_dsp::eq::{
    Band, GRAPHIC_10_FREQS, GRAPHIC_31_FREQS, OCTAVE_Q, THIRD_OCTAVE_Q, peak_gain_db,
};
use aurion_dsp::pitch::MAX_SEMITONES;
use aurion_dsp::virtualizer::HrirSet;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    /// Use the 31 third-octave bands instead of the 10 octave bands. Each mode keeps
    /// its own gains.
    pub thirty_one: bool,
    /// Gains of the 10 octave bands ([`GRAPHIC_10_FREQS`]), in dB.
    pub gains_db: [f32; 10],
    /// Gains of the 31 third-octave bands ([`GRAPHIC_31_FREQS`]), in dB.
    pub gains_31_db: [f32; 31],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            thirty_one: false,
            gains_db: [4.0, 3.0, 1.0, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0],
            gains_31_db: [0.0; 31],
        }
    }
}

impl EqSettings {
    /// The bands the active mode applies (for the pre-amp estimate).
    fn bands(&self) -> Vec<Band> {
        if self.thirty_one {
            GRAPHIC_31_FREQS
                .iter()
                .zip(self.gains_31_db)
                .map(|(&f, g)| Band::peaking(f, THIRD_OCTAVE_Q, g))
                .collect()
        } else {
            GRAPHIC_10_FREQS
                .iter()
                .zip(self.gains_db)
                .map(|(&f, g)| Band::peaking(f, OCTAVE_Q, g))
                .collect()
        }
    }
}

/// Per-app volume (macOS). Apps are keyed by bundle identifier; an app missing
/// from `volumes` plays at full volume.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppVolumes {
    pub enabled: bool,
    /// Bundle identifier → volume, 0..1.
    pub volumes: BTreeMap<String, f32>,
    /// Bundle identifier → display name, so apps that are not running can still be listed.
    pub names: BTreeMap<String, String>,
}

impl AppVolumes {
    /// Apps that need their own tap: switched on and not at full volume.
    pub fn adjusted(&self) -> BTreeMap<String, f32> {
        if !self.enabled {
            return BTreeMap::new();
        }
        self.volumes
            .iter()
            .filter(|(_, v)| **v < 1.0)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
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

/// A headphone correction curve, kept in the settings so it works offline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeadphoneProfile {
    /// Headphone model, e.g. "Sennheiser HD 600".
    pub name: String,
    /// Who measured it (for AutoEq profiles: oratory1990, crinacle, ...).
    pub source: String,
    pub filters: Vec<Filter>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorrectionSettings {
    pub enabled: bool,
    pub profile: Option<HeadphoneProfile>,
}

impl CorrectionSettings {
    /// The active filters as DSP bands (empty when off or no profile).
    pub fn bands(&self) -> Vec<Band> {
        let Some(profile) = self.profile.as_ref().filter(|_| self.enabled) else {
            return Vec::new();
        };
        profile
            .filters
            .iter()
            .filter(|f| f.freq_hz.is_finite() && f.gain_db.is_finite() && f.q.is_finite())
            .take(MAX_CORRECTION_BANDS)
            .map(|f| {
                let kind = match f.kind {
                    FilterType::Peaking => FilterKind::Peaking,
                    FilterType::LowShelf => FilterKind::LowShelf,
                    FilterType::HighShelf => FilterKind::HighShelf,
                    FilterType::LowPass => FilterKind::LowPass,
                    FilterType::HighPass => FilterKind::HighPass,
                    FilterType::Notch => FilterKind::Notch,
                };
                Band::new(
                    kind,
                    f.freq_hz.clamp(10.0, 24_000.0),
                    f.q.clamp(0.05, 20.0),
                    f.gain_db.clamp(-24.0, 24.0),
                )
            })
            .collect()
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
    /// Headphone correction (AutoEq), applied before the user's EQ.
    pub correction: CorrectionSettings,
    pub eq: EqSettings,
    /// Low-shelf gain in dB.
    pub bass: Level,
    /// High-shelf ("air") gain in dB.
    pub fidelity: Level,
    /// Pitch shift in semitones.
    pub pitch: Level,
    pub surround: SurroundSettings,
    /// Stereo width: 0 = mono, 1 = unchanged, 2 = extra wide.
    pub width: Level,
    pub ambience: AmbienceSettings,
    pub night_mode: bool,
    /// Volume boost in dB before the limiter.
    pub boost: Level,
    /// Limiter ceiling in dBFS.
    pub ceiling_db: f32,
    /// Per-app volume; not part of presets.
    pub apps: AppVolumes,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            correction: CorrectionSettings::default(),
            eq: EqSettings::default(),
            bass: Level::new(6.0),
            fidelity: Level::new(4.0),
            pitch: Level::new(-2.0),
            surround: SurroundSettings::default(),
            width: Level::new(1.5),
            ambience: AmbienceSettings::default(),
            night_mode: false,
            boost: Level::new(6.0),
            ceiling_db: -0.3,
            apps: AppVolumes::default(),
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
        for g in &mut s.eq.gains_31_db {
            *g = clamp(*g, -GAIN_RANGE_DB, GAIN_RANGE_DB, 0.0);
        }
        s.bass.amount = clamp(s.bass.amount, -GAIN_RANGE_DB, GAIN_RANGE_DB, d.bass.amount);
        s.fidelity.amount = clamp(
            s.fidelity.amount,
            -GAIN_RANGE_DB,
            GAIN_RANGE_DB,
            d.fidelity.amount,
        );
        s.pitch.amount = clamp(
            s.pitch.amount,
            -MAX_SEMITONES,
            MAX_SEMITONES,
            d.pitch.amount,
        );
        // An entry without a name predates bundle-identifier keys (or is corrupt): drop it.
        let names = &s.apps.names;
        s.apps
            .volumes
            .retain(|k, v| !k.is_empty() && v.is_finite() && names.contains_key(k));
        let volumes = &s.apps.volumes;
        s.apps.names.retain(|k, _| volumes.contains_key(k));
        for v in s.apps.volumes.values_mut() {
            *v = v.clamp(0.0, 1.0);
        }
        s.surround.intensity = clamp(s.surround.intensity, 0.0, 1.0, d.surround.intensity);
        s.width.amount = clamp(s.width.amount, 0.0, 2.0, d.width.amount);
        s.ambience.mix = clamp(s.ambience.mix, 0.0, 1.0, d.ambience.mix);
        s.ambience.decay_s = clamp(s.ambience.decay_s, 0.1, 10.0, d.ambience.decay_s);
        s.ambience.size = clamp(s.ambience.size, 0.0, 1.0, d.ambience.size);
        s.boost.amount = clamp(s.boost.amount, 0.0, MAX_BOOST_DB, d.boost.amount);
        s.ceiling_db = clamp(s.ceiling_db, -12.0, 0.0, d.ceiling_db);
        if let Some(profile) = &mut s.correction.profile {
            profile
                .filters
                .retain(|f| f.freq_hz.is_finite() && f.gain_db.is_finite() && f.q.is_finite());
            profile.filters.truncate(MAX_CORRECTION_BANDS);
        }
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
            eq_31: s.eq.thirty_one,
            eq_gains_db: s.eq.gains_db,
            eq_gains_31_db: s.eq.gains_31_db,
            bass_db: s.bass.effective(0.0),
            fidelity_db: s.fidelity.effective(0.0),
            pitch_semitones: s.pitch.effective(0.0),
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

        let correction = s.correction.bands();
        for (slot, band) in c.correction.iter_mut().zip(&correction) {
            *slot = *band;
        }
        c.correction_len = correction.len();

        // The pre-amp covers the combined boost of correction, EQ and the shelves.
        let mut bands = correction;
        if s.eq.enabled {
            bands.extend(s.eq.bands());
        }
        if c.fidelity_db != 0.0 {
            bands.push(Band::new(
                FilterKind::HighShelf,
                FIDELITY_SHELF_HZ,
                0.707,
                c.fidelity_db,
            ));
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

    /// `self` with the EQ of `preset`. A preset is an EQ curve: the effects,
    /// boost and headphone correction stay as the listener set them.
    pub fn with_preset(&self, preset: &Settings) -> Settings {
        Settings {
            eq: preset.eq.clone(),
            ..self.clone()
        }
    }

    /// One-line summary of the effects (for terminal tools).
    pub fn summary(&self) -> String {
        if !self.enabled {
            return "OFF".into();
        }
        let on = |b: bool| if b { "ON " } else { "off" };
        let correction = match &self.correction.profile {
            Some(p) => format!("HP {} ({})  ", on(self.correction.enabled), p.name),
            None => String::new(),
        };
        format!(
            "{correction}EQ {}{}  Bass {} ({:+.0} dB)  Fidelity {} ({:+.0} dB)  Pitch {} ({:+.1} st)  3D {} ({:.0}%)  Wide {}  Ambience {} ({:.0}%)  Night {}  Boost {} ({:+.0} dB)",
            on(self.eq.enabled),
            if self.eq.thirty_one { " (31)" } else { "" },
            on(self.bass.enabled),
            self.bass.amount,
            on(self.fidelity.enabled),
            self.fidelity.amount,
            on(self.pitch.enabled),
            self.pitch.amount,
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
    /// (`eq,bass,fidelity,pitch,3d,wide,ambience,night,boost`).
    pub fn enable_effects(&mut self, list: &str) -> Result<(), String> {
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match name {
                "eq" => self.eq.enabled = true,
                "bass" => self.bass.enabled = true,
                "fidelity" => self.fidelity.enabled = true,
                "pitch" => self.pitch.enabled = true,
                "3d" => self.surround.enabled = true,
                "wide" => self.width.enabled = true,
                "ambience" => self.ambience.enabled = true,
                "night" => self.night_mode = true,
                "boost" => self.boost.enabled = true,
                other => {
                    return Err(format!(
                        "unknown effect '{other}' (use eq,bass,fidelity,pitch,3d,wide,ambience,night,boost)"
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
    fn preamp_follows_the_active_eq_mode() {
        let mut s = Settings::default();
        s.eq.enabled = true;
        s.eq.gains_db = [0.0; 10];
        assert_eq!(s.chain_settings().preamp_db, 0.0);
        s.eq.thirty_one = true;
        s.eq.gains_31_db[10] = 6.0;
        s.eq.gains_31_db[11] = 6.0;
        let c = s.chain_settings();
        assert!(c.eq_31 && c.preamp_db < -6.0, "{}", c.preamp_db);
        s.fidelity.enabled = true;
        assert!(s.chain_settings().fidelity_db > 0.0);
    }

    #[test]
    fn app_volumes_only_tap_turned_down_apps() {
        let mut a = AppVolumes::default();
        a.volumes.insert("com.apple.Music".into(), 0.5);
        a.volumes.insert("com.spotify.client".into(), 1.0);
        assert!(a.adjusted().is_empty(), "off");
        a.enabled = true;
        assert_eq!(a.adjusted().keys().collect::<Vec<_>>(), ["com.apple.Music"]);
    }

    #[test]
    fn app_volumes_without_a_name_are_dropped() {
        let mut s = Settings::default();
        s.apps.volumes.insert("Orca Agents".into(), 0.8);
        s.apps.volumes.insert("com.apple.Music".into(), 0.5);
        s.apps
            .names
            .insert("com.apple.Music".into(), "Music".into());
        s.apps.names.insert("com.gone.App".into(), "Gone".into());
        let c = s.sanitized();
        assert_eq!(
            c.apps.volumes.keys().collect::<Vec<_>>(),
            ["com.apple.Music"]
        );
        assert_eq!(c.apps.names.keys().collect::<Vec<_>>(), ["com.apple.Music"]);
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

    fn profile() -> HeadphoneProfile {
        HeadphoneProfile {
            name: "Test Phone".into(),
            source: "src".into(),
            filters: vec![
                Filter {
                    kind: FilterType::LowShelf,
                    freq_hz: 105.0,
                    gain_db: 6.0,
                    q: 0.7,
                },
                Filter {
                    kind: FilterType::Peaking,
                    freq_hz: 3000.0,
                    gain_db: f32::NAN,
                    q: 1.0,
                },
            ],
        }
    }

    #[test]
    fn correction_reaches_the_chain_with_preamp() {
        let mut s = Settings::default();
        s.correction.profile = Some(profile());
        assert_eq!(s.chain_settings().correction_len, 0, "off by default");
        s.correction.enabled = true;
        let c = s.chain_settings();
        assert_eq!(c.correction_len, 1, "invalid filters are dropped");
        assert_eq!(c.correction[0].kind, FilterKind::LowShelf);
        assert!(c.preamp_db < -5.0, "{}", c.preamp_db);
    }

    #[test]
    fn presets_keep_personal_gear() {
        let mut mine = Settings {
            correction: CorrectionSettings {
                enabled: true,
                profile: Some(profile()),
            },
            ..Default::default()
        };
        mine.surround.hrir = HrirChoice::Sofa {
            path: "me.sofa".into(),
        };
        let mine = mine.sanitized();
        assert_eq!(mine.correction.profile.as_ref().unwrap().filters.len(), 1);
        let mut mine = mine;
        mine.bass.enabled = true;
        let mut preset = Settings::default();
        preset.surround.enabled = true;
        preset.night_mode = true;
        preset.eq.enabled = true;
        preset.eq.gains_db[0] = 4.0;
        let applied = mine.with_preset(&preset);
        assert_eq!(applied.eq, preset.eq, "the preset's EQ is applied");
        assert!(
            !applied.night_mode && !applied.surround.enabled,
            "effects untouched"
        );
        assert!(applied.bass.enabled);
        assert_eq!(applied.correction, mine.correction);
        assert_eq!(applied.surround.hrir, mine.surround.hrir);
    }

    #[test]
    fn effect_list_parsing() {
        let mut s = Settings::default();
        s.enable_effects("3d, night, pitch").unwrap();
        assert!(s.pitch.enabled);
        assert!(s.surround.enabled && s.night_mode && !s.eq.enabled);
        assert!(s.enable_effects("nope").is_err());
    }
}
