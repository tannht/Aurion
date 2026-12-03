//! [`aurion_engine`] backend for the macOS system tap.

use aurion_dsp::ChainSettings;
use aurion_engine::{Backend, BackendFactory, HrirChoice};

use crate::macos::SystemTap;

/// Starts a [`SystemTap`] on the current default output device.
#[derive(Default)]
pub struct TapFactory;

impl BackendFactory for TapFactory {
    fn start(
        &mut self,
        chain: &ChainSettings,
        hrir: &HrirChoice,
    ) -> Result<Box<dyn Backend>, String> {
        let tap =
            SystemTap::start_with_hrirs(*chain, |sr| hrir.load(sr)).map_err(|e| e.to_string())?;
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
