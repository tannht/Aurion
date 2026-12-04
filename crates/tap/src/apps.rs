//! Per-app volume (macOS 14.2+).
//!
//! Core Audio lists every process that has opened audio. Helper processes are
//! grouped under the app the user knows (Safari's audio comes from a WebKit GPU
//! process, Chrome's from "Google Chrome Helper"), using the process macOS
//! holds responsible for each one.
//!
//! An app gets its own tap only when its volume is below 100%. The system-wide
//! tap then excludes exactly the processes that have their own tap, so nothing
//! plays twice and nothing goes silent. With every app at 100% the capture is
//! the same single tap as before.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use objc2_core_audio::{
    AudioObjectID, kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject, kAudioProcessPropertyIsRunningOutput, kAudioProcessPropertyPID,
};

use objc2_foundation::{NSBundle, NSString};

use crate::macos::{Result, get, get_bytes, get_size};
use crate::render::SharedGain;

/// Most apps with their own tap; quieter apps beyond this play at full volume.
pub const MAX_APP_TAPS: usize = 8;

unsafe extern "C" {
    /// Path of a process's executable (libproc).
    fn proc_pidpath(pid: i32, buffer: *mut c_void, size: u32) -> i32;
    /// The process macOS holds responsible for `pid` (the app that launched a
    /// helper). Not in the public headers, but exported by libSystem and stable
    /// since macOS 10.14.
    fn responsibility_get_pid_responsible_for_pid(pid: i32) -> i32;
}

/// An app that has opened audio, with all its audio processes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApp {
    /// Bundle identifier (the name when the bundle has none); volumes are stored under it.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Some process of the app is playing right now.
    pub playing: bool,
    /// Core Audio process objects, sorted.
    pub objects: Vec<AudioObjectID>,
}

fn pid_path(pid: i32) -> Option<String> {
    let mut buf = [0u8; 4096];
    // SAFETY: `buf` is writable for its full length.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// The app a user knows a process by: the outermost `.app` bundle in its path,
/// as `(bundle path, name)`. `None` for processes outside an app (system daemons).
pub fn app_bundle_from_path(path: &str) -> Option<(PathBuf, String)> {
    let mut bundle = PathBuf::new();
    for c in Path::new(path).components() {
        bundle.push(c);
        if let Some(name) = c.as_os_str().to_str().and_then(|c| c.strip_suffix(".app")) {
            return Some((bundle, name.to_string()));
        }
    }
    None
}

/// Bundle identifier of the app at `bundle`, cached: the process list is read
/// every time the app list refreshes.
fn bundle_id(bundle: &Path) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<String>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    cache
        .entry(bundle.to_path_buf())
        .or_insert_with(|| {
            let path = NSString::from_str(bundle.to_str()?);
            NSBundle::bundleWithPath(&path)?
                .bundleIdentifier()
                .map(|id| id.to_string())
        })
        .clone()
}

/// Every app that has opened audio, except Aurion itself and system daemons,
/// sorted by bundle identifier. Command-line players count as the app that launched them
/// (usually the terminal).
pub fn audio_apps() -> Result<Vec<AudioApp>> {
    let system = kAudioObjectSystemObject as AudioObjectID;
    let buf = get_bytes(
        system,
        kAudioHardwarePropertyProcessObjectList,
        kAudioObjectPropertyScopeGlobal,
    )?;
    let bytes = get_size(
        system,
        kAudioHardwarePropertyProcessObjectList,
        kAudioObjectPropertyScopeGlobal,
    )?;
    // SAFETY: the property is an array of AudioObjectIDs (u32) of `bytes` bytes.
    let objects: &[AudioObjectID] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), bytes / 4) };

    let own = std::process::id() as i32;
    let mut apps: BTreeMap<String, AudioApp> = BTreeMap::new();
    for &object in objects {
        let Ok(pid) = get::<i32, ()>(
            object,
            kAudioProcessPropertyPID,
            kAudioObjectPropertyScopeGlobal,
            None,
        ) else {
            continue;
        };
        // SAFETY: plain libSystem call on a pid.
        let responsible = unsafe { responsibility_get_pid_responsible_for_pid(pid) };
        let owner = if responsible > 0 { responsible } else { pid };
        if pid == own || owner == own {
            continue;
        }
        let Some(path) = pid_path(owner).or_else(|| pid_path(pid)) else {
            continue;
        };
        let playing = get::<u32, ()>(
            object,
            kAudioProcessPropertyIsRunningOutput,
            kAudioObjectPropertyScopeGlobal,
            None,
        )
        .is_ok_and(|v| v != 0);
        let Some((bundle, name)) = app_bundle_from_path(&path) else {
            continue;
        };
        let id = bundle_id(&bundle).unwrap_or_else(|| name.clone());
        let app = apps.entry(id.clone()).or_insert(AudioApp {
            id,
            name,
            playing: false,
            objects: Vec::new(),
        });
        app.playing |= playing;
        app.objects.push(object);
    }
    Ok(apps
        .into_values()
        .map(|mut a| {
            a.objects.sort_unstable();
            a
        })
        .collect())
}

/// An app tapped on its own in the running capture.
pub(crate) struct LiveApp {
    pub id: String,
    pub name: String,
    pub objects: Vec<AudioObjectID>,
    pub gain: SharedGain,
}

#[derive(Default)]
struct Inner {
    /// Bundle identifier → volume (0..1) for apps below full volume.
    wanted: BTreeMap<String, f32>,
    /// The `wanted` identifiers the running capture was built for.
    planned: Vec<String>,
    live: Vec<LiveApp>,
}

/// Shared between the UI side (which sets volumes) and the capture (which builds
/// one tap per turned-down app and reads the volumes on the audio thread).
#[derive(Clone, Default)]
pub struct AppVolumeControl(Arc<Mutex<Inner>>);

impl AppVolumeControl {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set the volumes of the apps below full volume. Returns `true` when an app
    /// the capture has no tap for was turned down, so it must be rebuilt;
    /// otherwise the new volumes take effect immediately.
    pub fn set(&self, wanted: BTreeMap<String, f32>) -> bool {
        let mut inner = self.lock();
        // shortcut: an app back at full volume keeps its tap (at gain 1) until the
        // next rebuild, so dragging a slider across 100% never restarts the capture.
        for app in &inner.live {
            let v = wanted.get(&app.id).copied().unwrap_or(1.0);
            app.gain
                .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
        let changed = wanted.keys().any(|id| !inner.planned.contains(id));
        inner.wanted = wanted;
        changed
    }

    /// Whether the processes of the turned-down apps differ from those tapped
    /// (an app started or stopped audio). Call it when the process list changes.
    pub fn needs_rebuild(&self) -> bool {
        let inner = self.lock();
        if inner.wanted.is_empty() {
            return false;
        }
        let Ok(apps) = audio_apps() else { return false };
        let current: Vec<(&str, &[AudioObjectID])> = apps
            .iter()
            .filter(|a| inner.wanted.contains_key(&a.id))
            .take(MAX_APP_TAPS)
            .map(|a| (a.id.as_str(), a.objects.as_slice()))
            .collect();
        let tapped: Vec<(&str, &[AudioObjectID])> = inner
            .live
            .iter()
            .map(|a| (a.id.as_str(), a.objects.as_slice()))
            .collect();
        current != tapped
    }

    /// The turned-down apps that currently have audio processes, with their
    /// volumes (at most [`MAX_APP_TAPS`]), and records that a capture is being
    /// built for the current wishes.
    pub(crate) fn plan(&self) -> Vec<(AudioApp, f32)> {
        let mut inner = self.lock();
        inner.planned = inner.wanted.keys().cloned().collect();
        if inner.wanted.is_empty() {
            return Vec::new();
        }
        audio_apps()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|a| inner.wanted.get(&a.id).map(|&v| (a, v)))
            .take(MAX_APP_TAPS)
            .collect()
    }

    /// Record the apps the running capture taps.
    pub(crate) fn attach(&self, live: Vec<LiveApp>) {
        self.lock().live = live;
    }

    pub(crate) fn new_gain(volume: f32) -> SharedGain {
        Arc::new(AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_come_from_the_outermost_app_bundle() {
        assert_eq!(
            app_bundle_from_path(
                "/Applications/Google Chrome.app/Contents/Frameworks/x.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper"
            ),
            Some((
                "/Applications/Google Chrome.app".into(),
                "Google Chrome".into()
            ))
        );
        assert_eq!(app_bundle_from_path("/usr/libexec/heard"), None);
    }

    #[test]
    fn bundle_identifier_is_read_from_the_bundle() {
        let music = Path::new("/System/Applications/Music.app");
        if music.exists() {
            assert_eq!(bundle_id(music).as_deref(), Some("com.apple.Music"));
        }
        assert_eq!(bundle_id(Path::new("/nonexistent/X.app")), None);
    }

    #[test]
    fn only_a_change_of_apps_needs_a_rebuild() {
        let c = AppVolumeControl::default();
        assert!(!c.set(BTreeMap::new()));
        let mut w = BTreeMap::from([("com.apple.Music".to_string(), 0.5)]);
        assert!(c.set(w.clone()), "new app");
        let _ = c.plan(); // the capture is rebuilt for it
        w.insert("com.apple.Music".into(), 0.2);
        assert!(!c.set(w.clone()), "only the volume moved");
        assert!(!c.set(BTreeMap::new()), "back to full volume keeps the tap");
        w.insert("com.apple.Music".into(), 0.9);
        assert!(!c.set(w.clone()), "turned down again: still tapped");
        w.insert("com.google.Chrome".into(), 0.5);
        assert!(c.set(w), "another app");
    }
}
