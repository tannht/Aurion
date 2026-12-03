//! Shared helpers: unit conversions and click-free parameter smoothing.

/// Convert decibels to a linear amplitude factor.
#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db * 0.05)
}

/// Convert a linear amplitude factor to decibels (floored at -200 dB).
#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.abs().max(1e-10).log10()
}

/// Feedback coefficient of a one-pole filter with the given time constant.
///
/// Returns 0 (instant) for non-positive times.
#[inline]
pub fn time_coeff(sample_rate: f32, time_ms: f32) -> f32 {
    if time_ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (time_ms * 0.001 * sample_rate)).exp()
    }
}

/// Distance below which a [`Smoother`] snaps to its target.
const SNAP: f32 = 1e-5;

/// One-pole exponential smoother used to ramp parameters without zipper noise.
#[derive(Clone, Debug)]
pub struct Smoother {
    current: f32,
    target: f32,
    coeff: f32,
}

impl Smoother {
    pub fn new(value: f32, sample_rate: f32, time_ms: f32) -> Self {
        Self {
            current: value,
            target: value,
            coeff: time_coeff(sample_rate, time_ms),
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Jump to `value` with no ramp.
    pub fn set_immediate(&mut self, value: f32) {
        self.current = value;
        self.target = value;
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn is_settled(&self) -> bool {
        self.current == self.target
    }

    /// Advance one sample and return the new value.
    #[inline]
    pub fn tick(&mut self) -> f32 {
        self.skip(1)
    }

    /// Advance `n` samples at once and return the new value.
    #[inline]
    pub fn skip(&mut self, n: usize) -> f32 {
        if self.current != self.target {
            let k = if n == 1 {
                self.coeff
            } else {
                self.coeff.powi(n as i32)
            };
            let next = self.target + (self.current - self.target) * k;
            // Also snap when rounding stalls progress (slow ramps in f32 can get stuck
            // a few ulps away from the target).
            self.current = if next == self.current || (next - self.target).abs() < SNAP {
                self.target
            } else {
                next
            };
        }
        self.current
    }
}

/// Fixed-capacity mono delay line. Allocates only in [`DelayLine::new`].
#[derive(Clone, Debug)]
pub struct DelayLine {
    buf: Vec<f32>,
    pos: usize,
    delay: usize,
}

impl DelayLine {
    /// Create a delay line able to hold up to `max_delay` samples, set to `max_delay`.
    pub fn new(max_delay: usize) -> Self {
        Self {
            buf: vec![0.0; max_delay + 1],
            pos: 0,
            delay: max_delay,
        }
    }

    /// Change the delay; values beyond the capacity are clamped.
    pub fn set_delay(&mut self, delay: usize) {
        self.delay = delay.min(self.buf.len() - 1);
    }

    pub fn delay(&self) -> usize {
        self.delay
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let cap = self.buf.len();
        self.buf[self.pos] = x;
        let read = (self.pos + cap - self.delay) % cap;
        self.pos = (self.pos + 1) % cap;
        self.buf[read]
    }

    /// The sample the next [`process`](Self::process) call will return, without
    /// advancing. Only meaningful for a delay of at least one sample.
    #[inline]
    pub fn peek(&self) -> f32 {
        let cap = self.buf.len();
        self.buf[(self.pos + cap - self.delay) % cap]
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_roundtrip() {
        for db in [-60.0f32, -6.0, 0.0, 3.0, 12.0] {
            assert!((gain_to_db(db_to_gain(db)) - db).abs() < 1e-4);
        }
        assert!((db_to_gain(-6.0206) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn smoother_converges_and_snaps() {
        let mut s = Smoother::new(0.0, 48_000.0, 10.0);
        s.set_target(1.0);
        let first = s.tick();
        assert!(first > 0.0 && first < 0.01);
        for _ in 0..48_000 {
            s.tick();
        }
        assert!(s.is_settled());
        assert_eq!(s.current(), 1.0);
    }

    #[test]
    fn smoother_skip_matches_steps() {
        let mut a = Smoother::new(0.0, 48_000.0, 5.0);
        let mut b = a.clone();
        a.set_target(2.0);
        b.set_target(2.0);
        for _ in 0..32 {
            a.tick();
        }
        b.skip(32);
        assert!((a.current() - b.current()).abs() < 1e-5);
    }

    #[test]
    fn delay_line_delays() {
        let mut d = DelayLine::new(3);
        let out: Vec<f32> = [1.0, 2.0, 3.0, 4.0, 5.0]
            .iter()
            .map(|&x| d.process(x))
            .collect();
        assert_eq!(out, vec![0.0, 0.0, 0.0, 1.0, 2.0]);
        d.set_delay(0);
        assert_eq!(d.process(9.0), 9.0);
    }
}
