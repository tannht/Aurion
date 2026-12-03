//! Print what Aurion extracts from a SOFA file.
//! `cargo run -p aurion-sofa --example sofa_info -- file.sofa [sample_rate]`

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: sofa_info <file.sofa> [sample_rate]")?;
    let sr: f32 = args
        .next()
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(48_000.0);
    let hrtf = aurion_sofa::SofaHrtf::open(&path, sr)?;
    println!(
        "{path}: {} measurements, resampled to {sr} Hz",
        hrtf.measurements()
    );
    let set = hrtf.speaker_set()?;
    let onset = |x: &[f32]| {
        let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        x.iter().position(|v| v.abs() > 0.1 * peak).unwrap_or(0)
    };
    let db = |x: &[f32]| 10.0 * x.iter().map(|v| v * v).sum::<f32>().max(1e-12).log10();
    for (name, h) in [
        ("front left  (-30°)", &set.front_left),
        ("front right (+30°)", &set.front_right),
        ("rear left  (-110°)", &set.rear_left),
        ("rear right (+110°)", &set.rear_right),
        ("centre        (0°)", &set.center),
    ] {
        let itd_ms = (onset(&h.left) as f32 - onset(&h.right) as f32) / sr * 1000.0;
        println!(
            "{name}: {} taps, ILD (R-L) {:+5.1} dB, ITD (L-R onset) {:+.2} ms",
            h.left.len(),
            db(&h.right) - db(&h.left),
            itd_ms
        );
    }
    Ok(())
}
