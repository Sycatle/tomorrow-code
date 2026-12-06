import { render } from "solid-js/web";
import { start, watchVisibility } from "./data";
import { initLocale, t } from "./i18n";
import { offerPush } from "./push";
import { interceptLinks } from "./router";
import { Shell } from "./shell/Shell";
import { applyTheme, theme } from "./theme";
import { installTips } from "./tip";
import "./styles.css";

applyTheme(theme());
interceptLinks();
installTips();
watchVisibility();

// The pairing link `/pair#<code>`: the code buys the cookie of this device, then the app opens.
async function pairHere(): Promise<boolean> {
  const code = location.hash.slice(1);
  const shell = new URLSearchParams(location.search).get("shell") === "1";
  const phone = !shell && /android|iphone|ipad/i.test(navigator.userAgent);
  const res = await fetch("/api/pair", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      code,
      name: shell ? "Desktop" : phone ? "Phone" : "Browser",
      kind: phone ? "phone" : "laptop",
    }),
  });
  if (res.ok) {
    offerPush();
    const next = new URLSearchParams(location.search).get("next") ?? "";
    location.replace(next.startsWith("/") && !next.startsWith("//") ? next : "/");
    return true;
  }
  await initLocale();
  document.body.textContent = t("pair.invalid");
  return false;
}

const root = document.getElementById("app");
if (root && location.pathname === "/pair") {
  await pairHere();
} else if (root) {
  await initLocale();
  render(() => <Shell />, root);
  void start();
  const splash = document.getElementById("splash");
  splash?.classList.add("out");
  setTimeout(() => splash?.remove(), 200);
  if (import.meta.env.PROD && "serviceWorker" in navigator) void navigator.serviceWorker.register("/sw.js");
}
