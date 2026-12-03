//! Core Audio process tap (macOS 14.2+).
//!
//! ```text
//! every app's audio ─► process tap (muted at the source) ─┐
//!                                                          ├─ private aggregate device ─► IOProc ─► Renderer ─► output device
//! real output device (clock + playback) ───────────────────┘
//! ```
//!
//! Aurion's own process is excluded from the tap so its output is not captured
//! again. Everything is torn down in `Drop`, in reverse order of creation.

use std::ffi::c_void;
use std::fmt;
use std::mem::{MaybeUninit, size_of};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aurion_dsp::virtualizer::HrirSet;
use aurion_dsp::{Chain, ChainSettings};
use objc2::AllocAnyThread;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap,
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector, AudioObjectRemovePropertyListener, CATapDescription,
    CATapMuteBehavior, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyStreams,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyProcessObjectList, kAudioHardwarePropertyTapList,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioStreamPropertyVirtualFormat,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSArray, NSNumber, NSString};

use crate::aggregate::{AggregateSpec, UID_PREFIX};
use crate::apps::{AppVolumeControl, LiveApp};
use crate::render::{InputBuffer, Meters, OutputBuffer, Renderer};

/// Upper bound on the streams of one aggregate device handled by the IO callback.
const MAX_BUFFERS: usize = 64;
/// The tap delivers one stereo pair after the output device's own input channels.
const TAP_CHANNELS: usize = 2;
const MAX_FRAMES: usize = 4096;

#[derive(Debug)]
pub enum TapError {
    /// A Core Audio call returned a non-zero `OSStatus`.
    CoreAudio {
        call: &'static str,
        status: i32,
    },
    NoOutputDevice,
    /// Core Audio could not identify Aurion's own process, so it cannot be excluded
    /// from the tap (it would capture its own output).
    OwnProcessNotFound,
    /// The aggregate's input has fewer channels than the stereo tap.
    MissingTapChannels {
        found: usize,
    },
    /// A stream of the aggregate is not 32-bit float linear PCM.
    UnsupportedFormat {
        scope: &'static str,
    },
    /// The HRIR provider failed for the device's sample rate.
    Hrir(String),
}

impl fmt::Display for TapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CoreAudio { call, status } => {
                let bytes = status.to_be_bytes();
                if bytes.iter().all(|b| b.is_ascii_graphic()) {
                    write!(
                        f,
                        "{call} failed: '{}' ({status})",
                        String::from_utf8_lossy(&bytes)
                    )
                } else {
                    write!(f, "{call} failed: {status}")
                }
            }
            Self::NoOutputDevice => write!(f, "no default output device"),
            Self::OwnProcessNotFound => write!(
                f,
                "could not find Aurion's own audio process to exclude it from the tap"
            ),
            Self::MissingTapChannels { found } => {
                write!(
                    f,
                    "the aggregate device has {found} input channels, fewer than the stereo tap"
                )
            }
            Self::UnsupportedFormat { scope } => {
                write!(f, "{scope} stream is not 32-bit float PCM")
            }
            Self::Hrir(e) => write!(f, "cannot load HRIRs: {e}"),
        }
    }
}

impl std::error::Error for TapError {}

pub(crate) type Result<T> = std::result::Result<T, TapError>;

fn check(call: &'static str, status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(TapError::CoreAudio { call, status })
    }
}

fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Read a fixed-size property.
pub(crate) fn get<T: Copy, Q>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    qualifier: Option<&Q>,
) -> Result<T> {
    let addr = address(selector, scope);
    let mut size = size_of::<T>() as u32;
    let mut out = MaybeUninit::<T>::uninit();
    let (qsize, qptr) = match qualifier {
        Some(q) => (size_of::<Q>() as u32, q as *const Q as *const c_void),
        None => (0, ptr::null()),
    };
    // SAFETY: `out` has room for `size` bytes; the address and qualifier outlive the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            qsize,
            qptr,
            NonNull::from(&mut size),
            NonNull::new(out.as_mut_ptr().cast()).expect("non-null"),
        )
    };
    check("AudioObjectGetPropertyData", status)?;
    // SAFETY: Core Audio filled the value.
    Ok(unsafe { out.assume_init() })
}

/// Read a variable-size property into 8-byte aligned storage.
pub(crate) fn get_bytes(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<Vec<u64>> {
    let addr = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: valid pointers for the duration of the call.
    check("AudioObjectGetPropertyDataSize", unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    })?;
    let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` holds at least `size` bytes.
    check("AudioObjectGetPropertyData", unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new(buf.as_mut_ptr().cast()).expect("non-null"),
        )
    })?;
    Ok(buf)
}

/// Size in bytes of a property's current value.
pub(crate) fn get_size(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<usize> {
    let addr = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: valid pointers for the duration of the call.
    check("AudioObjectGetPropertyDataSize", unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    })?;
    Ok(size as usize)
}

fn get_string(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Result<String> {
    let raw: *const CFString =
        get::<_, ()>(object, selector, kAudioObjectPropertyScopeGlobal, None)?;
    let raw = NonNull::new(raw as *mut CFString).ok_or(TapError::CoreAudio {
        call: "string property",
        status: -1,
    })?;
    // SAFETY: Core Audio returns a +1 retained CFString for string properties.
    let s = unsafe { CFRetained::from_raw(raw) };
    Ok(s.to_string())
}

fn default_output_device() -> Result<AudioObjectID> {
    let id: AudioObjectID = get::<_, ()>(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
        None,
    )?;
    if id == 0 {
        Err(TapError::NoOutputDevice)
    } else {
        Ok(id)
    }
}

/// Total channels in the input streams of `device`.
fn input_channels(device: AudioObjectID) -> Result<usize> {
    let buf = get_bytes(
        device,
        kAudioDevicePropertyStreamConfiguration,
        kAudioObjectPropertyScopeInput,
    )?;
    // SAFETY: the property is an AudioBufferList laid out in `buf`.
    let buffers = unsafe {
        buffer_list(NonNull::new(buf.as_ptr() as *mut AudioBufferList).expect("non-null"))
    };
    Ok(buffers.iter().map(|b| b.mNumberChannels as usize).sum())
}

/// The buffers of an `AudioBufferList`.
///
/// # Safety
/// `list` must point to a valid list whose buffers outlive the returned slice.
unsafe fn buffer_list<'a>(list: NonNull<AudioBufferList>) -> &'a [AudioBuffer] {
    let list = list.as_ptr();
    // SAFETY: caller guarantees validity; `mBuffers` is a flexible array member.
    unsafe {
        let n = (*list).mNumberBuffers as usize;
        std::slice::from_raw_parts(ptr::addr_of!((*list).mBuffers).cast::<AudioBuffer>(), n)
    }
}

/// Aggregate devices created by Aurion that are visible to this process.
pub fn aurion_aggregate_devices() -> Result<Vec<AudioObjectID>> {
    let buf = get_bytes(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    )?;
    // SAFETY: the property is an array of AudioObjectIDs (u32); `buf` is 8-byte aligned.
    let ids: &[AudioObjectID] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 2) };
    Ok(ids
        .iter()
        .copied()
        .filter(|&id| id != 0)
        .filter(|&id| {
            get_string(id, kAudioDevicePropertyDeviceUID)
                .is_ok_and(|uid| uid.starts_with(UID_PREFIX))
        })
        .collect())
}

/// Process taps that exist on the system (visible to this process).
pub fn process_taps() -> Result<Vec<AudioObjectID>> {
    let buf = get_bytes(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyTapList,
        kAudioObjectPropertyScopeGlobal,
    )?;
    let bytes = get_size(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyTapList,
        kAudioObjectPropertyScopeGlobal,
    )?;
    // SAFETY: the property is an array of AudioObjectIDs (u32) of `bytes` bytes.
    let ids: &[AudioObjectID] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), bytes / 4) };
    Ok(ids.to_vec())
}

/// Ensure every stream of `device` in `scope` carries 32-bit float samples.
fn require_float_streams(
    device: AudioObjectID,
    scope: AudioObjectPropertyScope,
    label: &'static str,
) -> Result<()> {
    let buf = get_bytes(device, kAudioDevicePropertyStreams, scope)?;
    let bytes = get_size(device, kAudioDevicePropertyStreams, scope)?;
    // SAFETY: the property is an array of stream object IDs.
    let streams: &[AudioObjectID] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), bytes / 4) };
    for &stream in streams {
        let format: AudioStreamBasicDescription = get::<_, ()>(
            stream,
            kAudioStreamPropertyVirtualFormat,
            kAudioObjectPropertyScopeGlobal,
            None,
        )?;
        let float32 = format.mFormatID == kAudioFormatLinearPCM
            && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
            && format.mBitsPerChannel == 32;
        if !float32 {
            return Err(TapError::UnsupportedFormat { scope: label });
        }
    }
    Ok(())
}

/// State shared with the IO callback.
struct CallbackState {
    renderer: Renderer,
    cycles: Arc<AtomicU64>,
}

unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the `CallbackState` registered in `SystemTap::start`; Core Audio
    // never runs two IO cycles of one IOProc at once.
    let cb = unsafe { &mut *(client as *mut CallbackState) };
    // SAFETY: Core Audio hands us valid lists for the duration of the callback.
    let (ins, outs) = unsafe { (buffer_list(input), buffer_list(output)) };

    let mut in_bufs: [InputBuffer; MAX_BUFFERS] = std::array::from_fn(|_| InputBuffer {
        data: &[],
        channels: 0,
    });
    let mut out_bufs: [OutputBuffer; MAX_BUFFERS] = std::array::from_fn(|_| OutputBuffer {
        data: &mut [],
        channels: 0,
    });
    let n_in = ins.len().min(MAX_BUFFERS);
    let n_out = outs.len().min(MAX_BUFFERS);
    for (slot, b) in in_bufs.iter_mut().zip(ins) {
        if !b.mData.is_null() {
            // SAFETY: the aggregate's streams carry native-endian f32 samples.
            slot.data = unsafe {
                std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4)
            };
            slot.channels = b.mNumberChannels as usize;
        }
    }
    for (slot, b) in out_bufs.iter_mut().zip(outs) {
        if !b.mData.is_null() {
            // SAFETY: as above, and each output buffer is a distinct region.
            slot.data = unsafe {
                std::slice::from_raw_parts_mut(b.mData as *mut f32, b.mDataByteSize as usize / 4)
            };
            slot.channels = b.mNumberChannels as usize;
        }
    }

    // A panic must not unwind into Core Audio; play silence for this cycle instead.
    let rendered = catch_unwind(AssertUnwindSafe(|| {
        cb.renderer.render(&in_bufs[..n_in], &mut out_bufs[..n_out])
    }));
    if rendered.is_err() {
        for b in &mut out_bufs[..n_out] {
            b.data.fill(0.0);
        }
    }
    cb.cycles.fetch_add(1, Ordering::Relaxed);
    0
}

/// A running system-wide capture. Dropping it restores normal audio.
pub struct SystemTap {
    tap: AudioObjectID,
    /// Taps of apps with their own volume.
    app_taps: Vec<AudioObjectID>,
    aggregate: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    running: bool,
    state: *mut CallbackState,
    cycles: Arc<AtomicU64>,
    meters: Arc<Meters>,
    settings: Option<rtrb::Producer<ChainSettings>>,
    info: String,
}

// SAFETY: the raw callback-state pointer is only dereferenced by Core Audio's IO thread
// while running, and freed in `Drop` after the IOProc has been destroyed.
unsafe impl Send for SystemTap {}

impl SystemTap {
    /// Start capturing everything that plays on the default output device, using the
    /// built-in spherical-head HRIRs for the virtualizer.
    pub fn start(settings: ChainSettings) -> Result<Self> {
        Self::start_with_hrirs(settings, |sr| Ok(HrirSet::spherical_head(sr)))
    }

    /// Like [`start`](Self::start), with HRIRs supplied by `hrirs` for the sample rate
    /// the output device runs at (only known once the aggregate device exists).
    pub fn start_with_hrirs(
        settings: ChainSettings,
        hrirs: impl FnOnce(f32) -> std::result::Result<HrirSet, String>,
    ) -> Result<Self> {
        Self::start_with_apps(settings, hrirs, None)
    }

    /// Like [`start_with_hrirs`](Self::start_with_hrirs), giving each app that
    /// `apps` turns down its own tap and volume.
    pub fn start_with_apps(
        settings: ChainSettings,
        hrirs: impl FnOnce(f32) -> std::result::Result<HrirSet, String>,
        apps: Option<&AppVolumeControl>,
    ) -> Result<Self> {
        let mut tap = Self {
            tap: 0,
            app_taps: Vec::new(),
            aggregate: 0,
            proc_id: None,
            running: false,
            state: ptr::null_mut(),
            cycles: Arc::new(AtomicU64::new(0)),
            meters: Arc::new(Meters::default()),
            settings: None,
            info: String::new(),
        };
        // On error, `tap` is dropped here and undoes whatever was already created.
        tap.build(settings, hrirs, apps)?;
        Ok(tap)
    }

    fn build(
        &mut self,
        settings: ChainSettings,
        hrirs: impl FnOnce(f32) -> std::result::Result<HrirSet, String>,
        apps: Option<&AppVolumeControl>,
    ) -> Result<()> {
        let planned = apps.map(AppVolumeControl::plan).unwrap_or_default();
        let output = default_output_device()?;
        let output_uid = get_string(output, kAudioDevicePropertyDeviceUID)?;
        let pid = std::process::id() as i32;
        let own_process: AudioObjectID = get(
            kAudioObjectSystemObject as AudioObjectID,
            kAudioHardwarePropertyTranslatePIDToProcessObject,
            kAudioObjectPropertyScopeGlobal,
            Some(&pid),
        )?;

        if own_process == 0 {
            return Err(TapError::OwnProcessNotFound);
        }

        // 1. One tap per turned-down app, holding all of its processes. An app whose
        //    processes went away meanwhile is skipped (it plays at full volume until
        //    the process watcher triggers the next rebuild).
        let mut app_tap_uids = Vec::new();
        let mut live = Vec::new();
        let mut skipped = Vec::new();
        for (app, volume) in planned {
            let objects: Vec<_> = app.objects.iter().copied().map(NSNumber::new_u32).collect();
            let objects = NSArray::from_retained_slice(&objects);
            let mut id: AudioObjectID = 0;
            // SAFETY: plain Objective-C object construction and property setters.
            let created = unsafe {
                let desc = CATapDescription::initStereoMixdownOfProcesses(
                    CATapDescription::alloc(),
                    &objects,
                );
                desc.setName(&NSString::from_str(&format!("Aurion: {}", app.name)));
                desc.setPrivate(true);
                desc.setMuteBehavior(CATapMuteBehavior::MutedWhenTapped);
                check(
                    "AudioHardwareCreateProcessTap",
                    AudioHardwareCreateProcessTap(Some(&desc), &mut id),
                )
                .map(|()| desc.UUID().UUIDString().to_string())
            };
            match created {
                Ok(uid) => {
                    self.app_taps.push(id);
                    app_tap_uids.push(uid);
                    live.push(LiveApp {
                        id: app.id,
                        name: app.name,
                        objects: app.objects,
                        gain: AppVolumeControl::new_gain(volume),
                    });
                }
                Err(e) => skipped.push(format!("{} ({e})", app.name)),
            }
        }

        // 1b. The system-wide tap: all processes except ours and those tapped above,
        //     muted at the source while tapped.
        let excluded: Vec<_> = std::iter::once(own_process)
            .chain(live.iter().flat_map(|app| app.objects.iter().copied()))
            .map(NSNumber::new_u32)
            .collect();
        let excluded = NSArray::from_retained_slice(&excluded);
        // SAFETY: plain Objective-C object construction and property setters.
        let tap_uid = unsafe {
            let desc = CATapDescription::initStereoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &excluded,
            );
            desc.setName(&NSString::from_str("Aurion"));
            desc.setPrivate(true);
            desc.setMuteBehavior(CATapMuteBehavior::MutedWhenTapped);
            check(
                "AudioHardwareCreateProcessTap",
                AudioHardwareCreateProcessTap(Some(&desc), &mut self.tap),
            )?;
            desc.UUID().UUIDString().to_string()
        };
        let mut tap_uids = vec![tap_uid.clone()];
        tap_uids.extend(app_tap_uids);

        // 2. The aggregate device joining the taps and the real output.
        let spec = AggregateSpec::new(&output_uid, &tap_uids);
        let dict = spec.to_cf_dictionary();
        // SAFETY: the dictionary follows the aggregate-device description schema.
        check("AudioHardwareCreateAggregateDevice", unsafe {
            AudioHardwareCreateAggregateDevice(dict.as_opaque(), NonNull::from(&mut self.aggregate))
        })?;

        // 3. The renderer, fed through a lock-free settings queue. Layout, rate and
        //    sample format are read from the aggregate itself, which is what the IO
        //    callback actually sees.
        require_float_streams(self.aggregate, kAudioObjectPropertyScopeInput, "input")?;
        require_float_streams(self.aggregate, kAudioObjectPropertyScopeOutput, "output")?;
        let aggregate_inputs = input_channels(self.aggregate)?;
        let tap_channels = TAP_CHANNELS * tap_uids.len();
        if aggregate_inputs < tap_channels {
            return Err(TapError::MissingTapChannels {
                found: aggregate_inputs,
            });
        }
        // shortcut: assumes the taps' channels follow the device's own inputs in
        // tap-list order (what Core Audio does today); map streams to taps if that
        // ever changes.
        let input_offset = aggregate_inputs - tap_channels;
        let sample_rate: f64 = get::<_, ()>(
            self.aggregate,
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
            None,
        )?;
        let sr = sample_rate as f32;
        let hrirs = hrirs(sr).map_err(TapError::Hrir)?;
        let (mut renderer, mut tx) = Renderer::new(Chain::new(sr, &hrirs), MAX_FRAMES);
        renderer.set_input_offset(input_offset);
        renderer.set_sources(
            sr,
            live.iter()
                .enumerate()
                .map(|(i, app)| (input_offset + TAP_CHANNELS * (i + 1), Arc::clone(&app.gain)))
                .collect(),
        );
        let app_names: Vec<String> = live.iter().map(|a| a.name.clone()).collect();
        if let Some(apps) = apps {
            apps.attach(live);
        }
        self.meters = renderer.meters();
        let _ = tx.push(settings);
        self.settings = Some(tx);
        self.state = Box::into_raw(Box::new(CallbackState {
            renderer,
            cycles: Arc::clone(&self.cycles),
        }));

        // 4. The IO callback.
        // SAFETY: `state` stays alive until after the IOProc is destroyed in Drop.
        check("AudioDeviceCreateIOProcID", unsafe {
            AudioDeviceCreateIOProcID(
                self.aggregate,
                Some(io_proc),
                self.state.cast(),
                NonNull::from(&mut self.proc_id),
            )
        })?;
        // SAFETY: valid device and IOProc.
        check("AudioDeviceStart", unsafe {
            AudioDeviceStart(self.aggregate, self.proc_id)
        })?;
        self.running = true;

        let output_name = get_string(
            output,
            objc2_core_audio::kAudioDevicePropertyDeviceNameCFString,
        )
        .unwrap_or_else(|_| output_uid.clone());
        let mut per_app = String::new();
        if !app_names.is_empty() {
            per_app += &format!(", own volume: {}", app_names.join(", "));
        }
        if !skipped.is_empty() {
            per_app += &format!(", not tapped: {}", skipped.join(", "));
        }
        self.info = format!(
            "output \"{output_name}\" ({output_uid}), {sample_rate} Hz, {aggregate_inputs} input ch (tap at {input_offset}), tap {tap_uid}, aggregate {}{per_app}",
            spec.uid
        );
        Ok(())
    }

    /// Send new chain settings to the audio thread (ignored if the queue is full).
    pub fn set_settings(&mut self, settings: ChainSettings) {
        if let Some(tx) = &mut self.settings {
            let _ = tx.push(settings);
        }
    }

    /// Number of IO cycles processed so far.
    pub fn cycles(&self) -> u64 {
        self.cycles.load(Ordering::Relaxed)
    }

    /// Peak `(input, output)` levels since the previous call (linear, 0..1+).
    /// An input that stays at 0 while something plays means the tap delivers
    /// silence, usually because System Audio Recording permission was not granted.
    pub fn levels(&self) -> (f32, f32) {
        self.meters.take()
    }

    /// Human-readable summary of the devices involved.
    pub fn describe(&self) -> &str {
        &self.info
    }
}

impl Drop for SystemTap {
    fn drop(&mut self) {
        // SAFETY: each call only undoes something this struct created.
        unsafe {
            if self.running {
                AudioDeviceStop(self.aggregate, self.proc_id);
            }
            if self.proc_id.is_some() {
                AudioDeviceDestroyIOProcID(self.aggregate, self.proc_id);
            }
            if self.aggregate != 0 {
                AudioHardwareDestroyAggregateDevice(self.aggregate);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
            for &tap in &self.app_taps {
                AudioHardwareDestroyProcessTap(tap);
            }
            if !self.state.is_null() {
                drop(Box::from_raw(self.state));
            }
        }
    }
}

/// Callback type stored behind the listener's client-data pointer.
type DeviceCallback = Box<dyn Fn() + Send + Sync>;

unsafe extern "C-unwind" fn default_output_listener(
    _object: AudioObjectID,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the boxed callback owned by a live `DefaultOutputWatcher`;
    // it is unregistered before being freed.
    let callback = unsafe { &*(client as *const DeviceCallback) };
    // Never unwind into Core Audio.
    let _ = catch_unwind(AssertUnwindSafe(callback));
    0
}

/// Calls a function whenever the system's default output device changes
/// (headphones plugged in or out, Bluetooth device connected, user choice).
/// The callback runs on a Core Audio thread and should only post a message.
pub struct DefaultOutputWatcher {
    callback: *mut DeviceCallback,
    selector: AudioObjectPropertySelector,
}

// SAFETY: the pointer is only shared with Core Audio and freed in Drop after the
// listener is removed; the callback itself is Send + Sync.
unsafe impl Send for DefaultOutputWatcher {}

impl DefaultOutputWatcher {
    pub fn new(callback: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        Self::watch(kAudioHardwarePropertyDefaultOutputDevice, callback)
    }

    /// Calls a function whenever the list of processes using audio changes (an
    /// app opens or closes audio). Same threading rules as [`new`](Self::new).
    pub fn audio_processes(callback: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        Self::watch(kAudioHardwarePropertyProcessObjectList, callback)
    }

    fn watch(
        selector: AudioObjectPropertySelector,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let boxed: DeviceCallback = Box::new(callback);
        let callback = Box::into_raw(Box::new(boxed));
        let addr = address(selector, kAudioObjectPropertyScopeGlobal);
        // SAFETY: the callback pointer stays valid until Drop removes the listener.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&addr),
                Some(default_output_listener),
                callback.cast(),
            )
        };
        if let Err(e) = check("AudioObjectAddPropertyListener", status) {
            // SAFETY: registration failed, so Core Audio holds no reference.
            drop(unsafe { Box::from_raw(callback) });
            return Err(e);
        }
        Ok(Self { callback, selector })
    }
}

impl Drop for DefaultOutputWatcher {
    fn drop(&mut self) {
        let addr = address(self.selector, kAudioObjectPropertyScopeGlobal);
        // SAFETY: same object/address/function/client as registered. Core Audio waits
        // for in-flight listener calls before removal returns.
        unsafe {
            AudioObjectRemovePropertyListener(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&addr),
                Some(default_output_listener),
                self.callback.cast(),
            );
            drop(Box::from_raw(self.callback));
        }
    }
}
