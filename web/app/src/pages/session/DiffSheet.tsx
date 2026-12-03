import { For, onCleanup, onMount, Show } from "solid-js";
import { send } from "../../data";
import type { DiffScope } from "../../gen/DiffScope";
import type { SessionDetail } from "../../gen/SessionDetail";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";

const kind = (line: string) =>
  line.startsWith("+") && !line.startsWith("+++")
    ? "a"
    : line.startsWith("-") && !line.startsWith("---")
      ? "d"
      : line.startsWith("@@")
        ? "hunk"
        : "";

/** `/diff`: the changes of the last turn or of the session, full screen. */
export function DiffSheet(props: { d: SessionDetail; onClose: () => void }) {
  const scope = (): DiffScope => props.d.diff?.scope ?? "last_turn";
  const ask = (s: DiffScope) =>
    void send({ cmd: "session", session: props.d.head.id, command: { type: "diff", scope: s } });
  const keys = (e: KeyboardEvent) => e.key === "Escape" && props.onClose();
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="sheet-scrim">
      <div class="sheet wide" role="dialog" aria-label={t("session.diff.title")}>
        <div class="sheet-head">
          <code>{t("session.diff.title")}</code>
          <div class="seg" role="group" aria-label={t("session.diff.title")}>
            <button type="button" aria-pressed={scope() === "last_turn"} onClick={() => ask("last_turn")}>
              {t("session.diff.last")}
            </button>
            <button type="button" aria-pressed={scope() === "session"} onClick={() => ask("session")}>
              {t("session.diff.session")}
            </button>
          </div>
          <button
            class="btn ghost icon"
            type="button"
            title={t("session.close_preview")}
            onClick={props.onClose}
          >
            <Icon name="x" />
          </button>
        </div>
        <Show when={props.d.diff} fallback={<div class="calm">…</div>}>
          {(diff) => (
            <Show
              when={diff().error ?? diff().patch.trim()}
              fallback={<div class="calm">{t("session.diff.none")}</div>}
            >
              <Show when={diff().error}>{(e) => <div class="calm">{e()}</div>}</Show>
              <pre class="diff">
                <For each={diff().patch.split("\n")}>{(l) => <span class={kind(l)}>{l}</span>}</For>
              </pre>
            </Show>
          )}
        </Show>
      </div>
    </div>
  );
}
