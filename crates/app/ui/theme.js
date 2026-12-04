// Loaded in <head> so the saved theme applies before the page paints.
// "system" follows the OS light/dark setting; the choice lives in localStorage.
const systemDark = matchMedia("(prefers-color-scheme: dark)");
const savedTheme = () => localStorage.getItem("theme") || "system";
function applyTheme(name) {
  document.documentElement.dataset.theme =
    name === "system" ? (systemDark.matches ? "dark" : "light") : name;
}
applyTheme(savedTheme());
systemDark.addEventListener("change", () => applyTheme(savedTheme()));

// macOS draws its window buttons over the sidebar (Overlay title bar): leave room.
document.documentElement.classList.toggle("mac", /Mac/.test(navigator.platform));
