import { For } from "solid-js";

/** Text with `code` spans between backticks. */
export function Rich(props: { text: string }) {
  const parts = () => props.text.split("`");
  return <For each={parts()}>{(p, i) => (i() % 2 === 1 ? <code>{p}</code> : p)}</For>;
}
