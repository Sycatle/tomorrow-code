import { createMemo, createResource, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";

interface Row {
  id: string;
  link: string;
  version: number;
  title: string;
  kind: string;
  at_ms: number;
}

async function load(): Promise<Row[]> {
  const res = await fetch("/api/artifacts");
  return res.ok ? ((await res.json()) as Row[]) : [];
}

const PINS = "tmrw.artifacts.pinned";

function loadPins(): string[] {
  try {
    return JSON.parse(localStorage.getItem(PINS) ?? "[]") as string[];
  } catch {
    return [];
  }
}

export default function Artifacts() {
  const [raw] = createResource(load);
  const [pins, setPins] = createSignal(loadPins());
  const rows = createMemo(() => {
    const p = pins();
    const all = raw() ?? [];
    return [...all.filter((r) => p.includes(r.id)), ...all.filter((r) => !p.includes(r.id))];
  });
  const toggle = (id: string) => {
    const next = pins().includes(id) ? pins().filter((x) => x !== id) : [...pins(), id];
    setPins(next);
    try {
      localStorage.setItem(PINS, JSON.stringify(next));
    } catch {
      /* storage blocked: the pin lasts until the page closes */
    }
  };
  return (
    <div class="page">
      <Show when={rows().length > 0} fallback={<p>{t("artifacts.empty")}</p>}>
        <For each={rows()}>
          {(row) => (
            <p>
              <button type="button" aria-pressed={pins().includes(row.id)} onClick={() => toggle(row.id)}>
                {pins().includes(row.id) ? t("artifacts.unpin") : t("artifacts.pin")}
              </button>{" "}
              <a href={row.link} target="_blank" rel="noopener">
                {row.title}
              </a>{" "}
              <small>
                {row.kind} · v{row.version} · {new Date(row.at_ms).toLocaleString()}
              </small>
            </p>
          )}
        </For>
      </Show>
    </div>
  );
}
