//! The engine: owns the audio backend on a control thread and keeps it in step
//! with the user's settings and the system's output device.
//!
//! - Settings that only change DSP parameters are applied live.
//! - Settings that need a different chain (HRIR file) or no audio at all (master
//!   switch) rebuild or release the backend.
//! - A change of default output device (headphones plugged in, Bluetooth
//!   connected) rebuilds the backend on the new device. Bursts of notifications
//!   are coalesced so one change causes one rebuild.
//! - If a SOFA file cannot be loaded, the engine falls back to the built-in HRIRs
//!   and reports a warning instead of going silent.
//!
//! The platform part is behind [`BackendFactory`], so this logic is tested with a
//! fake backend.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aurion_dsp::ChainSettings;

use crate::settings::{HrirChoice, Settings};

/// A running audio pipeline (for example the macOS system tap).
pub trait Backend: Send {
    /// Apply new DSP parameters without interrupting audio.
    fn apply(&mut self, chain: &ChainSettings);
    /// Human-readable description of the devices in use.
    fn describe(&self) -> String;
    /// Peak `(input, output)` levels since the previous call.
    fn levels(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
}

/// Creates backends on the current default output device.
pub trait BackendFactory: Send + 'static {
    fn start(
        &mut self,
        chain: &ChainSettings,
        hrir: &HrirChoice,
    ) -> Result<Box<dyn Backend>, String>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    /// Master switch off: system audio is untouched.
    #[default]
    Off,
    Running,
    /// The backend could not start; see [`Status::error`].
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub state: RunState,
    /// Description of the active devices while running.
    pub device: String,
    pub error: Option<String>,
    /// Non-fatal problem, such as an HRIR file that could not be loaded.
    pub warning: Option<String>,
    /// Number of times the backend has been (re)started.
    pub starts: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct EngineConfig {
    /// How long to wait for more device notifications before rebuilding.
    pub device_debounce: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            device_debounce: Duration::from_millis(250),
        }
    }
}

enum Command {
    Update(Box<Settings>),
    DeviceChanged,
    Restart,
    Levels(Sender<(f32, f32)>),
    Shutdown,
}

/// Cheap, cloneable handle for notifying the engine from other threads
/// (for example a Core Audio device listener).
#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<Command>,
}

impl EngineHandle {
    /// The default output device changed; the engine rebuilds after a short debounce.
    pub fn device_changed(&self) {
        let _ = self.tx.send(Command::DeviceChanged);
    }
}

pub struct Engine {
    tx: Sender<Command>,
    status: Arc<Mutex<Status>>,
    settings: Settings,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(factory: impl BackendFactory, settings: Settings) -> Self {
        Self::with_config(factory, settings, EngineConfig::default())
    }

    pub fn with_config(
        factory: impl BackendFactory,
        settings: Settings,
        config: EngineConfig,
    ) -> Self {
        let settings = settings.sanitized();
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let worker = Worker {
            factory: Box::new(factory),
            backend: None,
            settings: settings.clone(),
            status: Arc::clone(&status),
            config,
        };
        let thread = std::thread::Builder::new()
            .name("aurion-engine".into())
            .spawn(move || worker.run(rx))
            .expect("spawn engine thread");
        Self {
            tx,
            status,
            settings,
            thread: Some(thread),
        }
    }

    pub fn handle(&self) -> EngineHandle {
        EngineHandle {
            tx: self.tx.clone(),
        }
    }

    /// The settings last passed to the engine (sanitized).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Replace the settings; applied live or by rebuilding the backend as needed.
    pub fn update(&mut self, settings: Settings) {
        self.settings = settings.sanitized();
        let _ = self
            .tx
            .send(Command::Update(Box::new(self.settings.clone())));
    }

    /// Rebuild the backend now (for example after the user fixed a permission).
    pub fn restart(&self) {
        let _ = self.tx.send(Command::Restart);
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Peak `(input, output)` levels since the previous call; zero when not running.
    pub fn levels(&self) -> (f32, f32) {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Command::Levels(reply)).is_err() {
            return (0.0, 0.0);
        }
        rx.recv_timeout(Duration::from_millis(200))
            .unwrap_or((0.0, 0.0))
    }
}

impl Engine {
    /// Release the backend (and the system audio) and stop the control thread.
    /// Later calls do nothing; dropping the engine does the same.
    pub fn stop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker {
    factory: Box<dyn BackendFactory>,
    backend: Option<Box<dyn Backend>>,
    settings: Settings,
    status: Arc<Mutex<Status>>,
    config: EngineConfig,
}

impl Worker {
    fn run(mut self, rx: Receiver<Command>) {
        self.rebuild();
        let mut pending_device_change: Option<Instant> = None;
        loop {
            let command = match pending_device_change {
                Some(deadline) => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(wait) {
                        Ok(c) => c,
                        Err(RecvTimeoutError::Timeout) => {
                            pending_device_change = None;
                            self.rebuild();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match rx.recv() {
                    Ok(c) => c,
                    Err(_) => break,
                },
            };
            match command {
                Command::Update(next) => {
                    let restart = self.settings.needs_restart(&next);
                    self.settings = *next;
                    if restart {
                        self.rebuild();
                    } else if let Some(b) = &mut self.backend {
                        b.apply(&self.settings.chain_settings());
                    }
                }
                Command::DeviceChanged => {
                    pending_device_change = Some(Instant::now() + self.config.device_debounce);
                }
                Command::Restart => {
                    pending_device_change = None;
                    self.rebuild();
                }
                Command::Levels(reply) => {
                    let levels = self.backend.as_ref().map_or((0.0, 0.0), |b| b.levels());
                    let _ = reply.send(levels);
                }
                Command::Shutdown => break,
            }
        }
        // Release the system audio before the thread exits.
        self.backend = None;
    }

    fn set_status(&self, update: impl FnOnce(&mut Status)) {
        if let Ok(mut s) = self.status.lock() {
            update(&mut s);
        }
    }

    /// Tear down the current backend and start a fresh one if enabled.
    fn rebuild(&mut self) {
        // Drop first: the old tap must release the device before a new one is made.
        self.backend = None;
        if !self.settings.enabled {
            self.set_status(|s| {
                s.state = RunState::Off;
                s.device.clear();
                s.error = None;
                s.warning = None;
            });
            return;
        }

        let chain = self.settings.chain_settings();
        let hrir = self.settings.surround.hrir.clone();
        let mut warning = None;
        let mut result = self.factory.start(&chain, &hrir);
        if let (Err(e), HrirChoice::Sofa { .. }) = (&result, &hrir) {
            warning = Some(format!(
                "could not use HRIR {} ({e}); using the built-in model",
                hrir.label()
            ));
            result = self.factory.start(&chain, &HrirChoice::SphericalHead);
        }

        match result {
            Ok(backend) => {
                let device = backend.describe();
                if let Some(other) = conflicting_output(&device) {
                    let note = format!(
                        "the output is {other}'s virtual device, so the sound is processed twice; quit {other} or pick your real speakers as the output"
                    );
                    warning = Some(match warning {
                        Some(w) => format!("{w}; {note}"),
                        None => note,
                    });
                }
                self.backend = Some(backend);
                self.set_status(|s| {
                    s.state = RunState::Running;
                    s.device = device;
                    s.error = None;
                    s.warning = warning;
                    s.starts += 1;
                });
            }
            // If the fallback failed too, the problem is not the HRIR file, so only
            // the error is reported.
            Err(e) => self.set_status(|s| {
                s.state = RunState::Failed;
                s.device.clear();
                s.error = Some(e);
                s.warning = None;
            }),
        }
    }
}

/// Name of another audio enhancer whose virtual device is the output in `device`
/// (a backend description). Capturing it would process the sound twice.
pub fn conflicting_output(device: &str) -> Option<&'static str> {
    const KNOWN: [(&str, &str); 2] = [("BoomAudio", "Boom 3D"), ("GDAudioDevice", "Boom 3D")];
    KNOWN
        .iter()
        .find(|(marker, _)| device.contains(marker))
        .map(|&(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Records what the engine asked of it.
    #[derive(Default)]
    struct Log {
        starts: AtomicUsize,
        drops: AtomicUsize,
        applies: AtomicUsize,
        last_hrir: Mutex<Option<HrirChoice>>,
        last_chain: Mutex<Option<ChainSettings>>,
    }

    struct FakeBackend(Arc<Log>);

    impl Backend for FakeBackend {
        fn apply(&mut self, chain: &ChainSettings) {
            self.0.applies.fetch_add(1, Ordering::SeqCst);
            *self.0.last_chain.lock().unwrap() = Some(*chain);
        }
        fn describe(&self) -> String {
            format!("fake #{}", self.0.starts.load(Ordering::SeqCst))
        }
        fn levels(&self) -> (f32, f32) {
            (0.5, 0.25)
        }
    }

    impl Drop for FakeBackend {
        fn drop(&mut self) {
            self.0.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeFactory {
        log: Arc<Log>,
        /// Fail every start while true.
        fail: Arc<Mutex<bool>>,
    }

    impl BackendFactory for FakeFactory {
        fn start(
            &mut self,
            chain: &ChainSettings,
            hrir: &HrirChoice,
        ) -> Result<Box<dyn Backend>, String> {
            if *self.fail.lock().unwrap() {
                return Err("device unavailable".into());
            }
            if let HrirChoice::Sofa { path } = hrir
                && path.to_string_lossy().contains("broken")
            {
                return Err("bad SOFA".into());
            }
            self.log.starts.fetch_add(1, Ordering::SeqCst);
            *self.log.last_hrir.lock().unwrap() = Some(hrir.clone());
            *self.log.last_chain.lock().unwrap() = Some(*chain);
            Ok(Box::new(FakeBackend(Arc::clone(&self.log))))
        }
    }

    fn engine(settings: Settings) -> (Engine, Arc<Log>, Arc<Mutex<bool>>) {
        let log = Arc::new(Log::default());
        let fail = Arc::new(Mutex::new(false));
        let factory = FakeFactory {
            log: Arc::clone(&log),
            fail: Arc::clone(&fail),
        };
        let config = EngineConfig {
            device_debounce: Duration::from_millis(30),
        };
        (Engine::with_config(factory, settings, config), log, fail)
    }

    /// Wait until `cond` holds (the engine works on its own thread).
    fn eventually(cond: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cond() {
            assert!(Instant::now() < deadline, "condition not reached in time");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn starts(log: &Log) -> usize {
        log.starts.load(Ordering::SeqCst)
    }

    #[test]
    fn starts_running_and_reports_device() {
        let (e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        assert_eq!(starts(&log), 1);
        assert_eq!(e.status().device, "fake #1");
        assert_eq!(e.levels(), (0.5, 0.25));
    }

    #[test]
    fn parameter_changes_apply_live() {
        let (mut e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        let mut s = e.settings().clone();
        s.surround.enabled = true;
        s.bass.enabled = true;
        e.update(s);
        eventually(|| log.applies.load(Ordering::SeqCst) == 1);
        assert_eq!(starts(&log), 1);
        let chain = log.last_chain.lock().unwrap().unwrap();
        assert!(chain.virtualizer_enabled && chain.bass_db > 0.0);
    }

    #[test]
    fn master_switch_releases_and_restores_audio() {
        let (mut e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        let mut s = e.settings().clone();
        s.enabled = false;
        e.update(s.clone());
        eventually(|| e.status().state == RunState::Off);
        assert_eq!(log.drops.load(Ordering::SeqCst), 1);
        assert_eq!(e.levels(), (0.0, 0.0));
        s.enabled = true;
        e.update(s);
        eventually(|| e.status().state == RunState::Running);
        assert_eq!(starts(&log), 2);
    }

    #[test]
    fn device_change_bursts_rebuild_once() {
        let (e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        let h = e.handle();
        for _ in 0..5 {
            h.device_changed();
        }
        eventually(|| starts(&log) == 2);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(starts(&log), 2);
        assert_eq!(e.status().starts, 2);
    }

    #[test]
    fn hrir_change_rebuilds_with_new_hrir() {
        let (mut e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        let mut s = e.settings().clone();
        s.surround.hrir = HrirChoice::Sofa {
            path: "kemar.sofa".into(),
        };
        e.update(s.clone());
        eventually(|| starts(&log) == 2);
        assert_eq!(*log.last_hrir.lock().unwrap(), Some(s.surround.hrir));
    }

    #[test]
    fn recognises_other_enhancers_output() {
        assert_eq!(
            conflicting_output(r#"output "BoomAudio" (GDAudioDevice_UID), 48000 Hz"#),
            Some("Boom 3D")
        );
        assert_eq!(conflicting_output(r#"output "MacBook Pro Speakers""#), None);
    }

    #[test]
    fn bad_hrir_falls_back_with_warning() {
        let mut s = Settings::default();
        s.surround.hrir = HrirChoice::Sofa {
            path: "broken.sofa".into(),
        };
        let (e, log, _) = engine(s);
        eventually(|| e.status().state == RunState::Running);
        assert_eq!(
            *log.last_hrir.lock().unwrap(),
            Some(HrirChoice::SphericalHead)
        );
        assert!(e.status().warning.unwrap().contains("broken.sofa"));
    }

    #[test]
    fn failure_is_reported_and_recovered_on_device_change() {
        let log = Arc::new(Log::default());
        let fail = Arc::new(Mutex::new(true));
        let factory = FakeFactory {
            log: Arc::clone(&log),
            fail: Arc::clone(&fail),
        };
        let config = EngineConfig {
            device_debounce: Duration::from_millis(10),
        };
        let e = Engine::with_config(factory, Settings::default(), config);
        eventually(|| e.status().state == RunState::Failed);
        assert_eq!(e.status().error.as_deref(), Some("device unavailable"));
        *fail.lock().unwrap() = false;
        e.handle().device_changed();
        eventually(|| e.status().state == RunState::Running);
        assert_eq!(e.status().error, None);
    }

    #[test]
    fn drop_releases_the_backend() {
        let (e, log, _) = engine(Settings::default());
        eventually(|| e.status().state == RunState::Running);
        drop(e);
        assert_eq!(log.drops.load(Ordering::SeqCst), 1);
    }
}
