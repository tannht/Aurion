//! Seam A: the realtime renderer that sits inside the Core Audio IO callback.

use aurion_dsp::Chain;
use aurion_dsp::virtualizer::HrirSet;
use aurion_tap::render::{InputBuffer, OutputBuffer, Renderer};

const SR: f32 = 48_000.0;

fn renderer() -> (Renderer, rtrb::Producer<aurion_dsp::ChainSettings>) {
    let chain = Chain::new(SR, &HrirSet::spherical_head(SR));
    Renderer::new(chain, 512)
}

fn energy(x: impl Iterator<Item = f32>) -> f32 {
    x.map(|v| v * v).sum()
}

/// Interleaved stereo frames where only the left channel carries a tone.
fn left_only_interleaved(frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|i| [(i as f32 * 0.05).sin() * 0.5, 0.0])
        .collect()
}

#[test]
fn stereo_interleaved_input_keeps_left_and_right_apart() {
    let (mut r, _tx) = renderer();
    let frames = 4096;
    let input = left_only_interleaved(frames);
    let mut output = vec![0.0f32; frames * 2];

    r.render(
        &[InputBuffer {
            data: &input,
            channels: 2,
        }],
        &mut [OutputBuffer {
            data: &mut output,
            channels: 2,
        }],
    );

    let left = energy(output.iter().step_by(2).copied());
    let right = energy(output.iter().skip(1).step_by(2).copied());
    assert!(
        left > 10.0,
        "left channel should carry the tone, energy {left}"
    );
    assert!(
        right < left * 1e-6,
        "right channel should stay silent, energy {right}"
    );
}

#[test]
fn planar_buffers_on_both_sides_keep_left_and_right_apart() {
    let (mut r, _tx) = renderer();
    let frames = 2048;
    let in_left: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let in_right = vec![0.0f32; frames];
    let mut out_left = vec![0.0f32; frames];
    let mut out_right = vec![0.0f32; frames];

    r.render(
        &[
            InputBuffer {
                data: &in_left,
                channels: 1,
            },
            InputBuffer {
                data: &in_right,
                channels: 1,
            },
        ],
        &mut [
            OutputBuffer {
                data: &mut out_left,
                channels: 1,
            },
            OutputBuffer {
                data: &mut out_right,
                channels: 1,
            },
        ],
    );

    let left = energy(out_left.iter().copied());
    let right = energy(out_right.iter().copied());
    assert!(
        left > 10.0,
        "left buffer should carry the tone, energy {left}"
    );
    assert!(
        right < left * 1e-6,
        "right buffer should stay silent, energy {right}"
    );
}

#[test]
fn extra_output_channels_are_silenced() {
    let (mut r, _tx) = renderer();
    let frames = 1024;
    let input = left_only_interleaved(frames);
    // Leftover garbage from a previous cycle.
    let mut output = vec![1.0f32; frames * 4];

    r.render(
        &[InputBuffer {
            data: &input,
            channels: 2,
        }],
        &mut [OutputBuffer {
            data: &mut output,
            channels: 4,
        }],
    );

    for (i, frame) in output.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(frame[2], 0.0, "channel 3 at frame {i}");
        assert_eq!(frame[3], 0.0, "channel 4 at frame {i}");
    }
}

#[test]
fn mono_output_device_hears_both_channels() {
    let (mut r, _tx) = renderer();
    let frames = 2048;
    // Tone only on the RIGHT channel.
    let input: Vec<f32> = (0..frames)
        .flat_map(|i| [0.0, (i as f32 * 0.05).sin() * 0.5])
        .collect();
    let mut output = vec![0.0f32; frames];

    r.render(
        &[InputBuffer {
            data: &input,
            channels: 2,
        }],
        &mut [OutputBuffer {
            data: &mut output,
            channels: 1,
        }],
    );

    assert!(
        energy(output.iter().copied()) > 10.0,
        "right channel must reach a mono device"
    );
}

#[test]
fn mono_input_feeds_both_output_channels() {
    let (mut r, _tx) = renderer();
    let frames = 2048;
    let input: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let mut output = vec![0.0f32; frames * 2];

    r.render(
        &[InputBuffer {
            data: &input,
            channels: 1,
        }],
        &mut [OutputBuffer {
            data: &mut output,
            channels: 2,
        }],
    );

    let left = energy(output.iter().step_by(2).copied());
    let right = energy(output.iter().skip(1).step_by(2).copied());
    assert!(left > 10.0 && right > 10.0, "left {left} right {right}");
}

fn rms(x: impl Iterator<Item = f32>) -> f32 {
    let (sum, n) = x.fold((0.0f32, 0usize), |(s, n), v| (s + v * v, n + 1));
    (sum / n as f32).sqrt()
}

#[test]
fn settings_pushed_from_the_control_thread_take_effect() {
    let (mut r, mut tx) = renderer();
    let frames = 48_000;
    let input: Vec<f32> = (0..frames)
        .flat_map(|i| {
            let s = (i as f32 * 0.05).sin() * 0.5;
            [s, s]
        })
        .collect();
    let mut before = vec![0.0f32; frames * 2];
    r.render(
        &[InputBuffer {
            data: &input,
            channels: 2,
        }],
        &mut [OutputBuffer {
            data: &mut before,
            channels: 2,
        }],
    );

    tx.push(aurion_dsp::ChainSettings {
        preamp_db: -20.0,
        ..Default::default()
    })
    .unwrap();
    let mut after = vec![0.0f32; frames * 2];
    r.render(
        &[InputBuffer {
            data: &input,
            channels: 2,
        }],
        &mut [OutputBuffer {
            data: &mut after,
            channels: 2,
        }],
    );

    // Compare the settled second halves.
    let half = frames; // samples, i.e. half of each interleaved buffer
    let drop_db =
        20.0 * (rms(after[half..].iter().copied()) / rms(before[half..].iter().copied())).log10();
    assert!(
        (drop_db + 20.0).abs() < 0.5,
        "level changed by {drop_db} dB, expected -20"
    );
}

#[test]
fn input_channels_ahead_of_the_tap_are_skipped() {
    let (mut r, _tx) = renderer();
    // The aggregate lists the output device's own inputs (e.g. a headset mic) first.
    r.set_input_offset(1);
    let frames = 2048;
    let mic = vec![0.9f32; frames];
    let tap = left_only_interleaved(frames);
    let mut output = vec![0.0f32; frames * 2];

    r.render(
        &[
            InputBuffer {
                data: &mic,
                channels: 1,
            },
            InputBuffer {
                data: &tap,
                channels: 2,
            },
        ],
        &mut [OutputBuffer {
            data: &mut output,
            channels: 2,
        }],
    );

    let left = energy(output.iter().step_by(2).copied());
    let right = energy(output.iter().skip(1).step_by(2).copied());
    assert!(left > 10.0, "tap left must reach the output, energy {left}");
    assert!(
        right < left * 1e-6,
        "the mic must not leak in, right energy {right}"
    );
}
