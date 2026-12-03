//! Head-related impulse responses (HRIRs).
//!
//! Measured HRIR sets (SOFA files such as MIT KEMAR or SADIE II) will be loaded by
//! another crate and passed in as [`Hrir`] values. Until then, and as a fallback,
//! [`spherical_head`] synthesises a simple model: interaural time difference
//! (Woodworth-style path around a sphere) plus a first-order head-shadow filter
//! (Brown & Duda, "A structural model for binaural sound synthesis", 1998).

use std::f32::consts::PI;

/// Impulse responses from one source direction to the left and right ears,
/// at the processing sample rate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hrir {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

impl Hrir {
    pub fn len(&self) -> usize {
        self.left.len().max(self.right.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn scale(&mut self, k: f32) {
        for s in self.left.iter_mut().chain(&mut self.right) {
            *s *= k;
        }
    }
}

/// Average head radius in metres.
pub const HEAD_RADIUS_M: f32 = 0.0875;
const SPEED_OF_SOUND: f32 = 343.0;

/// Synthesise an HRIR for a source at `azimuth_deg` on the horizontal plane
/// (0° = front, positive = to the right, ±180° = behind).
pub fn spherical_head(sample_rate: f32, azimuth_deg: f32, length: usize) -> Hrir {
    Hrir {
        left: ear_response(sample_rate, azimuth_deg, -90.0, length),
        right: ear_response(sample_rate, azimuth_deg, 90.0, length),
    }
}

/// Smallest angle in degrees between two azimuths.
fn angle_between(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    if d > 180.0 { 360.0 - d } else { d }
}

fn ear_response(sample_rate: f32, source_deg: f32, ear_deg: f32, length: usize) -> Vec<f32> {
    let theta = angle_between(source_deg, ear_deg); // 0 = facing the ear
    let a_over_c = HEAD_RADIUS_M / SPEED_OF_SOUND;

    // Arrival time relative to the head centre, shifted to be non-negative.
    let theta_rad = theta.to_radians();
    let delay_s = if theta < 90.0 {
        -a_over_c * theta_rad.cos()
    } else {
        a_over_c * (theta_rad - PI / 2.0)
    } + a_over_c;
    let delay = delay_s * sample_rate;

    // Head shadow: H(s) = (1 + α s / 2ω0) / (1 + s / 2ω0), ω0 = c / a.
    const ALPHA_MIN: f32 = 0.1;
    const THETA_MIN: f32 = 150.0;
    let alpha = (1.0 + ALPHA_MIN / 2.0) + (1.0 - ALPHA_MIN / 2.0) * (theta / THETA_MIN * PI).cos();
    let tau = 1.0 / (2.0 * SPEED_OF_SOUND / HEAD_RADIUS_M); // 1 / (2 ω0)
    let k = 2.0 * sample_rate; // bilinear transform
    let (b0, b1) = (1.0 + alpha * tau * k, 1.0 - alpha * tau * k);
    let (a0, a1) = (1.0 + tau * k, 1.0 - tau * k);

    // Impulse split linearly across two samples for the fractional delay.
    let mut x = vec![0.0f32; length];
    let i = delay.floor() as usize;
    let frac = delay - delay.floor();
    if i < length {
        x[i] = 1.0 - frac;
    }
    if i + 1 < length {
        x[i + 1] = frac;
    }

    let (mut x1, mut y1) = (0.0f32, 0.0f32);
    x.iter()
        .map(|&xn| {
            let y = (b0 * xn + b1 * x1 - a1 * y1) / a0;
            x1 = xn;
            y1 = y;
            y
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn onset(ir: &[f32]) -> usize {
        ir.iter().position(|x| x.abs() > 1e-3).unwrap()
    }

    fn energy(ir: &[f32]) -> f32 {
        ir.iter().map(|x| x * x).sum()
    }

    #[test]
    fn source_on_the_right_reaches_right_ear_first_and_louder() {
        let h = spherical_head(48_000.0, 60.0, 128);
        assert!(onset(&h.right) < onset(&h.left));
        assert!(energy(&h.right) > energy(&h.left));
    }

    #[test]
    fn frontal_source_is_symmetric() {
        let h = spherical_head(48_000.0, 0.0, 128);
        for (l, r) in h.left.iter().zip(&h.right) {
            assert!((l - r).abs() < 1e-6);
        }
    }

    #[test]
    fn itd_is_in_physical_range() {
        let h = spherical_head(48_000.0, 90.0, 128);
        let itd_s = (onset(&h.left) - onset(&h.right)) as f32 / 48_000.0;
        // Woodworth ITD at 90° is about 0.66 ms for an 8.75 cm head.
        assert!(itd_s > 0.5e-3 && itd_s < 0.8e-3, "{itd_s}");
    }
}
