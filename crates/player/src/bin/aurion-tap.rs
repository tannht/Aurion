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
    use anyhow::{Context, bail};
    use aurion_play::{Extra, Fx, KEYS_HELP, control_loop};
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

    // The chain is rebuilt inside the tap at the device rate; 48 kHz is only used to
    // size the automatic pre-amp, which does not depend on the rate in practice.
    let rate = 48_000.0;
    let tap =
        SystemTap::start(fx.settings(rate)).context("could not start the system audio tap")?;
    println!("Aurion is processing all system audio: {}", tap.describe());
    println!("{KEYS_HELP}");

    // Both the status line and the key handler need the tap.
    let tap = std::cell::RefCell::new(tap);
    let mut last = (std::time::Instant::now(), tap.borrow().callbacks());
    let result = control_loop(
        &mut fx,
        |fx| {
            let now = (std::time::Instant::now(), tap.borrow().callbacks());
            let rate =
                (now.1 - last.1) as f64 / now.0.duration_since(last.0).as_secs_f64().max(1e-3);
            last = now;
            format!("{}  | {rate:.0} cycles/s", fx.status())
        },
        |fx| tap.borrow_mut().set_settings(fx.settings(rate)),
        |_| Extra::Ignored,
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
