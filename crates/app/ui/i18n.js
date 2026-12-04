// Translations. English is the source: each i18n/<lang>.json maps an English
// string to its translation, and anything missing falls back to English.
// Loaded in <head> after theme.js; app.js awaits i18nReady, then calls translateDom().
const LANGS = {
  en: "English", vi: "Tiếng Việt", zh: "简体中文", es: "Español", fr: "Français",
  de: "Deutsch", pt: "Português", ru: "Русский", ja: "日本語", ko: "한국어",
};
let STR = {};

/// The saved choice ("auto" follows the system), and the language actually used.
const langSetting = () => localStorage.getItem("lang") || "auto";
function resolveLang() {
  const saved = langSetting();
  if (saved !== "auto" && LANGS[saved]) return saved;
  for (const l of navigator.languages || [navigator.language]) {
    const base = String(l).toLowerCase().split("-")[0];
    if (LANGS[base]) return base;
  }
  return "en";
}
const LANG = resolveLang();
document.documentElement.lang = LANG;

const i18nReady = LANG === "en"
  ? Promise.resolve()
  : fetch(`i18n/${LANG}.json`).then((r) => r.json()).then((j) => { STR = j; }).catch(() => {});

/// Translate an English string; {name} placeholders are filled from vars.
function t(en, vars) {
  let s = STR[en] || en;
  if (vars) for (const k in vars) s = s.replaceAll(`{${k}}`, vars[k]);
  return s;
}

/// [data-i18n]: translate the element's own text nodes (icons inside stay).
/// [data-i18n-attr="title,aria-label,…"]: translate those attributes.
function translateDom(root = document) {
  root.querySelectorAll("[data-i18n]").forEach((el) => {
    for (const n of el.childNodes) {
      if (n.nodeType !== Node.TEXT_NODE || !n.textContent.trim()) continue;
      n.i18nSrc ??= n.textContent.trim();
      n.textContent = n.textContent.replace(/\S(.*\S)?/s, () => t(n.i18nSrc));
    }
  });
  root.querySelectorAll("[data-i18n-attr]").forEach((el) => {
    for (const a of el.dataset.i18nAttr.split(",")) {
      const key = `src${a.replace(/-./g, (m) => m[1].toUpperCase())}`;
      el.dataset[key] ??= el.getAttribute(a) ?? "";
      if (el.dataset[key]) el.setAttribute(a, t(el.dataset[key]));
    }
  });
}
