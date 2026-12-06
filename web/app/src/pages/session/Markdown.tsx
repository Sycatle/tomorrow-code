import { createMemo, createResource, For, type JSX, Show } from "solid-js";
import { t } from "../../i18n";
import { toast } from "../../ui";
import { type Inline, type Item, type Node, parse } from "./md";
import { PathLink } from "./Rich";

function Spans(props: { c: Inline[] }) {
  return <For each={props.c}>{(x) => <Span x={x} />}</For>;
}

function Span(props: { x: Inline }): JSX.Element {
  const x = props.x;
  switch (x.t) {
    case "text":
      return x.v;
    case "strong":
      return (
        <strong>
          <Spans c={x.c} />
        </strong>
      );
    case "em":
      return (
        <em>
          <Spans c={x.c} />
        </em>
      );
    case "del":
      return (
        <del>
          <Spans c={x.c} />
        </del>
      );
    case "br":
      return <br />;
    case "code":
      return x.path ? (
        <PathLink path={x.path}>
          <code>{x.v}</code>
        </PathLink>
      ) : (
        <code>{x.v}</code>
      );
    case "link":
      return x.path ? (
        <PathLink path={x.path}>
          <Spans c={x.c} />
        </PathLink>
      ) : (
        <a href={x.href} target="_blank" rel="noopener noreferrer">
          <Spans c={x.c} />
        </a>
      );
  }
}

/** A fenced block, highlighted by lezer once its grammar has loaded; plain text until then. */
function Code(props: { lang: string; v: string }) {
  const [spans] = createResource(
    () => [props.v, props.lang] as const,
    async ([v, lang]) => (await import("./highlight")).highlight(v, lang),
  );
  return (
    <div class="md-code-w">
      <button
        class="md-copy"
        type="button"
        onClick={() =>
          void navigator.clipboard?.writeText(props.v).then(() => toast(t("session.insp.copied")))
        }
      >
        {t("session.copy")}
      </button>
      <pre class="md-code">
        <code>
          <Show when={spans()} fallback={props.v}>
            {(s) => <For each={s()}>{([text, cls]) => (cls ? <span class={cls}>{text}</span> : text)}</For>}
          </Show>
        </code>
      </pre>
    </div>
  );
}

function ListItem(props: { it: Item }) {
  return (
    <li classList={{ task: props.it.task }}>
      <Show when={props.it.task}>
        <input type="checkbox" checked={props.it.checked} disabled />
      </Show>
      <Blocks nodes={props.it.c} />
    </li>
  );
}

function Blocks(props: { nodes: Node[] }) {
  return <For each={props.nodes}>{(n) => <BlockNode n={n} />}</For>;
}

function BlockNode(props: { n: Node }): JSX.Element {
  const n = props.n;
  switch (n.t) {
    case "p":
      return (
        <p>
          <Spans c={n.c} />
        </p>
      );
    case "h":
      return n.level <= 1 ? (
        <h2 class="md-h1">
          <Spans c={n.c} />
        </h2>
      ) : n.level === 2 ? (
        <h3 class="md-h2">
          <Spans c={n.c} />
        </h3>
      ) : (
        <h4 class="md-h3">
          <Spans c={n.c} />
        </h4>
      );
    case "list": {
      const items = <For each={n.items}>{(it) => <ListItem it={it} />}</For>;
      return n.ordered ? <ol start={n.start}>{items}</ol> : <ul>{items}</ul>;
    }
    case "code":
      return <Code lang={n.lang} v={n.v} />;
    case "quote":
      return (
        <blockquote>
          <Blocks nodes={n.c} />
        </blockquote>
      );
    case "hr":
      return <hr />;
    case "table":
      return (
        <div class="md-table">
          <table>
            <thead>
              <tr>
                <For each={n.head}>
                  {(c, i) => (
                    <th style={{ "text-align": n.align[i()] ?? undefined }}>
                      <Spans c={c} />
                    </th>
                  )}
                </For>
              </tr>
            </thead>
            <tbody>
              <For each={n.rows}>
                {(r) => (
                  <tr>
                    <For each={r}>
                      {(c, i) => (
                        <td style={{ "text-align": n.align[i()] ?? undefined }}>
                          <Spans c={c} />
                        </td>
                      )}
                    </For>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </div>
      );
  }
}

/** Markdown (an answer, a plan) rendered from plain data; `code` spans and path links open their file. */
export function Markdown(props: { text: string; class?: string }) {
  const nodes = createMemo(() => parse(props.text));
  return (
    <div class={`md ${props.class ?? ""}`}>
      <Blocks nodes={nodes()} />
    </div>
  );
}
