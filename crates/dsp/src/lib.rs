//! Realtime audio DSP for Aurion.
//!
//! Every processor works on planar stereo `f32` buffers in place, allocates only
//! when constructed, and ramps its parameters so they can be changed while audio
//! is running. The full effect chain lives in [`chain::Chain`].
//!
//! All algorithms here are Aurion's own implementations of standard techniques
//! (RBJ biquads, Linkwitz-Riley crossovers, partitioned FFT convolution, FDN
//! reverb, spherical-head HRTF model); no code or presets from other products.

#![forbid(unsafe_code)]

pub mod biquad;
pub mod chain;
pub mod convolver;
pub mod crossover;
pub mod dynamics;
pub mod eq;
pub mod hrtf;
pub mod pitch;
pub mod reverb;
pub mod stereo;
pub mod util;
pub mod virtualizer;

pub use chain::{Chain, ChainSettings};

/// A stereo processor operating in place on planar buffers.
///
/// `left` and `right` should have the same length; extra samples in the longer
/// one are left untouched.
pub trait StereoProcessor {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]);

    /// Clear internal state (delay lines, filter memories) without changing settings.
    fn reset(&mut self);

    /// Delay introduced by the processor, in samples.
    fn latency_samples(&self) -> usize {
        0
    }
}
