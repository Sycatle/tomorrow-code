import { createSignal } from "solid-js";
import { en } from "./en";
import type { Key } from "./fr";

export type Locale = "en" | "fr";

const STORAGE = "tmrw.locale";
const initial = (): Locale => {
  const saved = localStorage.getItem(STORAGE);
  if (saved === "fr" || saved === "en") return saved;
  return navigator.language.startsWith("fr") ? "fr" : "en";
};

const [locale, setLocaleSignal] = createSignal<Locale>("en");
const [dict, setDict] = createSignal<Record<Key, string>>(en);

/** English is bundled; French is a separate chunk, loaded only for French users. */
export async function setLocale(next: Locale): Promise<void> {
  if (next === "fr") setDict((await import("./fr")).fr);
  else setDict(en);
  setLocaleSignal(next);
  document.documentElement.lang = next;
  localStorage.setItem(STORAGE, next);
}

export const initLocale = (): Promise<void> => setLocale(initial());
export { locale };

export function t(key: Key, vars?: Record<string, string | number>): string {
  const text = dict()[key];
  return vars ? text.replace(/\{(\w+)\}/g, (_, name: string) => String(vars[name] ?? "")) : text;
}
