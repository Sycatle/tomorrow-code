import { createEffect, createRoot, createSignal, on } from "solid-js";
import { createStore, produce, reconcile } from "solid-js/store";
import type { DetailDelta } from "../../gen/DetailDelta";
import type { SessionDetail } from "../../gen/SessionDetail";
import { applyDetailDelta } from "../../sessionState";

const HIDDEN_CUTOFF_MS = 30_000;

export type DetailLoad = "loading" | "ready" | "missing" | "error";

/** One session: its snapshot, then its numbered deltas; the stream is cut after 30 s on a hidden tab. */
export function createSessionDetail(id: () => string) {
  return createRoot((dispose) => {
    const [detail, setDetail] = createStore<{ value: SessionDetail | null }>({ value: null });
    const [load, setLoad] = createSignal<DetailLoad>("loading");
    const [connected, setConnected] = createSignal(false);
    let source: EventSource | undefined;
    let hiddenTimer: ReturnType<typeof setTimeout> | undefined;
    let current = "";

    const close = () => {
      source?.close();
      source = undefined;
      setConnected(false);
    };

    async function start(): Promise<void> {
      const target = id();
      current = target;
      try {
        const res = await fetch(`/api/session?id=${encodeURIComponent(target)}`);
        if (target !== current) return;
        if (res.status === 404) {
          setLoad("missing");
          return;
        }
        if (!res.ok) throw new Error(String(res.status));
        const snapshot: SessionDetail = await res.json();
        if (detail.value && detail.value.head.id === target) setDetail("value", reconcile(snapshot));
        else setDetail("value", snapshot);
        setLoad("ready");
        close();
        source = new EventSource(
          `/api/session/events?id=${encodeURIComponent(target)}&since=${snapshot.seq}`,
        );
        source.onopen = () => setConnected(true);
        source.onerror = () => setConnected(false);
        source.addEventListener("resync", () => void start());
        source.onmessage = (e) => {
          const delta: DetailDelta = JSON.parse(e.data);
          let ok = true;
          setDetail(
            produce((draft) => {
              if (draft.value) ok = applyDetailDelta(draft.value, delta);
            }),
          );
          if (!ok) void start();
        };
      } catch {
        setLoad("error");
        setConnected(false);
      }
    }

    createEffect(
      on(id, () => {
        close();
        setDetail("value", null);
        setLoad("loading");
        void start();
      }),
    );

    const onVisibility = () => {
      if (document.hidden) hiddenTimer = setTimeout(close, HIDDEN_CUTOFF_MS);
      else {
        clearTimeout(hiddenTimer);
        if (!source) void start();
      }
    };
    document.addEventListener("visibilitychange", onVisibility);

    return {
      detail: () => detail.value,
      load,
      connected,
      retry: () => void start(),
      dispose: () => {
        document.removeEventListener("visibilitychange", onVisibility);
        close();
        dispose();
      },
    };
  });
}
