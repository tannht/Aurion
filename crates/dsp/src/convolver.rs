//! Uniformly partitioned FFT convolution (overlap-save with a frequency-domain delay line).
//!
//! Latency is exactly one partition (`block_size` samples). All buffers are
//! allocated in [`Convolver::new`]; processing never allocates.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

pub struct Convolver {
    block: usize,
    fft: Arc<dyn RealToComplex<f32>>,
    ifft: Arc<dyn ComplexToReal<f32>>,
    /// Spectra of the impulse-response partitions.
    ir_parts: Vec<Vec<Complex<f32>>>,
    /// Ring of input-block spectra, newest at `fdl_pos`.
    fdl: Vec<Vec<Complex<f32>>>,
    fdl_pos: usize,
    /// Last two input blocks (time domain, length 2 * block).
    window: Vec<f32>,
    fft_in: Vec<f32>,
    acc: Vec<Complex<f32>>,
    time_out: Vec<f32>,
    scratch_fwd: Vec<Complex<f32>>,
    scratch_inv: Vec<Complex<f32>>,
    in_block: Vec<f32>,
    out_block: Vec<f32>,
    pos: usize,
}

impl Convolver {
    /// Build a convolver for `ir` processing in partitions of `block_size` samples.
    ///
    /// `block_size` must be > 0; an empty IR produces silence.
    pub fn new(ir: &[f32], block_size: usize) -> Self {
        assert!(block_size > 0, "block size must be positive");
        let n = 2 * block_size;
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let ifft = planner.plan_fft_inverse(n);
        let bins = n / 2 + 1;
        let parts = ir.len().div_ceil(block_size).max(1);

        let mut scratch_fwd = fft.make_scratch_vec();
        let mut buf = vec![0.0f32; n];
        let ir_parts = (0..parts)
            .map(|p| {
                buf.fill(0.0);
                let start = p * block_size;
                let end = (start + block_size).min(ir.len());
                if start < end {
                    buf[..end - start].copy_from_slice(&ir[start..end]);
                }
                let mut spec = vec![Complex::default(); bins];
                fft.process_with_scratch(&mut buf, &mut spec, &mut scratch_fwd)
                    .expect("buffer sizes match the plan");
                spec
            })
            .collect();

        Self {
            block: block_size,
            scratch_inv: ifft.make_scratch_vec(),
            fft,
            ifft,
            ir_parts,
            fdl: vec![vec![Complex::default(); bins]; parts],
            fdl_pos: 0,
            window: vec![0.0; n],
            fft_in: vec![0.0; n],
            acc: vec![Complex::default(); bins],
            time_out: vec![0.0; n],
            scratch_fwd,
            in_block: vec![0.0; block_size],
            out_block: vec![0.0; block_size],
            pos: 0,
        }
    }

    pub fn latency_samples(&self) -> usize {
        self.block
    }

    /// Convolve `input` into `output` (same length; any length is accepted).
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        debug_assert_eq!(input.len(), output.len());
        for (x, y) in input.iter().zip(output.iter_mut()) {
            self.in_block[self.pos] = *x;
            *y = self.out_block[self.pos];
            self.pos += 1;
            if self.pos == self.block {
                self.pos = 0;
                self.process_block();
            }
        }
    }

    fn process_block(&mut self) {
        let b = self.block;
        // Slide the 2-block window and append the new block.
        self.window.copy_within(b.., 0);
        self.window[b..].copy_from_slice(&self.in_block);

        let parts = self.fdl.len();
        self.fdl_pos = (self.fdl_pos + 1) % parts;
        self.fft_in.copy_from_slice(&self.window);
        self.fft
            .process_with_scratch(
                &mut self.fft_in,
                &mut self.fdl[self.fdl_pos],
                &mut self.scratch_fwd,
            )
            .expect("buffer sizes match the plan");

        self.acc.fill(Complex::default());
        for (p, h) in self.ir_parts.iter().enumerate() {
            let x = &self.fdl[(self.fdl_pos + parts - p) % parts];
            for ((a, xv), hv) in self.acc.iter_mut().zip(x).zip(h) {
                *a += xv * hv;
            }
        }
        // Real signals have purely real DC and Nyquist bins; drop rounding residue.
        self.acc[0].im = 0.0;
        if let Some(last) = self.acc.last_mut() {
            last.im = 0.0;
        }
        self.ifft
            .process_with_scratch(&mut self.acc, &mut self.time_out, &mut self.scratch_inv)
            .expect("buffer sizes match the plan");

        // Overlap-save: the second half holds the valid linear-convolution output.
        let scale = 1.0 / (2 * b) as f32;
        for (o, t) in self.out_block.iter_mut().zip(&self.time_out[b..]) {
            *o = t * scale;
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.fdl {
            s.fill(Complex::default());
        }
        self.window.fill(0.0);
        self.in_block.fill(0.0);
        self.out_block.fill(0.0);
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(input: &[f32], ir: &[f32]) -> Vec<f32> {
        (0..input.len())
            .map(|n| {
                ir.iter()
                    .enumerate()
                    .filter(|(k, _)| *k <= n)
                    .map(|(k, h)| h * input[n - k])
                    .sum()
            })
            .collect()
    }

    fn noise(n: usize, mut seed: u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect()
    }

    #[test]
    fn matches_direct_convolution_with_latency() {
        for (ir_len, block) in [(1, 16), (37, 16), (300, 64), (64, 64)] {
            let ir = noise(ir_len, 7);
            let input = noise(1000, 99);
            let mut conv = Convolver::new(&ir, block);
            let mut out = vec![0.0; input.len()];
            // Feed in uneven chunks to exercise buffering.
            let mut start = 0;
            for chunk in [5, 100, 3, 250, 642] {
                let end = (start + chunk).min(input.len());
                conv.process(&input[start..end], &mut out[start..end]);
                start = end;
            }
            let want = direct(&input, &ir);
            let lat = conv.latency_samples();
            for i in lat..input.len() {
                assert!(
                    (out[i] - want[i - lat]).abs() < 1e-4,
                    "ir {ir_len} block {block} at {i}: {} vs {}",
                    out[i],
                    want[i - lat]
                );
            }
        }
    }
}
