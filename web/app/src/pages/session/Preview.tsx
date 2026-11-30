import { createResource, For, onCleanup, onMount, Show } from "solid-js";
import type { FilePreview } from "../../gen/FilePreview";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";

async function load(path: string): Promise<FilePreview | null> {
  const res = await fetch(`/api/preview?path=${encodeURIComponent(path)}`);
  return res.ok ? ((await res.json()) as FilePreview) : null;
}

const KEYWORDS =
  /\b(fn|let|mut|match|return|impl|pub|for|in|crate|Some|None|Ok|Err|const|import|export|from|if|else)\b/g;

/** One line, its comment and its keywords marked; the rest stays plain text. */
function Line(props: { text: string }) {
  const cut = () => {
    const i = props.text.indexOf("//");
    return i < 0 ? [props.text, ""] : [props.text.slice(0, i), props.text.slice(i)];
  };
  const parts = () => cut()[0]?.split(KEYWORDS) ?? [];
  return (
    <>
      <For each={parts()}>{(p, i) => (i() % 2 ? <span class="k">{p}</span> : p)}</For>
      <Show when={cut()[1]}>
        <span class="c">{cut()[1]}</span>
      </Show>
    </>
  );
}

/** The file as a session changed it: read-only, the touched lines marked. */
export default function Preview(props: { path: string; onClose: () => void }) {
  const [file] = createResource(() => props.path, load);
  const keys = (e: KeyboardEvent) => e.key === "Escape" && props.onClose();
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="sheet-scrim" onClick={(e) => e.target === e.currentTarget && props.onClose()}>
      <div class="sheet" role="dialog" aria-label={t("session.preview")}>
        <div class="sheet-head">
          <code>{props.path}</code>
          <Show when={file()}>
            {(f) => <span class="tag">{t("session.changed_lines", { n: f().changed.length })}</span>}
          </Show>
          <button
            class="btn ghost icon"
            type="button"
            title={t("session.close_preview")}
            onClick={props.onClose}
          >
            <Icon name="x" />
          </button>
        </div>
        <div class="code-view">
          <For each={file()?.lines}>
            {(text, i) => {
              const n = () => (file()?.start ?? 1) + i();
              return (
                <div class={`l ${file()?.changed.includes(n()) ? "chg" : ""}`}>
                  <i>{n()}</i>
                  <span>{text ? <Line text={text} /> : " "}</span>
                </div>
              );
            }}
          </For>
        </div>
      </div>
    </div>
  );
}
