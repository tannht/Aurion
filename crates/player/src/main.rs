//! `aurion-play`: listen to a WAV file through the Aurion DSP chain.
//!
//! ```text
//! aurion-play song.wav                        # play, toggle effects with keys
//! aurion-play song.wav --fx 3d,bass           # start with some effects on
//! aurion-play song.wav --fx 3d --render out.wav   # process offline into a 32-bit float WAV
//! ```

use std::io::{Write, stdout};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aurion_dsp::eq::{Band, GRAPHIC_10_FREQS, OCTAVE_Q, peak_gain_db};
use aurion_dsp::virtualizer::HrirSet;
use aurion_dsp::{Chain, ChainSettings, StereoProcessor};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};

/// Demo "smile" curve for the graphic EQ toggle.
const EQ_DEMO_DB: [f32; 10] = [4.0, 3.0, 1.0, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0];
const BLOCK: usize = 512;

// ---------------------------------------------------------------------------
// Effect toggles

#[derive(Clone, Copy, Debug)]
struct Fx {
    bypass: bool,
    eq: bool,
    bass: bool,
    virtualizer: bool,
    intensity: f32,
    wide: bool,
    ambience: bool,
    ambience_mix: f32,
    night: bool,
    boost: bool,
}

impl Default for Fx {
    fn default() -> Self {
        Self {
            bypass: false,
            eq: false,
            bass: false,
            virtualizer: false,
            intensity: 1.0,
            wide: false,
            ambience: false,
            ambience_mix: 0.18,
            night: false,
            boost: false,
        }
    }
}

impl Fx {
    fn parse_list(list: &str) -> Result<Self> {
        let mut fx = Self::default();
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match name {
                "eq" => fx.eq = true,
                "bass" => fx.bass = true,
                "3d" => fx.virtualizer = true,
                "wide" => fx.wide = true,
                "ambience" => fx.ambience = true,
                "night" => fx.night = true,
                "boost" => fx.boost = true,
                other => {
                    bail!("unknown effect '{other}' (use eq,bass,3d,wide,ambience,night,boost)")
                }
            }
        }
        Ok(fx)
    }

    fn settings(&self, sample_rate: f32) -> ChainSettings {
        if self.bypass {
            return ChainSettings::default();
        }
        let mut s = ChainSettings {
            eq_enabled: self.eq,
            eq_gains_db: EQ_DEMO_DB,
            bass_db: if self.bass { 6.0 } else { 0.0 },
            virtualizer_enabled: self.virtualizer,
            width: if self.wide { 1.5 } else { 1.0 },
            ambience_enabled: self.ambience,
            night_mode: self.night,
            boost_db: if self.boost { 6.0 } else { 0.0 },
            ..Default::default()
        };
        s.virtualizer.intensity = self.intensity;
        s.ambience.mix = self.ambience_mix;

        // Automatic pre-amp so EQ and bass boosts do not just hit the limiter.
        let mut bands: Vec<Band> = Vec::new();
        if self.eq {
            bands.extend(
                GRAPHIC_10_FREQS
                    .iter()
                    .zip(EQ_DEMO_DB)
                    .map(|(&f, g)| Band::peaking(f, OCTAVE_Q, g)),
            );
        }
        if self.bass {
            bands.push(Band::new(
                aurion_dsp::biquad::FilterKind::LowShelf,
                aurion_dsp::chain::BASS_SHELF_HZ,
                0.707,
                s.bass_db,
            ));
        }
        s.preamp_db = -peak_gain_db(&bands, sample_rate);
        s
    }

    fn status(&self) -> String {
        let on = |b: bool| if b { "ON " } else { "off" };
        if self.bypass {
            return "BYPASS (all effects off — press b to return)".into();
        }
        format!(
            "1 EQ {}  2 Bass {}  3 3D {} ({:.0}%)  4 Wide {}  5 Ambience {} ({:.0}%)  6 Night {}  7 Boost {}",
            on(self.eq),
            on(self.bass),
            on(self.virtualizer),
            self.intensity * 100.0,
            on(self.wide),
            on(self.ambience),
            self.ambience_mix * 100.0,
            on(self.night),
            on(self.boost),
        )
    }
}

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

fn render(audio: &Audio, fx: &Fx, out: &Path) -> Result<()> {
    let sr = audio.sample_rate as f32;
    let mut chain = Chain::new(sr, &HrirSet::spherical_head(sr));
    chain.apply(&fx.settings(sr));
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
        fx.status()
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

/// Restores the terminal even if we exit through an error.
struct RawMode;

impl RawMode {
    fn enable() -> Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(stdout(), cursor::Hide)?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = execute!(stdout(), cursor::Show);
        let _ = terminal::disable_raw_mode();
        println!();
    }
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

fn play(audio: Audio, mut fx: Fx) -> Result<()> {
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

    let mut chain = Chain::new(sr as f32, &HrirSet::spherical_head(sr as f32));
    chain.apply(&fx.settings(sr as f32));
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

    println!("Output: {device_name} — {sr} Hz, {channels} ch, chain latency {latency} samples");
    if sr != audio.sample_rate {
        println!(
            "(file is {} Hz; resampled linearly to {sr} Hz)",
            audio.sample_rate
        );
    }
    println!(
        "Keys: 1-7 toggle effects · b bypass (A/B) · +/- 3D intensity · [/] ambience · r restart · q quit"
    );

    let _raw = RawMode::enable()?;
    loop {
        let p = meters.position.load(Ordering::Relaxed);
        let night = f32::from_bits(meters.night_gr_db.load(Ordering::Relaxed));
        let limiter = f32::from_bits(meters.limiter_gr_db.load(Ordering::Relaxed));
        let t = |samples: usize| {
            let s = samples / sr as usize;
            format!("{}:{:02}", s / 60, s % 60)
        };
        let mut line = format!(
            "\r[{} / {}] {}  | GR night {:5.1} dB  limiter {:5.1} dB",
            t(p),
            t(total),
            fx.status(),
            night,
            limiter
        );
        let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(160);
        line.truncate(width.saturating_sub(1).max(20));
        execute!(stdout(), terminal::Clear(terminal::ClearType::CurrentLine))?;
        print!("{line}");
        stdout().flush()?;

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) = event::read()?
        else {
            continue;
        };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => break,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => break,
            KeyCode::Char('1') => fx.eq ^= true,
            KeyCode::Char('2') => fx.bass ^= true,
            KeyCode::Char('3') => fx.virtualizer ^= true,
            KeyCode::Char('4') => fx.wide ^= true,
            KeyCode::Char('5') => fx.ambience ^= true,
            KeyCode::Char('6') => fx.night ^= true,
            KeyCode::Char('7') => fx.boost ^= true,
            KeyCode::Char('b') | KeyCode::Char(' ') => fx.bypass ^= true,
            KeyCode::Char('+') | KeyCode::Char('=') => fx.intensity = (fx.intensity + 0.1).min(1.0),
            KeyCode::Char('-') => fx.intensity = (fx.intensity - 0.1).max(0.0),
            KeyCode::Char(']') => fx.ambience_mix = (fx.ambience_mix + 0.05).min(1.0),
            KeyCode::Char('[') => fx.ambience_mix = (fx.ambience_mix - 0.05).max(0.0),
            KeyCode::Char('r') => {
                meters.restart.store(true, Ordering::Relaxed);
                continue;
            }
            _ => continue,
        }
        // A full queue only happens if the audio thread stalled; the next key press retries.
        let _ = tx.push(fx.settings(sr as f32));
    }
    drop(stream);
    Ok(())
}

// ---------------------------------------------------------------------------

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut input = None;
    let mut fx = Fx::default();
    let mut render_to = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fx" => fx = Fx::parse_list(&args.next().context("--fx needs a list")?)?,
            "--render" => render_to = Some(args.next().context("--render needs an output path")?),
            "-h" | "--help" => {
                println!(
                    "usage: aurion-play <input.wav> [--fx eq,bass,3d,wide,ambience,night,boost] [--render out.wav]"
                );
                return Ok(());
            }
            _ if input.is_none() => input = Some(arg),
            other => bail!("unexpected argument '{other}'"),
        }
    }
    let input = input.context("missing input WAV (see --help)")?;
    let audio = read_wav(Path::new(&input))?;
    match render_to {
        Some(out) => render(&audio, &fx, Path::new(&out)),
        None => play(audio, fx),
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

    #[test]
    fn fx_list_parsing() {
        let fx = Fx::parse_list("3d, bass").unwrap();
        assert!(fx.virtualizer && fx.bass && !fx.eq);
        assert!(Fx::parse_list("nope").is_err());
    }

    #[test]
    fn preamp_compensates_boosts() {
        let fx = Fx {
            eq: true,
            bass: true,
            ..Fx::default()
        };
        let s = fx.settings(48_000.0);
        assert!(s.preamp_db < -5.0, "{}", s.preamp_db);
        assert_eq!(
            Fx { bypass: true, ..fx }.settings(48_000.0),
            ChainSettings::default()
        );
    }
}
