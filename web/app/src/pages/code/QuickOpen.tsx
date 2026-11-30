import { createMemo, createResource, createSignal, For, onMount, Show } from "solid-js";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";

const fuzzy = (q: string, s: string): boolean => {
  let i = 0;
  for (const ch of s.toLowerCase()) if (ch === q[i]) i++;
  return i === q.length;
};

async function files(): Promise<string[]> {
  const res = await fetch("/api/files");
  return res.ok ? ((await res.json()) as string[]) : [];
}

/** Ctrl-P: fuzzy search on the project's paths. */
export default function QuickOpen(props: { onPick: (path: string) => void; onClose: () => void }) {
  const [all] = createResource(files);
  const [query, setQuery] = createSignal("");
  const [sel, setSel] = createSignal(0);
  let input!: HTMLInputElement;
  onMount(() => input.focus());

  const results = createMemo(() => {
    const q = query().toLowerCase().replace(/\s/g, "");
    const named = (p: string) => p.split("/").pop()?.toLowerCase().includes(q) ?? false;
    return (all() ?? [])
      .filter((p) => !q || fuzzy(q, p))
      .sort((a, b) => Number(named(b)) - Number(named(a)))
      .slice(0, 12);
  });
  const pick = (path: string | undefined) => {
    if (!path) return;
    props.onClose();
    props.onPick(path);
  };
  const onKey = (e: KeyboardEvent) => {
    const n = results().length;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setSel((i) => (i + (e.key === "ArrowDown" ? 1 : -1) + n) % Math.max(n, 1));
    } else if (e.key === "Enter") pick(results()[sel()]);
    else if (e.key === "Escape") props.onClose();
  };

  return (
    <div class="scrim" onClick={(e) => e.target === e.currentTarget && props.onClose()}>
      <div class="palette" role="dialog" aria-label={t("code.qo")}>
        <input
          ref={input}
          type="text"
          placeholder={t("code.qo_ph")}
          aria-label={t("code.qo")}
          value={query()}
          onInput={(e) => {
            setQuery(e.currentTarget.value);
            setSel(0);
          }}
          onKeyDown={onKey}
        />
        <div class="qo-list" role="listbox">
          <For each={results()} fallback={<div class="muted">{t("code.qo_none")}</div>}>
            {(p, i) => (
              <div role="option" aria-selected={i() === sel()} onClick={() => pick(p)}>
                <Icon name="file" />
                <span>{p.slice(p.lastIndexOf("/") + 1)}</span>
                <Show when={p.includes("/")}>
                  <small>{p.slice(0, p.lastIndexOf("/"))}</small>
                </Show>
              </div>
            )}
          </For>
        </div>
      </div>
    </div>
  );
}
