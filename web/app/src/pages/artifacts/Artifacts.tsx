import { createResource, For, Show } from "solid-js";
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

export default function Artifacts() {
  const [rows] = createResource(load);
  return (
    <div class="page">
      <Show when={(rows() ?? []).length > 0} fallback={<p>{t("artifacts.empty")}</p>}>
        <For each={rows()}>
          {(row) => (
            <p>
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
