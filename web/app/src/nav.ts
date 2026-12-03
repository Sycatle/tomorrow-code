import type { Key } from "./i18n";
import type { IconName } from "./shell/icons";

export type PageId =
  | "view"
  | "goals"
  | "tickets"
  | "sessions"
  | "new"
  | "code"
  | "prs"
  | "extensions"
  | "capacity"
  | "journal"
  | "artifacts"
  | "settings"
  | "system";

export interface Page {
  id: PageId;
  path: string;
  label: Key;
  question: Key;
  icon: IconName;
  /** Key of the `g` + letter shortcut. */
  key?: string;
}

const page = (id: PageId, path: string, label: Key, question: Key, icon: IconName, key?: string): Page => ({
  id,
  path,
  label,
  question,
  icon,
  key,
});

export const PILOT: Page[] = [
  page("view", "/", "nav.view", "page.view.q", "dash", "a"),
  page("goals", "/objectifs", "nav.goals", "page.goals.q", "target", "o"),
  page("tickets", "/tickets", "nav.tickets", "page.tickets.q", "inbox", "t"),
  page("sessions", "/sessions", "nav.sessions", "page.sessions.q", "layers", "e"),
];

/** Only inside a project. */
export const BUILD: Page[] = [
  page("code", "/code", "nav.code", "page.code.q", "code", "k"),
  page("prs", "/pull-requests", "nav.prs", "page.prs.q", "pr", "p"),
  page("extensions", "/extensions", "nav.extensions", "page.extensions.q", "ext", "x"),
];

/** Global pages; in a project only capacity and system remain under "Global". */
export const GLOBAL: Page[] = [
  page("capacity", "/capacite", "nav.capacity", "page.capacity.q", "gauge", "c"),
  page("journal", "/journal", "nav.journal", "page.journal.q", "history", "j"),
  page("artifacts", "/artifacts", "nav.artifacts", "page.artifacts.q", "ext", "l"),
  page("settings", "/reglages", "nav.settings", "page.settings.q", "settings", "r"),
  page("system", "/systeme", "nav.system", "page.system.q", "shield", "y"),
];

export const NEW_SESSION: Page = page("new", "/nouvelle", "nav.new_session", "page.new.q", "plus");

export const ALL_PAGES: Page[] = [...PILOT, ...BUILD, ...GLOBAL, NEW_SESSION];
export const GLOBAL_ONLY_IN_PROJECT: PageId[] = ["capacity", "system"];

export const pageByPath = (path: string): Page | undefined => ALL_PAGES.find((p) => p.path === path);
