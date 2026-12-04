import { For } from "solid-js";

/** Text with **bold** spans: translations keep their emphasis without carrying markup. */
export function Bold(props: { text: string; class?: string }) {
  const parts = () => props.text.split("**");
  return <For each={parts()}>{(p, i) => (i() % 2 === 1 ? <b class={props.class}>{p}</b> : p)}</For>;
}

/** Text with `code` spans, as a backlog line writes a command or a file. */
export function Code(props: { text: string }) {
  const parts = () => props.text.split("`");
  return <For each={parts()}>{(p, i) => (i() % 2 === 1 ? <code>{p}</code> : p)}</For>;
}
