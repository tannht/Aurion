//! Stereo image processing.

use crate::StereoProcessor;
use crate::util::Smoother;

/// Mid/side width control: 0 = mono, 1 = unchanged, up to 2 = extra wide.
pub struct StereoWidth {
    width: Smoother,
}

impl StereoWidth {
    pub const MAX: f32 = 2.0;

    pub fn new(sample_rate: f32) -> Self {
        Self {
            width: Smoother::new(1.0, sample_rate, 20.0),
        }
    }

    pub fn set_width(&mut self, width: f32) {
        self.width.set_target(width.clamp(0.0, Self::MAX));
    }
}

impl StereoProcessor for StereoWidth {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.width.is_settled() && self.width.current() == 1.0 {
            return;
        }
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let w = self.width.tick();
            let mid = 0.5 * (*l + *r);
            let side = 0.5 * (*l - *r) * w;
            *l = mid + side;
            *r = mid - side;
        }
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_extremes() {
        let mut w = StereoWidth::new(48_000.0);
        w.width.set_immediate(0.0);
        let (mut l, mut r) = (vec![1.0f32, 0.2], vec![0.0f32, -0.2]);
        w.process(&mut l, &mut r);
        assert_eq!(l, r);
        assert_eq!(l, vec![0.5, 0.0]);

        w.width.set_immediate(1.0);
        let (mut l, mut r) = (vec![0.3f32], vec![-0.1f32]);
        w.process(&mut l, &mut r);
        assert_eq!((l[0], r[0]), (0.3, -0.1));
    }
}
