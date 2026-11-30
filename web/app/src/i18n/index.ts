import { createSignal } from "solid-js";
import { en } from "./en";
import type { CoreKey } from "./fr";

export type Locale = "en" | "fr";

type GoalsKey = keyof typeof import("../pages/objectifs/strings").fr;
type SessionsKey = keyof typeof import("../pages/sessions/strings").fr;
type SessionKey = keyof typeof import("../pages/session/strings").fr;
type CapKey = keyof typeof import("../pages/capacite/strings").fr;
type JournalKey = keyof typeof import("../pages/journal/strings").fr;
type PrsKey = keyof typeof import("../pages/prs/strings").fr;
type ExtKey = keyof typeof import("../pages/extensions/strings").fr;
type SettingsKey = keyof typeof import("../pages/reglages/strings").fr;
type SysKey = keyof typeof import("../pages/systeme/strings").fr;
type NewKey = keyof typeof import("../pages/nouvelle/strings").fr;
type CodeKey = keyof typeof import("../pages/code/strings").fr;
type OnboardingKey = keyof typeof import("../pages/onboarding/strings").fr;
type ComposerKey = keyof typeof import("../pages/view/strings").fr;
type TicketsKey = keyof typeof import("../pages/tickets/strings").fr;
/** Every key of the interface: the core ones and those of the pages, which load with their page. */
export type Key =
  | CoreKey
  | GoalsKey
  | SessionsKey
  | SessionKey
  | TicketsKey
  | CapKey
  | JournalKey
  | PrsKey
  | ExtKey
  | SettingsKey
  | SysKey
  | NewKey
  | CodeKey
  | OnboardingKey
  | ComposerKey;

type Dict = Record<string, string>;
interface Strings {
  fr: Dict;
  en: Dict;
}

/** Page strings, split from the core so the first screen does not carry the other pages' text. */
const NAMESPACES: Record<string, () => Promise<Strings>> = {
  goals: () => import("../pages/objectifs/strings"),
  sessions: () => import("../pages/sessions/strings"),
  session: () => import("../pages/session/strings"),
  tickets: () => import("../pages/tickets/strings"),
  journal: () => import("../pages/journal/strings"),
  prs: () => import("../pages/prs/strings"),
  extensions: () => import("../pages/extensions/strings"),
  settings: () => import("../pages/reglages/strings"),
  system: () => import("../pages/systeme/strings"),
  newSession: () => import("../pages/nouvelle/strings"),
  capacity: () => import("../pages/capacite/strings"),
  code: () => import("../pages/code/strings"),
  onboarding: () => import("../pages/onboarding/strings"),
  composer: () => import("../pages/view/strings"),
};
export type Namespace = keyof typeof NAMESPACES;

const STORAGE = "tmrw.locale";
const initial = (): Locale => {
  const saved = localStorage.getItem(STORAGE);
  if (saved === "fr" || saved === "en") return saved;
  return navigator.language.startsWith("fr") ? "fr" : "en";
};

const [locale, setLocaleSignal] = createSignal<Locale>("en");
const [dict, setDict] = createSignal<Dict>(en);
const loaded = new Map<string, Strings>();
let core: Dict = en;

const merge = (lang: Locale): Dict => {
  const out: Dict = { ...core };
  for (const s of loaded.values()) Object.assign(out, s[lang]);
  return out;
};

/** English is bundled; French is a separate chunk, loaded only for French users. */
export async function setLocale(next: Locale): Promise<void> {
  core = next === "fr" ? (await import("./fr")).fr : en;
  setLocaleSignal(next);
  setDict(merge(next));
  document.documentElement.lang = next;
  localStorage.setItem(STORAGE, next);
}

/** Loads the strings of a page; the page renders only once they are there. */
export async function loadStrings(ns: Namespace | Namespace[]): Promise<void> {
  for (const name of Array.isArray(ns) ? ns : [ns]) {
    const load = NAMESPACES[name];
    if (!load || loaded.has(name)) continue;
    loaded.set(name, await load());
  }
  setDict(merge(locale()));
}

export const initLocale = (): Promise<void> => setLocale(initial());
export { locale };

export function t(key: Key, vars?: Record<string, string | number>): string {
  const text = dict()[key] ?? key;
  return vars ? text.replace(/\{(\w+)\}/g, (_, name: string) => String(vars[name] ?? "")) : text;
}
