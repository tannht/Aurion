//! Seam B: the description handed to `AudioHardwareCreateAggregateDevice`.
#![cfg(target_os = "macos")]

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};

use aurion_tap::aggregate::AggregateSpec;

// Core Audio key strings, taken from <CoreAudio/AudioHardware.h>.
const MAIN_SUB_DEVICE: &str = "master";
const SUB_DEVICE_LIST: &str = "subdevices";
const TAP_LIST: &str = "taps";
const IS_PRIVATE: &str = "private";
const TAP_AUTO_START: &str = "tapautostart";
const UID: &str = "uid";
const NAME: &str = "name";
const DRIFT: &str = "drift";

fn get(d: &CFDictionary<CFString, CFType>, key: &str) -> CFRetained<CFType> {
    d.get(&CFString::from_str(key))
        .unwrap_or_else(|| panic!("missing key {key}"))
}

fn string(d: &CFDictionary<CFString, CFType>, key: &str) -> String {
    get(d, key)
        .downcast::<CFString>()
        .expect("a string")
        .to_string()
}

fn int(d: &CFDictionary<CFString, CFType>, key: &str) -> i32 {
    get(d, key)
        .downcast::<CFNumber>()
        .expect("a number")
        .as_i32()
        .unwrap()
}

fn dicts(
    d: &CFDictionary<CFString, CFType>,
    key: &str,
) -> Vec<CFRetained<CFDictionary<CFString, CFType>>> {
    let array = get(d, key).downcast::<CFArray>().expect("an array");
    // SAFETY: every CF array element is a CFType.
    let array: CFRetained<CFArray<CFType>> = unsafe { CFRetained::cast_unchecked(array) };
    (0..array.len())
        .map(|i| {
            let item = array.get(i).unwrap();
            let dict = item.downcast::<CFDictionary>().expect("a dictionary");
            // SAFETY: Core Audio sub-device descriptions are string-keyed dictionaries.
            unsafe { CFRetained::cast_unchecked(dict) }
        })
        .collect()
}

#[test]
fn tap_is_routed_into_the_real_output_device() {
    let spec = AggregateSpec::new(
        "BuiltInSpeakerDevice",
        &["6F2C-TAP".into(), "APP-TAP".into()],
    );
    let d = spec.to_cf_dictionary();

    assert_eq!(string(&d, MAIN_SUB_DEVICE), "BuiltInSpeakerDevice");
    let subs = dicts(&d, SUB_DEVICE_LIST);
    assert_eq!(subs.len(), 1);
    assert_eq!(string(&subs[0], UID), "BuiltInSpeakerDevice");

    let taps = dicts(&d, TAP_LIST);
    assert_eq!(taps.len(), 2, "system-wide tap, then one per app, in order");
    assert_eq!(string(&taps[0], UID), "6F2C-TAP");
    assert_eq!(string(&taps[1], UID), "APP-TAP");
    assert_eq!(
        int(&taps[0], DRIFT),
        1,
        "the tap must be drift-compensated against the output clock"
    );

    assert_eq!(int(&d, IS_PRIVATE), 1, "must not show up in Sound settings");
    assert_eq!(int(&d, TAP_AUTO_START), 1);
    assert!(string(&d, NAME).contains("Aurion"));
}

#[test]
fn every_aggregate_gets_its_own_uid() {
    let a = AggregateSpec::new("Out", &["Tap".into()]).to_cf_dictionary();
    let b = AggregateSpec::new("Out", &["Tap".into()]).to_cf_dictionary();
    assert_ne!(string(&a, UID), string(&b, UID));
    assert!(!string(&a, UID).is_empty());
}
