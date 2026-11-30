import { createSignal, onCleanup } from "solid-js";
import { createStore, produce } from "solid-js/store";
import { render } from "solid-js/web";
import type { Delta } from "./gen/Delta";
import type { Snapshot } from "./gen/Snapshot";
import { applyDelta } from "./state";

const [state, setState] = createStore<Snapshot>({
  seq: 0,
  decisions: [],
  sessions: [],
  objectives: [],
  accounts: [],
});
const [online, setOnline] = createSignal(false);

async function resync(): Promise<void> {
  const snapshot: Snapshot = await (await fetch("/snapshot")).json();
  setState(snapshot);
}

function connect(): () => void {
  let source: EventSource | undefined;
  const open = async () => {
    await resync();
    source = new EventSource(`/events?since=${state.seq}`);
    source.onopen = () => setOnline(true);
    source.onerror = () => setOnline(false);
    source.onmessage = (e) => {
      const delta: Delta = JSON.parse(e.data);
      let ok = true;
      setState(
        produce((draft) => {
          ok = applyDelta(draft, delta);
        }),
      );
      if (!ok) {
        source?.close();
        void open();
      }
    };
  };
  void open();
  return () => source?.close();
}

function App() {
  onCleanup(connect());
  return (
    <main>
      <p>
        {online() ? "en ligne" : "hors ligne"} · seq {state.seq}
      </p>
      <p>
        {state.decisions.length} décisions · {state.sessions.length} sessions
      </p>
    </main>
  );
}

const root = document.getElementById("app");
if (root) render(() => <App />, root);
