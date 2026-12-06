import { classHighlighter, highlightCode } from "@lezer/highlight";

type Parser = { parse(code: string): Parameters<typeof highlightCode>[1] };

/** A grammar is its own chunk, loaded when a block of that language first shows. */
const GRAMMARS: Record<string, () => Promise<Parser>> = {
  rust: async () => (await import("@codemirror/lang-rust")).rustLanguage.parser,
  json: async () => (await import("@codemirror/lang-json")).jsonLanguage.parser,
  ts: async () => (await import("@codemirror/lang-javascript")).typescriptLanguage.parser,
  tsx: async () => (await import("@codemirror/lang-javascript")).tsxLanguage.parser,
  js: async () => (await import("@codemirror/lang-javascript")).javascriptLanguage.parser,
  jsx: async () => (await import("@codemirror/lang-javascript")).jsxLanguage.parser,
};
const ALIASES: Record<string, string> = {
  rs: "rust",
  typescript: "ts",
  javascript: "js",
  mjs: "js",
  cjs: "js",
  jsonc: "json",
};

/** The code as spans of `[text, classes]`, `tok-*` classes from lezer; null for an unknown language. */
export async function highlight(code: string, lang: string): Promise<[string, string][] | null> {
  const key = lang.toLowerCase();
  const load = GRAMMARS[ALIASES[key] ?? key];
  if (!load) return null;
  const tree = (await load()).parse(code);
  const out: [string, string][] = [];
  highlightCode(
    code,
    tree,
    classHighlighter,
    (text, cls) => out.push([text, cls]),
    () => out.push(["\n", ""]),
  );
  return out;
}
