//! Aurion engine: user settings, presets and the audio backend lifecycle.
//!
//! - [`settings`]: the user-facing parameter model and its mapping onto the DSP chain.
//! - [`preset`]: built-in and user presets plus the remembered state, as JSON files.
//! - [`engine`]: runs a platform backend on a control thread, applies settings live
//!   and rebuilds on output-device changes.

#![forbid(unsafe_code)]

pub mod engine;
pub mod preset;
pub mod settings;

pub use aurion_dsp::ChainSettings;
pub use engine::{Backend, BackendFactory, Engine, EngineConfig, EngineHandle, RunState, Status};
pub use preset::{Preset, Store, StoreError};
pub use settings::{AppVolumes, HrirChoice, Settings};
