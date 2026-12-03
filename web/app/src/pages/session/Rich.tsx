import { For } from "solid-js";
import { setPreviewPath } from "./previewState";

/** A relative or absolute path, with an extension, and an optional `:line`. */
const PATH = /^((?:\.{0,2}\/)?(?:[\w.@-]+\/)*[\w.@-]+\.[A-Za-z0-9]{1,8})(?::\d+(?::\d+)?)?$/;

/** Text with `code` spans between backticks; a span that is a file path opens its preview. */
export function Rich(props: { text: string }) {
  const parts = () => props.text.split("`");
  return (
    <For each={parts()}>
      {(p, i) => {
        if (i() % 2 === 0) return p;
        const path = PATH.exec(p)?.[1];
        return path ? (
          <a
            href={`#${path}`}
            class="path"
            onClick={(e) => {
              e.preventDefault();
              setPreviewPath(path);
            }}
          >
            <code>{p}</code>
          </a>
        ) : (
          <code>{p}</code>
        );
      }}
    </For>
  );
}
