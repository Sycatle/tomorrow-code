import { batch, createMemo, createRoot, createSignal } from "solid-js";
import { createStore, produce, reconcile } from "solid-js/store";
import type { Command } from "./gen/Command";
import type { Delta } from "./gen/Delta";
import type { Reply } from "./gen/Reply";
import type { Snapshot } from "./gen/Snapshot";
import { param } from "./router";
import { applyDelta } from "./state";

const HIDDEN_CUTOFF_MS = 30_000;

const empty = (): Snapshot => ({
  seq: 0,
  hosts: [],
  projects: [],
  decisions: [],
  sessions: [],
  objectives: [],
  accounts: [],
  feed: [],
  delivered: [],
  periods: [],
  capacity: [],
  routines: [],
  settings: { autopilot: true, auto_switch: true, quiet_hours: null },
});

export const [state, setState] = createStore<Snapshot>(empty());

export type Load = "loading" | "ready" | "error";
const [load, setLoad] = createSignal<Load>("loading");
const [connected, setConnected] = createSignal(false);

/** Simulated state (`?etat=`), for design review without a daemon in that state. */
export const ETATS = ["chargement", "vide", "erreur", "hors-ligne", "charge"] as const;
export type Etat = (typeof ETATS)[number];
export const etat = (): Etat | null => {
  const e = param("etat");
  return ETATS.includes(e as Etat) ? (e as Etat) : null;
};

const derived = createRoot(() => ({
  loadState: createMemo<Load>(() => {
    const e = etat();
    if (e === "chargement") return "loading";
    if (e === "erreur") return "error";
    return load();
  }),
  online: createMemo(() => (etat() === "hors-ligne" ? false : connected())),
  isEmpty: createMemo(() => etat() === "vide" || (load() === "ready" && state.projects.length === 0)),
  waiting: createMemo(() => state.decisions.length),
  working: createMemo(() => state.sessions.filter((s) => s.state === "working").length),
}));

export const { loadState, online, isEmpty, waiting, working } = derived;

let source: EventSource | undefined;
let hiddenTimer: ReturnType<typeof setTimeout> | undefined;

async function resync(): Promise<void> {
  try {
    const res = await fetch("/api/snapshot");
    if (res.status === 401) {
      document.body.textContent = "Appareil non appairé. Lancez `tmrw web` pour ouvrir un lien d'appairage.";
      throw new Error("unpaired");
    }
    if (!res.ok) throw new Error(String(res.status));
    const snapshot: Snapshot = await res.json();
    batch(() => {
      if (state.seq === 0) setState(snapshot);
      else setState(reconcile(snapshot, { key: "id" }));
      setLoad("ready");
    });
  } catch {
    setLoad("error");
    throw new Error("snapshot");
  }
}

function openStream(): void {
  source?.close();
  source = new EventSource(`/api/events?since=${state.seq}`);
  source.onopen = () => setConnected(true);
  source.onerror = () => setConnected(false);
  // The daemon no longer holds our `seq`: start over from a snapshot.
  source.addEventListener("resync", () => void start());
  source.onmessage = (e) => {
    const delta: Delta = JSON.parse(e.data);
    let ok = true;
    setState(
      produce((draft) => {
        ok = applyDelta(draft, delta);
      }),
    );
    if (!ok) void start();
  };
}

export async function start(): Promise<void> {
  try {
    await resync();
    openStream();
  } catch {
    setConnected(false);
  }
}

export function stop(): void {
  source?.close();
  source = undefined;
  setConnected(false);
}

/** A hidden tab cuts its stream after 30 s and comes back by snapshot, to spare battery and daemon. */
export function watchVisibility(): void {
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) hiddenTimer = setTimeout(stop, HIDDEN_CUTOFF_MS);
    else {
      clearTimeout(hiddenTimer);
      if (!source) void start();
    }
  });
}

/** Sends an intent and returns the daemon's reply; null when the daemon did not answer. */
export async function ask(command: Command): Promise<Reply | null> {
  try {
    const res = await fetch("/api/commands", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(command),
    });
    return res.ok ? ((await res.json()) as Reply) : null;
  } catch {
    return null;
  }
}

export async function send(command: Command): Promise<boolean> {
  try {
    const res = await fetch("/api/commands", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(command),
    });
    return res.ok;
  } catch {
    return false;
  }
}
