import { For, type JSX } from "solid-js";
import { pathOf } from "./md";
import { setPreviewPath } from "./previewState";

/** A link that opens a file in the preview. */
export function PathLink(props: { path: string; children: JSX.Element }) {
  return (
    <a
      href={`#${props.path}`}
      class="path"
      onClick={(e) => {
        e.preventDefault();
        setPreviewPath(props.path);
      }}
    >
      {props.children}
    </a>
  );
}

/** Text with `code` spans between backticks; a span that is a file path opens its preview. */
export function Rich(props: { text: string }) {
  const parts = () => props.text.split("`");
  return (
    <For each={parts()}>
      {(p, i) => {
        if (i() % 2 === 0) return p;
        const path = pathOf(p);
        return path ? (
          <PathLink path={path}>
            <code>{p}</code>
          </PathLink>
        ) : (
          <code>{p}</code>
        );
      }}
    </For>
  );
}
