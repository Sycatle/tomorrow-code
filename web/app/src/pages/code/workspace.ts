import { batch, createSignal } from "solid-js";
import { createStore, produce } from "solid-js/store";
import type { FileContent } from "../../gen/FileContent";

export type Program = "claude" | "codex" | "tmrw" | "shell";

export type Tab =
  | { kind: "file"; id: string; path: string }
  | { kind: "term"; id: string; program: Program; title: string; session: string | null }
  | { kind: "diff"; id: string; session: string }
  | { kind: "session"; id: string; session: string };

export interface Group {
  list: string[];
  active: string | null;
}

export interface Buffer {
  text: string;
  saved: string;
  language: string;
}

const STORAGE = "tmrw.tree-open";

/** The open tabs of the Code page: at most two groups side by side, file buffers, and the tree's open folders. */
export function createWorkspace() {
  const [tabs, setTabs] = createStore<Record<string, Tab>>({});
  const [groups, setGroups] = createStore<Group[]>([{ list: [], active: null }]);
  const [buffers, setBuffers] = createStore<Record<string, Buffer | "missing">>({});
  const [focus, setFocus] = createSignal(0);
  const [cursor, setCursor] = createSignal<[number, number]>([1, 1]);
  const [line, setLine] = createSignal<{ path: string; line: number } | null>(null);
  const open = new Set<string>(JSON.parse(localStorage.getItem(STORAGE) ?? "null") ?? []);
  const [openDirs, setOpenDirs] = createSignal(open, { equals: false });

  const activeTab = (g = focus()): Tab | undefined => {
    const id = groups[g]?.active;
    return id ? tabs[id] : undefined;
  };
  const activePath = (): string | null => {
    const tab = activeTab();
    return tab?.kind === "file" ? tab.path : null;
  };
  const dirty = (path: string): boolean => {
    const b = buffers[path];
    return !!b && b !== "missing" && b.text !== b.saved;
  };

  const show = (tab: Tab, g = focus()) => {
    batch(() => {
      if (!tabs[tab.id]) setTabs(tab.id, tab);
      const owner = groups.findIndex((x) => x.list.includes(tab.id));
      const into = owner >= 0 ? owner : Math.min(g, groups.length - 1);
      if (owner < 0) setGroups(into, "list", (l) => [...l, tab.id]);
      setGroups(into, "active", tab.id);
      setFocus(into);
    });
  };

  async function load(path: string): Promise<void> {
    if (buffers[path]) return;
    const res = await fetch(`/api/file?path=${encodeURIComponent(path)}`);
    if (!res.ok) return void setBuffers(path, "missing");
    const file = (await res.json()) as FileContent;
    setBuffers(path, { text: file.text, saved: file.text, language: file.language });
  }

  return {
    tabs,
    groups,
    buffers,
    focus,
    setFocus,
    cursor,
    setCursor,
    line,
    activeTab,
    activePath,
    dirty,
    openDirs,
    show,
    load,

    openFile(path: string, at: number | null = null) {
      show({ kind: "file", id: `f:${path}`, path });
      setLine(at ? { path, line: at } : null);
      void load(path);
    },

    setText(path: string, text: string) {
      const b = buffers[path];
      if (b && b !== "missing") setBuffers(path, "text", text);
    },

    markSaved(path: string) {
      const b = buffers[path];
      if (b && b !== "missing") setBuffers(path, "saved", b.text);
    },

    /** A closed terminal stays in `tabs`: it keeps running and reopens from the Terminal menu. */
    close(id: string, g: number) {
      batch(() => {
        const list = groups[g]?.list ?? [];
        const i = list.indexOf(id);
        const rest = list.filter((x) => x !== id);
        const active =
          groups[g]?.active === id ? (rest[Math.max(0, i - 1)] ?? null) : (groups[g]?.active ?? null);
        setGroups(g, { list: rest, active });
        if (tabs[id]?.kind !== "term") setTabs(produce((t) => void delete t[id]));
        if (!rest.length && groups.length > 1) {
          setGroups((all) => all.filter((_, k) => k !== g));
          setFocus(0);
        }
      });
    },

    split() {
      const from = focus();
      const id = groups[from]?.active;
      if (!id) return;
      batch(() => {
        if (groups.length === 1) setGroups((all) => [...all, { list: [], active: null }]);
        const other = from === 0 ? 1 : 0;
        const list = groups[from]?.list ?? [];
        if (list.length > 1) {
          const rest = list.filter((x) => x !== id);
          setGroups(from, { list: rest, active: rest[rest.length - 1] ?? null });
        }
        if (!groups[other]?.list.includes(id)) setGroups(other, "list", (l) => [...l, id]);
        setGroups(other, "active", id);
        setFocus(other);
      });
    },

    hiddenTerminals(): Tab[] {
      const shown = new Set(groups.flatMap((g) => g.list));
      return Object.values(tabs).filter((t) => t.kind === "term" && !shown.has(t.id));
    },

    toggleDir(path: string) {
      if (!open.delete(path)) open.add(path);
      localStorage.setItem(STORAGE, JSON.stringify([...open]));
      setOpenDirs(open);
    },
  };
}

export type Workspace = ReturnType<typeof createWorkspace>;
