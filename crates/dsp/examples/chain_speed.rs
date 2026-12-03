//! Measures how much faster than realtime the full chain runs.
//! `cargo run --release -p aurion-dsp --example chain_speed`

use std::time::Instant;

use aurion_dsp::virtualizer::HrirSet;
use aurion_dsp::{Chain, ChainSettings, StereoProcessor};

fn main() {
    let sr = 48_000.0;
    let mut chain = Chain::new(sr, &HrirSet::spherical_head(sr));
    chain.apply(&ChainSettings {
        eq_enabled: true,
        eq_gains_db: [3.0, 2.0, 1.0, 0.0, -1.0, 0.0, 1.0, 2.0, 3.0, 4.0],
        bass_db: 4.0,
        virtualizer_enabled: true,
        width: 1.2,
        ambience_enabled: true,
        night_mode: true,
        boost_db: 6.0,
        ..Default::default()
    });

    let seconds = 60usize;
    let block = 512;
    let mut l = vec![0.0f32; block];
    let mut r = vec![0.0f32; block];
    let mut phase = 0.0f32;
    let start = Instant::now();
    for _ in 0..(seconds * sr as usize / block) {
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            phase += 0.0571;
            *a = 0.5 * phase.sin();
            *b = 0.5 * (phase * 1.31).sin();
        }
        chain.process(&mut l, &mut r);
    }
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "{seconds} s of stereo audio in {:.3} s → {:.0}× realtime (latency {} samples)",
        elapsed,
        seconds as f64 / elapsed,
        chain.latency_samples()
    );
}
