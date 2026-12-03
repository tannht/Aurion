//! `aurion-tap`: run everything your Mac plays through the Aurion chain.
//!
//! ```text
//! aurion-tap                  # start with all effects off, toggle with keys
//! aurion-tap --fx 3d,bass     # start with some effects on
//! ```
//!
//! Needs macOS 14.2+. The first run asks for the "System Audio Recording"
//! permission (for the terminal app that launches it). Original audio is muted
//! while the tap runs and comes back as soon as it exits.

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    use std::cell::RefCell;
    use std::time::Instant;

    use anyhow::{Context, bail};
    use aurion_play::{Fx, KEYS_HELP, control_loop};
    use aurion_tap::macos::SystemTap;

    let mut args = std::env::args().skip(1);
    let mut fx = Fx::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fx" => fx = Fx::parse_list(&args.next().context("--fx needs a list")?)?,
            "-h" | "--help" => {
                println!("usage: aurion-tap [--fx eq,bass,3d,wide,ambience,night,boost]");
                return Ok(());
            }
            other => bail!("unexpected argument '{other}'"),
        }
    }

    // The tap builds its chain at the device rate. This rate only feeds the automatic
    // pre-amp estimate, which samples 20 Hz–20 kHz and barely depends on it.
    let preamp_rate = 48_000.0;
    let tap = SystemTap::start(fx.settings(preamp_rate))
        .context("could not start the system audio tap")?;
    println!("Aurion is processing all system audio: {}", tap.describe());
    println!("{KEYS_HELP}");

    // Both the status line and the key handler need the tap.
    let tap = RefCell::new(tap);
    let mut last_time = Instant::now();
    let mut last_cycles = tap.borrow().cycles();
    let result = control_loop(
        &mut fx,
        |fx| {
            let (now, cycles) = (Instant::now(), tap.borrow().cycles());
            let per_second = (cycles - last_cycles) as f64
                / now.duration_since(last_time).as_secs_f64().max(1e-3);
            (last_time, last_cycles) = (now, cycles);
            format!("{}  | {per_second:.0} cycles/s", fx.status())
        },
        |fx| tap.borrow_mut().set_settings(fx.settings(preamp_rate)),
        |_| {},
    );
    drop(tap);
    println!("Tap stopped; normal audio restored.");
    result
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("aurion-tap currently supports macOS only");
    std::process::exit(1);
}
