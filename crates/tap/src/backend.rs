//! [`aurion_engine`] backend for the platform's system capture.

use aurion_dsp::ChainSettings;
use aurion_engine::{Backend, BackendFactory, HrirChoice};

#[cfg(target_os = "macos")]
use crate::macos::SystemTap;
#[cfg(target_os = "windows")]
use crate::windows::SystemTap;

/// Starts the platform `SystemTap` on the current output device.
#[derive(Default)]
pub struct TapFactory {
    /// Per-app volumes shared with the UI (macOS).
    #[cfg(target_os = "macos")]
    pub apps: Option<crate::apps::AppVolumeControl>,
}

impl BackendFactory for TapFactory {
    fn start(
        &mut self,
        chain: &ChainSettings,
        hrir: &HrirChoice,
    ) -> Result<Box<dyn Backend>, String> {
        #[cfg(target_os = "macos")]
        let tap = SystemTap::start_with_apps(*chain, |sr| hrir.load(sr), self.apps.as_ref());
        #[cfg(target_os = "windows")]
        let tap = SystemTap::start_with_hrirs(*chain, |sr| hrir.load(sr));
        let tap = tap.map_err(|e| e.to_string())?;
        Ok(Box::new(TapBackend(tap)))
    }
}

struct TapBackend(SystemTap);

impl Backend for TapBackend {
    fn apply(&mut self, chain: &ChainSettings) {
        self.0.set_settings(*chain);
    }

    fn describe(&self) -> String {
        self.0.describe().to_string()
    }

    fn levels(&self) -> (f32, f32) {
        self.0.levels()
    }
}
