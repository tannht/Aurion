//! `aurion-tap`: run everything your Mac plays through the Aurion chain.
//!
//! ```text
//! aurion-tap                          # resume the last settings
//! aurion-tap --preset movie           # start from a preset
//! aurion-tap --fx 3d,bass --hrir kemar.sofa
//! aurion-tap --probe 5                # print levels for 5 s, no key controls
//! ```
//!
//! macOS: needs 14.2+ and the "System Audio Recording" permission for the app that
//! launches it; original audio is muted while the tap runs and comes back when it
//! exits. Windows: needs VB-CABLE, with "CABLE Input" as the default playback
//! device; Aurion plays the processed audio on your real device. Settings are remembered between runs; switching the output device (for
//! example plugging in headphones) moves the processing to the new device.

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> anyhow::Result<()> {
    use std::time::Duration;

    use anyhow::Context;
    use aurion_engine::{Engine, RunState, Settings, Store};
    use aurion_play::{
        KEYS_HELP, SETTINGS_OPTIONS_HELP, SettingsArgs, control_loop, print_headphone_search,
        print_presets, unexpected,
    };
    use aurion_tap::DefaultOutputWatcher;
    use aurion_tap::backend::TapFactory;

    let mut args = std::env::args().skip(1);
    let mut options = SettingsArgs::default();
    let mut probe_seconds: Option<u64> = None;
    let mut fresh = false;
    while let Some(arg) = args.next() {
        if options.take(&arg, &mut args)? {
            continue;
        }
        match arg.as_str() {
            "--probe" => {
                probe_seconds = Some(
                    args.next()
                        .context("--probe needs a number of seconds")?
                        .parse()
                        .context("--probe needs a number of seconds")?,
                )
            }
            "--fresh" => fresh = true,
            "-h" | "--help" => {
                println!(
                    "usage: aurion-tap [options]\n{SETTINGS_OPTIONS_HELP}\n  \
                     --fresh             ignore the remembered settings\n  \
                     --probe SECONDS     print levels once per second instead of key controls"
                );
                return Ok(());
            }
            other => unexpected(other)?,
        }
    }

    let store = Store::default_location().ok();
    if options.list_presets {
        print_presets(store.as_ref());
        return Ok(());
    }
    if let Some(query) = &options.search_headphones {
        return print_headphone_search(query);
    }
    let remembered = match (&store, fresh) {
        (Some(store), false) => store.load_state().unwrap_or_else(|e| {
            eprintln!("ignoring remembered settings: {e}");
            None
        }),
        _ => None,
    };
    let mut settings = options.resolve(store.as_ref(), remembered.unwrap_or_default())?;
    // Starting the tool means "process my audio".
    settings.enabled = true;

    let mut engine = Engine::start(TapFactory::default(), settings.clone());
    let handle = engine.handle();
    let _watcher = DefaultOutputWatcher::new(move || handle.device_changed())
        .context("cannot watch the default output device")?;

    // Wait for the first start so errors are shown before the key loop.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while engine.status().starts == 0
        && engine.status().state != RunState::Failed
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = engine.status();
    match status.state {
        RunState::Running => println!("Aurion is processing all system audio: {}", status.device),
        _ => anyhow::bail!(
            "could not start the system audio tap: {}",
            status.error.unwrap_or_else(|| "timed out".into())
        ),
    }
    if let Some(w) = &status.warning {
        println!("warning: {w}");
    }
    if status.device.contains("BlackHole") {
        println!(
            "note: the output device is BlackHole, a virtual loopback — nothing reaches your \
             speakers. Pick your headphones or speakers in System Settings → Sound; Aurion \
             follows the change."
        );
    }
    println!("3D HRIRs: {}", settings.surround.hrir.label());

    if let Some(seconds) = probe_seconds {
        let mut silent_input = true;
        for _ in 0..seconds {
            std::thread::sleep(Duration::from_secs(1));
            let (input, output) = engine.levels();
            println!("in {}  out {}", level(input), level(output));
            silent_input &= input == 0.0;
        }
        drop(engine);
        if silent_input {
            println!("{SILENT_INPUT_HINT}");
        }
        return Ok(());
    }

    println!("{KEYS_HELP} · p next preset");
    let presets: Vec<_> = match &store {
        Some(s) => s.presets().0,
        None => aurion_engine::preset::builtin_presets(),
    };
    let mut preset_index: Option<usize> = None;
    let preset_name = std::cell::RefCell::new(String::new());
    let mut last_starts = engine.status().starts;
    let engine = std::cell::RefCell::new(&mut engine);
    let result = control_loop(
        &mut settings,
        |s| {
            let engine = engine.borrow();
            let status = engine.status();
            let (input, output) = engine.levels();
            let state = match status.state {
                RunState::Running if status.starts != last_starts => {
                    last_starts = status.starts;
                    "restarted on new device".to_string()
                }
                RunState::Running => format!("in {}  out {}", level(input), level(output)),
                RunState::Off => "off — system audio untouched".into(),
                RunState::Failed => format!(
                    "FAILED: {}",
                    status.error.as_deref().unwrap_or("unknown error")
                ),
            };
            let name = preset_name.borrow();
            let preset = if name.is_empty() {
                String::new()
            } else {
                format!("[{name}] ")
            };
            format!("{preset}{}  | {state}", s.summary())
        },
        |s| engine.borrow_mut().update(s.clone()),
        |key, s| {
            if key != 'p' || presets.is_empty() {
                return false;
            }
            let i = preset_index.map_or(0, |i| (i + 1) % presets.len());
            preset_index = Some(i);
            *preset_name.borrow_mut() = presets[i].name.clone();
            // Presets do not carry personal gear (headphone correction, HRIR file).
            *s = Settings {
                enabled: true,
                ..s.with_preset(&presets[i].settings)
            };
            true
        },
    );
    let engine = engine.into_inner();
    if let Some(store) = &store
        && let Err(e) = store.save_state(engine.settings())
    {
        eprintln!("could not remember settings: {e}");
    }
    result?;
    println!("Tap stopped; normal audio restored.");
    Ok(())
}

/// Peak level as dBFS text.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn level(peak: f32) -> String {
    if peak <= 0.0 {
        "  silent".into()
    } else {
        format!("{:5.1} dB", 20.0 * peak.log10())
    }
}

#[cfg(target_os = "windows")]
const SILENT_INPUT_HINT: &str = "\
Aurion received only silence. If audio was playing, make sure \"CABLE Input\" is the
default playback device (Settings → System → Sound → Output), so apps play into the
cable instead of straight to your speakers.";

#[cfg(target_os = "macos")]
const SILENT_INPUT_HINT: &str = "\
The tap delivered only silence. If audio was playing, macOS most likely did not grant
\"System Audio Recording\" to the app that launched aurion-tap. Open System Settings →
Privacy & Security → Screen & System Audio Recording, enable your terminal under
\"System Audio Recording Only\", then quit and reopen that terminal.";

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() {
    eprintln!("aurion-tap supports macOS and Windows only");
    std::process::exit(1);
}
