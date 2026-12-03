//! Seam C: the real Core Audio objects. Needs macOS 14.2+ and the
//! "System Audio Recording" permission, so it only runs on demand:
//! `cargo test -p aurion-tap --test system_tap -- --ignored --nocapture`
#![cfg(target_os = "macos")]

use std::time::Duration;

use aurion_dsp::ChainSettings;
use aurion_tap::macos::{SystemTap, aurion_aggregate_devices};

#[test]
#[ignore = "touches the real audio system; run manually"]
fn tap_comes_up_runs_and_leaves_nothing_behind() {
    assert!(
        aurion_aggregate_devices().unwrap().is_empty(),
        "stale aggregate before the test"
    );

    let tap = SystemTap::start(ChainSettings::default()).expect("tap should start");
    println!("{}", tap.describe());
    assert_eq!(
        aurion_aggregate_devices().unwrap().len(),
        1,
        "exactly one aggregate while running"
    );

    std::thread::sleep(Duration::from_millis(500));
    assert!(tap.callbacks() > 0, "the IO callback never ran");

    drop(tap);
    // Core Audio destroys aggregate devices asynchronously; allow it a moment.
    let gone = (0..40).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        aurion_aggregate_devices().unwrap().is_empty()
    });
    assert!(gone, "aggregate still present 2 s after drop");
}
