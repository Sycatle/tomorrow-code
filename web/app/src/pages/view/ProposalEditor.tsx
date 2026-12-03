import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
import { EditorView, keymap, lineNumbers } from "@codemirror/view";
import { onCleanup, onMount } from "solid-js";

/** The text an edit proposes, in an editor: every change goes up through `onChange`. */
export default function ProposalEditor(props: { text: string; onChange: (text: string) => void }) {
  let host!: HTMLDivElement;
  let view: EditorView | undefined;
  onMount(() => {
    view = new EditorView({
      parent: host,
      state: EditorState.create({
        doc: props.text,
        extensions: [
          lineNumbers(),
          history(),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          EditorView.updateListener.of((u) => u.docChanged && props.onChange(u.state.doc.toString())),
        ],
      }),
    });
    view.focus();
  });
  onCleanup(() => view?.destroy());
  return <div class="proposal-editor" ref={host} />;
}
