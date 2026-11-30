import { For, type JSX } from "solid-js";

/** The "empty" state of a page (spec 6.3): an explanation and one or two actions. `code` spans come from backticks. */
export function EmptyBig(props: {
  title: string;
  text: string;
  actions: { label: string; run: () => void }[];
}) {
  const parts = () => props.text.split("`");
  return (
    <div class="card empty-big">
      <b>{props.title}</b>
      <p>
        <For each={parts()}>{(part, i): JSX.Element => (i() % 2 ? <code>{part}</code> : part)}</For>
      </p>
      <div class="ob-acts">
        <For each={props.actions}>
          {(a, i) => (
            <button class={`btn sm ${i() ? "ghost" : "primary"}`} type="button" onClick={a.run}>
              {a.label}
            </button>
          )}
        </For>
      </div>
    </div>
  );
}
