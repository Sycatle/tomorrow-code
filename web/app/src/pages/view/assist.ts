// What the input only needs once it is used: suggestions after `@` and `/`, uploads, dictation.
import type { Extensions } from "../../gen/Extensions";
import { locale, t } from "../../i18n";
import type { IconName } from "../../shell/icons";
import type { Attached } from "./tray";

export interface Suggestion {
  grp: string;
  label: string;
  note: string;
  icon: IconName;
  ins: string;
}

const COMMANDS = [
  ["/review", "ac.review"],
  ["/plan", "ac.plan"],
  ["/compact", "ac.compact"],
  ["/model", "ac.model"],
  ["/bench", "ac.bench"],
  ["/clear", "ac.clear"],
] as const;

const cache = new Map<string, Promise<unknown>>();
function once<T>(url: string, fallback: T): Promise<T> {
  let hit = cache.get(url) as Promise<T> | undefined;
  if (!hit) {
    hit = fetch(url)
      .then((r) => (r.ok ? (r.json() as Promise<T>) : fallback))
      .catch(() => fallback);
    cache.set(url, hit);
  }
  return hit;
}

/** The `@` or `/` word under the cursor, when it can open suggestions. */
function token(field: HTMLTextAreaElement) {
  const before = field.value.slice(0, field.selectionStart);
  const m = before.match(/(^|\s)([@/])([^\s]*)$/);
  if (!m) return null;
  const start = before.length - (m[3]?.length ?? 0) - 1;
  const sigil = m[2] as "@" | "/";
  if (sigil === "/" && start > 0 && before[start - 1] !== "\n" && before.slice(0, start).trim() !== "")
    return null;
  return { sigil, q: m[3] ?? "", start };
}

export async function complete(field: HTMLTextAreaElement, project: string): Promise<Suggestion[]> {
  const tk = token(field);
  return tk ? suggest(tk.sigil, tk.q, project) : [];
}

/** The text with the suggestion in place of the word under the cursor, and where the cursor goes. */
export function insert(field: HTMLTextAreaElement, ins: string): { text: string; pos: number } | null {
  const tk = token(field);
  if (!tk) return null;
  return {
    text: `${field.value.slice(0, tk.start)}${ins} ${field.value.slice(field.selectionStart)}`,
    pos: tk.start + ins.length + 1,
  };
}

async function suggest(sigil: "@" | "/", query: string, project: string): Promise<Suggestion[]> {
  const q = query.toLowerCase();
  const p = encodeURIComponent(project);
  const ext = await once<Extensions>(`/api/extensions?p=${p}`, { items: [], suggestion: null });
  const where = (scope: string) =>
    scope === "user" ? t("ac.you") : scope.startsWith("plugin:") ? t("ac.plugin") : scope;
  if (sigil === "@") {
    const agents = ext.items
      .filter((x) => x.kind === "agent" && x.name.includes(q))
      .map((x) => ({
        grp: t("ac.agents"),
        label: `@${x.name}`,
        note: where(x.scope),
        icon: "bot" as const,
        ins: `@${x.name}`,
      }));
    const files = project ? await once<string[]>(`/api/files?p=${p}`, []) : [];
    return [
      ...agents,
      ...files
        .filter((f) => f.toLowerCase().includes(q))
        .slice(0, 8)
        .map((f) => ({ grp: t("ac.files"), label: f, note: "", icon: "file" as const, ins: `@${f}` })),
    ];
  }
  const skills = ext.items
    .filter((x) => x.kind === "skill" && x.name.includes(q))
    .map((x) => ({
      grp: t("ac.skills"),
      label: `/${x.name}`,
      note: where(x.scope),
      icon: "zap" as const,
      ins: `/${x.name}`,
    }));
  return [
    ...skills,
    ...COMMANDS.filter(([v]) => v.includes(q) && !skills.some((s) => s.label === v)).map(([v, k]) => ({
      grp: t("ac.commands"),
      label: v,
      note: t(k),
      icon: "slash" as const,
      ins: v,
    })),
  ];
}

/** Sends a file to the daemon and returns the id the session start refers to. */
export async function upload(file: File): Promise<string | null> {
  try {
    const res = await fetch(`/api/upload?name=${encodeURIComponent(file.name || "capture.png")}`, {
      method: "POST",
      body: file,
    });
    return res.ok ? ((await res.json()) as { id: string }).id : null;
  } catch {
    return null;
  }
}

interface Recognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult:
    | ((e: {
        resultIndex: number;
        results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }>;
      }) => void)
    | null;
  onend: (() => void) | null;
  onerror: (() => void) | null;
  start(): void;
  stop(): void;
}

const recognition = (): (new () => Recognition) | undefined => {
  const w = window as unknown as Record<string, new () => Recognition>;
  return w.SpeechRecognition ?? w.webkitSpeechRecognition;
};

let attachedKey = 0;
/** Adds each file to the tray at once, then sends it; `on.id` gets the daemon's id, or null when the upload failed. */
export function attach(
  files: File[],
  on: { add: (a: Attached) => void; id: (key: number, id: string | null) => void },
): void {
  for (const f of files) {
    const item: Attached = {
      key: ++attachedKey,
      name: f.name || "capture.png",
      size: f.size,
      url: f.type.startsWith("image/") ? URL.createObjectURL(f) : null,
      id: null,
    };
    on.add(item);
    void upload(f).then((id) => on.id(item.key, id));
  }
}

/** Voice dictation through the browser, with its clock; `end` fires once, whatever the reason. */
export function listen(on: {
  text: (s: string) => void;
  tick: (seconds: number) => void;
  end: (failed: boolean) => void;
}): (() => void) | null {
  const Ctor = recognition();
  if (!Ctor) return null;
  const r = new Ctor();
  r.lang = locale() === "fr" ? "fr-FR" : "en-US";
  r.continuous = true;
  r.interimResults = false;
  let failed = false;
  let seconds = 0;
  const clock = window.setInterval(() => on.tick(++seconds), 1000);
  r.onresult = (e) => {
    for (let i = e.resultIndex; i < e.results.length; i++) {
      const part = e.results[i];
      if (part?.isFinal) on.text((part[0].transcript ?? "").trim());
    }
  };
  r.onerror = () => {
    failed = true;
  };
  r.onend = () => {
    clearInterval(clock);
    on.end(failed);
  };
  r.start();
  return () => r.stop();
}
