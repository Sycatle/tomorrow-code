import { render } from "solid-js/web";
import { start, watchVisibility } from "./data";
import { initLocale } from "./i18n";
import { interceptLinks } from "./router";
import { Shell } from "./shell/Shell";
import { applyTheme, theme } from "./theme";
import { installTips } from "./tip";
import "./styles.css";

applyTheme(theme());
interceptLinks();
installTips();
watchVisibility();

const root = document.getElementById("app");
if (root) {
  await initLocale();
  render(() => <Shell />, root);
  void start();
  const splash = document.getElementById("splash");
  splash?.classList.add("out");
  setTimeout(() => splash?.remove(), 200);
  if (import.meta.env.PROD && "serviceWorker" in navigator) void navigator.serviceWorker.register("/sw.js");
}
