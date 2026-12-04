//! Aurion desktop app: a menu-bar item and a control window around the engine.
//!
//! The window is plain HTML/JS (`ui/`) talking to the commands below through
//! `window.__TAURI__.core.invoke`. Settings are remembered after every change.
//! Closing the window only hides it; Aurion keeps running in the menu bar.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod radio;
mod track;
mod update;

use std::collections::HashMap;
use std::sync::Mutex;

use aurion_autoeq::Entry;
use aurion_autoeq::fetch::{AutoEq, Freshness};
use aurion_engine::settings::{CorrectionSettings, HeadphoneProfile};
use aurion_engine::{BackendFactory, Engine, HrirChoice, RunState, Settings, Store};
use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent, Wry};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

/// Toggles Aurion on and off from anywhere.
const TOGGLE_SHORTCUT: &str = "CmdOrCtrl+Alt+Shift+A";
/// Event sent to the window when settings change outside it (menu bar, hotkey).
const SETTINGS_EVENT: &str = "settings-changed";

#[cfg(target_os = "macos")]
type AppVolumes = aurion_tap::apps::AppVolumeControl;
/// Per-app volume is macOS-only; elsewhere this placeholder keeps the code paths shared.
#[cfg(not(target_os = "macos"))]
#[derive(Clone)]
struct AppVolumes;

#[cfg(target_os = "macos")]
fn backend_factory(apps: &AppVolumes) -> impl BackendFactory {
    aurion_tap::backend::TapFactory {
        apps: Some(apps.clone()),
    }
}

#[cfg(target_os = "windows")]
fn backend_factory(_: &AppVolumes) -> impl BackendFactory {
    aurion_tap::backend::TapFactory::default()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn backend_factory(_: &AppVolumes) -> impl BackendFactory {
    struct Unsupported;
    impl BackendFactory for Unsupported {
        fn start(
            &mut self,
            _: &aurion_engine::ChainSettings,
            _: &HrirChoice,
        ) -> Result<Box<dyn aurion_engine::Backend>, String> {
            Err("system audio capture is not available on this platform yet".into())
        }
    }
    Unsupported
}

struct AppState {
    engine: Mutex<Engine>,
    store: Option<Store>,
    /// AutoEq client and index, loaded on first search.
    autoeq: Mutex<Option<(AutoEq, Vec<Entry>)>>,
    /// Menu-bar "Aurion On" item, kept in sync with the settings.
    toggle_item: Mutex<Option<CheckMenuItem<Wry>>>,
    /// A newer release, once a check found one.
    update: Mutex<Option<update::Update>>,
    /// Menu-bar "Check for Updates…" item; names the new version when there is one.
    update_item: Mutex<Option<MenuItem<Wry>>>,
    /// The other menu-bar texts: Presets submenu, Open, Quit.
    menu_items: Mutex<Option<MenuTexts>>,
    /// Menu-bar and dialog strings in the UI's language: English text -> translation.
    labels: Mutex<HashMap<String, String>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    _watchers: Mutex<Vec<aurion_tap::DefaultOutputWatcher>>,
    #[cfg(target_os = "macos")]
    apps: AppVolumes,
}

impl AppState {
    /// `en` in the UI's language (English when the UI sent no translation).
    fn tr(&self, en: &str) -> String {
        let labels = self.labels.lock().expect("labels lock");
        labels
            .get(en)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| en.to_string())
    }

    /// Put the current language's texts on the menu-bar items.
    fn relabel_menu(&self) {
        if let Some(item) = self.toggle_item.lock().expect("menu lock").as_ref() {
            let _ = item.set_text(self.tr("Aurion On"));
        }
        if let Some(item) = self.update_item.lock().expect("menu lock").as_ref() {
            let text = match self.update.lock().expect("update lock").as_ref() {
                Some(u) => self.tr("Update Available: {v}…").replace("{v}", &u.version),
                None => self.tr("Check for Updates…"),
            };
            let _ = item.set_text(text);
        }
        if let Some((presets, open, quit)) = self.menu_items.lock().expect("menu lock").as_ref() {
            let _ = presets.set_text(self.tr("Presets"));
            let _ = open.set_text(self.tr("Open Aurion…"));
            let _ = quit.set_text(self.tr("Quit Aurion"));
        }
    }

    fn settings(&self) -> Settings {
        self.engine.lock().expect("engine lock").settings().clone()
    }

    /// Apply, remember and reflect new settings.
    fn set(&self, settings: Settings) -> Settings {
        let restart = self.set_app_volumes(&settings.sanitized());
        let applied = {
            let mut engine = self.engine.lock().expect("engine lock");
            engine.update(settings);
            if restart {
                // A different set of apps needs its own tap.
                engine.restart();
            }
            engine.settings().clone()
        };
        if let Some(store) = &self.store
            && let Err(e) = store.save_state(&applied)
        {
            eprintln!("could not remember settings: {e}");
        }
        if let Some(item) = self.toggle_item.lock().expect("menu lock").as_ref() {
            let _ = item.set_checked(applied.enabled);
        }
        applied
    }
}

impl AppState {
    /// Hand the per-app volumes to the capture; `true` when it must be rebuilt.
    #[cfg(target_os = "macos")]
    fn set_app_volumes(&self, settings: &Settings) -> bool {
        self.apps.set(settings.apps.adjusted())
    }

    #[cfg(not(target_os = "macos"))]
    fn set_app_volumes(&self, _: &Settings) -> bool {
        false
    }
}

#[derive(Serialize)]
struct UiApp {
    /// Bundle identifier; the key in `settings.apps.volumes`.
    id: String,
    name: String,
    playing: bool,
    /// 0..1; apps never turned down are at 1.
    volume: f32,
}

/// Apps that have opened audio, playing ones first, plus apps with a stored volume.
#[tauri::command]
fn list_apps(state: State<AppState>) -> Result<Vec<UiApp>, String> {
    #[cfg(target_os = "macos")]
    {
        let settings = state.settings();
        let volume = |id: &str| settings.apps.volumes.get(id).copied().unwrap_or(1.0);
        let mut apps: Vec<UiApp> = aurion_tap::apps::audio_apps()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|a| UiApp {
                volume: volume(&a.id),
                id: a.id,
                name: a.name,
                playing: a.playing,
            })
            .collect();
        for (id, name) in &settings.apps.names {
            if !apps.iter().any(|a| &a.id == id) {
                apps.push(UiApp {
                    id: id.clone(),
                    name: name.clone(),
                    playing: false,
                    volume: volume(id),
                });
            }
        }
        apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.name.cmp(&b.name)));
        Ok(apps)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = state;
        Err("per-app volume is only available on macOS".into())
    }
}

#[derive(Serialize)]
struct UiStatus {
    /// "off", "running" or "failed".
    state: &'static str,
    device: String,
    error: Option<String>,
    warning: Option<String>,
    update: Option<update::Update>,
    /// Peak levels since the last poll, in dBFS (None when silent).
    input_db: Option<f32>,
    output_db: Option<f32>,
}

#[derive(Serialize)]
struct UiPreset {
    name: String,
    builtin: bool,
}

#[derive(Serialize)]
struct UiState {
    settings: Settings,
    presets: Vec<UiPreset>,
    shortcut: &'static str,
    /// Per-app volume works on this platform.
    apps_supported: bool,
    /// Aurion has a Dock icon (macOS); `None` where there is no Dock.
    in_dock: Option<bool>,
}

fn db(peak: f32) -> Option<f32> {
    (peak > 0.0).then(|| 20.0 * peak.log10())
}

fn presets(state: &AppState) -> Vec<aurion_engine::Preset> {
    match &state.store {
        Some(store) => store.presets().0,
        None => aurion_engine::preset::builtin_presets(),
    }
}

#[tauri::command]
fn get_state(state: State<AppState>) -> UiState {
    UiState {
        settings: state.settings(),
        presets: presets(&state)
            .into_iter()
            .map(|p| UiPreset {
                name: p.name,
                builtin: p.builtin,
            })
            .collect(),
        shortcut: TOGGLE_SHORTCUT,
        apps_supported: cfg!(target_os = "macos"),
        in_dock: cfg!(target_os = "macos").then(|| !dock_hidden_marker().exists()),
    }
}

/// Present when the listener chose a menu-bar-only Aurion (no Dock icon).
fn dock_hidden_marker() -> std::path::PathBuf {
    Store::default_location()
        .map(|s| s.root().join("hide-dock"))
        .unwrap_or_else(|_| std::env::temp_dir().join("aurion-hide-dock"))
}

/// Show or hide Aurion's Dock icon (a Dock icon can be kept in the Dock).
#[tauri::command]
fn set_in_dock(app: AppHandle, visible: bool) -> Result<(), String> {
    let marker = dock_hidden_marker();
    let saved = if visible {
        std::fs::remove_file(&marker).or_else(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        })
    } else {
        marker
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&marker, b""))
    };
    saved.map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    {
        app.set_activation_policy(if visible {
            tauri::ActivationPolicy::Regular
        } else {
            tauri::ActivationPolicy::Accessory
        })
        .map_err(|e| e.to_string())?;
        // Changing the policy can send the window behind other apps.
        show_window(&app);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}

#[tauri::command]
fn poll_status(state: State<AppState>) -> UiStatus {
    let engine = state.engine.lock().expect("engine lock");
    let status = engine.status();
    let (input, output) = engine.levels();
    UiStatus {
        state: match status.state {
            RunState::Off => "off",
            RunState::Running => "running",
            RunState::Failed => "failed",
        },
        device: status.device,
        error: status.error,
        warning: status.warning,
        update: state.update.lock().expect("update lock").clone(),
        input_db: db(input),
        output_db: db(output),
    }
}

#[tauri::command]
fn set_settings(state: State<AppState>, settings: Settings) -> Settings {
    state.set(settings)
}

#[tauri::command]
fn restart_engine(state: State<AppState>) {
    state.engine.lock().expect("engine lock").restart();
}

#[tauri::command]
fn apply_preset(state: State<AppState>, name: String) -> Result<Settings, String> {
    let preset = presets(&state)
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("no preset named '{name}'"))?;
    let current = state.settings();
    let next = Settings {
        enabled: current.enabled,
        ..current.with_preset(&preset.settings)
    };
    Ok(state.set(next))
}

#[tauri::command]
fn save_preset(state: State<AppState>, name: String) -> Result<(), String> {
    let store = state.store.as_ref().ok_or("no configuration folder")?;
    store
        .save_preset(&name, &state.settings())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_preset(state: State<AppState>, name: String) -> Result<(), String> {
    let store = state.store.as_ref().ok_or("no configuration folder")?;
    store
        .delete_preset(&name)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct SearchResult {
    hits: Vec<Entry>,
    /// The headphone list could only be read from an outdated cache.
    stale: bool,
}

#[tauri::command]
async fn search_headphones(app: AppHandle, query: String) -> Result<SearchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut cache = state.autoeq.lock().map_err(|_| "busy")?;
        let mut stale = false;
        if cache.is_none() {
            let client = AutoEq::new().map_err(|e| e.to_string())?;
            let (entries, freshness) = client.index().map_err(|e| e.to_string())?;
            stale = freshness == Freshness::Stale;
            *cache = Some((client, entries));
        }
        let (_, entries) = cache.as_ref().expect("loaded above");
        let hits = aurion_autoeq::search(entries, &query)
            .into_iter()
            .take(30)
            .cloned()
            .collect();
        Ok(SearchResult { hits, stale })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn select_headphones(app: AppHandle, entry: Entry) -> Result<Settings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let eq = {
            let mut cache = state.autoeq.lock().map_err(|_| "busy")?;
            if cache.is_none() {
                let client = AutoEq::new().map_err(|e| e.to_string())?;
                *cache = Some((client, Vec::new()));
            }
            let (client, _) = cache.as_ref().expect("set above");
            client.profile(&entry).map_err(|e| e.to_string())?
        };
        let mut settings = state.settings();
        settings.correction = CorrectionSettings {
            enabled: true,
            profile: Some(HeadphoneProfile {
                name: entry.name.clone(),
                source: entry.source.clone(),
                filters: eq.filters,
            }),
        };
        Ok(state.set(settings))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn clear_headphones(state: State<AppState>) -> Settings {
    let mut settings = state.settings();
    settings.correction = CorrectionSettings::default();
    state.set(settings)
}

/// Use measured HRIRs from `path`, or the built-in model when `path` is None.
#[tauri::command]
async fn set_hrir(app: AppHandle, path: Option<String>) -> Result<Settings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let hrir = match path {
            Some(p) => {
                aurion_sofa::load_speaker_set(&p, 48_000.0).map_err(|e| e.to_string())?;
                HrirChoice::Sofa { path: p.into() }
            }
            None => HrirChoice::SphericalHead,
        };
        let mut settings = state.settings();
        settings.surround.hrir = hrir;
        Ok(state.set(settings))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The UI's translations of the menu-bar and dialog strings (English -> text).
#[tauri::command]
fn set_labels(state: State<AppState>, labels: HashMap<String, String>) {
    *state.labels.lock().expect("labels lock") = labels;
    state.relabel_menu();
}

#[tauri::command]
fn open_update(state: State<AppState>) {
    if let Some(u) = state.update.lock().expect("update lock").as_ref() {
        update::open(&u.url);
    }
}

/// Look for a newer release; `manual` reports the outcome even when there is none.
fn check_for_update(app: &AppHandle, manual: bool) {
    let found = update::check();
    let state = app.state::<AppState>();
    match &found {
        Ok(Some(u)) => {
            if let Some(item) = state.update_item.lock().expect("menu lock").as_ref() {
                let _ = item.set_text(
                    state
                        .tr("Update Available: {v}…")
                        .replace("{v}", &u.version),
                );
            }
            *state.update.lock().expect("update lock") = Some(u.clone());
        }
        Ok(None) => {}
        Err(e) => eprintln!("update check failed: {e}"),
    }
    if manual {
        use tauri_plugin_dialog::DialogExt;
        match found {
            Ok(Some(u)) => update::open(&u.url),
            Ok(None) => {
                app.dialog()
                    .message(
                        state
                            .tr("Aurion {v} is the latest version.")
                            .replace("{v}", env!("CARGO_PKG_VERSION")),
                    )
                    .title(state.tr("Aurion is up to date"))
                    .show(|_| {});
            }
            Err(e) => {
                app.dialog()
                    .message(
                        state
                            .tr("Could not check for updates: {e}")
                            .replace("{e}", &e),
                    )
                    .title("Aurion")
                    .show(|_| {});
            }
        }
    }
}

/// File extensions the player offers (what the system WebView can decode).
const AUDIO_EXTENSIONS: [&str; 13] = [
    "mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "caf", "mp4", "ogg", "oga", "opus", "webm",
];

fn is_audio(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The audio files among `paths`, folders searched (in name order, hidden
/// entries skipped, at most 8 levels deep).
fn collect_audio(path: &std::path::Path, depth: u32, out: &mut Vec<std::path::PathBuf>) {
    if path.is_dir() {
        if depth > 8 {
            return;
        }
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            })
            .collect();
        entries.sort();
        for entry in entries {
            collect_audio(&entry, depth + 1, out);
        }
    } else if is_audio(path) {
        out.push(path.to_path_buf());
    }
}

#[tauri::command]
async fn search_radio(query: String) -> Result<Vec<radio::Station>, String> {
    tauri::async_runtime::spawn_blocking(move || radio::search(&query))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn track_info(path: std::path::PathBuf) -> Result<track::TrackInfo, String> {
    tauri::async_runtime::spawn_blocking(move || track::read(&path))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn audio_files(paths: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        collect_audio(&path, 0, &mut out);
    }
    out
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Change settings from outside the window and tell the window about it.
fn update_from_outside(app: &AppHandle, change: impl FnOnce(&mut Settings)) {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    change(&mut settings);
    let applied = state.set(settings);
    let _ = app.emit(SETTINGS_EVENT, applied);
}

/// Presets submenu, Open and Quit items.
type MenuTexts = (Submenu<Wry>, MenuItem<Wry>, MenuItem<Wry>);

/// The menu-bar items whose text changes: toggle, update check, Presets, Open, Quit.
type TrayItems = (
    CheckMenuItem<Wry>,
    MenuItem<Wry>,
    Submenu<Wry>,
    MenuItem<Wry>,
    MenuItem<Wry>,
);

fn build_tray(app: &AppHandle, enabled: bool) -> tauri::Result<TrayItems> {
    let toggle = CheckMenuItem::with_id(app, "toggle", "Aurion On", true, enabled, None::<&str>)?;
    let state = app.state::<AppState>();
    let preset_items = presets(&state)
        .into_iter()
        .map(|p| {
            MenuItem::with_id(
                app,
                format!("preset:{}", p.name),
                &p.name,
                true,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let preset_refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = preset_items
        .iter()
        .map(|i| i as &dyn tauri::menu::IsMenuItem<Wry>)
        .collect();
    let presets_menu = Submenu::with_items(app, "Presets", true, &preset_refs)?;
    let open = MenuItem::with_id(app, "open", "Open Aurion…", true, None::<&str>)?;
    let check = MenuItem::with_id(app, "update", "Check for Updates…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Aurion", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &toggle,
            &PredefinedMenuItem::separator(app)?,
            &presets_menu,
            &PredefinedMenuItem::separator(app)?,
            &open,
            &check,
            &quit,
        ],
    )?;

    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id("aurion")
        // Drawn as a template so macOS tints it for light and dark menu bars.
        .icon_templated(icon)
        .tooltip("Aurion")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => update_from_outside(app, |s| s.enabled = !s.enabled),
            "open" => show_window(app),
            "update" => {
                let known = app
                    .state::<AppState>()
                    .update
                    .lock()
                    .expect("update lock")
                    .clone();
                match known {
                    Some(u) => update::open(&u.url),
                    None => {
                        let app = app.clone();
                        std::thread::spawn(move || check_for_update(&app, true));
                    }
                }
            }
            "quit" => app.exit(0),
            id => {
                if let Some(name) = id.strip_prefix("preset:") {
                    let state = app.state::<AppState>();
                    if let Some(p) = presets(&state).into_iter().find(|p| p.name == name) {
                        update_from_outside(app, |s| *s = s.with_preset(&p.settings));
                    }
                }
            }
        })
        .build(app)?;
    Ok((toggle, check, presets_menu, open, quit))
}

/// Load the settings and start processing. Runs after the single-instance check,
/// so a second launch exits before it touches the system audio.
fn start() -> AppState {
    let store = Store::default_location().ok();
    let mut settings = store
        .as_ref()
        .and_then(|s| s.load_state().ok().flatten())
        .unwrap_or_default();
    // Launching Aurion means "process my audio".
    settings.enabled = true;
    #[cfg(target_os = "macos")]
    let apps = AppVolumes::default();
    #[cfg(not(target_os = "macos"))]
    let apps = AppVolumes;
    #[cfg(target_os = "macos")]
    apps.set(settings.sanitized().apps.adjusted());
    let engine = Engine::start(backend_factory(&apps), settings.clone());

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let watchers = {
        let mut watchers = Vec::new();
        let handle = engine.handle();
        match aurion_tap::DefaultOutputWatcher::new(move || handle.device_changed()) {
            Ok(w) => watchers.push(w),
            Err(e) => eprintln!("cannot watch output devices: {e}"),
        }
        // A turned-down app that starts or stops audio needs its tap rebuilt.
        #[cfg(target_os = "macos")]
        {
            let handle = engine.handle();
            let apps = apps.clone();
            match aurion_tap::DefaultOutputWatcher::audio_processes(move || {
                if apps.needs_rebuild() {
                    handle.device_changed();
                }
            }) {
                Ok(w) => watchers.push(w),
                Err(e) => eprintln!("cannot watch audio apps: {e}"),
            }
        }
        watchers
    };

    AppState {
        engine: Mutex::new(engine),
        store,
        autoeq: Mutex::new(None),
        toggle_item: Mutex::new(None),
        update: Mutex::new(None),
        update_item: Mutex::new(None),
        menu_items: Mutex::new(None),
        labels: Mutex::new(HashMap::new()),
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        _watchers: Mutex::new(watchers),
        #[cfg(target_os = "macos")]
        apps,
    }
}

fn main() {
    tauri::Builder::default()
        // First, so a second launch only brings up the running one's window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        update_from_outside(app, |s| s.enabled = !s.enabled);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            get_state,
            poll_status,
            set_labels,
            set_settings,
            restart_engine,
            apply_preset,
            save_preset,
            delete_preset,
            search_headphones,
            select_headphones,
            clear_headphones,
            set_hrir,
            list_apps,
            open_update,
            audio_files,
            search_radio,
            track_info,
            set_in_dock,
        ])
        .setup(|app| {
            // A Dock icon unless the listener chose menu bar only.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(if dock_hidden_marker().exists() {
                tauri::ActivationPolicy::Accessory
            } else {
                tauri::ActivationPolicy::Regular
            });

            app.manage(start());
            let enabled = app.state::<AppState>().settings().enabled;
            let (toggle, check, presets, open, quit) = build_tray(app.handle(), enabled)?;
            let state = app.state::<AppState>();
            *state.toggle_item.lock().expect("menu lock") = Some(toggle);
            *state.update_item.lock().expect("menu lock") = Some(check);
            *state.menu_items.lock().expect("menu lock") = Some((presets, open, quit));

            let handle = app.handle().clone();
            std::thread::spawn(move || {
                loop {
                    check_for_update(&handle, false);
                    std::thread::sleep(update::INTERVAL);
                }
            });

            if let Err(e) = app.global_shortcut().register(TOGGLE_SHORTCUT) {
                eprintln!("could not register {TOGGLE_SHORTCUT}: {e}");
            }
            // First launch: show the window so the user sees what Aurion is doing.
            show_window(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Keep running in the menu bar.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Aurion")
        .run(|app, event| {
            // Opening Aurion again (Finder, Launchpad, Spotlight) while it runs.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                show_window(app);
                return;
            }
            if let tauri::RunEvent::Exit = event {
                // Remember the settings, then release the system audio before the
                // process ends (managed state is not guaranteed to be dropped).
                // A second launch exits before the state exists.
                let Some(state) = app.try_state::<AppState>() else {
                    return;
                };
                if let Some(store) = &state.store {
                    let _ = store.save_state(&state.settings());
                }
                if let Ok(mut engine) = state.engine.lock() {
                    engine.stop();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_audio_files_in_folders() {
        let dir = std::env::temp_dir().join(format!("aurion-audio-{}", std::process::id()));
        let album = dir.join("Album");
        std::fs::create_dir_all(album.join(".hidden")).unwrap();
        for f in ["b.MP3", "a.flac", "cover.jpg", ".hidden/x.mp3"] {
            std::fs::write(album.join(f), b"").unwrap();
        }
        std::fs::write(dir.join("single.m4a"), b"").unwrap();
        let found = audio_files(vec![
            dir.join("single.m4a"),
            album.clone(),
            dir.join("notes.txt"),
        ]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            found,
            vec![
                dir.join("single.m4a"),
                album.join("a.flac"),
                album.join("b.MP3")
            ]
        );
    }
}
