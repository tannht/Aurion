// Aurion control window. Talks to the Rust side through Tauri commands; the Rust
// side owns the settings and answers every change with the applied (sanitized)
// settings, which are then rendered.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const EQ_FREQS_10 = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
const EQ_FREQS_31 = ["20", "25", "31.5", "40", "50", "63", "80", "100", "125", "160", "200", "250",
  "315", "400", "500", "630", "800", "1k", "1.25k", "1.6k", "2k", "2.5k", "3.15k", "4k", "5k",
  "6.3k", "8k", "10k", "12.5k", "16k", "20k"];
/// Number of EQ bands the graph is currently built for.
let eqBuiltFor = 0;

const eqFreqs = () => (settings.eq.thirty_one ? EQ_FREQS_31 : EQ_FREQS_10);
const eqGains = () => (settings.eq.thirty_one ? settings.eq.gains_31_db : settings.eq.gains_db);
const EQ_RANGE = 12; // dB either way
// Band centres and widths as the engine applies them (aurion-dsp eq.rs).
const EQ_HZ_10 = [31.25, 62.5, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
const EQ_HZ_31 = [20, 25, 31.5, 40, 50, 63, 80, 100, 125, 160, 200, 250, 315, 400, 500, 630, 800,
  1000, 1250, 1600, 2000, 2500, 3150, 4000, 5000, 6300, 8000, 10000, 12500, 16000, 20000];
const EQ_Q_10 = Math.SQRT2;
const EQ_Q_31 = 4.318;

/// Gain in dB of an RBJ peaking biquad (as biquad.rs designs it) at `f`, at 48 kHz.
function peakingDb(f, f0, q, gainDb) {
  const sr = 48000;
  const w0 = (2 * Math.PI * Math.min(f0, sr * 0.499)) / sr;
  const alpha = Math.sin(w0) / (2 * q);
  const a = 10 ** (gainDb / 40);
  const c = -2 * Math.cos(w0);
  const [b0, b1, b2, a0, a1, a2] = [1 + alpha * a, c, 1 - alpha * a, 1 + alpha / a, c, 1 - alpha / a];
  const w = (2 * Math.PI * f) / sr;
  const [c1, s1, c2, s2] = [Math.cos(w), Math.sin(w), Math.cos(2 * w), Math.sin(2 * w)];
  const nr = b0 + b1 * c1 + b2 * c2, ni = -(b1 * s1 + b2 * s2);
  const dr = a0 + a1 * c1 + a2 * c2, di = -(a1 * s1 + a2 * s2);
  return 10 * Math.log10((nr * nr + ni * ni) / (dr * dr + di * di));
}

/// The EQ's actual response, as SVG points across the graph (x 0–1000, y 0–100).
function eqResponse(gains) {
  const hz = gains.length === 31 ? EQ_HZ_31 : EQ_HZ_10;
  const q = gains.length === 31 ? EQ_Q_31 : EQ_Q_10;
  const n = gains.length;
  const logs = hz.map(Math.log);
  const points = [];
  for (let k = 0; k <= (n - 1) * 12; k++) {
    // t walks the band index from the first band to the last; columns are evenly spaced.
    const t = k / 12;
    const i = Math.min(n - 2, Math.max(0, Math.floor(t)));
    const f = Math.exp(logs[i] + (t - i) * (logs[i + 1] - logs[i]));
    const db = gains.reduce((sum, g, b) => sum + (g ? peakingDb(f, hz[b], q, g) : 0), 0);
    const y = Math.min(100, Math.max(0, (1 - (db + EQ_RANGE) / (2 * EQ_RANGE)) * 100));
    points.push([((t + 0.5) * 1000) / n, y]);
  }
  return points;
}
const PRESET_ICONS = { Flat: "i-preset", Music: "i-bass", Movie: "i-cube", Night: "i-night", Spatial: "i-ambience" };
const SVG_NS = "http://www.w3.org/2000/svg";

let settings = null;
let presets = [];
let currentPreset = null;
let presetFilter = "all";
let editingPresets = false;
let searchTimer = null;
let sendTimer = null;

const $ = (id) => document.getElementById(id);

// ---- settings paths ("surround.intensity") -------------------------------

function getPath(obj, path) {
  return path.split(".").reduce((o, k) => (o == null ? o : o[k]), obj);
}

function setPath(obj, path, value) {
  const keys = path.split(".");
  const last = keys.pop();
  const target = keys.reduce((o, k) => o[k], obj);
  target[last] = value;
}

function format(value, kind) {
  switch (kind) {
    case "percent": return `${Math.round(value * 100)}%`;
    case "db": return `${value > 0 ? "+" : ""}${Number(value).toFixed(1)} dB`;
    case "seconds": return `${Number(value).toFixed(1)} s`;
    case "semitones": return `${value > 0 ? "+" : ""}${Number(value).toFixed(1)} st`;
    default: return String(value);
  }
}

function icon(id) {
  const svg = document.createElementNS(SVG_NS, "svg");
  const use = document.createElementNS(SVG_NS, "use");
  use.setAttribute("href", `#${id}`);
  svg.append(use);
  return svg;
}

// ---- sending -------------------------------------------------------------

async function send(now = false) {
  clearTimeout(sendTimer);
  const go = async () => {
    try {
      settings = await invoke("set_settings", { settings });
      render();
    } catch (e) {
      showWarning(t("Could not apply settings: {e}", { e }));
    }
  };
  if (now) await go();
  else sendTimer = setTimeout(go, 40); // coalesce slider and knob drags
}

/// A user edit: the settings no longer match a preset.
function edited() {
  currentPreset = null;
  renderPresetLabel();
}

// ---- knobs ---------------------------------------------------------------

function polar(deg) {
  const a = (deg * Math.PI) / 180;
  return `${(50 + 44 * Math.cos(a)).toFixed(2)} ${(50 + 44 * Math.sin(a)).toFixed(2)}`;
}

function buildKnob(el) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 100 100");
  svg.innerHTML =
    `<path class="track" d="M ${polar(135)} A 44 44 0 1 1 ${polar(45)}" fill="none" stroke-width="4" stroke-linecap="round"/>` +
    `<path class="value" fill="none" stroke-width="4" stroke-linecap="round"/>` +
    `<circle class="thumb" r="6"/>`;
  el.append(svg);
  el.tabIndex = 0;
  el.setAttribute("role", "slider");

  const min = Number(el.dataset.min);
  const max = Number(el.dataset.max);
  const path = el.dataset.path;
  const set = (v) => {
    setPath(settings, path, Math.min(max, Math.max(min, v)));
    edited();
    render();
    send();
  };

  // The value follows the pointer's angle around the ring (135° … 405°, as drawn).
  const fromPointer = (e) => {
    const r = el.getBoundingClientRect();
    const deg = (Math.atan2(e.clientY - (r.top + r.height / 2), e.clientX - (r.left + r.width / 2)) * 180) / Math.PI;
    const along = (deg - 135 + 720) % 360;
    // In the gap below the ring, stay at whichever end the value is nearer.
    const t = along <= 270 ? along / 270 : (getPath(settings, path) - min) / (max - min) > 0.5 ? 1 : 0;
    return min + t * (max - min);
  };
  let dragging = false;
  el.addEventListener("pointerdown", (e) => {
    el.dataset.dragged = "";
    const r = el.getBoundingClientRect();
    const dist = Math.hypot(e.clientX - (r.left + r.width / 2), e.clientY - (r.top + r.height / 2));
    // The centre (the icon) stays a click that switches the effect.
    if (dist < r.width * 0.3) return;
    e.stopPropagation();
    dragging = true;
    el.dataset.dragged = "1";
    el.setPointerCapture(e.pointerId);
    set(fromPointer(e));
  });
  el.addEventListener("pointermove", (e) => { if (dragging) set(fromPointer(e)); });
  el.addEventListener("pointerup", () => { dragging = false; });
  // A drag on the knob must not also toggle the tile underneath.
  el.addEventListener("click", (e) => { if (el.dataset.dragged) e.stopPropagation(); });
  el.addEventListener("wheel", (e) => {
    e.preventDefault();
    set(getPath(settings, path) - Math.sign(e.deltaY) * (max - min) / 50);
  }, { passive: false });
  el.addEventListener("keydown", (e) => {
    const step = (max - min) / 50;
    const dir = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 }[e.key];
    if (!dir) return;
    e.preventDefault();
    e.stopPropagation();
    set(getPath(settings, path) + dir * step);
  });
}

function renderKnob(el) {
  const min = Number(el.dataset.min);
  const max = Number(el.dataset.max);
  const v = getPath(settings, el.dataset.path);
  const t = (v - min) / (max - min);
  const end = 135 + 270 * t;
  el.querySelector(".value").setAttribute("d",
    t > 0.001 ? `M ${polar(135)} A 44 44 0 ${270 * t > 180 ? 1 : 0} 1 ${polar(end)}` : "");
  const [x, y] = polar(end).split(" ");
  const thumb = el.querySelector(".thumb");
  thumb.setAttribute("cx", x);
  thumb.setAttribute("cy", y);
  el.setAttribute("aria-valuemin", min);
  el.setAttribute("aria-valuemax", max);
  el.setAttribute("aria-valuenow", v);
  el.setAttribute("aria-valuetext", format(v, el.dataset.format));
}

// ---- rendering -----------------------------------------------------------

function fill(input) {
  const t = (input.value - input.min) / (input.max - input.min);
  input.style.setProperty("--fill", `${t * 100}%`);
}

function render() {
  if (!settings) return;
  queueMicrotask(() => document.body.dataset.view === "music" && renderNowPlaying());
  document.body.classList.toggle("off", !settings.enabled);
  $("enabled").setAttribute("aria-checked", String(settings.enabled));
  $("enabled-label").textContent = settings.enabled ? t("ON") : t("OFF");

  document.querySelectorAll("[data-toggle]").forEach((el) => {
    const on = !!getPath(settings, el.dataset.toggle);
    el.classList.toggle("on", on);
    el.setAttribute("aria-pressed", String(on));
    if (el.getAttribute("role") === "switch") el.setAttribute("aria-checked", String(on));
  });

  document.querySelectorAll("input[data-path]").forEach((el) => {
    if (document.activeElement !== el) el.value = getPath(settings, el.dataset.path);
    fill(el);
  });
  document.querySelectorAll(".knob").forEach(renderKnob);
  document.querySelectorAll("output[data-for]").forEach((out) => {
    const src = document.querySelector(`[data-path="${out.dataset.for}"]`);
    out.textContent = format(getPath(settings, out.dataset.for), src?.dataset.format);
  });

  $("ambience-extra").hidden = !settings.ambience.enabled;
  $("apps-state").textContent = settings.apps.enabled ? t("ON") : t("OFF");
  $("apps-pop").classList.toggle("off", !settings.apps.enabled);
  $("surround-panel").classList.toggle("surround-off", !settings.surround.enabled);

  renderEq();

  const profile = settings.correction.profile;
  const hp = $("hp-current");
  hp.textContent = "";
  if (profile) {
    const b = document.createElement("b");
    b.textContent = profile.name;
    hp.append(b, ` · ${profile.source}, ${profile.filters.length} filters`);
    hp.title = t("{name} — measured by {source}", { name: profile.name, source: profile.source });
  } else {
    hp.textContent = t("No headphones selected");
    hp.title = "";
  }
  $("hp-clear").disabled = !profile;

  const hrir = settings.surround.hrir;
  $("hrir-label").textContent = hrir.kind === "sofa"
    ? t("Head model: {name}", { name: hrir.path.split(/[\\/]/).pop() })
    : t("Head model: built-in");
  $("hrir-label").title = hrir.kind === "sofa" ? hrir.path : "";
}

function renderEq() {
  const gains = eqGains();
  if (eqBuiltFor !== gains.length) buildEq();
  document.querySelectorAll("[data-bands]").forEach((b) => b.classList.toggle("on", Number(b.dataset.bands) === gains.length));
  const eq = $("eq");
  eq.classList.toggle("off", !settings.eq.enabled);
  const ys = gains.map((g) => (1 - (g + EQ_RANGE) / (2 * EQ_RANGE)) * 100);
  eq.querySelectorAll(".band-dot").forEach((dot, i) => {
    dot.style.top = `calc(10px + (100% - 20px) * ${ys[i] / 100})`;
    dot.setAttribute("aria-valuenow", gains[i]);
    dot.setAttribute("aria-valuetext", format(gains[i], "db"));
    dot.nextElementSibling.textContent = format(gains[i], "db");
  });
  const xs = gains.map((_, i) => ((i + 0.5) * 1000) / gains.length);
  const graph = eq.querySelector(".graph");
  const curve = eqResponse(gains);
  graph.querySelector(".area").setAttribute("d",
    `M ${curve[0][0]} 50 ` + curve.map(([x, y]) => `L ${x.toFixed(1)} ${y.toFixed(2)}`).join(" ") + ` L ${curve[curve.length - 1][0]} 50 Z`);
  graph.querySelector(".stems").setAttribute("d", xs.map((x, i) => `M ${x} 50 V ${ys[i]}`).join(" "));

  // The arrow sits at the curve's average level.
  const mean = gains.reduce((a, g) => a + g, 0) / gains.length;
  const mark = $("level-mark");
  mark.style.top = `calc(32px + (100% - 42px) * ${(1 - (mean + EQ_RANGE) / (2 * EQ_RANGE))})`;
  mark.setAttribute("aria-valuenow", mean.toFixed(1));
  mark.setAttribute("aria-valuetext", format(mean, "db"));
}

/// Move every band by `delta` dB from `from`, as far as the ±range allows
/// without flattening the curve's shape.
function shiftEq(from, delta) {
  const lo = -EQ_RANGE - Math.min(...from);
  const hi = EQ_RANGE - Math.max(...from);
  const d = Math.round(Math.min(hi, Math.max(lo, delta)) * 2) / 2;
  const gains = eqGains();
  from.forEach((g, i) => { gains[i] = g + d; });
  settings.eq.enabled = true;
  edited();
  render();
  send();
}

function wireEqShift() {
  const area = $("eq-shift");
  const mark = $("level-mark");
  let start = null;
  area.addEventListener("pointerdown", (e) => {
    area.setPointerCapture(e.pointerId);
    start = { y: e.clientY, gains: [...eqGains()] };
    mark.focus({ preventScroll: true });
  });
  area.addEventListener("pointermove", (e) => {
    if (!start || !area.hasPointerCapture(e.pointerId)) return;
    const span = area.getBoundingClientRect().height - 42;
    shiftEq(start.gains, ((start.y - e.clientY) / span) * 2 * EQ_RANGE);
  });
  area.addEventListener("pointerup", () => { start = null; });
  area.addEventListener("dblclick", () => {
    const gains = [...eqGains()];
    shiftEq(gains, -gains.reduce((a, g) => a + g, 0) / gains.length);
  });
  mark.addEventListener("keydown", (e) => {
    const dir = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 }[e.key];
    if (!dir) return;
    e.preventDefault();
    shiftEq([...eqGains()], dir * 0.5);
  });
}

function renderPresetLabel() {
  $("preset-current").textContent = currentPreset ? presetLabel(currentPreset) : t("Custom");
  const p = presets.find((x) => x.name === currentPreset);
  const id = !p ? "i-sliders" : p.builtin ? PRESET_ICONS[p.name] ?? "i-preset" : "i-user";
  $("preset-icon").querySelector("use").setAttribute("href", `#${id}`);
}

/// Built-in preset names are translated for display; user presets show as typed.
const presetLabel = (name) => presets.find((p) => p.name === name)?.builtin ? t(name) : name;

function renderPresets() {
  renderPresetLabel();
  const list = $("preset-list");
  list.innerHTML = "";
  const groups = [
    ["Aurion Presets", presets.filter((p) => p.builtin)],
    ["My Presets", presets.filter((p) => !p.builtin)],
  ].filter(([title]) => presetFilter === "all" || title === "My Presets");

  for (const [title, items] of groups) {
    const head = document.createElement("li");
    head.className = "group";
    head.textContent = t(title);
    list.append(head);
    if (!items.length) {
      const li = document.createElement("li");
      li.className = "empty";
      li.textContent = t("None yet. Use ★ to save the current sound.");
      list.append(li);
    }
    for (const p of items) {
      const li = document.createElement("li");
      li.className = "item" + (p.name === currentPreset ? " on" : "");
      li.tabIndex = 0;
      li.setAttribute("role", "option");
      li.setAttribute("aria-selected", String(p.name === currentPreset));
      li.append(icon(p.builtin ? PRESET_ICONS[p.name] ?? "i-preset" : "i-user"));
      const name = document.createElement("span");
      name.textContent = p.builtin ? t(p.name) : p.name;
      li.append(name);
      if (editingPresets && !p.builtin) {
        const del = document.createElement("button");
        del.className = "del";
        del.textContent = t("Delete");
        del.addEventListener("click", (e) => { e.stopPropagation(); deletePreset(p.name); });
        li.append(del);
      }
      const pick = () => applyPreset(p.name);
      li.addEventListener("click", pick);
      li.addEventListener("keydown", (e) => { if (e.key === "Enter") pick(); });
      list.append(li);
    }
  }
  $("preset-edit").classList.toggle("on", editingPresets);
  $("preset-edit").textContent = editingPresets ? t("Done") : t("Edit");
}

let stickyUntil = 0;

/// Shows a warning; one from a user action stays for a few seconds instead of
/// being cleared by the next status poll.
function renderSearchIcon() {
  $("hp-query-clear").querySelector("use").setAttribute("href", $("hp-query").value ? "#i-close" : "#i-search");
}

function showWarning(text, fromPoll = false) {
  if (fromPoll && Date.now() < stickyUntil) return;
  if (!fromPoll && text) stickyUntil = Date.now() + 6000;
  const w = $("warning");
  w.textContent = text || "";
  w.title = text || "";
  w.hidden = !text;
}

function levelWidth(db) {
  if (db == null) return 0;
  return Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
}

async function poll() {
  if (document.visibilityState !== "visible") return;
  try {
    const s = await invoke("poll_status");
    // s.device is a diagnostic line: output "Name" (uid), 48000 Hz, ...
    const device = s.device?.match(/"([^"]*)"/)?.[1] ?? "";
    $("status-dot").className = `dot ${s.state}`;
    $("status").textContent =
      s.state === "running" ? t("Processing: {device}", { device })
      : s.state === "off" ? t("Off — your audio is untouched.")
      : t("Not running: {error}", { error: s.error ?? t("unknown error") });
    $("status").title = $("status").textContent;
    $("device-name").textContent = device || t("System default");
    $("restart").hidden = s.state !== "failed";
    $("update").hidden = !s.update;
    if (s.update) $("update").textContent = t("Update to {v}", { v: s.update.version });
    showWarning(s.warning, true);
    $("meter-in").style.width = `${levelWidth(s.input_db)}%`;
    $("meter-out").style.width = `${levelWidth(s.output_db)}%`;
    outDb = s.output_db ?? -90;
  } catch (e) {
    console.error(e);
  }
}

// ---- views ---------------------------------------------------------------
// The highlighted sidebar item and the title follow the 3D Surround panel when it is open, else the view.
function syncNav() {
  const active = !$("surround-panel").hidden ? document.querySelector('[data-nav-open="surround-open"]')
    : document.querySelector(`[data-nav="${document.body.dataset.view}"]`);
  document.querySelectorAll(".nav button").forEach((b) => b.classList.toggle("on", b === active));
  $("view-title").textContent = active.textContent;
}

function showView(view) {
  document.body.dataset.view = view;
  localStorage.setItem("view", view);
  syncNav();
  if (view === "music") { renderPlaylist(); renderNowPlaying(); }
}

// ---- popovers ------------------------------------------------------------

let openPop = null;

function closePop() {
  if (!openPop) return;
  openPop.pop.hidden = true;
  openPop.button?.setAttribute("aria-expanded", "false");
  openPop = null;
}

/// Opens `pop` under `button`, right-aligned to it, or across the window when `wide`.
function togglePop(pop, button, wide = false) {
  if (openPop?.pop === pop) return closePop();
  closePop();
  pop.hidden = false;
  const r = button.getBoundingClientRect();
  // Popovers with class "up" open above their button, anchored at its left.
  if (pop.classList.contains("up")) {
    const left = Math.max(8, r.left - 8);
    pop.style.top = "auto";
    pop.style.bottom = `${window.innerHeight - r.top + 10}px`;
    pop.style.left = `${left}px`;
    pop.style.right = "auto";
    pop.style.setProperty("--arrow", `${pop.offsetWidth - (r.left + r.width / 2 - left) - 7}px`);
    button.setAttribute("aria-expanded", "true");
    openPop = { pop, button };
    return;
  }
  const right = wide ? 16 : Math.max(8, window.innerWidth - r.right);
  pop.style.top = `${r.bottom + 10}px`;
  pop.style.right = `${right}px`;
  pop.style.left = wide ? "16px" : "auto";
  pop.style.setProperty("--arrow", `${window.innerWidth - right - (r.left + r.width / 2) - 7}px`);
  button.setAttribute("aria-expanded", "true");
  openPop = { pop, button };
  pop.querySelector("input")?.focus();
}

function openPresetMenu(open) {
  $("preset-menu").hidden = !open;
  $("preset-btn").setAttribute("aria-expanded", String(open));
  if (!open) editingPresets = false;
  else renderPresets();
}

// ---- presets -------------------------------------------------------------

async function applyPreset(name) {
  try {
    settings = await invoke("apply_preset", { name });
    currentPreset = name;
    render();
    renderPresets();
    openPresetMenu(false);
  } catch (e) {
    showWarning(String(e));
  }
}

async function deletePreset(name) {
  try {
    await invoke("delete_preset", { name });
    if (currentPreset === name) currentPreset = null;
    await reloadPresets();
  } catch (e) {
    showWarning(String(e));
  }
}

async function savePreset() {
  const name = $("preset-name").value.trim();
  if (!name) return;
  try {
    await invoke("save_preset", { name });
    $("preset-name").value = "";
    currentPreset = name;
    closePop();
    await reloadPresets();
  } catch (e) {
    showWarning(String(e));
  }
}

async function reloadPresets() {
  const state = await invoke("get_state");
  presets = state.presets;
  renderPresets();
}

// ---- per-app volume (macOS) ----------------------------------------------

let draggingApp = false;
addEventListener("pointerup", () => { draggingApp = false; });
addEventListener("pointercancel", () => { draggingApp = false; });

async function refreshApps() {
  const list = $("apps-list");
  if ($("apps-pop").hidden) return;
  // Don't rebuild the list under a slider being dragged (a click doesn't focus
  // a range input in WebKit, so focus can't tell).
  if (draggingApp) return;
  let apps;
  try {
    apps = await invoke("list_apps");
  } catch (e) {
    list.innerHTML = "";
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = String(e);
    list.append(li);
    return;
  }
  list.innerHTML = "";
  if (!apps.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = t("No app has played audio yet.");
    list.append(li);
  }
  for (const app of apps) {
    const li = document.createElement("li");
    li.classList.toggle("playing", app.playing);
    const head = document.createElement("div");
    head.className = "app-name";
    const avatar = document.createElement("span");
    avatar.className = "avatar";
    avatar.textContent = app.name.slice(0, 1).toUpperCase();
    const name = document.createElement("span");
    name.textContent = app.name;
    head.append(avatar, name);

    const row = document.createElement("label");
    row.className = "app-vol";
    const out = document.createElement("output");
    const input = document.createElement("input");
    Object.assign(input, { type: "range", min: 0, max: 100, step: 1 });
    input.setAttribute("aria-label", `${app.name} volume`);
    input.addEventListener("pointerdown", () => { draggingApp = true; });
    const volume = settings.apps.volumes[app.id] ?? app.volume;
    input.value = Math.round(volume * 100);
    out.textContent = input.value;
    fill(input);
    input.addEventListener("input", () => {
      out.textContent = input.value;
      fill(input);
      settings.apps.volumes[app.id] = Number(input.value) / 100;
      settings.apps.names[app.id] = app.name;
      // Moving a slider implies wanting per-app volume on.
      settings.apps.enabled = true;
      render();
      send();
    });
    row.append(icon("i-volume"), out, input);
    li.append(head, row);
    list.append(li);
  }
}

// ---- music player ----------------------------------------------------------
// The window plays the music itself; the system WebView plays it from its own
// process, which Aurion's capture includes, so every effect applies.
// Items: { path } for a file, { url, name, info } for a radio station.

const player = new Audio();
player.preload = "metadata";
let playlist = (() => { try { return JSON.parse(localStorage.getItem("playlist")) ?? []; } catch { return []; } })();
let track = Number(localStorage.getItem("playlist-track") ?? -1);
let shuffle = localStorage.getItem("playlist-shuffle") === "1";
let repeat = localStorage.getItem("playlist-repeat") ?? "off"; // off | all | one
let seeking = false;
let failures = 0;
let wantPlay = false; // the listener asked for playback (so a broken file may be skipped)
let radioResults = [];

const fileName = (p) => p.split(/[\\/]/).pop();
const trackTitle = (item) => item.url ? item.name : item.title || fileName(item.path).replace(/\.[^.]+$/, "");
const trackSub = (item) => item.url ? item.info || t("Internet radio")
  : item.artist ? [item.artist, item.album].filter(Boolean).join(" — ") : item.path.split(/[\\/]/).slice(-2, -1)[0] ?? "";

/// A small cover: the image when it loads, a note (or radio) symbol otherwise.
function thumb(src, radio = false) {
  const box = document.createElement("span");
  box.className = "thumb";
  box.append(icon(radio ? "i-radio" : "i-note"));
  if (src) {
    const img = document.createElement("img");
    img.alt = "";
    img.loading = "lazy";
    img.referrerPolicy = "no-referrer";
    img.addEventListener("error", () => img.remove());
    img.src = src;
    box.append(img);
  }
  return box;
}

/// Covers of playlist files, read one file at a time (the list may be long).
const artCache = new Map();
const artQueue = [];
let artBusy = false;
function loadArt(item, box) {
  artQueue.push([item, box]);
  if (!artBusy) nextArt();
}
async function nextArt() {
  const job = artQueue.shift();
  if (!job) { artBusy = false; return; }
  artBusy = true;
  const [item, box] = job;
  if (!artCache.has(item.path)) {
    try {
      const info = await invoke("track_info", { path: item.path });
      artCache.set(item.path, info.art ?? null);
      if (info.title && !item.title) { item.title = info.title; item.artist = info.artist; item.album = info.album; }
    } catch { artCache.set(item.path, null); }
  }
  const art = artCache.get(item.path);
  if (art && box.isConnected && !box.querySelector("img")) box.replaceWith(thumb(art));
  nextArt();
}

/// Three little bars that dance on the playing row.
function bars() {
  const b = document.createElement("i");
  b.className = "eqbars";
  b.append(document.createElement("i"), document.createElement("i"), document.createElement("i"));
  return b;
}

/// The Music view's header: cover, title, what is shaping the sound.
function renderNowPlaying() {
  const item = playlist[track] ?? (player.src && player.dataset.radio ? JSON.parse(player.dataset.radio) : null);
  const live = !!item?.url;
  $("mv-kicker").textContent = !item ? t("Nothing playing") : live ? t("Live radio") : t("Now playing");
  $("mv-kicker").classList.toggle("live-k", live);
  $("mv-title").textContent = item ? trackTitle(item) : t("No music");
  $("mv-sub").textContent = item ? trackSub(item) : t("Add music or pick a radio station");
  const chips = [];
  if (settings?.enabled) {
    if (settings.eq?.enabled) chips.push(`${t("Equalizer")} · ${$("preset-btn").textContent.trim()}`);
    // the tile's visible name; 3D Surround's sits outside its switch
    document.querySelectorAll(".effects .fx[aria-pressed='true']").forEach((fx) =>
      chips.push((fx.querySelector(".fx-label") ?? fx.parentElement.querySelector(".fx-label")).textContent.trim()));
    if (settings.correction?.enabled && settings.correction?.profile) chips.push(t("Headphone EQ"));
  }
  $("mv-chips").replaceChildren(...(chips.length ? chips : [t("Off — your audio is untouched.")]).map((c) => {
    const el = document.createElement("span");
    el.textContent = c;
    return el;
  }));
  document.querySelector(".view-music").classList.toggle("playing", !player.paused);
}

/// A level display for the Music view: bars shaped like the current EQ curve, moving with
/// Aurion's output level (the player's audio is not analysed, so this is not a spectrum).
let outDb = -90;
/// The power orb breathes with the output level: fast to rise, slow to fall, small in size.
let beat = 0;
let avgDb = -40;
const clamp01 = (x) => Math.max(0, Math.min(1, x));
function pulse() {
  // Mostly the peaks above the recent average (the beat), a little of the loudness itself.
  avgDb += (outDb - avgDb) * 0.02;
  const target = settings?.enabled && !document.hidden
    ? 0.3 * clamp01((outDb + 50) / 40) + 0.7 * clamp01((outDb - avgDb + 1) / 7) : 0;
  const next = beat + (target - beat) * (target > beat ? 0.22 : 0.05);
  if (Math.abs(next - beat) < 0.002) return;
  beat = next;
  $("enabled").style.setProperty("--beat", beat.toFixed(3));
}

function drawViz() {
  requestAnimationFrame(drawViz);
  pulse();
  if (document.body.dataset.view !== "music" || document.hidden) return;
  const c = $("mv-viz");
  const w = c.clientWidth, h = c.clientHeight, dpr = devicePixelRatio || 1;
  if (!w) return;
  if (c.width !== w * dpr) { c.width = w * dpr; c.height = h * dpr; }
  const g = c.getContext("2d");
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, w, h);
  const n = Math.max(24, Math.floor(w / 9));
  const eq = settings?.eq;
  const gains = eq?.thirty_one ? eq.gains_31_db : eq?.gains_db ?? [];
  const level = player.paused ? 0 : Math.max(0, Math.min(1, (outDb + 60) / 54));
  const now = performance.now() / 1000;
  const css = getComputedStyle(document.documentElement);
  const grad = g.createLinearGradient(0, 0, w, 0);
  grad.addColorStop(0, css.getPropertyValue("--ring-a").trim() || "#9d85ff");
  grad.addColorStop(0.5, css.getPropertyValue("--ring-b").trim() || "#d06bff");
  grad.addColorStop(1, css.getPropertyValue("--ring-c").trim() || "#3fd0ff");
  g.fillStyle = grad;
  const bw = w / n;
  drawViz.h ??= [];
  for (let i = 0; i < n; i++) {
    const at = gains.length ? gains[Math.min(gains.length - 1, Math.floor((i / n) * gains.length))] : 0;
    const shape = 0.55 + (eq?.enabled ? at / 24 : 0);
    const wobble = 0.55 + 0.45 * Math.sin(now * (2.1 + (i % 7) * 0.37) + i * 1.7) * Math.sin(now * 1.3 + i * 0.6);
    const target = 0.06 + level * shape * wobble;
    const prev = drawViz.h[i] ?? 0.06;
    const v = prev + (target - prev) * (target > prev ? 0.35 : 0.08);
    drawViz.h[i] = v;
    const bh = Math.max(3, v * h);
    g.globalAlpha = 0.35 + 0.65 * v;
    g.beginPath();
    g.roundRect(i * bw + 1.5, h - bh, bw - 3, bh, 2);
    g.fill();
  }
  g.globalAlpha = 1;
}

function showArt(src) {
  for (const img of [$("np-art"), $("mv-art")]) {
    img.hidden = !src;
    if (src) img.src = src;
    else img.removeAttribute("src");
  }
  if ("mediaSession" in navigator && navigator.mediaSession.metadata) {
    navigator.mediaSession.metadata.artwork = src ? [{ src }] : [];
  }
}
const clock = (s) => (Number.isFinite(s) ? `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}` : "0:00");

function savePlaylist() {
  localStorage.setItem("playlist", JSON.stringify(playlist));
  localStorage.setItem("playlist-track", String(track));
  localStorage.setItem("playlist-shuffle", shuffle ? "1" : "0");
  localStorage.setItem("playlist-repeat", repeat);
}

function playItem(item, autoplay = true) {
  player.src = item.url ?? window.__TAURI__.core.convertFileSrc(item.path);
  wantPlay = autoplay;
  if (autoplay) player.play().catch((e) => showWarning(t("Cannot play {title}: {e}", { title: trackTitle(item), e: e.message ?? e })));
  if ("mediaSession" in navigator) {
    navigator.mediaSession.metadata = new MediaMetadata({ title: trackTitle(item), artist: trackSub(item), album: "Aurion" });
  }
  $("np-art").addEventListener("error", () => showArt(null), { once: true });
  showArt(item.url ? item.icon : null);
  if (item.path) {
    // Title, artist and cover from the file's tags; remember the text for the list.
    invoke("track_info", { path: item.path }).then((info) => {
      if (info.title) item.title = info.title;
      if (info.artist) item.artist = info.artist;
      if (info.album) item.album = info.album;
      savePlaylist();
      if (player.src !== window.__TAURI__.core.convertFileSrc(item.path)) return; // moved on
      if (info.art) artCache.set(item.path, info.art);
      showArt(info.art);
      if ("mediaSession" in navigator) {
        navigator.mediaSession.metadata = new MediaMetadata({
          title: trackTitle(item), artist: item.artist ?? "", album: item.album ?? "", artwork: info.art ? [{ src: info.art }] : [],
        });
      }
      renderPlayer();
    }).catch((e) => console.error("track info", e));
  }
  renderPlayer();
}

function loadTrack(i, autoplay = true) {
  if (i < 0 || i >= playlist.length) return;
  track = i;
  delete player.dataset.radio;
  savePlaylist();
  playItem(playlist[i], autoplay);
}

function nextTrack(auto = false) {
  if (!playlist.length) return;
  if (auto && repeat === "one" && track >= 0) { player.currentTime = 0; player.play(); return; }
  let i;
  if (shuffle && playlist.length > 1) {
    do i = Math.floor(Math.random() * playlist.length); while (i === track);
  } else {
    i = track + 1;
    if (i >= playlist.length) {
      if (auto && repeat === "off") { player.pause(); renderPlayer(); return; }
      i = 0;
    }
  }
  loadTrack(i);
}

function prevTrack() {
  if (!playlist.length) return;
  if (player.currentTime > 3) { player.currentTime = 0; return; }
  loadTrack(track > 0 ? track - 1 : playlist.length - 1);
}

function togglePlay() {
  if (!player.src) {
    if (playlist.length) loadTrack(Math.max(0, track));
    else showView("music");
    return;
  }
  wantPlay = player.paused;
  if (player.paused) player.play().catch((e) => showWarning(t("Cannot play: {e}", { e: e.message ?? e })));
  else player.pause();
}

function addToPlaylist(items) {
  const known = new Set(playlist.map((x) => x.path ?? x.url));
  const fresh = items.filter((x) => !known.has(x.path ?? x.url));
  playlist.push(...fresh);
  savePlaylist();
  renderPlaylist();
  renderPlayer();
  return fresh.length;
}

async function addFiles(directory) {
  try {
    const picked = await invoke("plugin:dialog|open", {
      options: directory
        ? { directory: true, multiple: true }
        : { multiple: true, filters: [{ name: "Audio", extensions: ["mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "caf", "mp4", "ogg", "oga", "opus", "webm"] }] },
    });
    if (!picked) return;
    const paths = await invoke("audio_files", { paths: [].concat(picked) });
    if (!paths.length) { showWarning(t("No audio files there.")); return; }
    const start = playlist.length;
    addToPlaylist(paths.map((path) => ({ path })));
    if (player.paused && !player.src) loadTrack(start);
  } catch (e) {
    showWarning(t("Could not add files: {e}", { e }));
  }
}

function removeTrack(i) {
  playlist.splice(i, 1);
  if (i === track) { player.pause(); player.removeAttribute("src"); player.load(); track = -1; }
  else if (i < track) track -= 1;
  savePlaylist();
  renderPlaylist();
  renderPlayer();
}

function renderPlayer() {
  const item = playlist[track] ?? (player.src && player.dataset.radio ? JSON.parse(player.dataset.radio) : null);
  const live = !!item?.url;
  $("np-title").textContent = item ? trackTitle(item) : t("No music");
  $("np-title").title = $("np-title").textContent;
  $("np-sub").innerHTML = "";
  if (live) {
    const tag = document.createElement("span");
    tag.className = "live";
    tag.textContent = "LIVE";
    $("np-sub").append(tag, ` ${trackSub(item)}`);
  } else {
    $("np-sub").textContent = item ? `${trackSub(item)} · ${track + 1} of ${playlist.length}`
      : playlist.length ? t("{n} in the playlist", { n: playlist.length }) : t("Add music or pick a radio station");
  }
  $("pl-play").querySelector("use").setAttribute("href", player.paused ? "#i-play" : "#i-pause");
  $("pl-play").setAttribute("aria-label", player.paused ? t("Play") : t("Pause"));
  $("pl-prev").disabled = $("pl-next").disabled = playlist.length < 2;
  $("pl-seek").disabled = live || !player.src;
  $("pl-time").hidden = $("pl-dur").hidden = live;
  $("pl-shuffle").setAttribute("aria-pressed", String(shuffle));
  $("pl-repeat").setAttribute("aria-pressed", String(repeat !== "off"));
  $("pl-repeat").setAttribute("aria-label", t({ off: "Repeat: off", all: "Repeat: all", one: "Repeat: one" }[repeat]));
  $("pl-repeat").querySelector("use").setAttribute("href", repeat === "one" ? "#i-repeat-one" : "#i-repeat");
  if (document.body.dataset.view === "music") { renderPlaylist(); renderNowPlaying(); }
}

function renderPlaylist() {
  const list = $("pl-list");
  list.innerHTML = "";
  if (!playlist.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = t("Add audio files or a folder, or pick a station under Radio. Everything you play goes through Aurion's effects.");
    list.append(li);
    return;
  }
  playlist.forEach((item, i) => {
    const li = document.createElement("li");
    li.classList.toggle("on", i === track);
    li.classList.toggle("playing", i === track && !player.paused);
    const num = document.createElement("span");
    num.className = "num";
    num.textContent = String(i + 1);
    num.append(bars());
    const label = document.createElement("span");
    label.className = "t";
    const name = document.createElement("b");
    name.textContent = trackTitle(item);
    const small = document.createElement("small");
    small.textContent = item.url ? item.info || t("Internet radio") : trackSub(item);
    label.append(name, small);
    const kind = document.createElement("span");
    kind.className = "kind";
    kind.textContent = item.url ? t("Radio") : (item.path.split(".").pop() || "").toUpperCase();
    const cover = thumb(item.url ? item.icon : artCache.get(item.path), !!item.url);
    if (item.path && !artCache.has(item.path)) loadArt(item, cover);
    const x = document.createElement("button");
    x.className = "x";
    x.setAttribute("aria-label", t("Remove {title}", { title: trackTitle(item) }));
    x.append(icon("i-close"));
    x.addEventListener("click", (e) => { e.stopPropagation(); removeTrack(i); });
    li.append(num, cover, label, kind, x);
    li.addEventListener("click", () => (i === track && player.src ? togglePlay() : loadTrack(i)));
    li.title = item.path ?? item.url;
    list.append(li);
  });
}

let radioTimer;
async function searchRadio() {
  const list = $("radio-list");
  const q = $("radio-q").value;
  list.innerHTML = `<li class="empty">${t("Searching…")}</li>`;
  try {
    radioResults = await invoke("search_radio", { query: q });
  } catch (e) {
    list.innerHTML = "";
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = t("Could not reach the station list: {e}", { e });
    list.append(li);
    return;
  }
  if (q !== $("radio-q").value) return; // a newer search is on its way
  list.innerHTML = "";
  if (!radioResults.length) list.innerHTML = `<li class="empty">${t("No stations found.")}</li>`;
  for (const s of radioResults) {
    const li = document.createElement("li");
    const label = document.createElement("span");
    label.className = "t";
    label.textContent = s.name;
    const small = document.createElement("small");
    small.textContent = s.info;
    label.append(small);
    const add = document.createElement("button");
    add.className = "add";
    add.title = t("Keep in the playlist");
    add.setAttribute("aria-label", t("Add {name} to the playlist", { name: s.name }));
    add.append(icon("i-plus"));
    add.addEventListener("click", (e) => {
      e.stopPropagation();
      if (addToPlaylist([{ url: s.url, name: s.name, info: s.info, icon: s.icon }])) showWarning(t("{name} added to the playlist.", { name: s.name }));
    });
    li.append(thumb(s.icon, true), label, add);
    li.title = s.url;
    li.addEventListener("click", () => {
      const at = playlist.findIndex((x) => x.url === s.url);
      if (at >= 0) return loadTrack(at);
      // Not kept: play it without touching the playlist.
      track = -1;
      const station = { url: s.url, name: s.name, info: s.info, icon: s.icon };
      player.dataset.radio = JSON.stringify(station);
      playItem(station);
    });
    list.append(li);
  }
}

function showPlTab(tab) {
  document.querySelectorAll("[data-pl-tab]").forEach((b) => b.classList.toggle("on", b.dataset.plTab === tab));
  $("pl-list").hidden = tab !== "list";
  $("pl-list-tools").hidden = tab !== "list";
  $("radio-pane").hidden = tab !== "radio";
  if (tab === "radio") {
    $("radio-q").focus();
    if (!radioResults.length) searchRadio();
  }
}

function wirePlayer() {
  $("pl-btn").addEventListener("click", () => showView("music"));
  $("pl-play").addEventListener("click", togglePlay);
  $("pl-next").addEventListener("click", () => nextTrack());
  $("pl-prev").addEventListener("click", prevTrack);
  $("pl-shuffle").addEventListener("click", () => { shuffle = !shuffle; savePlaylist(); renderPlayer(); });
  $("pl-repeat").addEventListener("click", () => {
    repeat = { off: "all", all: "one", one: "off" }[repeat];
    savePlaylist();
    renderPlayer();
  });
  $("pl-add").addEventListener("click", () => addFiles(false));
  $("pl-add-folder").addEventListener("click", () => addFiles(true));
  $("pl-clear").addEventListener("click", () => {
    playlist = [];
    track = -1;
    delete player.dataset.radio;
    player.pause();
    player.removeAttribute("src");
    player.load();
    savePlaylist();
    renderPlaylist();
    renderPlayer();
  });
  document.querySelectorAll("[data-pl-tab]").forEach((b) => b.addEventListener("click", () => showPlTab(b.dataset.plTab)));
  $("radio-q").addEventListener("input", () => { clearTimeout(radioTimer); radioTimer = setTimeout(searchRadio, 350); });

  const seek = $("pl-seek");
  seek.addEventListener("input", () => {
    seeking = true;
    $("pl-time").textContent = clock((seek.value / 1000) * player.duration);
    fill(seek);
  });
  seek.addEventListener("change", () => {
    if (Number.isFinite(player.duration)) player.currentTime = (seek.value / 1000) * player.duration;
    seeking = false;
  });

  player.addEventListener("timeupdate", () => {
    if (seeking || !Number.isFinite(player.duration)) return;
    seek.value = Math.round((player.currentTime / player.duration) * 1000);
    $("pl-time").textContent = clock(player.currentTime);
    fill(seek);
  });
  player.addEventListener("durationchange", () => { $("pl-dur").textContent = clock(player.duration); });
  player.addEventListener("play", renderPlayer);
  player.addEventListener("pause", renderPlayer);
  player.addEventListener("playing", () => { failures = 0; });
  player.addEventListener("ended", () => nextTrack(true));
  player.addEventListener("error", () => {
    const item = playlist[track];
    showWarning(t("Cannot play {title}.", { title: item ? trackTitle(item) : t("this stream") }));
    // Skip a broken file, but stop once every item has failed in a row.
    if (wantPlay && item && !item.url && ++failures < playlist.length) nextTrack(true);
    renderPlayer();
  });

  if ("mediaSession" in navigator) {
    navigator.mediaSession.setActionHandler("play", togglePlay);
    navigator.mediaSession.setActionHandler("pause", togglePlay);
    navigator.mediaSession.setActionHandler("nexttrack", () => nextTrack());
    navigator.mediaSession.setActionHandler("previoustrack", prevTrack);
  }

  // Pick up where the last session left off, without starting to play.
  try {
    if (track >= 0 && track < playlist.length) loadTrack(track, false);
  } catch (e) {
    console.error("could not restore the last track", e);
  }
  fill(seek);
  renderPlayer();
}

// ---- headphones ----------------------------------------------------------

async function search(query) {
  const list = $("hp-results");
  if (query.trim().length < 2) {
    list.hidden = true;
    return;
  }
  list.hidden = false;
  list.innerHTML = `<li class='muted'>${t("Searching…")}</li>`;
  try {
    const { hits, stale } = await invoke("search_headphones", { query });
    list.innerHTML = "";
    if (stale) showWarning(t("Offline: the headphone list may be out of date."));
    if (!hits.length) {
      list.innerHTML = `<li class='muted'>${t("No match. Try fewer words.")}</li>`;
      return;
    }
    for (const entry of hits) {
      const li = document.createElement("li");
      li.tabIndex = 0;
      li.textContent = entry.name + " ";
      const small = document.createElement("small");
      small.textContent = entry.rig ? `${entry.source} on ${entry.rig}` : entry.source;
      li.append(small);
      const pick = () => selectHeadphones(entry);
      li.addEventListener("click", pick);
      li.addEventListener("keydown", (e) => { if (e.key === "Enter") pick(); });
      list.append(li);
    }
  } catch (e) {
    list.innerHTML = "";
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = t("Search failed: {e}", { e });
    list.append(li);
  }
}

async function selectHeadphones(entry) {
  $("hp-results").innerHTML = `<li class='muted'>${t("Downloading profile…")}</li>`;
  try {
    settings = await invoke("select_headphones", { entry });
    $("hp-results").hidden = true;
    $("hp-query").value = "";
    edited();
    render();
  } catch (e) {
    $("hp-results").innerHTML = "";
    showWarning(t("Could not load that profile: {e}", { e }));
  }
}

async function chooseHrir() {
  try {
    const path = await invoke("plugin:dialog|open", {
      options: { multiple: false, directory: false, filters: [{ name: "SOFA HRTF", extensions: ["sofa"] }] },
    });
    if (!path) return;
    settings = await invoke("set_hrir", { path });
    edited();
    render();
  } catch (e) {
    showWarning(t("Could not use that file: {e}", { e }));
  }
}

// ---- setup ---------------------------------------------------------------

/// (Re)build the EQ graph for the current mode (10 or 31 bands).
function buildEq() {
  const eq = $("eq");
  const freqs = eqFreqs();
  eq.innerHTML = "";
  eqBuiltFor = freqs.length;
  eq.style.gridTemplateColumns = `repeat(${freqs.length}, minmax(0, 1fr))`;
  eq.classList.toggle("dense", freqs.length > 10);
  freqs.forEach((label, i) => {
    const f = document.createElement("span");
    f.className = "freq";
    // With 31 bands only every third label fits.
    f.textContent = freqs.length > 10 && i % 3 !== 0 ? "" : `${label}Hz`;
    f.style.gridColumn = String(i + 1);
    eq.append(f);
  });

  const graph = document.createElementNS(SVG_NS, "svg");
  graph.classList.add("graph");
  graph.setAttribute("viewBox", "0 0 1000 100");
  graph.setAttribute("preserveAspectRatio", "none");
  const half = 500 / freqs.length;
  graph.innerHTML = `<path class="area"/><line class="zero" x1="${half}" y1="50" x2="${1000 - half}" y2="50" vector-effect="non-scaling-stroke"/><path class="stem stems"/>`;
  eq.append(graph);

  const setGain = (i, g) => {
    eqGains()[i] = Math.round(Math.min(EQ_RANGE, Math.max(-EQ_RANGE, g)) * 2) / 2;
    settings.eq.enabled = true;
    edited();
    render();
    send();
  };

  freqs.forEach((label, i) => {
    const col = document.createElement("div");
    col.className = "col";
    col.style.gridColumn = String(i + 1);
    const dot = document.createElement("span");
    dot.className = "band-dot";
    dot.tabIndex = 0;
    dot.setAttribute("role", "slider");
    dot.setAttribute("aria-label", `${label} Hz`);
    dot.setAttribute("aria-valuemin", -EQ_RANGE);
    dot.setAttribute("aria-valuemax", EQ_RANGE);
    const tip = document.createElement("span");
    tip.className = "band-tip";
    col.append(dot, tip);
    eq.append(col);

    // Drag anywhere in the band's column; the dot follows the pointer.
    const fromY = (y) => {
      const r = col.getBoundingClientRect();
      const t = (y - r.top - 10) / (r.height - 20);
      return EQ_RANGE - t * 2 * EQ_RANGE;
    };
    col.addEventListener("pointerdown", (e) => {
      col.setPointerCapture(e.pointerId);
      dot.classList.add("drag");
      dot.focus({ preventScroll: true });
      setGain(i, fromY(e.clientY));
    });
    col.addEventListener("pointermove", (e) => {
      if (col.hasPointerCapture(e.pointerId)) setGain(i, fromY(e.clientY));
    });
    col.addEventListener("pointerup", () => dot.classList.remove("drag"));
    col.addEventListener("dblclick", () => setGain(i, 0));
    dot.addEventListener("keydown", (e) => {
      const dir = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 }[e.key];
      if (!dir) return;
      e.preventDefault();
      setGain(i, eqGains()[i] + dir * 0.5);
    });
  });
}

function wireControls() {
  document.querySelectorAll(".knob").forEach(buildKnob);
  wireEqShift();
  wirePlayer();
  requestAnimationFrame(drawViz);

  document.querySelectorAll("input[data-path]").forEach((el) => {
    el.addEventListener("input", () => {
      setPath(settings, el.dataset.path, Number(el.value));
      // Moving the boost slider implies wanting the boost on.
      if (el.dataset.path === "boost.amount") settings.boost.enabled = true;
      edited();
      render();
      send();
    });
  });

  document.querySelectorAll("[data-toggle]").forEach((el) => {
    const toggle = () => {
      setPath(settings, el.dataset.toggle, !getPath(settings, el.dataset.toggle));
      edited();
      render();
      send(true);
    };
    el.addEventListener("click", toggle);
    if (el.tabIndex === 0 && el.tagName !== "BUTTON") {
      el.addEventListener("keydown", (e) => {
        if (e.target === el && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); toggle(); }
      });
    }
  });

  $("enabled").addEventListener("click", () => {
    settings.enabled = !settings.enabled;
    render();
    send(true);
  });
  $("restart").addEventListener("click", () => invoke("restart_engine"));
  $("update").addEventListener("click", () => invoke("open_update"));

  document.querySelectorAll("[data-bands]").forEach((b) => b.addEventListener("click", () => {
    settings.eq.thirty_one = b.dataset.bands === "31";
    edited();
    render();
    send(true);
  }));

  $("fx-reset").addEventListener("click", () => {
    // Mirrors the engine's Settings::default(); the HRIR choice and the master switch stay.
    Object.assign(settings, {
      bass: { enabled: false, amount: 6 },
      fidelity: { enabled: false, amount: 4 },
      pitch: { enabled: false, amount: -2 },
      width: { enabled: false, amount: 1.5 },
      ambience: { enabled: false, mix: 0.18, decay_s: 1.2, size: 0.6 },
      night_mode: false,
    });
    Object.assign(settings.surround, { enabled: false, intensity: 1 });
    edited();
    render();
    send(true);
  });

  $("eq-flat").addEventListener("click", () => {
    eqGains().fill(0);
    edited();
    render();
    send(true);
  });

  $("preset-btn").addEventListener("click", (e) => { e.stopPropagation(); closePop(); openPresetMenu(true); });
  $("preset-close").addEventListener("click", () => openPresetMenu(false));
  $("preset-edit").addEventListener("click", () => { editingPresets = !editingPresets; renderPresets(); });
  document.querySelectorAll(".seg button").forEach((b) => b.addEventListener("click", () => {
    presetFilter = b.dataset.filter;
    document.querySelectorAll(".seg button").forEach((x) => x.classList.toggle("on", x === b));
    renderPresets();
  }));

  $("preset-save").addEventListener("click", (e) => { e.stopPropagation(); togglePop($("save-pop"), $("preset-save")); });
  $("save-ok").addEventListener("click", savePreset);
  $("save-cancel").addEventListener("click", closePop);
  $("preset-name").addEventListener("keydown", (e) => { if (e.key === "Enter") savePreset(); });

  $("hp-info").addEventListener("click", (e) => { e.stopPropagation(); togglePop($("info-pop"), $("hp-info")); });
  $("output-btn").addEventListener("click", (e) => { e.stopPropagation(); togglePop($("output-pop"), $("output-btn")); });
  $("menu-btn").addEventListener("click", (e) => { e.stopPropagation(); togglePop($("menu-pop"), $("menu-btn")); });
  $("apps-btn").addEventListener("click", (e) => {
    e.stopPropagation();
    togglePop($("apps-pop"), $("apps-btn"));
    refreshApps();
  });

  // Clicks outside close whatever is open; clicks inside a popover don't.
  document.querySelectorAll(".popover, #preset-menu").forEach((p) => p.addEventListener("click", (e) => e.stopPropagation()));
  document.addEventListener("click", () => { closePop(); openPresetMenu(false); });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") { closePop(); openPresetMenu(false); }
  });
  window.addEventListener("resize", closePop);

  $("hp-query").addEventListener("input", () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => search($("hp-query").value), 250);
    renderSearchIcon();
  });
  $("hp-query-clear").addEventListener("click", () => {
    $("hp-query").value = "";
    search("");
    renderSearchIcon();
  });
  $("hp-query").addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); $("hp-query-clear").click(); } });
  $("hp-clear").addEventListener("click", async () => {
    settings = await invoke("clear_headphones");
    edited();
    render();
  });

  // Sidebar: views switch by body[data-view]; the other items open their panel.
  new MutationObserver(syncNav).observe($("surround-panel"), { attributes: true, attributeFilter: ["hidden"] });
  document.querySelectorAll("[data-nav]").forEach((b) => b.addEventListener("click", () => {
    $("surround-panel").hidden = true;
    showView(b.dataset.nav);
  }));
  document.querySelectorAll("[data-nav-open]").forEach((b) => b.addEventListener("click", (e) => {
    e.stopPropagation();
    $(b.dataset.navOpen).click();
  }));
  showView(["eq", "music"].includes(localStorage.getItem("view")) ? localStorage.getItem("view") : "sound");
  $("side-power").addEventListener("click", () => $("enabled").click());

  $("surround-open").addEventListener("click", (e) => { e.stopPropagation(); $("surround-panel").hidden = false; });
  $("surround-name").addEventListener("click", () => document.querySelector(".fx-3d").click());
  $("surround-done").addEventListener("click", () => { $("surround-panel").hidden = true; });
  $("hrir-choose").addEventListener("click", chooseHrir);
  $("hrir-default").addEventListener("click", async () => {
    settings = await invoke("set_hrir", { path: null });
    edited();
    render();
  });

  $("in-dock").addEventListener("change", async () => {
    try {
      await invoke("set_in_dock", { visible: $("in-dock").checked });
    } catch (e) {
      $("in-dock").checked = !$("in-dock").checked;
      showWarning(t("Could not change the Dock icon: {e}", { e }));
    }
  });
  // Language: "auto" follows the system; a change reloads so every string is redrawn.
  const langSel = $("lang");
  langSel.append(new Option(t("Automatic"), "auto"), ...Object.entries(LANGS).map(([code, name]) => new Option(name, code)));
  langSel.value = langSetting();
  langSel.addEventListener("change", () => {
    localStorage.setItem("lang", langSel.value);
    location.reload();
  });
  $("theme").value = savedTheme();
  $("theme").addEventListener("change", () => {
    localStorage.setItem("theme", $("theme").value);
    applyTheme($("theme").value);
  });
  $("autostart").addEventListener("change", async () => {
    try {
      await invoke($("autostart").checked ? "plugin:autostart|enable" : "plugin:autostart|disable");
    } catch (e) {
      showWarning(t("Launch at login: {e}", { e }));
      $("autostart").checked = !$("autostart").checked;
    }
  });
}

// Menu-bar strings live in Rust; send their translations once.
const TRAY_STRINGS = ["Aurion On", "Presets", "Open Aurion…", "Check for Updates…", "Update Available: {v}…",
  "Quit Aurion", "Aurion {v} is the latest version.", "Aurion is up to date", "Could not check for updates: {e}"];

async function init() {
  await i18nReady;
  translateDom();
  Object.assign($("side-power").dataset, { on: t("ON"), off: t("OFF") });
  invoke("set_labels", { labels: Object.fromEntries(TRAY_STRINGS.map((k) => [k, t(k)])) }).catch(() => {});
  wireControls();
  const state = await invoke("get_state");
  settings = state.settings;
  presets = state.presets;
  $("shortcut").textContent = state.shortcut.replace("CmdOrCtrl", "⌘").replace("Alt", "⌥").replace("Shift", "⇧").replaceAll("+", "");
  $("apps-btn").hidden = !state.apps_supported;
  $("dock-row").hidden = state.in_dock == null;
  $("in-dock").checked = !!state.in_dock;
  renderPresets();
  render();
  try {
    $("autostart").checked = await invoke("plugin:autostart|is_enabled");
  } catch (e) {
    $("autostart").disabled = true;
  }
  await listen("settings-changed", (event) => {
    settings = event.payload;
    edited();
    render();
  });
  poll();
  setInterval(poll, 150);
  setInterval(refreshApps, 1500);
}

init().catch((e) => {
  $("status").textContent = t("Failed to start the window: {e}", { e });
});
