# Aurion

System-wide audio enhancer written in Rust: equalizer, 3D surround for headphones
(HRTF virtualizer), headphone correction from AutoEq, ambience, stereo width,
night mode and volume boost, applied to everything your computer plays.

- Website & downloads: [aurion.aiflixmedia.net](https://aurion.aiflixmedia.net/)
- Releases: [github.com/tannht/Aurion/releases](https://github.com/tannht/Aurion/releases)

## Platforms

| | Capture | Requirements |
|---|---|---|
| macOS | Core Audio process tap (no driver) | macOS 14.2+, "System Audio Recording" permission |
| Windows | [VB-CABLE](https://vb-audio.com/Cable/) virtual cable + WASAPI | VB-CABLE installed, "CABLE Input" as the default playback device |

### Installing on macOS

Aurion is not notarized by Apple yet, so the first time you open it macOS blocks it.
This only has to be done once.

1. Open the `.dmg` and drag **Aurion** into **Applications**.
2. Open Aurion. macOS says it was not opened: click **Done** (not *Move to Bin*).

   <img src="site/assets/mac-not-opened.png" alt="&quot;Aurion.app&quot; Not Opened dialog" width="260">

3. Open **System Settings → Privacy & Security**, scroll down to **Security** and
   click **Open Anyway** next to *"Aurion.app" was blocked*. Confirm with your
   password or Touch ID, then click **Open Anyway** once more.

   <img src="site/assets/mac-open-anyway.jpg" alt="Open Anyway in Privacy &amp; Security" width="476">

4. Allow **System Audio Recording** when Aurion asks, so it can process your sound.

On macOS 15 and later, right-click → Open no longer skips this check; use step 3.

**Faster, from Terminal:** remove the download flag from the app instead of steps 2–3:

```sh
xattr -dr com.apple.quarantine /Applications/Aurion.app
```

**Turning Gatekeeper off (not recommended):** this lets every unsigned app open, not
just Aurion. Use it only if the steps above do not work, and turn it back on afterwards.

```sh
sudo spctl --master-disable
```

On macOS 15 and later, then open **System Settings → Privacy & Security** and set
**Allow applications from** to **Anywhere** (the option only appears after the command).
To turn Gatekeeper back on: `sudo spctl --master-enable`.

### Windows setup

1. Install VB-CABLE and restart.
2. Settings → System → Sound → Output: choose **CABLE Input (VB-Audio Virtual Cable)**.
3. Start Aurion. It plays the processed sound on your real speakers or headphones
   (the previous default, or the first non-cable device). To pick one explicitly,
   set `AURION_OUTPUT_DEVICE` to its name, e.g. `Headphones (USB DAC)`.

## Running

```sh
cargo run --release -p aurion-app                     # the app (menu bar + window)
cargo run --release -p aurion-play --bin aurion-tap   # terminal version
cargo run --release -p aurion-play -- song.wav        # play a WAV through the chain
```

Useful terminal options: `--preset movie`, `--fx 3d,bass`, `--headphones "HD 600"`,
`--search-headphones NAME`, `--hrir file.sofa`, `--probe 5` (print levels), `--help`.

Packaging the macOS app: `cargo install tauri-cli --version "^2"`, then
`cd crates/app && cargo tauri build --bundles app`.

CI: `.github/workflows/ci.yml` checks format, clippy, tests and docs (macOS, Windows,
Linux for the portable crates, Rust 1.94); `build.yml`
builds the macOS `.dmg` (universal: Apple silicon and Intel) and the Windows installer as downloadable artifacts.

## Workspace

| Crate | Purpose |
|---|---|
| `crates/dsp` | Realtime DSP: biquads, EQ, compressor/limiter, crossover, FFT convolver, virtualizer, reverb, the processing chain |
| `crates/sofa` | Measured HRIRs from SOFA files |
| `crates/autoeq` | AutoEq headphone profiles: parsing, search, download cache |
| `crates/engine` | Settings, presets, backend lifecycle and device changes |
| `crates/tap` | System capture: macOS process tap, Windows VB-CABLE/WASAPI |
| `crates/player` | Terminal tools `aurion-play` and `aurion-tap` |
| `crates/app` | Tauri 2 desktop app (plain HTML/JS UI) |

Cross-checking the Windows build from a Mac: `rustup target add x86_64-pc-windows-msvc`,
then `PATH=$(brew --prefix llvm)/bin:$PATH cargo check --workspace --target x86_64-pc-windows-msvc`
(`llvm-rc` is needed for the app's Windows resources).

## Credits

- Headphone correction data: [AutoEq](https://github.com/jaakkopasanen/AutoEq) by Jaakko Pasanen (MIT), downloaded on demand.
- SOFA reading: [sofar](https://github.com/andreiltd/sofar). Free HRIR sets: MIT KEMAR, SADIE II.
- Built with [Tauri](https://tauri.app), [wasapi-rs](https://github.com/HEnquist/wasapi-rs), [objc2](https://github.com/madsmtm/objc2), [realfft](https://github.com/HEnquist/realfft).
