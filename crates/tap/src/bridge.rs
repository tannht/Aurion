//! Hand-off of captured audio between two devices that run on separate clocks
//! (the virtual cable and the real output on Windows).
//!
//! The capture thread pushes interleaved stereo frames; the render thread pulls
//! planar blocks. Clock drift slowly fills or drains the buffer, so the reader:
//! - waits until `target` frames are buffered before playing (priming), and
//!   plays silence again after an underrun until it has re-primed;
//! - drops the excess when more than three times `target` has piled up, so
//!   latency cannot grow without bound.
//!
//! Lock-free and allocation-free after construction.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct BridgeStats {
    /// Frames lost because the buffer was full.
    pub dropped: AtomicU64,
    /// Times the reader ran dry.
    pub underruns: AtomicU64,
    /// Frames skipped to bring the latency back to the target.
    pub skipped: AtomicU64,
}

pub struct BridgeWriter {
    tx: rtrb::Producer<f32>,
    stats: Arc<BridgeStats>,
}

pub struct BridgeReader {
    rx: rtrb::Consumer<f32>,
    target: usize,
    primed: bool,
    stats: Arc<BridgeStats>,
}

/// A bridge holding up to `capacity` stereo frames, aiming for `target` frames of delay.
pub fn bridge(capacity: usize, target: usize) -> (BridgeWriter, BridgeReader, Arc<BridgeStats>) {
    let capacity = capacity.max(target * 4).max(1);
    let (tx, rx) = rtrb::RingBuffer::new(capacity * 2);
    let stats = Arc::new(BridgeStats::default());
    (
        BridgeWriter {
            tx,
            stats: Arc::clone(&stats),
        },
        BridgeReader {
            rx,
            target: target.max(1),
            primed: false,
            stats: Arc::clone(&stats),
        },
        stats,
    )
}

impl BridgeWriter {
    /// Queue interleaved stereo samples; frames that do not fit are dropped.
    pub fn push(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / 2;
        let fit = (self.tx.slots() / 2).min(frames);
        for &s in &interleaved[..fit * 2] {
            // Cannot fail: `fit` frames were counted as free above.
            let _ = self.tx.push(s);
        }
        if fit < frames {
            self.stats
                .dropped
                .fetch_add((frames - fit) as u64, Ordering::Relaxed);
        }
    }
}

impl BridgeReader {
    /// Frames currently buffered.
    pub fn buffered(&self) -> usize {
        self.rx.slots() / 2
    }

    fn discard(&mut self, frames: usize) {
        if let Ok(chunk) = self.rx.read_chunk(frames * 2) {
            chunk.commit_all();
        }
    }

    /// Fill `left` and `right` (same length) with the next frames, or silence.
    pub fn pull(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        let mut available = self.buffered();
        if !self.primed {
            if available < self.target {
                left[..n].fill(0.0);
                right[..n].fill(0.0);
                return;
            }
            self.primed = true;
        }
        if available > self.target * 3 {
            let skip = available - self.target;
            self.discard(skip);
            self.stats.skipped.fetch_add(skip as u64, Ordering::Relaxed);
            available -= skip;
        }
        let take = available.min(n);
        if let Ok(chunk) = self.rx.read_chunk(take * 2) {
            let (a, b) = chunk.as_slices();
            for (i, &s) in a.iter().chain(b).enumerate() {
                if i % 2 == 0 {
                    left[i / 2] = s;
                } else {
                    right[i / 2] = s;
                }
            }
            chunk.commit_all();
        }
        if take < n {
            left[take..n].fill(0.0);
            right[take..n].fill(0.0);
            self.primed = false;
            self.stats.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(start: usize, n: usize) -> Vec<f32> {
        (start..start + n)
            .flat_map(|i| [i as f32, -(i as f32)])
            .collect()
    }

    #[test]
    fn primes_then_passes_audio_in_order() {
        let (mut w, mut r, stats) = bridge(1024, 64);
        let (mut l, mut rr) = (vec![9.0; 32], vec![9.0; 32]);
        w.push(&frames(1, 32));
        r.pull(&mut l, &mut rr);
        assert!(l.iter().all(|&x| x == 0.0), "silent until primed");
        w.push(&frames(33, 64));
        r.pull(&mut l, &mut rr);
        assert_eq!(l[0], 1.0);
        assert_eq!(rr[31], -32.0);
        r.pull(&mut l, &mut rr);
        assert_eq!(l[0], 33.0);
        assert_eq!(stats.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn underrun_plays_silence_and_reprimes() {
        let (mut w, mut r, stats) = bridge(1024, 16);
        w.push(&frames(1, 20));
        let (mut l, mut rr) = (vec![0.0; 32], vec![0.0; 32]);
        r.pull(&mut l, &mut rr);
        assert_eq!(l[19], 20.0);
        assert!(l[20..].iter().all(|&x| x == 0.0));
        assert_eq!(stats.underruns.load(Ordering::Relaxed), 1);
        w.push(&frames(21, 8));
        r.pull(&mut l, &mut rr);
        assert!(l.iter().all(|&x| x == 0.0), "waits to re-prime");
    }

    #[test]
    fn excess_latency_is_trimmed_and_overflow_counted() {
        let (mut w, mut r, stats) = bridge(256, 16);
        w.push(&frames(1, 300));
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 300 - 256);
        let (mut l, mut rr) = (vec![0.0; 8], vec![0.0; 8]);
        r.pull(&mut l, &mut rr);
        // 256 buffered > 3 × 16: skip down to the target, then play the newest audio.
        assert_eq!(stats.skipped.load(Ordering::Relaxed), 256 - 16);
        assert_eq!(l[0], (256 - 16 + 1) as f32);
        assert_eq!(r.buffered(), 8);
    }
}
