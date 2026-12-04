// Scroll reveal and the themes gallery. The page works without this file.
document.documentElement.classList.add("js");

const reveal = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (e.isIntersecting) {
      e.target.classList.add("in");
      reveal.unobserve(e.target);
    }
  }
}, { rootMargin: "0px 0px -10% 0px" });
document.querySelectorAll(".reveal").forEach((el) => reveal.observe(el));

const img = document.getElementById("theme-img");
const tabs = document.querySelectorAll(".theme-tabs [data-shot]");
tabs.forEach((tab) => tab.addEventListener("click", () => {
  tabs.forEach((t) => t.setAttribute("aria-selected", String(t === tab)));
  img.classList.add("fade");
  const next = new Image();
  next.src = `assets/${tab.dataset.shot}`;
  next.decode().catch(() => {}).then(() => {
    img.src = next.src;
    img.classList.remove("fade");
  });
}));

// Translations: i18n/<lang>.json maps the English text of each [data-i18n] element
// (its inner HTML, or its own text when it holds an icon) to the translation.
const LANGS = {
  en: "English", vi: "Tiếng Việt", zh: "简体中文", es: "Español", fr: "Français",
  de: "Deutsch", pt: "Português", ru: "Русский", ja: "日本語", ko: "한국어",
};
const norm = (s) => s.replace(/\s+/g, " ").trim();
// An element with an icon or an empty span inside: translate its text only.
const textMode = (el) => [...el.children].some((c) => !c.textContent.trim());
function i18nKeys() {
  const keys = new Set();
  document.querySelectorAll("[data-i18n]").forEach((el) => {
    if (textMode(el)) el.childNodes.forEach((n) => n.nodeType === 3 && n.textContent.trim() && keys.add(norm(n.textContent)));
    else keys.add(norm(el.innerHTML));
  });
  document.querySelectorAll("[data-i18n-attr]").forEach((el) =>
    el.dataset.i18nAttr.split(",").forEach((a) => el.getAttribute(a) && keys.add(norm(el.getAttribute(a)))));
  return [...keys];
}
function translate(str) {
  const t = (en) => str[norm(en)] || en;
  document.querySelectorAll("[data-i18n]").forEach((el) => {
    if (textMode(el)) el.childNodes.forEach((n) => { if (n.nodeType === 3 && n.textContent.trim()) n.textContent = t(n.textContent); });
    else el.innerHTML = t(el.innerHTML);
  });
  document.querySelectorAll("[data-i18n-attr]").forEach((el) =>
    el.dataset.i18nAttr.split(",").forEach((a) => el.getAttribute(a) && el.setAttribute(a, t(el.getAttribute(a)))));
}
const params = new URLSearchParams(location.search);
if (params.has("i18n-keys")) document.body.dataset.keys = JSON.stringify(i18nKeys());
const lang = [params.get("lang"), localStorage.getItem("lang"), ...(navigator.languages || [])]
  .map((l) => String(l || "").toLowerCase().split("-")[0]).find((l) => LANGS[l]) || "en";
document.documentElement.lang = lang;
// Each language has its own URL (?lang=xx, see the hreflang links); keep the canonical on it.
if (params.get("lang") === lang && lang !== "en") document.querySelector('link[rel="canonical"]').href = `${location.origin}/?lang=${lang}`;
const picker = document.getElementById("lang");
for (const [code, name] of Object.entries(LANGS)) picker.add(new Option(name, code, false, code === lang));
picker.addEventListener("change", () => {
  localStorage.setItem("lang", picker.value);
  params.delete("lang");
  location.search = params.toString(); // reload in the new language
});
if (lang !== "en") fetch(`i18n/${lang}.json`).then((r) => r.json()).then(translate).catch(() => {});
