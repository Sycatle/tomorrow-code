import { For, Match, Switch } from "solid-js";
import { Rich } from "./Rich";

type Block =
  | { kind: "heading"; level: number; text: string }
  | { kind: "list"; ordered: boolean; items: string[] }
  | { kind: "code"; text: string }
  | { kind: "paragraph"; text: string };

/** Splits Markdown into headings, lists, fenced code and paragraphs; inline marks stay text. */
export function blocks(source: string): Block[] {
  const out: Block[] = [];
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const at = (i: number) => lines[i] ?? "";
  const ITEM = /^\s*(?:[-*+]|(\d+)[.)])\s+(.*)$/;
  let i = 0;
  while (i < lines.length) {
    const line = at(i);
    if (line.trim().startsWith("```")) {
      const code: string[] = [];
      i++;
      while (i < lines.length && !at(i).trim().startsWith("```")) code.push(at(i++));
      i++;
      out.push({ kind: "code", text: code.join("\n") });
      continue;
    }
    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    if (heading) {
      out.push({ kind: "heading", level: (heading[1] ?? "#").length, text: heading[2] ?? "" });
      i++;
      continue;
    }
    const item = ITEM.exec(line);
    if (item) {
      const ordered = item[1] !== undefined;
      const items: string[] = [];
      while (i < lines.length) {
        const next = ITEM.exec(at(i));
        if (next && (next[1] !== undefined) === ordered) items.push(next[2] ?? "");
        else if (items.length && /^\s{2,}\S/.test(at(i))) items[items.length - 1] += ` ${at(i).trim()}`;
        else break;
        i++;
      }
      out.push({ kind: "list", ordered, items });
      continue;
    }
    if (!line.trim()) {
      i++;
      continue;
    }
    const text: string[] = [];
    while (i < lines.length && at(i).trim() && !/^(#{1,6}\s|```|\s*([-*+]|\d+[.)])\s)/.test(at(i))) {
      text.push(at(i++).trim());
    }
    out.push({ kind: "paragraph", text: text.join(" ") });
  }
  return out;
}

/** A Markdown text (a plan) as blocks; `code` spans open their file as in the conversation. */
export function Markdown(props: { text: string; class?: string }) {
  return (
    <div class={props.class ?? "md"}>
      <For each={blocks(props.text)}>
        {(b) => (
          <Switch>
            <Match when={b.kind === "heading" && b}>
              {(h) => (
                <p class={`md-h md-h${Math.min(h().level, 3)}`}>
                  <Rich text={h().text} />
                </p>
              )}
            </Match>
            <Match when={b.kind === "list" && b}>
              {(l) => {
                const items = () => (
                  <For each={l().items}>
                    {(it) => (
                      <li>
                        <Rich text={it} />
                      </li>
                    )}
                  </For>
                );
                return l().ordered ? <ol>{items()}</ol> : <ul>{items()}</ul>;
              }}
            </Match>
            <Match when={b.kind === "code" && b}>
              {(c) => (
                <pre>
                  <code>{c().text}</code>
                </pre>
              )}
            </Match>
            <Match when={b.kind === "paragraph" && b}>
              {(p) => (
                <p>
                  <Rich text={p().text} />
                </p>
              )}
            </Match>
          </Switch>
        )}
      </For>
    </div>
  );
}
