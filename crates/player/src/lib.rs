//! Shared pieces of the Aurion listening tools (`aurion-play`, `aurion-tap`):
//! effect toggles and the interactive terminal controls.

use std::io::{Write, stdout};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use aurion_dsp::ChainSettings;
use aurion_dsp::eq::{Band, GRAPHIC_10_FREQS, OCTAVE_Q, peak_gain_db};
use aurion_dsp::virtualizer::HrirSet;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};

/// HRIRs for the 3D virtualizer at `sample_rate`: measured ones from a SOFA file
/// when `sofa` is given, otherwise the built-in spherical-head model.
pub fn load_hrirs(sofa: Option<&Path>, sample_rate: f32) -> Result<HrirSet> {
    match sofa {
        Some(path) => aurion_sofa::load_speaker_set(path, sample_rate)
            .with_context(|| format!("cannot load HRIRs from {}", path.display())),
        None => Ok(HrirSet::spherical_head(sample_rate)),
    }
}

/// Short description of the HRIR source for status output.
pub fn hrir_label(sofa: Option<&Path>) -> String {
    match sofa {
        Some(path) => format!(
            "HRIR {}",
            path.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ),
        None => "HRIR spherical-head model".into(),
    }
}

/// Demo "smile" curve for the graphic EQ toggle.
pub const EQ_DEMO_DB: [f32; 10] = [4.0, 3.0, 1.0, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0];

#[derive(Clone, Copy, Debug)]
pub struct Fx {
    pub bypass: bool,
    pub eq: bool,
    pub bass: bool,
    pub virtualizer: bool,
    pub intensity: f32,
    pub wide: bool,
    pub ambience: bool,
    pub ambience_mix: f32,
    pub night: bool,
    pub boost: bool,
}

impl Default for Fx {
    fn default() -> Self {
        Self {
            bypass: false,
            eq: false,
            bass: false,
            virtualizer: false,
            intensity: 1.0,
            wide: false,
            ambience: false,
            ambience_mix: 0.18,
            night: false,
            boost: false,
        }
    }
}

impl Fx {
    pub fn parse_list(list: &str) -> Result<Self> {
        let mut fx = Self::default();
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match name {
                "eq" => fx.eq = true,
                "bass" => fx.bass = true,
                "3d" => fx.virtualizer = true,
                "wide" => fx.wide = true,
                "ambience" => fx.ambience = true,
                "night" => fx.night = true,
                "boost" => fx.boost = true,
                other => {
                    bail!("unknown effect '{other}' (use eq,bass,3d,wide,ambience,night,boost)")
                }
            }
        }
        Ok(fx)
    }

    pub fn settings(&self, sample_rate: f32) -> ChainSettings {
        if self.bypass {
            return ChainSettings::default();
        }
        let mut s = ChainSettings {
            eq_enabled: self.eq,
            eq_gains_db: EQ_DEMO_DB,
            bass_db: if self.bass { 6.0 } else { 0.0 },
            virtualizer_enabled: self.virtualizer,
            width: if self.wide { 1.5 } else { 1.0 },
            ambience_enabled: self.ambience,
            night_mode: self.night,
            boost_db: if self.boost { 6.0 } else { 0.0 },
            ..Default::default()
        };
        s.virtualizer.intensity = self.intensity;
        s.ambience.mix = self.ambience_mix;

        // Automatic pre-amp so EQ and bass boosts do not just hit the limiter.
        let mut bands: Vec<Band> = Vec::new();
        if self.eq {
            bands.extend(
                GRAPHIC_10_FREQS
                    .iter()
                    .zip(EQ_DEMO_DB)
                    .map(|(&f, g)| Band::peaking(f, OCTAVE_Q, g)),
            );
        }
        if self.bass {
            bands.push(Band::new(
                aurion_dsp::biquad::FilterKind::LowShelf,
                aurion_dsp::chain::BASS_SHELF_HZ,
                0.707,
                s.bass_db,
            ));
        }
        s.preamp_db = -peak_gain_db(&bands, sample_rate);
        s
    }

    pub fn status(&self) -> String {
        let on = |b: bool| if b { "ON " } else { "off" };
        if self.bypass {
            return "BYPASS (all effects off — press b to return)".into();
        }
        format!(
            "1 EQ {}  2 Bass {}  3 3D {} ({:.0}%)  4 Wide {}  5 Ambience {} ({:.0}%)  6 Night {}  7 Boost {}",
            on(self.eq),
            on(self.bass),
            on(self.virtualizer),
            self.intensity * 100.0,
            on(self.wide),
            on(self.ambience),
            self.ambience_mix * 100.0,
            on(self.night),
            on(self.boost),
        )
    }
}

/// Restores the terminal even if we exit through an error.
pub struct RawMode;

impl RawMode {
    pub fn enable() -> Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(stdout(), cursor::Hide)?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = execute!(stdout(), cursor::Show);
        let _ = terminal::disable_raw_mode();
        println!();
    }
}

/// Help line for the keys handled by [`control_loop`].
pub const KEYS_HELP: &str =
    "Keys: 1-7 toggle effects · b bypass (A/B) · +/- 3D intensity · [/] ambience · q quit";

/// Interactive loop: redraws `status(&fx)` every 100 ms, maps the effect keys onto
/// `fx`, calls `apply` after every change and passes any other character key to `extra`.
/// Returns when the user presses q, Esc or Ctrl-C. The terminal is restored on exit.
pub fn control_loop(
    fx: &mut Fx,
    mut status: impl FnMut(&Fx) -> String,
    mut apply: impl FnMut(&Fx),
    mut extra: impl FnMut(char),
) -> Result<()> {
    let _raw = RawMode::enable()?;
    loop {
        let mut line = format!("\r{}", status(fx));
        let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(160);
        line.truncate(width.saturating_sub(1).max(20));
        execute!(stdout(), terminal::Clear(terminal::ClearType::CurrentLine))?;
        print!("{line}");
        stdout().flush()?;

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) = event::read()?
        else {
            continue;
        };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Char('1') => fx.eq ^= true,
            KeyCode::Char('2') => fx.bass ^= true,
            KeyCode::Char('3') => fx.virtualizer ^= true,
            KeyCode::Char('4') => fx.wide ^= true,
            KeyCode::Char('5') => fx.ambience ^= true,
            KeyCode::Char('6') => fx.night ^= true,
            KeyCode::Char('7') => fx.boost ^= true,
            KeyCode::Char('b') | KeyCode::Char(' ') => fx.bypass ^= true,
            KeyCode::Char('+') | KeyCode::Char('=') => fx.intensity = (fx.intensity + 0.1).min(1.0),
            KeyCode::Char('-') => fx.intensity = (fx.intensity - 0.1).max(0.0),
            KeyCode::Char(']') => fx.ambience_mix = (fx.ambience_mix + 0.05).min(1.0),
            KeyCode::Char('[') => fx.ambience_mix = (fx.ambience_mix - 0.05).max(0.0),
            KeyCode::Char(c) => {
                extra(c);
                continue;
            }
            _ => continue,
        }
        apply(fx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fx_list_parsing() {
        let fx = Fx::parse_list("3d, bass").unwrap();
        assert!(fx.virtualizer && fx.bass && !fx.eq);
        assert!(Fx::parse_list("nope").is_err());
    }

    #[test]
    fn preamp_compensates_boosts() {
        let fx = Fx {
            eq: true,
            bass: true,
            ..Fx::default()
        };
        let s = fx.settings(48_000.0);
        assert!(s.preamp_db < -5.0, "{}", s.preamp_db);
        assert_eq!(
            Fx { bypass: true, ..fx }.settings(48_000.0),
            ChainSettings::default()
        );
    }
}
