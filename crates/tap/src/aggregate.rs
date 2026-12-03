//! Description of the private aggregate device that joins the process tap
//! (input) with the real output device (output and clock).

use std::ffi::CStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceMainSubDeviceKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceSubDeviceListKey,
    kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioSubDeviceUIDKey, kAudioSubTapDriftCompensationKey,
    kAudioSubTapUIDKey,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};

pub const AGGREGATE_NAME: &str = "Aurion Tap";
/// Prefix of every aggregate device UID Aurion creates.
pub const UID_PREFIX: &str = "dev.aurion.tap.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateSpec {
    pub name: String,
    /// Unique per aggregate, so a crashed session can never collide with a new one.
    pub uid: String,
    /// UID of the device that plays the processed audio and drives the clock.
    pub output_uid: String,
    /// UIDs of the process taps feeding the input side, in input-channel order.
    pub tap_uids: Vec<String>,
}

impl AggregateSpec {
    pub fn new(output_uid: &str, tap_uids: &[String]) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self {
            name: AGGREGATE_NAME.to_string(),
            uid: format!("{UID_PREFIX}{}.{nanos}.{n}", std::process::id()),
            output_uid: output_uid.to_string(),
            tap_uids: tap_uids.to_vec(),
        }
    }

    /// The dictionary for `AudioHardwareCreateAggregateDevice`.
    pub fn to_cf_dictionary(&self) -> CFRetained<CFDictionary<CFString, CFType>> {
        let sub_device = dict(&[(
            kAudioSubDeviceUIDKey,
            &*CFString::from_str(&self.output_uid),
        )]);
        let taps: Vec<_> = self
            .tap_uids
            .iter()
            .map(|uid| {
                dict(&[
                    (kAudioSubTapUIDKey, &*CFString::from_str(uid)),
                    (kAudioSubTapDriftCompensationKey, &*CFNumber::new_i32(1)),
                ])
            })
            .collect();
        let tap_refs: Vec<&CFDictionary<CFString, CFType>> = taps.iter().map(|t| &**t).collect();
        let sub_devices = CFArray::from_objects(&[&*sub_device]);
        let taps = CFArray::from_objects(&tap_refs);
        dict(&[
            (
                kAudioAggregateDeviceNameKey,
                &*CFString::from_str(&self.name),
            ),
            (kAudioAggregateDeviceUIDKey, &*CFString::from_str(&self.uid)),
            (
                kAudioAggregateDeviceMainSubDeviceKey,
                &*CFString::from_str(&self.output_uid),
            ),
            (kAudioAggregateDeviceIsPrivateKey, &*CFNumber::new_i32(1)),
            (kAudioAggregateDeviceTapAutoStartKey, &*CFNumber::new_i32(1)),
            (kAudioAggregateDeviceSubDeviceListKey, &*sub_devices),
            (kAudioAggregateDeviceTapListKey, &*taps),
        ])
    }
}

fn dict(entries: &[(&CStr, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<CFRetained<CFString>> = entries
        .iter()
        .map(|(k, _)| CFString::from_str(k.to_str().expect("Core Audio keys are ASCII")))
        .collect();
    let key_refs: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&CFType> = entries.iter().map(|(_, v)| *v).collect();
    CFDictionary::from_slices(&key_refs, &values)
}
