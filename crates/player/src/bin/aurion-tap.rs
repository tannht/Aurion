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
    use aurion_play::{Fx, KEYS_HELP, control_loop, hrir_label, load_hrirs};
    use aurion_tap::macos::SystemTap;

    let mut args = std::env::args().skip(1);
    let mut fx = Fx::default();
    let mut probe_seconds: Option<u64> = None;
    let mut hrir: Option<std::path::PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fx" => fx = Fx::parse_list(&args.next().context("--fx needs a list")?)?,
            "--hrir" => hrir = Some(args.next().context("--hrir needs a .sofa file")?.into()),
            "--probe" => {
                probe_seconds = Some(
                    args.next()
                        .context("--probe needs a number of seconds")?
                        .parse()
                        .context("--probe needs a number of seconds")?,
                )
            }
            "-h" | "--help" => {
                println!(
                    "usage: aurion-tap [--fx eq,bass,3d,wide,ambience,night,boost] [--hrir file.sofa] [--probe SECONDS]\n\
                     --probe  run without keyboard controls and print levels once per second"
                );
                return Ok(());
            }
            other => bail!("unexpected argument '{other}'"),
        }
    }

    // The tap builds its chain at the device rate. This rate only feeds the automatic
    // pre-amp estimate, which samples 20 Hz–20 kHz and barely depends on it.
    let preamp_rate = 48_000.0;
    // Fail fast on a bad file before touching the system audio.
    if let Some(path) = &hrir {
        load_hrirs(Some(path), preamp_rate)?;
    }
    let tap = SystemTap::start_with_hrirs(fx.settings(preamp_rate), |sr| {
        load_hrirs(hrir.as_deref(), sr).map_err(|e| format!("{e:#}"))
    })
    .context("could not start the system audio tap")?;
    println!(
        "Aurion is processing all system audio: {}, {}",
        tap.describe(),
        hrir_label(hrir.as_deref())
    );

    if let Some(seconds) = probe_seconds {
        let mut silent_input = true;
        let mut last_cycles = tap.cycles();
        for _ in 0..seconds {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let (input, output) = tap.levels();
            let cycles = tap.cycles();
            println!(
                "{} cycles/s  in {}  out {}",
                cycles - last_cycles,
                level(input),
                level(output)
            );
            last_cycles = cycles;
            silent_input &= input == 0.0;
        }
        drop(tap);
        if silent_input {
            println!("{SILENT_INPUT_HINT}");
        }
        return Ok(());
    }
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
            let (input, output) = tap.borrow().levels();
            format!(
                "{}  | {per_second:.0} cycles/s  in {}  out {}",
                fx.status(),
                level(input),
                level(output)
            )
        },
        |fx| tap.borrow_mut().set_settings(fx.settings(preamp_rate)),
        |_| {},
    );
    drop(tap);
    println!("Tap stopped; normal audio restored.");
    result
}

/// Peak level as dBFS text.
#[cfg(target_os = "macos")]
fn level(peak: f32) -> String {
    if peak <= 0.0 {
        "  silent".into()
    } else {
        format!("{:5.1} dB", 20.0 * peak.log10())
    }
}

#[cfg(target_os = "macos")]
const SILENT_INPUT_HINT: &str = "\
The tap delivered only silence. If audio was playing, macOS most likely did not grant
\"System Audio Recording\" to the app that launched aurion-tap. Open System Settings →
Privacy & Security → Screen & System Audio Recording, enable your terminal app under
\"System Audio Recording Only\", then quit and reopen that terminal.";

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("aurion-tap currently supports macOS only");
    std::process::exit(1);
}
