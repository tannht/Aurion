//! Seam C: the real Core Audio objects. Needs macOS 14.2+ and the
//! "System Audio Recording" permission, so it only runs on demand:
//! `cargo test -p aurion-tap --test system_tap -- --ignored --nocapture`
#![cfg(target_os = "macos")]

use std::time::Duration;

use aurion_dsp::ChainSettings;
use aurion_tap::macos::{SystemTap, aurion_aggregate_devices, process_taps};

/// Core Audio tears these objects down asynchronously; poll for up to 2 s.
fn eventually(mut condition: impl FnMut() -> bool) -> bool {
    (0..40).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        condition()
    })
}

#[test]
#[ignore = "touches the real audio system; run manually"]
fn tap_comes_up_runs_and_leaves_nothing_behind() {
    assert!(
        aurion_aggregate_devices().unwrap().is_empty(),
        "stale aggregate before the test"
    );
    let taps_before = process_taps().unwrap().len();

    let tap = SystemTap::start(ChainSettings::default()).expect("tap should start");
    println!("{}", tap.describe());
    assert_eq!(
        aurion_aggregate_devices().unwrap().len(),
        1,
        "exactly one aggregate while running"
    );
    assert_eq!(
        process_taps().unwrap().len(),
        taps_before + 1,
        "exactly one new process tap while running"
    );

    std::thread::sleep(Duration::from_millis(500));
    assert!(tap.cycles() > 0, "the IO callback never ran");

    drop(tap);
    assert!(
        eventually(|| aurion_aggregate_devices().unwrap().is_empty()),
        "aggregate still present 2 s after drop"
    );
    assert!(
        eventually(|| process_taps().unwrap().len() == taps_before),
        "process tap still present 2 s after drop"
    );
}
