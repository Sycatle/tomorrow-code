import { createSignal } from "solid-js";

const STORAGE = "tmrw.project";

const read = () => new URL(location.href);
const [url, setUrl] = createSignal(read());

window.addEventListener("popstate", () => setUrl(read()));

export const path = (): string => url().pathname;
export const param = (name: string): string | null => url().searchParams.get(name);

/** Project in scope: `?p=` first, otherwise the last choice. Empty string means all projects. */
export const project = (): string => param("p") ?? localStorage.getItem(STORAGE) ?? "";

export function navigate(to: string, opts: { project?: string | null; replace?: boolean } = {}): void {
  const next = new URL(to, location.href);
  const p = opts.project === undefined ? project() : opts.project;
  if (p) next.searchParams.set("p", p);
  else next.searchParams.delete("p");
  if (!next.searchParams.has("etat") && param("etat")) next.searchParams.set("etat", param("etat") as string);
  localStorage.setItem(STORAGE, p ?? "");
  history[opts.replace ? "replaceState" : "pushState"](null, "", next);
  setUrl(read());
  window.scrollTo(0, 0);
}

/** Changes the project in scope without leaving the page. */
export const setProject = (p: string): void =>
  navigate(location.pathname + location.search.replace(/[?&]p=[^&]*/, ""), { project: p, replace: true });

/** `href` of an internal link that keeps the context. */
export function href(to: string, p: string = project()): string {
  const next = new URL(to, location.origin);
  if (p) next.searchParams.set("p", p);
  const etat = param("etat");
  if (etat) next.searchParams.set("etat", etat);
  return next.pathname + next.search;
}

/** Intercepts clicks on internal links, so navigation never reloads the page. */
export function interceptLinks(): void {
  document.addEventListener("click", (e) => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = (e.target as Element).closest("a[href]");
    if (!a || a.hasAttribute("target") || a.hasAttribute("download")) return;
    const target = new URL(a.getAttribute("href") as string, location.href);
    if (target.origin !== location.origin) return;
    e.preventDefault();
    navigate(target.pathname + target.search + target.hash, { project: target.searchParams.get("p") ?? "" });
  });
}
