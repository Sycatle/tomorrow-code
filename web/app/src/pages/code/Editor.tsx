import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { HighlightStyle, indentUnit, syntaxHighlighting } from "@codemirror/language";
import { Compartment, EditorState, type Extension } from "@codemirror/state";
import { drawSelection, EditorView, highlightActiveLineGutter, keymap, lineNumbers } from "@codemirror/view";
import { tags } from "@lezer/highlight";
import { createEffect, onCleanup, onMount } from "solid-js";
import type { Buffer } from "./workspace";

const style = HighlightStyle.define([
  { tag: [tags.comment, tags.docComment], color: "var(--faint)", fontStyle: "italic" },
  { tag: [tags.string, tags.special(tags.string), tags.regexp], color: "var(--ok)" },
  {
    tag: [tags.keyword, tags.controlKeyword, tags.definitionKeyword, tags.modifier],
    color: "var(--strong)",
    fontWeight: "600",
  },
  { tag: [tags.typeName, tags.className, tags.namespace], color: "var(--tk-t)" },
  { tag: [tags.number, tags.bool, tags.null], color: "var(--warn)" },
  { tag: [tags.attributeName, tags.meta, tags.annotation], color: "var(--muted)" },
  { tag: [tags.heading, tags.strong], color: "var(--strong)", fontWeight: "600" },
  {
    tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.macroName],
    color: "var(--tk-f)",
  },
  { tag: tags.monospace, color: "var(--ok)" },
]);

/** A language is its own chunk: the editor loads fast, the grammar of the open file follows. */
const LANGUAGES: Record<string, () => Promise<Extension>> = {
  rust: async () => (await import("@codemirror/lang-rust")).rust(),
  markdown: async () => (await import("@codemirror/lang-markdown")).markdown(),
  json: async () => (await import("@codemirror/lang-json")).json(),
  typescript: async () =>
    (await import("@codemirror/lang-javascript")).javascript({ typescript: true, jsx: true }),
};

export default function Editor(props: {
  path: string;
  buffer: Buffer;
  at: { path: string; line: number } | null;
  onChange: (text: string) => void;
  onSave: () => void;
  onCursor: (line: number, col: number) => void;
}) {
  let host!: HTMLDivElement;
  let view: EditorView | undefined;
  const language = new Compartment();

  onMount(() => {
    view = new EditorView({
      parent: host,
      state: EditorState.create({
        doc: props.buffer.text,
        extensions: [
          lineNumbers(),
          highlightActiveLineGutter(),
          drawSelection(),
          history(),
          indentUnit.of("    "),
          syntaxHighlighting(style),
          language.of([]),
          keymap.of([
            { key: "Mod-s", preventDefault: true, run: () => (props.onSave(), true) },
            indentWithTab,
            ...defaultKeymap,
            ...historyKeymap,
          ]),
          EditorView.contentAttributes.of({
            "aria-label": props.path,
            spellcheck: "false",
            autocapitalize: "off",
          }),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) props.onChange(u.state.doc.toString());
            if (u.docChanged || u.selectionSet) {
              const head = u.state.selection.main.head;
              const l = u.state.doc.lineAt(head);
              props.onCursor(l.number, head - l.from + 1);
            }
          }),
        ],
      }),
    });
    props.onCursor(1, 1);
    void LANGUAGES[props.buffer.language]?.().then((ext) =>
      view?.dispatch({ effects: language.reconfigure(ext) }),
    );
  });
  createEffect(() => {
    const at = props.at;
    if (!view || !at) return;
    const l = view.state.doc.line(Math.min(at.line, view.state.doc.lines));
    view.dispatch({
      selection: { anchor: l.from },
      effects: EditorView.scrollIntoView(l.from, { y: "center" }),
    });
    view.focus();
  });
  onCleanup(() => view?.destroy());

  return <div class="ed" ref={host} />;
}
