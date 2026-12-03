//! The realtime part of the tap: runs inside the Core Audio IO callback, pulls the
//! captured audio out of the input buffers, runs it through the DSP chain and
//! writes it to the output device's buffers. Never allocates after construction.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use aurion_dsp::util::Smoother;
use aurion_dsp::{Chain, ChainSettings, StereoProcessor};

/// A volume shared with the audio thread: `f32` bits in an atomic.
pub type SharedGain = Arc<AtomicU32>;

/// One extra captured stereo pair (an app with its own volume) mixed into the input.
struct Source {
    /// Input channel of the pair's left side.
    offset: usize,
    gain: SharedGain,
    smooth: Smoother,
}

/// Peak levels seen by the audio thread since the last read, for diagnostics.
///
/// Stored as `f32` bits: for non-negative floats the bit patterns order like the
/// values, so `fetch_max` on the integers keeps the larger peak without locks.
#[derive(Default)]
pub struct Meters {
    input_peak: AtomicU32,
    output_peak: AtomicU32,
}

impl Meters {
    pub(crate) fn record(&self, input: f32, output: f32) {
        self.input_peak
            .fetch_max(input.to_bits(), Ordering::Relaxed);
        self.output_peak
            .fetch_max(output.to_bits(), Ordering::Relaxed);
    }

    /// Return `(input_peak, output_peak)` since the previous call and reset them.
    pub fn take(&self) -> (f32, f32) {
        (
            f32::from_bits(self.input_peak.swap(0, Ordering::Relaxed)),
            f32::from_bits(self.output_peak.swap(0, Ordering::Relaxed)),
        )
    }
}

/// One Core Audio `AudioBuffer` of input: `channels` interleaved `f32` channels.
pub struct InputBuffer<'a> {
    pub data: &'a [f32],
    pub channels: usize,
}

/// One Core Audio `AudioBuffer` of output: `channels` interleaved `f32` channels.
pub struct OutputBuffer<'a> {
    pub data: &'a mut [f32],
    pub channels: usize,
}

pub struct Renderer {
    chain: Chain,
    settings: rtrb::Consumer<ChainSettings>,
    left: Vec<f32>,
    right: Vec<f32>,
    input_offset: usize,
    sources: Vec<Source>,
    meters: Arc<Meters>,
}

impl Renderer {
    /// `max_frames` sizes the scratch buffers; longer callbacks are processed in chunks.
    /// Settings pushed into the returned producer are applied at the next callback.
    pub fn new(chain: Chain, max_frames: usize) -> (Self, rtrb::Producer<ChainSettings>) {
        let (tx, rx) = rtrb::RingBuffer::new(64);
        let renderer = Self {
            chain,
            settings: rx,
            left: vec![0.0; max_frames],
            right: vec![0.0; max_frames],
            input_offset: 0,
            sources: Vec::new(),
            meters: Arc::new(Meters::default()),
        };
        (renderer, tx)
    }

    /// Number of input channels that precede the captured stereo pair (for example the
    /// output device's own microphone inside an aggregate device).
    pub fn set_input_offset(&mut self, channels: usize) {
        self.input_offset = channels;
    }

    /// Mix extra stereo pairs into the input, each at its own volume: `(left input
    /// channel, gain)`. Gain changes ramp in over a few milliseconds.
    pub fn set_sources(&mut self, sample_rate: f32, sources: Vec<(usize, SharedGain)>) {
        self.sources = sources
            .into_iter()
            .map(|(offset, gain)| {
                let g = f32::from_bits(gain.load(Ordering::Relaxed));
                Source {
                    offset,
                    gain,
                    smooth: Smoother::new(g, sample_rate, 15.0),
                }
            })
            .collect();
    }

    /// Shared handle to the level meters.
    pub fn meters(&self) -> Arc<Meters> {
        Arc::clone(&self.meters)
    }

    pub fn render(&mut self, input: &[InputBuffer], output: &mut [OutputBuffer]) {
        while let Ok(settings) = self.settings.pop() {
            self.chain.apply(&settings);
        }
        let Some(first) = output.first() else { return };
        let frames = first.data.len() / first.channels.max(1);
        let in_left = locate(input.iter().map(|b| b.channels), self.input_offset);
        // A mono source feeds both sides.
        let in_right = locate(input.iter().map(|b| b.channels), self.input_offset + 1).or(in_left);
        for src in &mut self.sources {
            src.smooth
                .set_target(f32::from_bits(src.gain.load(Ordering::Relaxed)));
        }
        let out_left = locate(output.iter().map(|b| b.channels), 0);
        let out_right = locate(output.iter().map(|b| b.channels), 1);
        for b in output.iter_mut() {
            b.data.fill(0.0);
        }

        let chunk = self.left.len();
        let (mut in_peak, mut out_peak) = (0.0f32, 0.0f32);
        let mut start = 0;
        while start < frames {
            let n = chunk.min(frames - start);
            for i in 0..n {
                let f = start + i;
                self.left[i] = read(input, in_left, f);
                self.right[i] = read(input, in_right, f);
                for src in &mut self.sources {
                    let g = src.smooth.tick();
                    let channels = input.iter().map(|b| b.channels);
                    let l = locate(channels.clone(), src.offset);
                    let r = locate(channels, src.offset + 1).or(l);
                    self.left[i] += g * read(input, l, f);
                    self.right[i] += g * read(input, r, f);
                }
                in_peak = in_peak.max(self.left[i].abs()).max(self.right[i].abs());
            }
            self.chain
                .process(&mut self.left[..n], &mut self.right[..n]);
            for i in 0..n {
                let f = start + i;
                out_peak = out_peak.max(self.left[i].abs()).max(self.right[i].abs());
                if out_right.is_some() {
                    write(output, out_left, f, self.left[i]);
                    write(output, out_right, f, self.right[i]);
                } else {
                    // Mono device: fold both sides down.
                    write(output, out_left, f, 0.5 * (self.left[i] + self.right[i]));
                }
            }
            start += n;
        }
        self.meters.record(in_peak, out_peak);
    }
}

/// Where logical channel `channel` lives: `(buffer index, channel within the buffer)`.
fn locate(
    channels_per_buffer: impl Iterator<Item = usize>,
    channel: usize,
) -> Option<(usize, usize)> {
    let mut first = 0;
    for (b, n) in channels_per_buffer.enumerate() {
        if channel < first + n {
            return Some((b, channel - first));
        }
        first += n;
    }
    None
}

#[inline]
fn read(buffers: &[InputBuffer], at: Option<(usize, usize)>, frame: usize) -> f32 {
    at.and_then(|(b, c)| buffers[b].data.get(frame * buffers[b].channels + c))
        .copied()
        .unwrap_or(0.0)
}

#[inline]
fn write(buffers: &mut [OutputBuffer], at: Option<(usize, usize)>, frame: usize, value: f32) {
    if let Some((b, c)) = at {
        let stride = buffers[b].channels;
        if let Some(s) = buffers[b].data.get_mut(frame * stride + c) {
            *s = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurion_dsp::virtualizer::HrirSet;

    #[test]
    fn app_sources_are_mixed_at_their_volume() {
        let sr = 48_000.0;
        let (mut r, mut tx) = Renderer::new(Chain::new(sr, &HrirSet::spherical_head(sr)), 512);
        let _ = tx.push(ChainSettings {
            ceiling_db: 0.0,
            ..Default::default()
        });
        let gain: SharedGain = Arc::new(AtomicU32::new(0.25f32.to_bits()));
        // Interleaved: global pair (channels 0-1) then the app pair (2-3).
        r.set_input_offset(0);
        r.set_sources(sr, vec![(2, Arc::clone(&gain))]);
        let frames = 4800;
        let input: Vec<f32> = (0..frames).flat_map(|_| [0.0, 0.0, 0.4, 0.4]).collect();
        let mut out = vec![0.0f32; frames * 2];
        r.render(
            &[InputBuffer {
                data: &input,
                channels: 4,
            }],
            &mut [OutputBuffer {
                data: &mut out,
                channels: 2,
            }],
        );
        let peak = out[out.len() / 2..]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((peak - 0.1).abs() < 0.01, "{peak}");

        gain.store(0.0f32.to_bits(), Ordering::Relaxed);
        let mut out = vec![0.0f32; frames * 2];
        // Two blocks: the first carries the ramp down.
        for _ in 0..2 {
            r.render(
                &[InputBuffer {
                    data: &input,
                    channels: 4,
                }],
                &mut [OutputBuffer {
                    data: &mut out,
                    channels: 2,
                }],
            );
        }
        let tail = out[out.len() / 2..]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(tail < 1e-3, "{tail}");
    }
}
