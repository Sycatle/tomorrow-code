import { createEffect, createMemo, createRoot, createSignal } from "solid-js";
import { loadState, send, state } from "./data";
import type { Decision } from "./gen/Decision";
import { t } from "./i18n";
import { navigate } from "./router";
import { inScope } from "./shell/scope";
import { toast } from "./ui";

const LEAVE_MS = 280;

/** The default quiet hours of the channels (22:00 to 08:00): no system notification inside them. */
function quiet(): boolean {
  const h = new Date().getHours();
  return h >= 22 || h < 8;
}

/** In the desktop shell (a Chromium app window), a decision that arrives out of sight is a system notification. */
function notifyShell(count: number): void {
  if (!window.matchMedia("(display-mode: standalone)").matches || !document.hidden || quiet()) return;
  if (!("Notification" in window)) return;
  if (Notification.permission === "default") void Notification.requestPermission();
  if (Notification.permission === "granted")
    new Notification("tmrw", { body: t("ctx.waiting_n", { n: count }) });
}

/** A scheduled run that ends out of sight is a system notification; a click opens its session. */
function notifyRun(prompt: string, session: string, outcome: "done" | "failed"): void {
  if (!window.matchMedia("(display-mode: standalone)").matches || !document.hidden || quiet()) return;
  if (!("Notification" in window)) return;
  if (Notification.permission === "default") void Notification.requestPermission();
  if (Notification.permission !== "granted") return;
  const n = new Notification(t(outcome === "failed" ? "plan.notify_failed" : "plan.notify_done"), {
    body: prompt.split("\n")[0],
  });
  n.onclick = () => {
    window.focus();
    navigate(`/session?s=${session}`);
  };
}

createRoot(() => {
  const running = new Map<string, string>();
  let primed = false;
  createEffect(() => {
    if (loadState() !== "ready") return;
    const now = new Map<string, string>();
    for (const r of state.routines) {
      for (const run of r.runs) {
        if (run.outcome === "running") now.set(run.session, r.prompt);
        else if (primed && running.has(run.session)) notifyRun(r.prompt, run.session, run.outcome);
      }
    }
    running.clear();
    for (const [k, v] of now) running.set(k, v);
    primed = true;
  });
});

const [gone, setGone] = createSignal<ReadonlySet<string>>(new Set());
const [leaving, setLeaving] = createSignal<ReadonlySet<string>>(new Set());
const [flash, setFlash] = createSignal<string | null>(null);

const without = (s: ReadonlySet<string>, ids: string[]) => new Set([...s].filter((id) => !ids.includes(id)));
const withIds = (s: ReadonlySet<string>, ids: string[]) => new Set([...s, ...ids]);

export const isLeaving = (id: string): boolean => leaving().has(id);
export const flashed = flash;

// New decisions that arrive while the user reads the queue wait in a pill instead of pushing the rows.
const [held, setHeld] = createSignal<ReadonlySet<string>>(new Set());
const [reading, setReading] = createSignal(false);

export { setReading };
export const heldCount = (): number => held().size;
export function releaseHeld(): void {
  setHeld(new Set<string>());
}

/** Queue in scope, highest impact first, without the decisions already settled and waiting for their undo delay. */
export const queue = createRoot(() => {
  const known = new Set<string>();
  let primed = false;
  createEffect(() => {
    const ids = state.decisions.map((d) => d.id);
    if (!primed) {
      if (loadState() !== "ready") return;
      for (const id of ids) known.add(id);
      primed = true;
      return;
    }
    const fresh = ids.filter((id) => !known.has(id));
    for (const id of fresh) known.add(id);
    if (fresh.length > 0) notifyShell(fresh.length);
    if (fresh.length > 0 && reading()) setHeld((s) => withIds(s, fresh));
  });
  createEffect(() => {
    if (!reading()) releaseHeld();
  });
  return createMemo(() =>
    state.decisions
      .filter((d) => inScope(d.project) && !gone().has(d.id) && !held().has(d.id))
      .sort((a, b) => b.impact - a.impact),
  );
});

/** Settles at once on screen (the row slides out), and really sends after the undo delay. */
export function settle(
  list: Decision[],
  message: string,
  command: (d: Decision) => Promise<boolean>,
  ms = 6000,
): void {
  const ids = list.map((d) => d.id);
  setLeaving((s) => withIds(s, ids));
  setTimeout(() => {
    setGone((s) => withIds(s, ids));
    setLeaving((s) => without(s, ids));
  }, LEAVE_MS);
  toast(message, {
    ms,
    undo: () => {
      setGone((s) => without(s, ids));
      setLeaving((s) => without(s, ids));
      setFlash(ids[0] ?? null);
      setTimeout(() => setFlash(null), 1500);
    },
    commit: () => {
      void Promise.all(list.map(command)).then((oks) => {
        const failed = list.filter((_, i) => !oks[i]).map((d) => d.id);
        if (failed.length) setGone((s) => without(s, failed));
      });
    },
  });
}

/** Message shown once a decision is settled: what really happened. */
const done = (d: Decision): string => t(`done.${d.kind}` as const, { action: d.action });

export function resolve(
  list: Decision[],
  choice: string | null = null,
  note: string | null = null,
  edited: string | null = null,
): void {
  const first = list[0];
  settle(list, list.length === 1 && first ? done(first) : t("queue.settled_many", { n: list.length }), (d) =>
    send({ cmd: "resolve_decision", id: d.id, choice, note, edited }),
  );
}

/** "Later" brings the decision back tomorrow at 9:00. */
export function snooze(list: Decision[]): void {
  settle(list, t("queue.snoozed"), (d) => send({ cmd: "snooze_decision", id: d.id }), 2500);
}

/** Kinds settled on the row itself; scoping and drift open the drawer. */
export const SIMPLE_KINDS = new Set(["delivery", "budget", "trust", "permission", "question"]);
