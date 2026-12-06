import { createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { t } from "../i18n";
import { type AskRequest, asking } from "../ui";
import { Icon } from "./Icon";

function Dialog(props: { req: AskRequest }) {
  const [value, setValue] = createSignal(props.req.value);
  let root!: HTMLDivElement;
  const cancel = () => props.req.answer(null);
  const ok = () => props.req.answer(value().trim() || null);
  const keys = (e: KeyboardEvent) => e.key === "Escape" && cancel();
  onMount(() => {
    document.addEventListener("keydown", keys);
    const input = root.querySelector("input");
    input?.focus();
    input?.select();
  });
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="scrim" ref={root} onClick={(e) => e.target === e.currentTarget && cancel()}>
      <div class="modal np" role="dialog" aria-label={props.req.title}>
        <div class="np-h">
          <b>{props.req.title}</b>
          <button class="btn ghost icon sm" type="button" title={t("ask.cancel")} onClick={cancel}>
            <Icon name="x" />
          </button>
        </div>
        <div class="np-b">
          <Show
            when={props.req.choices.length > 0}
            fallback={
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  ok();
                }}
              >
                <input
                  class="input"
                  value={value()}
                  spellcheck={false}
                  onInput={(e) => setValue(e.currentTarget.value)}
                />
              </form>
            }
          >
            <div class="np-list">
              <For each={props.req.choices}>
                {(choice) => (
                  <button type="button" onClick={() => props.req.answer(choice)}>
                    <Icon name="layers" />
                    <span>{choice}</span>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>
        <div class="np-f">
          <span class="sp" />
          <button class="btn ghost" type="button" onClick={cancel}>
            {t("ask.cancel")}
          </button>
          <Show when={props.req.choices.length === 0}>
            <button class="btn primary" type="button" onClick={ok}>
              {t("ask.ok")}
            </button>
          </Show>
        </div>
      </div>
    </div>
  );
}

/** The question the app asks in place of the browser's own `prompt`. */
export function Ask() {
  return <Show when={asking()}>{(req) => <Dialog req={req()} />}</Show>;
}
