//! `aurion-play`: listen to a WAV file through the Aurion DSP chain.
//!
//! ```text
//! aurion-play song.wav                        # play, toggle effects with keys
//! aurion-play song.wav --fx 3d,bass           # start with some effects on
//! aurion-play song.wav --fx 3d --render out.wav   # process offline into a 32-bit float WAV
//! ```

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use aurion_dsp::{Chain, ChainSettings, StereoProcessor};
use aurion_engine::{Settings, Store};
use aurion_play::{
    KEYS_HELP, SETTINGS_OPTIONS_HELP, SettingsArgs, control_loop, print_headphone_search,
    print_presets, unexpected,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const BLOCK: usize = 512;
// ---------------------------------------------------------------------------
// WAV I/O

struct Audio {
    left: Vec<f32>,
    right: Vec<f32>,
    sample_rate: u32,
}

fn read_wav(path: &Path) -> Result<Audio> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        bail!("WAV file has no channels");
    }
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    let frames = samples.len() / channels;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for frame in samples.chunks_exact(channels) {
        left.push(frame[0]);
        right.push(if channels > 1 { frame[1] } else { frame[0] });
    }
    if left.is_empty() {
        bail!("WAV file is empty");
    }
    Ok(Audio {
        left,
        right,
        sample_rate: spec.sample_rate,
    })
}

fn write_wav(path: &Path, left: &[f32], right: &[f32], sample_rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec)
        .with_context(|| format!("cannot create {}", path.display()))?;
    for (l, r) in left.iter().zip(right) {
        w.write_sample(*l)?;
        w.write_sample(*r)?;
    }
    w.finalize()?;
    Ok(())
}

/// Linear-interpolation resampler (good enough for a listening tool).
fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return x.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = (x.len() as f64 / ratio).floor() as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * ratio;
            let j = pos as usize;
            let frac = (pos - j as f64) as f32;
            let a = x[j];
            let b = *x.get(j + 1).unwrap_or(&a);
            a + (b - a) * frac
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Offline render

fn render(audio: &Audio, settings: &Settings, out: &Path) -> Result<()> {
    let sr = audio.sample_rate as f32;
    let hrirs = settings.surround.hrir.load(sr).map_err(|e| anyhow!(e))?;
    let mut chain = Chain::new(sr, &hrirs);
    chain.apply(&settings.chain_settings());
    let latency = chain.latency_samples();

    // Pad with the latency so the tail is not cut, then drop the leading delay.
    let mut l = audio.left.clone();
    let mut r = audio.right.clone();
    l.resize(l.len() + latency, 0.0);
    r.resize(r.len() + latency, 0.0);
    for (a, b) in l.chunks_mut(BLOCK).zip(r.chunks_mut(BLOCK)) {
        chain.process(a, b);
    }
    write_wav(out, &l[latency..], &r[latency..], audio.sample_rate)?;
    println!(
        "Rendered {} ({:.1} s, {} Hz) with: {}",
        out.display(),
        audio.left.len() as f32 / sr,
        audio.sample_rate,
        settings.summary()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Realtime playback

#[derive(Default)]
struct Meters {
    position: AtomicUsize,
    limiter_gr_db: AtomicU32,
    night_gr_db: AtomicU32,
    restart: AtomicBool,
}
fn pick_config(device: &cpal::Device, wanted: u32) -> Result<cpal::SupportedStreamConfig> {
    let configs: Vec<_> = device
        .supported_output_configs()?
        .filter(|c| c.sample_format() == cpal::SampleFormat::F32 && c.channels() >= 1)
        .collect();
    let stereo_first =
        |c: &&cpal::SupportedStreamConfigRange| if c.channels() == 2 { 0 } else { 1 };
    let mut matching: Vec<_> = configs
        .iter()
        .filter(|c| c.min_sample_rate() <= wanted && wanted <= c.max_sample_rate())
        .collect();
    matching.sort_by_key(stereo_first);
    if let Some(c) = matching.first() {
        return Ok((**c).with_sample_rate(wanted));
    }
    let default = device.default_output_config()?;
    if default.sample_format() != cpal::SampleFormat::F32 {
        bail!("output device does not offer 32-bit float samples");
    }
    Ok(default)
}

fn play(audio: Audio, mut settings: Settings) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no output device"))?;
    let device_name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "?".into());
    let config = pick_config(&device, audio.sample_rate)?;
    let sr = config.sample_rate();
    let channels = config.channels() as usize;

    let (left, right) = if sr == audio.sample_rate {
        (audio.left, audio.right)
    } else {
        (
            resample(&audio.left, audio.sample_rate, sr),
            resample(&audio.right, audio.sample_rate, sr),
        )
    };
    let total = left.len();

    let hrirs = settings
        .surround
        .hrir
        .load(sr as f32)
        .map_err(|e| anyhow!(e))?;
    let mut chain = Chain::new(sr as f32, &hrirs);
    chain.apply(&settings.chain_settings());
    let latency = chain.latency_samples();

    let (mut tx, mut rx) = rtrb::RingBuffer::<ChainSettings>::new(64);
    let meters = Arc::new(Meters::default());
    let m = Arc::clone(&meters);
    let mut buf_l = vec![0.0f32; BLOCK];
    let mut buf_r = vec![0.0f32; BLOCK];
    let mut pos = 0usize;

    let stream = device.build_output_stream(
        config.config(),
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            while let Ok(s) = rx.pop() {
                chain.apply(&s);
            }
            if m.restart.swap(false, Ordering::Relaxed) {
                pos = 0;
            }
            for out in data.chunks_mut(BLOCK * channels) {
                let n = out.len() / channels;
                for i in 0..n {
                    buf_l[i] = left[pos];
                    buf_r[i] = right[pos];
                    pos = (pos + 1) % total;
                }
                chain.process(&mut buf_l[..n], &mut buf_r[..n]);
                for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
                    if channels == 1 {
                        frame[0] = 0.5 * (buf_l[i] + buf_r[i]);
                    } else {
                        frame[0] = buf_l[i];
                        frame[1] = buf_r[i];
                        frame[2..].fill(0.0);
                    }
                }
            }
            let (night, limiter) = chain.gain_reduction_db();
            m.position.store(pos, Ordering::Relaxed);
            m.night_gr_db.store(night.to_bits(), Ordering::Relaxed);
            m.limiter_gr_db.store(limiter.to_bits(), Ordering::Relaxed);
        },
        |err| eprintln!("\r\nstream error: {err}\r"),
        None,
    )?;
    stream.play()?;

    println!(
        "Output: {device_name} — {sr} Hz, {channels} ch, chain latency {latency} samples, 3D HRIRs: {}",
        settings.surround.hrir.label()
    );
    if sr != audio.sample_rate {
        println!(
            "(file is {} Hz; resampled linearly to {sr} Hz)",
            audio.sample_rate
        );
    }
    println!("{KEYS_HELP} · r restart");

    let t = move |samples: usize| {
        let s = samples / sr as usize;
        format!("{}:{:02}", s / 60, s % 60)
    };
    control_loop(
        &mut settings,
        |s| {
            let p = meters.position.load(Ordering::Relaxed);
            let night = f32::from_bits(meters.night_gr_db.load(Ordering::Relaxed));
            let limiter = f32::from_bits(meters.limiter_gr_db.load(Ordering::Relaxed));
            format!(
                "[{} / {}] {}  | GR night {night:5.1} dB  limiter {limiter:5.1} dB",
                t(p),
                t(total),
                s.summary()
            )
        },
        // A full queue only happens if the audio thread stalled; the next key press retries.
        |s| {
            let _ = tx.push(s.chain_settings());
        },
        |key, _| {
            if key == 'r' {
                meters.restart.store(true, Ordering::Relaxed);
            }
            false
        },
    )?;
    drop(stream);
    Ok(())
}

// ---------------------------------------------------------------------------

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut input = None;
    let mut options = SettingsArgs::default();
    let mut render_to = None;
    while let Some(arg) = args.next() {
        if options.take(&arg, &mut args)? {
            continue;
        }
        match arg.as_str() {
            "--render" => render_to = Some(args.next().context("--render needs an output path")?),
            "-h" | "--help" => {
                println!(
                    "usage: aurion-play <input.wav> [options]\n{SETTINGS_OPTIONS_HELP}\n  \
                     --render OUT.wav    process offline into a 32-bit float WAV"
                );
                return Ok(());
            }
            _ if input.is_none() && !arg.starts_with("--") => input = Some(arg),
            other => unexpected(other)?,
        }
    }
    let store = Store::default_location().ok();
    if options.list_presets {
        print_presets(store.as_ref());
        return Ok(());
    }
    if let Some(query) = &options.search_headphones {
        return print_headphone_search(query);
    }
    let settings = options.resolve(store.as_ref(), Settings::default())?;
    let input = input.context("missing input WAV (see --help)")?;
    let audio = read_wav(Path::new(&input))?;
    match render_to {
        Some(out) => render(&audio, &settings, Path::new(&out)),
        None => play(audio, settings),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_keeps_duration_and_shape() {
        let x: Vec<f32> = (0..44_100).map(|i| (i as f32 * 0.01).sin()).collect();
        let y = resample(&x, 44_100, 48_000);
        assert_eq!(y.len(), 48_000);
        assert!((y[48_000 / 2] - x[44_100 / 2]).abs() < 0.01);
    }
}
