import { createSignal } from "solid-js";

export type Theme = "system" | "dark" | "light" | "contrast" | "colorblind";
export const THEMES: Theme[] = ["system", "dark", "light", "contrast", "colorblind"];

const STORAGE = "tmrw.theme";
const saved = localStorage.getItem(STORAGE);
const [theme, setThemeSignal] = createSignal<Theme>(
  THEMES.includes(saved as Theme) ? (saved as Theme) : "system",
);

export function applyTheme(next: Theme): void {
  setThemeSignal(next);
  if (next === "system") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", next);
  localStorage.setItem(STORAGE, next);
  const color = getComputedStyle(document.documentElement).getPropertyValue("--bg").trim();
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content", color || "#09090b");
}

export const cycleTheme = (): void =>
  applyTheme(THEMES[(THEMES.indexOf(theme()) + 1) % THEMES.length] as Theme);
export { theme };
