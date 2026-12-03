//! Manual check of per-app volume (macOS): plays a sound with `afplay`, then
//! captures with that app at full volume and at 0%, printing the tapped levels.
//!
//! Run: `cargo run -p aurion-tap --example app_volume`

#[cfg(target_os = "macos")]
fn main() {
    use std::collections::BTreeMap;
    use std::process::Command;
    const TONE: &str = "/System/Library/Sounds/Submarine.aiff";
    let tone = std::env::var("TONE").unwrap_or_else(|_| TONE.to_string());
    use std::time::{Duration, Instant};

    use aurion_dsp::ChainSettings;
    use aurion_tap::apps::{AppVolumeControl, audio_apps};
    use aurion_tap::macos::SystemTap;

    let mut player = Command::new("afplay")
        .args(["-v", "0.5", &tone])
        .spawn()
        .expect("afplay");
    let restart_player = |p: &mut std::process::Child| {
        if p.try_wait().ok().flatten().is_some() {
            *p = Command::new("afplay")
                .args(["-v", "0.5", &tone])
                .spawn()
                .expect("afplay");
        }
    };
    std::thread::sleep(Duration::from_millis(300));
    let apps = audio_apps().expect("list apps");
    for a in &apps {
        println!(
            "app {:?} ({}) playing={} objects={:?}",
            a.name, a.id, a.playing, a.objects
        );
    }
    let target = std::env::args()
        .nth(1)
        .or_else(|| apps.iter().find(|a| a.playing).map(|a| a.id.clone()))
        .expect("no app is playing");
    println!("target: {target}");

    let measure = |control: &AppVolumeControl, player: &mut std::process::Child| {
        let tap = SystemTap::start_with_apps(
            ChainSettings::default(),
            |sr| Ok(aurion_dsp::virtualizer::HrirSet::spherical_head(sr)),
            Some(control),
        )
        .expect("tap");
        println!("  {}", tap.describe());
        let start = Instant::now();
        let mut peak = 0.0f32;
        while start.elapsed() < Duration::from_secs(2) {
            restart_player(player);
            std::thread::sleep(Duration::from_millis(100));
            peak = peak.max(tap.levels().0);
        }
        peak
    };

    // Other playing apps are silenced so only the target is measured.
    let others: BTreeMap<String, f32> = apps
        .iter()
        .filter(|a| a.playing && a.id != target)
        .map(|a| (a.id.clone(), 0.0))
        .collect();
    let with_target = |v: f32| {
        let mut m = others.clone();
        m.insert(target.clone(), v);
        m
    };
    let control = AppVolumeControl::default();
    let baseline = measure(&control, &mut player);
    println!("baseline (no per-app taps): {baseline:.4}");
    control.set(with_target(1.0 - f32::EPSILON));
    let full = measure(&control, &mut player);
    control.set(with_target(0.5));
    let half = measure(&control, &mut player);
    control.set(with_target(0.0));
    let muted = measure(&control, &mut player);
    let _ = player.kill();
    println!("input peak: 100% {full:.4}  50% {half:.4}  0% {muted:.4}");
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("per-app volume is macOS-only");
}
