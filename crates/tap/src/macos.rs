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
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    CATapDescription, CATapMuteBehavior, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreamConfiguration,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSArray, NSNumber, NSString};

use crate::aggregate::AggregateSpec;
use crate::render::{InputBuffer, OutputBuffer, Renderer};

/// Prefix of every aggregate device UID Aurion creates.
pub const AGGREGATE_UID_PREFIX: &str = "dev.aurion.tap.";
const MAX_BUFFERS: usize = 16;
const MAX_FRAMES: usize = 4096;

#[derive(Debug)]
pub enum TapError {
    /// A Core Audio call returned a non-zero `OSStatus`.
    CoreAudio {
        call: &'static str,
        status: i32,
    },
    NoOutputDevice,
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
        }
    }
}

impl std::error::Error for TapError {}

type Result<T> = std::result::Result<T, TapError>;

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
fn get<T: Copy, Q>(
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
fn get_bytes(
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
                .is_ok_and(|uid| uid.starts_with(AGGREGATE_UID_PREFIX))
        })
        .collect())
}

/// State shared with the IO callback.
struct Callback {
    renderer: Renderer,
    callbacks: Arc<AtomicU64>,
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
    // SAFETY: `client` is the `Callback` registered in `SystemTap::start`; Core Audio
    // never runs two IO cycles of one IOProc at once.
    let cb = unsafe { &mut *(client as *mut Callback) };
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
    cb.callbacks.fetch_add(1, Ordering::Relaxed);
    0
}

/// A running system-wide capture. Dropping it restores normal audio.
pub struct SystemTap {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    running: bool,
    callback: *mut Callback,
    callbacks: Arc<AtomicU64>,
    settings: Option<rtrb::Producer<ChainSettings>>,
    info: String,
}

// SAFETY: the raw callback pointer is only dereferenced by Core Audio's IO thread
// while running, and freed in `Drop` after the IOProc has been destroyed.
unsafe impl Send for SystemTap {}

impl SystemTap {
    /// Start capturing everything that plays on the default output device.
    pub fn start(settings: ChainSettings) -> Result<Self> {
        let mut tap = Self {
            tap: 0,
            aggregate: 0,
            proc_id: None,
            running: false,
            callback: ptr::null_mut(),
            callbacks: Arc::new(AtomicU64::new(0)),
            settings: None,
            info: String::new(),
        };
        // On error, `tap` is dropped here and undoes whatever was already created.
        tap.build(settings)?;
        Ok(tap)
    }

    fn build(&mut self, settings: ChainSettings) -> Result<()> {
        let output = default_output_device()?;
        let output_uid = get_string(output, kAudioDevicePropertyDeviceUID)?;
        let sample_rate: f64 = get::<_, ()>(
            output,
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
            None,
        )?;
        let pid = std::process::id() as i32;
        let own_process: AudioObjectID = get(
            kAudioObjectSystemObject as AudioObjectID,
            kAudioHardwarePropertyTranslatePIDToProcessObject,
            kAudioObjectPropertyScopeGlobal,
            Some(&pid),
        )?;

        // 1. The tap: all processes except ours, muted at the source while tapped.
        let excluded = if own_process == 0 {
            vec![]
        } else {
            vec![NSNumber::new_u32(own_process)]
        };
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

        // 2. The aggregate device joining the tap and the real output.
        let spec = AggregateSpec::new(&output_uid, &tap_uid);
        let dict = spec.to_cf_dictionary();
        // SAFETY: the dictionary follows the aggregate-device description schema.
        check("AudioHardwareCreateAggregateDevice", unsafe {
            AudioHardwareCreateAggregateDevice(dict.as_opaque(), NonNull::from(&mut self.aggregate))
        })?;

        // 3. The renderer, fed through a lock-free settings queue.
        let input_offset = input_channels(output).unwrap_or(0);
        let sr = sample_rate as f32;
        let (mut renderer, mut tx) =
            Renderer::new(Chain::new(sr, &HrirSet::spherical_head(sr)), MAX_FRAMES);
        renderer.set_input_offset(input_offset);
        let _ = tx.push(settings);
        self.settings = Some(tx);
        self.callback = Box::into_raw(Box::new(Callback {
            renderer,
            callbacks: Arc::clone(&self.callbacks),
        }));

        // 4. The IO callback.
        // SAFETY: `callback` stays alive until after the IOProc is destroyed in Drop.
        check("AudioDeviceCreateIOProcID", unsafe {
            AudioDeviceCreateIOProcID(
                self.aggregate,
                Some(io_proc),
                self.callback.cast(),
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
        self.info = format!(
            "output \"{output_name}\" ({output_uid}), {sample_rate} Hz, input offset {input_offset}, tap {tap_uid}, aggregate {}",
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
    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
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
            if !self.callback.is_null() {
                drop(Box::from_raw(self.callback));
            }
        }
    }
}
