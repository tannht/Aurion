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
      showWarning(`Could not apply settings: ${e}`);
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

  let start = null;
  el.addEventListener("pointerdown", (e) => {
    e.stopPropagation();
    start = { y: e.clientY, value: getPath(settings, path) };
    el.dataset.dragged = "";
    el.setPointerCapture(e.pointerId);
  });
  el.addEventListener("pointermove", (e) => {
    if (!start) return;
    const dy = start.y - e.clientY;
    if (Math.abs(dy) > 2) el.dataset.dragged = "1";
    set(start.value + (dy / 160) * (max - min));
  });
  el.addEventListener("pointerup", () => { start = null; });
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
  document.body.classList.toggle("off", !settings.enabled);
  $("enabled").setAttribute("aria-checked", String(settings.enabled));
  $("enabled-label").textContent = settings.enabled ? "ON" : "OFF";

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
  $("apps-state").textContent = settings.apps.enabled ? "ON" : "OFF";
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
    hp.title = `${profile.name} — measured by ${profile.source}`;
  } else {
    hp.textContent = "No headphones selected";
    hp.title = "";
  }
  $("hp-clear").disabled = !profile;

  const hrir = settings.surround.hrir;
  $("hrir-label").textContent = hrir.kind === "sofa"
    ? `Head model: ${hrir.path.split(/[\\/]/).pop()}`
    : "Head model: built-in";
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
  graph.querySelector(".area").setAttribute("d",
    `M ${xs[0]} 50 ` + xs.map((x, i) => `L ${x} ${ys[i]}`).join(" ") + ` L ${xs[xs.length - 1]} 50 Z`);
  graph.querySelector(".stems").setAttribute("d", xs.map((x, i) => `M ${x} 50 V ${ys[i]}`).join(" "));
}

function renderPresetLabel() {
  $("preset-current").textContent = currentPreset ?? "Custom";
  const p = presets.find((x) => x.name === currentPreset);
  const id = !p ? "i-sliders" : p.builtin ? PRESET_ICONS[p.name] ?? "i-preset" : "i-user";
  $("preset-icon").querySelector("use").setAttribute("href", `#${id}`);
}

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
    head.textContent = title;
    list.append(head);
    if (!items.length) {
      const li = document.createElement("li");
      li.className = "empty";
      li.textContent = "None yet. Use ★ to save the current sound.";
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
      name.textContent = p.name;
      li.append(name);
      if (editingPresets && !p.builtin) {
        const del = document.createElement("button");
        del.className = "del";
        del.textContent = "Delete";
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
  $("preset-edit").textContent = editingPresets ? "Done" : "Edit";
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
    const device = s.device ? s.device.split(",")[0] : "";
    $("status-dot").className = `dot ${s.state}`;
    $("status").textContent =
      s.state === "running" ? `Processing: ${device}`
      : s.state === "off" ? "Off — your audio is untouched."
      : `Not running: ${s.error ?? "unknown error"}`;
    $("status").title = $("status").textContent;
    $("device-name").textContent = device || "System default";
    $("restart").hidden = s.state !== "failed";
    showWarning(s.warning, true);
    $("meter-in").style.width = `${levelWidth(s.input_db)}%`;
    $("meter-out").style.width = `${levelWidth(s.output_db)}%`;
    $("level-mark").style.top = `calc(32px + (100% - 42px) * ${1 - levelWidth(s.output_db) / 100})`;
  } catch (e) {
    console.error(e);
  }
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

async function refreshApps() {
  const list = $("apps-list");
  if ($("apps-pop").hidden) return;
  // Don't rebuild the list under a slider being dragged.
  if (list.contains(document.activeElement) && document.activeElement.type === "range") return;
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
    li.textContent = "No app has played audio yet.";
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

// ---- headphones ----------------------------------------------------------

async function search(query) {
  const list = $("hp-results");
  if (query.trim().length < 2) {
    list.hidden = true;
    return;
  }
  list.hidden = false;
  list.innerHTML = "<li class='muted'>Searching…</li>";
  try {
    const { hits, stale } = await invoke("search_headphones", { query });
    list.innerHTML = "";
    if (stale) showWarning("Offline: the headphone list may be out of date.");
    if (!hits.length) {
      list.innerHTML = "<li class='muted'>No match. Try fewer words.</li>";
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
    li.textContent = `Search failed: ${e}`;
    list.append(li);
  }
}

async function selectHeadphones(entry) {
  $("hp-results").innerHTML = "<li class='muted'>Downloading profile…</li>";
  try {
    settings = await invoke("select_headphones", { entry });
    $("hp-results").hidden = true;
    $("hp-query").value = "";
    edited();
    render();
  } catch (e) {
    $("hp-results").innerHTML = "";
    showWarning(`Could not load that profile: ${e}`);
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
    showWarning(`Could not use that file: ${e}`);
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

  document.querySelectorAll("[data-bands]").forEach((b) => b.addEventListener("click", () => {
    settings.eq.thirty_one = b.dataset.bands === "31";
    edited();
    render();
    send(true);
  }));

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

  $("surround-open").addEventListener("click", (e) => { e.stopPropagation(); $("surround-panel").hidden = false; });
  $("surround-name").addEventListener("click", () => document.querySelector(".fx-3d").click());
  $("surround-done").addEventListener("click", () => { $("surround-panel").hidden = true; });
  $("hrir-choose").addEventListener("click", chooseHrir);
  $("hrir-default").addEventListener("click", async () => {
    settings = await invoke("set_hrir", { path: null });
    edited();
    render();
  });

  $("autostart").addEventListener("change", async () => {
    try {
      await invoke($("autostart").checked ? "plugin:autostart|enable" : "plugin:autostart|disable");
    } catch (e) {
      showWarning(`Launch at login: ${e}`);
      $("autostart").checked = !$("autostart").checked;
    }
  });
}

async function init() {
  wireControls();
  const state = await invoke("get_state");
  settings = state.settings;
  presets = state.presets;
  $("shortcut").textContent = state.shortcut.replace("CmdOrCtrl", "⌘").replace("Alt", "⌥").replace("Shift", "⇧").replaceAll("+", "");
  $("apps-btn").hidden = !state.apps_supported;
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
  $("status").textContent = `Failed to start the window: ${e}`;
});
