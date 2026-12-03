//! Presets and the remembered state, stored as JSON in the user's config folder:
//!
//! ```text
//! <config dir>/Aurion/
//!   state.json            last settings, restored at start-up
//!   presets/<slug>.json   user presets
//! ```
//!
//! `<config dir>` is `~/Library/Application Support` on macOS, `%APPDATA%` on
//! Windows and `$XDG_CONFIG_HOME` (or `~/.config`) on Linux. Writes go to a
//! temporary file that is renamed into place, so a crash never leaves a
//! half-written file.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::Settings;

/// Version written into every file; newer files are refused instead of misread.
pub const FORMAT_VERSION: u32 = 1;
pub const APP_DIR: &str = "Aurion";

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub settings: Settings,
    /// Shipped with Aurion (cannot be overwritten or deleted).
    pub builtin: bool,
}

/// Presets shipped with Aurion. Their values are Aurion's own starting points.
pub fn builtin_presets() -> Vec<Preset> {
    let base = Settings::default();
    let mut music = base.clone();
    music.eq.enabled = true;
    music.bass.enabled = true;
    music.bass.amount = 3.0;
    music.width.enabled = true;
    music.width.amount = 1.2;

    let mut movie = base.clone();
    movie.surround.enabled = true;
    movie.bass.enabled = true;
    movie.bass.amount = 4.0;
    movie.ambience.enabled = true;
    movie.ambience.mix = 0.12;

    let mut night = base.clone();
    night.night_mode = true;
    night.bass.enabled = true;
    night.bass.amount = -3.0;

    let mut spatial = base.clone();
    spatial.surround.enabled = true;
    spatial.surround.intensity = 0.8;
    spatial.ambience.enabled = true;
    spatial.ambience.mix = 0.1;
    spatial.ambience.size = 0.4;

    let scenes = [
        ("Flat", base.clone()),
        ("Music", music),
        ("Movie", movie),
        ("Night", night),
        ("Spatial", spatial),
    ];
    // Genre curves on the 10-band EQ (31 Hz … 16 kHz), Aurion's own: broad,
    // gentle shapes within ±6 dB. The pre-amp follows the curve, so boosts
    // never clip.
    let genres = GENRE_CURVES.iter().map(|&(name, gains)| {
        let mut s = base.clone();
        s.eq.enabled = true;
        s.eq.gains_db = gains;
        (name, s)
    });
    scenes
        .into_iter()
        .chain(genres)
        .map(|(name, settings)| Preset {
            name: name.into(),
            settings,
            builtin: true,
        })
        .collect()
}

/// Bands: 31, 62, 125, 250, 500 Hz, 1, 2, 4, 8, 16 kHz.
const GENRE_CURVES: [(&str, [f32; 10]); 11] = [
    ("Rock", [4.0, 3.0, 1.5, 0.0, -1.0, -1.0, 1.0, 2.5, 3.5, 3.5]),
    (
        "Pop",
        [-1.0, 0.0, 1.5, 2.5, 2.5, 1.0, 0.0, -0.5, -0.5, -1.0],
    ),
    ("Jazz", [2.0, 1.5, 1.0, 0.5, -1.0, -1.0, 0.0, 1.0, 2.0, 2.5]),
    (
        "Classical",
        [2.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 2.0],
    ),
    (
        "Electronic",
        [5.0, 4.0, 1.0, 0.0, -1.0, 0.5, 0.0, 1.0, 3.0, 4.0],
    ),
    (
        "Hip-Hop",
        [5.0, 4.0, 2.0, 1.0, -1.0, -1.0, 0.5, 0.0, 1.0, 2.0],
    ),
    (
        "Vocal",
        [-2.0, -2.0, -1.0, 0.0, 2.0, 3.0, 3.0, 2.0, 0.0, -1.0],
    ),
    (
        "Bass Booster",
        [6.0, 5.0, 3.5, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    ),
    (
        "Treble Booster",
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 1.5, 3.5, 5.0, 6.0],
    ),
    (
        "Speech",
        [-4.0, -3.0, -1.0, 1.0, 2.0, 3.0, 3.0, 2.0, 0.0, -2.0],
    ),
    (
        "Loudness",
        [5.0, 3.0, 0.5, 0.0, -1.0, 0.0, -0.5, 0.0, 2.5, 3.5],
    ),
];

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Json(serde_json::Error),
    /// The file was written by a newer Aurion.
    NewerFormat {
        found: u32,
    },
    /// Built-in presets cannot be replaced or deleted.
    Builtin(String),
    InvalidName,
    NoConfigDir,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Json(e) => write!(f, "invalid file: {e}"),
            Self::NewerFormat { found } => write!(
                f,
                "file format {found} is newer than this Aurion ({FORMAT_VERSION})"
            ),
            Self::Builtin(name) => write!(f, "'{name}' is a built-in preset"),
            Self::InvalidName => write!(f, "preset name must contain a letter or digit"),
            Self::NoConfigDir => write!(f, "no configuration folder on this system"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

#[derive(Serialize, Deserialize)]
struct PresetFile {
    version: u32,
    name: String,
    settings: Settings,
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u32,
    settings: Settings,
}

/// File-backed preset and state storage rooted at one folder.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The platform's standard location (`<config dir>/Aurion`).
    pub fn default_location() -> Result<Self, StoreError> {
        dirs::config_dir()
            .map(|d| Self::at(d.join(APP_DIR)))
            .ok_or(StoreError::NoConfigDir)
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn presets_dir(&self) -> PathBuf {
        self.root.join("presets")
    }

    fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    /// Built-in presets followed by the user's, sorted by name. Unreadable user
    /// files are skipped and reported in the second element.
    pub fn presets(&self) -> (Vec<Preset>, Vec<(PathBuf, StoreError)>) {
        let mut presets = builtin_presets();
        let mut errors = Vec::new();
        let mut user = Vec::new();
        if let Ok(entries) = fs::read_dir(self.presets_dir()) {
            for path in entries.flatten().map(|e| e.path()) {
                if path.extension().is_some_and(|e| e == "json") {
                    match read_preset(&path) {
                        Ok(p) => user.push(p),
                        Err(e) => errors.push((path, e)),
                    }
                }
            }
        }
        user.sort_by_key(|p| p.name.to_lowercase());
        presets.extend(user);
        (presets, errors)
    }

    /// Find a preset by name, ignoring case.
    pub fn find(&self, name: &str) -> Option<Preset> {
        let wanted = name.trim().to_lowercase();
        self.presets()
            .0
            .into_iter()
            .find(|p| p.name.to_lowercase() == wanted)
    }

    /// Save (or replace) a user preset.
    pub fn save_preset(&self, name: &str, settings: &Settings) -> Result<(), StoreError> {
        let name = name.trim();
        if is_builtin(name) {
            return Err(StoreError::Builtin(name.into()));
        }
        let slug = slug(name).ok_or(StoreError::InvalidName)?;
        let file = PresetFile {
            version: FORMAT_VERSION,
            name: name.into(),
            settings: settings.sanitized(),
        };
        write_json(&self.presets_dir().join(format!("{slug}.json")), &file)
    }

    /// Delete a user preset. Returns `false` if it did not exist.
    pub fn delete_preset(&self, name: &str) -> Result<bool, StoreError> {
        let name = name.trim();
        if is_builtin(name) {
            return Err(StoreError::Builtin(name.into()));
        }
        let slug = slug(name).ok_or(StoreError::InvalidName)?;
        match fs::remove_file(self.presets_dir().join(format!("{slug}.json"))) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// The remembered settings, or `None` on first run.
    pub fn load_state(&self) -> Result<Option<Settings>, StoreError> {
        let text = match fs::read_to_string(self.state_path()) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file: StateFile = serde_json::from_str(&text)?;
        check_version(file.version)?;
        Ok(Some(file.settings.sanitized()))
    }

    pub fn save_state(&self, settings: &Settings) -> Result<(), StoreError> {
        let file = StateFile {
            version: FORMAT_VERSION,
            settings: settings.sanitized(),
        };
        write_json(&self.state_path(), &file)
    }
}

fn is_builtin(name: &str) -> bool {
    builtin_presets()
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case(name))
}

fn check_version(found: u32) -> Result<(), StoreError> {
    if found > FORMAT_VERSION {
        Err(StoreError::NewerFormat { found })
    } else {
        Ok(())
    }
}

fn read_preset(path: &Path) -> Result<Preset, StoreError> {
    let file: PresetFile = serde_json::from_str(&fs::read_to_string(path)?)?;
    check_version(file.version)?;
    Ok(Preset {
        name: file.name,
        settings: file.settings.sanitized(),
        builtin: false,
    })
}

/// File-name-safe form of a preset name (`"Late Night!"` → `"late-night"`).
fn slug(name: &str) -> Option<String> {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    (!out.is_empty()).then_some(out)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    let dir = path.parent().expect("store paths have a parent");
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty store under the system temp folder.
    fn temp_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!(
            "aurion-store-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Store::at(dir)
    }

    #[test]
    fn builtin_presets_are_unique_and_already_valid() {
        let presets = builtin_presets();
        for (i, p) in presets.iter().enumerate() {
            assert!(
                presets[..i]
                    .iter()
                    .all(|q| !q.name.eq_ignore_ascii_case(&p.name)),
                "duplicate {}",
                p.name
            );
            assert_eq!(
                p.settings.sanitized(),
                p.settings,
                "{} changes when sanitized",
                p.name
            );
            assert!(slug(&p.name).is_some(), "{} has no file name", p.name);
        }
        let rock = presets.iter().find(|p| p.name == "Rock").unwrap();
        assert!(rock.settings.eq.enabled && rock.settings.chain_settings().preamp_db < 0.0);
    }

    #[test]
    fn builtins_are_listed_and_protected() {
        let store = temp_store("builtin");
        let (presets, errors) = store.presets();
        assert!(errors.is_empty());
        assert_eq!(presets[0].name, "Flat");
        assert!(presets.iter().all(|p| p.builtin));
        assert!(matches!(
            store.save_preset("music", &Settings::default()),
            Err(StoreError::Builtin(_))
        ));
        assert!(store.delete_preset("Night").is_err());
    }

    #[test]
    fn user_preset_roundtrip() {
        let store = temp_store("roundtrip");
        let mut s = Settings::default();
        s.surround.enabled = true;
        s.bass.amount = 2.5;
        store.save_preset("Late Night!", &s).unwrap();
        let found = store.find("late night!").expect("found");
        assert_eq!(found.name, "Late Night!");
        assert_eq!(found.settings, s);
        assert!(!found.builtin);
        assert!(store.root().join("presets/late-night.json").exists());
        assert!(store.delete_preset("Late Night!").unwrap());
        assert!(!store.delete_preset("Late Night!").unwrap());
        assert!(store.find("Late Night!").is_none());
        fs::remove_dir_all(store.root()).ok();
    }

    #[test]
    fn state_roundtrip_and_first_run() {
        let store = temp_store("state");
        assert_eq!(store.load_state().unwrap(), None);
        let s = Settings {
            night_mode: true,
            ..Default::default()
        };
        store.save_state(&s).unwrap();
        assert_eq!(store.load_state().unwrap(), Some(s));
        fs::remove_dir_all(store.root()).ok();
    }

    #[test]
    fn bad_and_newer_files_are_reported_not_fatal() {
        let store = temp_store("bad");
        let dir = store.root().join("presets");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("broken.json"), "{ nope").unwrap();
        fs::write(
            dir.join("future.json"),
            r#"{"version": 99, "name": "Future", "settings": {}}"#,
        )
        .unwrap();
        let (presets, errors) = store.presets();
        assert_eq!(presets.len(), builtin_presets().len());
        assert_eq!(errors.len(), 2);
        assert!(
            errors
                .iter()
                .any(|(_, e)| matches!(e, StoreError::NewerFormat { found: 99 }))
        );
        fs::remove_dir_all(store.root()).ok();
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Late Night!").as_deref(), Some("late-night"));
        assert_eq!(slug("  Rock  &  Roll ").as_deref(), Some("rock-roll"));
        assert_eq!(slug("Café Jazz").as_deref(), Some("café-jazz"));
        assert_eq!(slug("!!!"), None);
    }
}
