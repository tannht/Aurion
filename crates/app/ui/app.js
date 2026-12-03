// Aurion control window. Talks to the Rust side through Tauri commands; the Rust
// side owns the settings and answers every change with the applied (sanitized)
// settings, which are then rendered.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const EQ_FREQS = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];

let settings = null;
let presets = [];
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
    default: return String(value);
  }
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
  else sendTimer = setTimeout(go, 40); // coalesce slider drags
}

// ---- rendering -----------------------------------------------------------

function render() {
  if (!settings) return;
  $("enabled").checked = settings.enabled;

  document.querySelectorAll("[data-path]").forEach((el) => {
    const v = getPath(settings, el.dataset.path);
    if (el.type === "checkbox") el.checked = !!v;
    else if (document.activeElement !== el) el.value = v;
    const out = document.querySelector(`output[data-for="${el.dataset.path}"]`);
    if (out) out.textContent = format(v, el.dataset.format);
  });

  document.querySelectorAll(".eq input").forEach((el, i) => {
    if (document.activeElement !== el) el.value = settings.eq.gains_db[i];
    el.previousElementSibling.textContent = Math.round(settings.eq.gains_db[i]);
  });

  const profile = settings.correction.profile;
  $("hp-current").textContent = profile
    ? `${profile.name} — measured by ${profile.source}, ${profile.filters.length} filters`
    : "No headphone correction selected.";
  $("hp-clear").disabled = !profile;

  const hrir = settings.surround.hrir;
  $("hrir-label").textContent = hrir.kind === "sofa"
    ? `HRIR: ${hrir.path.split(/[\\/]/).pop()}`
    : "HRIR: built-in head model";
  $("hrir-label").title = hrir.kind === "sofa" ? hrir.path : "";

  document.querySelectorAll(".card").forEach((card) => {
    const toggle = card.querySelector(".card-head input[type=checkbox]");
    card.classList.toggle("disabled-card", !settings.enabled || (toggle && !toggle.checked));
  });
}

function renderPresets(selected) {
  const sel = $("preset");
  sel.innerHTML = "";
  const placeholder = new Option("Choose a preset…", "");
  placeholder.disabled = true;
  sel.add(placeholder);
  for (const p of presets) {
    sel.add(new Option(p.builtin ? p.name : `${p.name} (mine)`, p.name));
  }
  sel.value = selected ?? "";
  updatePresetButtons();
}

function updatePresetButtons() {
  const p = presets.find((x) => x.name === $("preset").value);
  $("preset-delete").disabled = !p || p.builtin;
}

function showWarning(text) {
  const w = $("warning");
  w.textContent = text || "";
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
    const status = $("status");
    status.className = `status ${s.state}`;
    status.textContent =
      s.state === "running" ? `Processing: ${s.device.split(",")[0]}`
      : s.state === "off" ? "Off — your Mac's audio is untouched."
      : `Not running: ${s.error ?? "unknown error"}`;
    $("restart").hidden = s.state !== "failed";
    if (s.warning) showWarning(s.warning);
    else if ($("warning").dataset.sticky !== "1") showWarning("");
    $("meter-in").style.width = `${levelWidth(s.input_db)}%`;
    $("meter-out").style.width = `${levelWidth(s.output_db)}%`;
  } catch (e) {
    console.error(e);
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
    render();
  } catch (e) {
    $("hp-results").innerHTML = "";
    showWarning(`Could not load that profile: ${e}`);
  }
}

// ---- setup ---------------------------------------------------------------

function buildEq() {
  const eq = $("eq");
  EQ_FREQS.forEach((label, i) => {
    const band = document.createElement("label");
    band.className = "band";
    const out = document.createElement("output");
    const input = document.createElement("input");
    Object.assign(input, { type: "range", min: -12, max: 12, step: 0.5 });
    input.setAttribute("aria-label", `${label} Hz`);
    input.addEventListener("input", () => {
      settings.eq.gains_db[i] = Number(input.value);
      settings.eq.enabled = true;
      render();
      send();
    });
    const freq = document.createElement("span");
    freq.textContent = label;
    band.append(out, input, freq);
    eq.append(band);
  });
}

function wireControls() {
  document.querySelectorAll("[data-path]").forEach((el) => {
    const handler = () => {
      const value = el.type === "checkbox" ? el.checked : Number(el.value);
      setPath(settings, el.dataset.path, value);
      // Moving a slider implies wanting the effect on.
      if (el.type === "range") {
        const card = el.closest(".card");
        const toggle = card?.querySelector(".card-head input[type=checkbox]");
        if (toggle && !toggle.checked) setPath(settings, toggle.dataset.path, true);
      }
      render();
      send(el.type === "checkbox");
    };
    el.addEventListener(el.type === "checkbox" ? "change" : "input", handler);
  });

  $("enabled").addEventListener("change", () => {
    settings.enabled = $("enabled").checked;
    send(true);
  });
  $("restart").addEventListener("click", () => invoke("restart_engine"));

  $("eq-flat").addEventListener("click", () => {
    settings.eq.gains_db = settings.eq.gains_db.map(() => 0);
    render();
    send(true);
  });

  $("preset").addEventListener("change", async () => {
    updatePresetButtons();
    const name = $("preset").value;
    if (!name) return;
    try {
      settings = await invoke("apply_preset", { name });
      render();
    } catch (e) {
      showWarning(String(e));
    }
  });
  $("preset-save").addEventListener("click", async () => {
    const name = $("preset-name").value.trim();
    if (!name) return;
    try {
      await invoke("save_preset", { name });
      $("preset-name").value = "";
      await reloadPresets(name);
    } catch (e) {
      showWarning(String(e));
    }
  });
  $("preset-delete").addEventListener("click", async () => {
    const name = $("preset").value;
    try {
      await invoke("delete_preset", { name });
      await reloadPresets();
    } catch (e) {
      showWarning(String(e));
    }
  });

  $("hp-query").addEventListener("input", () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => search($("hp-query").value), 250);
  });
  $("hp-clear").addEventListener("click", async () => {
    settings = await invoke("clear_headphones");
    render();
  });

  $("hrir-choose").addEventListener("click", async () => {
    try {
      const path = await invoke("plugin:dialog|open", {
        options: { multiple: false, directory: false, filters: [{ name: "SOFA HRTF", extensions: ["sofa"] }] },
      });
      if (!path) return;
      settings = await invoke("set_hrir", { path });
      render();
    } catch (e) {
      showWarning(`Could not use that file: ${e}`);
    }
  });
  $("hrir-default").addEventListener("click", async () => {
    settings = await invoke("set_hrir", { path: null });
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

async function reloadPresets(selected) {
  const state = await invoke("get_state");
  presets = state.presets;
  renderPresets(selected);
}

async function init() {
  buildEq();
  wireControls();
  const state = await invoke("get_state");
  settings = state.settings;
  presets = state.presets;
  $("shortcut").textContent = state.shortcut.replace("CmdOrCtrl", "⌘").replace("Alt", "⌥").replace("Shift", "⇧").replaceAll("+", "");
  renderPresets();
  render();
  try {
    $("autostart").checked = await invoke("plugin:autostart|is_enabled");
  } catch (e) {
    $("autostart").disabled = true;
  }
  await listen("settings-changed", (event) => {
    settings = event.payload;
    render();
  });
  poll();
  setInterval(poll, 150);
}

init().catch((e) => {
  $("status").textContent = `Failed to start the window: ${e}`;
});
