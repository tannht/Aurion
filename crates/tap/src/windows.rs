//! Windows capture through VB-CABLE with WASAPI.
//!
//! ```text
//! apps ─► "CABLE Input" (default playback) ─► "CABLE Output" ─► capture thread ─┐
//!                                                                                 bridge
//! real output device ◄─ render thread (Aurion chain) ◄──────────────────────────┘
//! ```
//!
//! Both streams are shared-mode and event-driven. The capture stream asks WASAPI
//! to convert to the output device's sample rate, so the chain runs at one rate.
//! The two devices have separate clocks; [`crate::bridge`] absorbs the drift.
//! Each thread creates its own COM objects; only device IDs cross threads.
//!
//! Set `AURION_OUTPUT_DEVICE` to a playback device name to choose the output
//! explicitly (otherwise the default device, or the first real device when the
//! default is the cable).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use aurion_dsp::virtualizer::HrirSet;
use aurion_dsp::{Chain, ChainSettings, StereoProcessor};
use wasapi::{
    DeviceEnumerator, DeviceEventCallbacks, Direction, Role, SampleType, StreamMode, WaveFormat,
    initialize_mta,
};

use crate::bridge::{BridgeReader, BridgeStats, BridgeWriter, bridge};
use crate::render::Meters;
use crate::routing::{Endpoint, Route, choose_route};

/// WASAPI buffer length requested for both streams (100 ns units): 20 ms.
const BUFFER_HNS: i64 = 200_000;
/// Delay the bridge aims for, in milliseconds.
const BRIDGE_TARGET_MS: usize = 20;
/// Most frames processed per chunk on the render thread.
const BLOCK: usize = 2048;
/// How long a thread waits for a buffer event before checking for shutdown.
const EVENT_TIMEOUT_MS: u32 = 100;

#[derive(Debug)]
pub struct TapError(pub String);

impl fmt::Display for TapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TapError {}

impl From<wasapi::WasapiError> for TapError {
    fn from(e: wasapi::WasapiError) -> Self {
        Self(e.to_string())
    }
}

impl From<crate::routing::RouteError> for TapError {
    fn from(e: crate::routing::RouteError) -> Self {
        Self(e.to_string())
    }
}

type Result<T> = std::result::Result<T, TapError>;

fn endpoints(enumerator: &DeviceEnumerator, direction: Direction) -> Result<Vec<Endpoint>> {
    // The collection only lists active endpoints.
    let collection = enumerator.get_device_collection(direction)?;
    let mut out = Vec::new();
    for i in 0..collection.get_nbr_devices()? {
        let device = collection.get_device_at_index(i)?;
        out.push(Endpoint {
            id: device.get_id()?,
            name: device.get_friendlyname()?,
        });
    }
    Ok(out)
}

fn float_format(sample_rate: usize, channels: usize) -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, sample_rate, channels, None)
}

/// A running capture-and-replay pipeline. Dropping it stops both streams.
pub struct SystemTap {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    settings: rtrb::Producer<ChainSettings>,
    meters: Arc<Meters>,
    stats: Arc<BridgeStats>,
    info: String,
}

impl SystemTap {
    /// Start with the built-in spherical-head HRIRs.
    pub fn start(settings: ChainSettings) -> Result<Self> {
        Self::start_with_hrirs(settings, |sr| Ok(HrirSet::spherical_head(sr)))
    }

    /// Start, with HRIRs supplied for the output device's sample rate.
    pub fn start_with_hrirs(
        settings: ChainSettings,
        hrirs: impl FnOnce(f32) -> std::result::Result<HrirSet, String>,
    ) -> Result<Self> {
        let _ = initialize_mta();
        let enumerator = DeviceEnumerator::new()?;
        let captures = endpoints(&enumerator, Direction::Capture)?;
        let renders = endpoints(&enumerator, Direction::Render)?;
        let default_id = enumerator
            .get_default_device(Direction::Render)
            .ok()
            .and_then(|d| d.get_id().ok());
        let preferred = std::env::var("AURION_OUTPUT_DEVICE").ok();
        let route = choose_route(
            &captures,
            &renders,
            default_id.as_deref(),
            preferred.as_deref(),
        )?;

        let output = enumerator.get_device(&route.output.id)?;
        let mix = output.get_iaudioclient()?.get_mixformat()?;
        let sample_rate = mix.get_samplespersec() as usize;
        let out_channels = (mix.get_nchannels() as usize).max(1);

        let hrirs = hrirs(sample_rate as f32).map_err(TapError)?;
        let mut chain = Chain::new(sample_rate as f32, &hrirs);
        chain.apply(&settings);
        let (settings_tx, settings_rx) = rtrb::RingBuffer::new(64);

        let target = sample_rate * BRIDGE_TARGET_MS / 1000;
        let (writer, reader, stats) = bridge(sample_rate / 2, target);
        let stop = Arc::new(AtomicBool::new(false));
        let meters = Arc::new(Meters::default());
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

        let mut tap = Self {
            stop: Arc::clone(&stop),
            threads: Vec::new(),
            settings: settings_tx,
            meters: Arc::clone(&meters),
            stats,
            info: describe(&route, sample_rate),
        };

        let capture = CaptureThread {
            device_id: route.capture.id.clone(),
            sample_rate,
            writer,
            stop: Arc::clone(&stop),
        };
        let ready = ready_tx.clone();
        tap.threads
            .push(spawn("aurion-capture", move || capture.run(ready))?);

        let render = RenderThread {
            device_id: route.output.id.clone(),
            sample_rate,
            channels: out_channels,
            reader,
            chain,
            settings: settings_rx,
            meters,
            stop,
        };
        tap.threads
            .push(spawn("aurion-render", move || render.run(ready_tx))?);

        // Both streams must come up; otherwise `tap` is dropped and stops the other.
        for _ in 0..2 {
            ready_rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| TapError("audio device did not start in time".into()))??;
        }
        Ok(tap)
    }

    /// Send new chain settings to the render thread (ignored if the queue is full).
    pub fn set_settings(&mut self, settings: ChainSettings) {
        let _ = self.settings.push(settings);
    }

    /// Peak `(input, output)` levels since the previous call.
    pub fn levels(&self) -> (f32, f32) {
        self.meters.take()
    }

    pub fn describe(&self) -> &str {
        &self.info
    }

    /// Bridge health counters: `(dropped frames, underruns, skipped frames)`.
    pub fn bridge_stats(&self) -> (u64, u64, u64) {
        (
            self.stats.dropped.load(Ordering::Relaxed),
            self.stats.underruns.load(Ordering::Relaxed),
            self.stats.skipped.load(Ordering::Relaxed),
        )
    }
}

impl Drop for SystemTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn describe(route: &Route, sample_rate: usize) -> String {
    let mut s = format!(
        "output \"{}\", {sample_rate} Hz, capturing \"{}\"",
        route.output.name, route.capture.name
    );
    if !route.cable_is_default {
        s.push_str(
            " — choose \"CABLE Input\" as the default playback device so apps play through Aurion",
        );
    }
    s
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map_err(|e| TapError(format!("cannot start {name}: {e}")))
}

struct CaptureThread {
    device_id: String,
    sample_rate: usize,
    writer: BridgeWriter,
    stop: Arc<AtomicBool>,
}

impl CaptureThread {
    fn run(mut self, ready: mpsc::Sender<Result<()>>) {
        let _ = initialize_mta();
        if let Err(e) = self.stream(&ready) {
            // Before start-up this reaches the caller; afterwards it is only logged.
            if ready.send(Err(TapError(format!("capture: {e}")))).is_err() {
                eprintln!("aurion capture stopped: {e}");
            }
        }
    }

    fn stream(&mut self, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
        let device = DeviceEnumerator::new()?.get_device(&self.device_id)?;
        let mut client = device.get_iaudioclient()?;
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: BUFFER_HNS,
        };
        client.initialize_client(
            &float_format(self.sample_rate, 2),
            Direction::Capture,
            mode,
            None,
        )?;
        let event = client.set_get_eventhandle()?;
        let capture = client.get_audiocaptureclient()?;
        let frames = client.get_buffer_size()? as usize;
        let mut bytes = vec![0u8; frames * 8];
        let mut samples = vec![0f32; frames * 2];
        client.start_stream()?;
        let _ = ready.send(Ok(()));

        while !self.stop.load(Ordering::Relaxed) {
            if event.wait_for_event(EVENT_TIMEOUT_MS).is_err() {
                continue;
            }
            while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                let (n, _) = capture.read_from_device(&mut bytes)?;
                let n = n as usize * 2;
                for (s, b) in samples[..n].iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *s = f32::from_le_bytes(*b);
                }
                self.writer.push(&samples[..n]);
            }
        }
        client.stop_stream()?;
        Ok(())
    }
}

struct RenderThread {
    device_id: String,
    sample_rate: usize,
    channels: usize,
    reader: BridgeReader,
    chain: Chain,
    settings: rtrb::Consumer<ChainSettings>,
    meters: Arc<Meters>,
    stop: Arc<AtomicBool>,
}

impl RenderThread {
    fn run(mut self, ready: mpsc::Sender<Result<()>>) {
        let _ = initialize_mta();
        if let Err(e) = self.stream(&ready)
            && ready.send(Err(TapError(format!("playback: {e}")))).is_err()
        {
            eprintln!("aurion playback stopped: {e}");
        }
    }

    fn stream(&mut self, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
        let device = DeviceEnumerator::new()?.get_device(&self.device_id)?;
        let mut client = device.get_iaudioclient()?;
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: BUFFER_HNS,
        };
        client.initialize_client(
            &float_format(self.sample_rate, self.channels),
            Direction::Render,
            mode,
            None,
        )?;
        let event = client.set_get_eventhandle()?;
        let render = client.get_audiorenderclient()?;
        let mut left = vec![0f32; BLOCK];
        let mut right = vec![0f32; BLOCK];
        let mut bytes = vec![0u8; BLOCK * self.channels * 4];
        client.start_stream()?;
        let _ = ready.send(Ok(()));

        while !self.stop.load(Ordering::Relaxed) {
            if event.wait_for_event(EVENT_TIMEOUT_MS).is_err() {
                continue;
            }
            while let Ok(s) = self.settings.pop() {
                self.chain.apply(&s);
            }
            let mut space = client.get_available_space_in_frames()? as usize;
            let (mut in_peak, mut out_peak) = (0f32, 0f32);
            while space > 0 {
                let n = space.min(BLOCK);
                self.reader.pull(&mut left[..n], &mut right[..n]);
                in_peak = peak(in_peak, &left[..n], &right[..n]);
                self.chain.process(&mut left[..n], &mut right[..n]);
                out_peak = peak(out_peak, &left[..n], &right[..n]);
                let frame_bytes = self.channels * 4;
                for (i, frame) in bytes[..n * frame_bytes]
                    .chunks_exact_mut(frame_bytes)
                    .enumerate()
                {
                    frame.fill(0);
                    if self.channels == 1 {
                        frame[..4].copy_from_slice(&(0.5 * (left[i] + right[i])).to_le_bytes());
                    } else {
                        frame[..4].copy_from_slice(&left[i].to_le_bytes());
                        frame[4..8].copy_from_slice(&right[i].to_le_bytes());
                    }
                }
                render.write_to_device(&bytes[..n * frame_bytes], None)?;
                space -= n;
            }
            self.meters.record(in_peak, out_peak);
        }
        client.stop_stream()?;
        Ok(())
    }
}

fn peak(p: f32, a: &[f32], b: &[f32]) -> f32 {
    a.iter().chain(b).fold(p, |m, x| m.max(x.abs()))
}

/// Calls a function whenever the default playback device changes. The Windows
/// notification object lives on its own thread for as long as the watcher.
pub struct DefaultOutputWatcher {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl DefaultOutputWatcher {
    pub fn new(callback: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let thread = spawn("aurion-devices", move || {
            let _ = initialize_mta();
            let registration = (|| -> Result<_> {
                let enumerator = DeviceEnumerator::new()?;
                let mut callbacks = DeviceEventCallbacks::new();
                callbacks.set_default_device_callback(move |direction, role, _id| {
                    if direction == Direction::Render && role == Role::Console {
                        callback();
                    }
                });
                Ok((
                    enumerator.register_notification_callback(callbacks)?,
                    enumerator,
                ))
            })();
            match registration {
                Ok(_keep_alive) => {
                    let _ = ready_tx.send(Ok(()));
                    // Hold the registration until the watcher is dropped.
                    let _ = stop_rx.recv();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })?;
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| TapError("device watcher did not start".into()))??;
        Ok(Self {
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }
}

impl Drop for DefaultOutputWatcher {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
