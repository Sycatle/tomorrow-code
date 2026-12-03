import type { Block } from "../../gen/Block";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { Turn } from "../../gen/Turn";

/** What a block says in a conversation as text; a step is its title. */
function blockText(b: Block): string {
  switch (b.block) {
    case "text":
    case "intent":
    case "notice":
      return b.text;
    case "step":
      return `[${b.step.title}]`;
    default:
      return "";
  }
}

/** The answer of a turn: the text of its blocks, steps left out. */
export function answerText(turn: Turn): string {
  return turn.blocks
    .filter((b) => b.block === "text")
    .map(blockText)
    .join("\n\n");
}

/** The conversation as text, as `/export` writes it. */
export function conversationText(d: SessionDetail): string {
  const out = [`# ${d.head.title}`];
  for (const turn of d.turns) {
    out.push(`## User\n\n${turn.user.text}`);
    const body = turn.blocks.map(blockText).filter(Boolean).join("\n\n");
    if (body) out.push(`## Assistant\n\n${body}`);
  }
  return `${out.join("\n\n")}\n`;
}

/** `/export`, "Exporter": saves the conversation as a text file. */
export function exportSession(d: SessionDetail) {
  const url = URL.createObjectURL(new Blob([conversationText(d)], { type: "text/markdown" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `${d.head.title.replace(/[^\p{L}\p{N}]+/gu, "-") || "session"}.md`;
  a.click();
  URL.revokeObjectURL(url);
}
