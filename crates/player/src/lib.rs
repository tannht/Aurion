//! Shared pieces of the Aurion terminal tools (`aurion-play`, `aurion-tap`):
//! command-line settings options and the interactive key controls, both working on
//! [`aurion_engine::Settings`].

use std::io::{Write, stdout};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aurion_engine::{HrirChoice, Settings, Store};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};

/// Help text for the options handled by [`SettingsArgs`].
pub const SETTINGS_OPTIONS_HELP: &str = "\
  --preset NAME       start from a preset (see --list-presets)
  --fx LIST           turn on effects: eq,bass,3d,wide,ambience,night,boost
  --hrir FILE.sofa    measured HRIRs for the 3D effect
  --list-presets      print the available presets and exit";

/// Settings-related command-line options shared by the tools.
#[derive(Default)]
pub struct SettingsArgs {
    pub preset: Option<String>,
    pub fx: Option<String>,
    pub hrir: Option<std::path::PathBuf>,
    pub list_presets: bool,
}

impl SettingsArgs {
    /// Consume `arg` (and its value from `rest`) if it is one of ours.
    pub fn take(&mut self, arg: &str, rest: &mut impl Iterator<Item = String>) -> Result<bool> {
        let mut value = |what: &str| rest.next().ok_or_else(|| anyhow!("{arg} needs {what}"));
        match arg {
            "--preset" => self.preset = Some(value("a preset name")?),
            "--fx" => self.fx = Some(value("a list of effects")?),
            "--hrir" => self.hrir = Some(value("a .sofa file")?.into()),
            "--list-presets" => self.list_presets = true,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Build the starting settings: `base` (for example the remembered state),
    /// replaced by `--preset`, then `--fx` and `--hrir` on top.
    pub fn resolve(&self, store: Option<&Store>, base: Settings) -> Result<Settings> {
        let mut settings = base;
        if let Some(name) = &self.preset {
            let preset = match store {
                Some(store) => store.find(name),
                None => aurion_engine::preset::builtin_presets()
                    .into_iter()
                    .find(|p| p.name.eq_ignore_ascii_case(name)),
            };
            settings = preset
                .with_context(|| format!("no preset named '{name}' (see --list-presets)"))?
                .settings;
        }
        if let Some(list) = &self.fx {
            settings.enable_effects(list).map_err(|e| anyhow!(e))?;
        }
        if let Some(path) = &self.hrir {
            // Check the file now rather than after the audio has been rerouted.
            aurion_sofa::load_speaker_set(path, 48_000.0)
                .with_context(|| format!("cannot load HRIRs from {}", path.display()))?;
            let path = path.canonicalize().unwrap_or_else(|_| path.clone());
            settings.surround.hrir = HrirChoice::Sofa { path };
        }
        Ok(settings)
    }
}

/// Print built-in and user presets.
pub fn print_presets(store: Option<&Store>) {
    let presets = match store {
        Some(store) => {
            let (presets, errors) = store.presets();
            for (path, e) in errors {
                eprintln!("skipping {}: {e}", path.display());
            }
            presets
        }
        None => aurion_engine::preset::builtin_presets(),
    };
    for p in presets {
        let kind = if p.builtin { "built-in" } else { "user" };
        println!("{:<16} {kind:<9} {}", p.name, p.settings.summary());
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
pub const KEYS_HELP: &str = "Keys: 1 EQ · 2 Bass · 3 3D · 4 Wide · 5 Ambience · 6 Night · 7 Boost · \
b on/off (A/B) · +/- 3D intensity · [/] ambience · q quit";

/// Apply one effect key to `settings`. Returns `false` for keys it does not handle.
pub fn apply_key(settings: &mut Settings, key: char) -> bool {
    match key {
        '1' => settings.eq.enabled ^= true,
        '2' => settings.bass.enabled ^= true,
        '3' => settings.surround.enabled ^= true,
        '4' => settings.width.enabled ^= true,
        '5' => settings.ambience.enabled ^= true,
        '6' => settings.night_mode ^= true,
        '7' => settings.boost.enabled ^= true,
        'b' | ' ' => settings.enabled ^= true,
        '+' | '=' => settings.surround.intensity = (settings.surround.intensity + 0.1).min(1.0),
        '-' => settings.surround.intensity = (settings.surround.intensity - 0.1).max(0.0),
        ']' => settings.ambience.mix = (settings.ambience.mix + 0.05).min(1.0),
        '[' => settings.ambience.mix = (settings.ambience.mix - 0.05).max(0.0),
        _ => return false,
    }
    true
}

/// Interactive loop: redraws `status(&settings)` every 100 ms, applies the effect
/// keys to `settings`, calls `apply` after every change and passes other character
/// keys to `extra` (which may change `settings` and returns whether it did).
/// Returns when the user presses q, Esc or Ctrl-C. The terminal is restored on exit.
pub fn control_loop(
    settings: &mut Settings,
    mut status: impl FnMut(&Settings) -> String,
    mut apply: impl FnMut(&Settings),
    mut extra: impl FnMut(char, &mut Settings) -> bool,
) -> Result<()> {
    let _raw = RawMode::enable()?;
    loop {
        let mut line = format!("\r{}", status(settings));
        let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(160);
        if line.chars().count() > width.saturating_sub(1) {
            line = line.chars().take(width.saturating_sub(1).max(20)).collect();
        }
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
        let changed = match code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Char(c) => apply_key(settings, c) || extra(c, settings),
            _ => false,
        };
        if changed {
            apply(settings);
        }
    }
}

/// Fail with a clear message for options a tool does not accept.
pub fn unexpected(arg: &str) -> Result<()> {
    bail!("unexpected argument '{arg}' (see --help)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_toggle_effects() {
        let mut s = Settings::default();
        assert!(apply_key(&mut s, '3'));
        assert!(s.surround.enabled);
        assert!(apply_key(&mut s, '-'));
        assert!((s.surround.intensity - 0.9).abs() < 1e-6);
        assert!(apply_key(&mut s, 'b'));
        assert!(!s.enabled);
        assert!(!apply_key(&mut s, 'x'));
    }

    #[test]
    fn args_resolve_preset_then_effects() {
        let mut args = SettingsArgs::default();
        let mut rest = vec!["night".to_string(), "3d".to_string()].into_iter();
        assert!(args.take("--preset", &mut rest).unwrap());
        assert!(args.take("--fx", &mut rest).unwrap());
        assert!(!args.take("--other", &mut rest).unwrap());
        let s = args.resolve(None, Settings::default()).unwrap();
        assert!(s.night_mode && s.surround.enabled);
        args.preset = Some("does not exist".into());
        assert!(args.resolve(None, Settings::default()).is_err());
    }
}
