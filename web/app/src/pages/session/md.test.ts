import { describe, expect, it } from "vitest";
import { type Inline, type Node, parse, pathOf } from "./md";

const text = (c: Inline[]): string =>
  c.map((x) => (x.t === "text" || x.t === "code" ? x.v : "c" in x ? text(x.c) : "\n")).join("");

describe("parse", () => {
  it("reads a GFM table with its header and cells", () => {
    const [t] = parse("| Élément | Valeur |\n|---|---:|\n| Couverture | **93 %** |\n");
    expect(t?.t).toBe("table");
    const tb = t as Extract<Node, { t: "table" }>;
    expect(tb.head.map(text)).toEqual(["Élément", "Valeur"]);
    expect(tb.align).toEqual([null, "right"]);
    expect(tb.rows[0]?.[1]).toEqual([{ t: "strong", c: [{ t: "text", v: "93 %" }] }]);
  });

  it("keeps list items apart, tasks checked", () => {
    const [l] = parse("- un\n- deux\n- [x] fait\n") as Extract<Node, { t: "list" }>[];
    expect(l?.items.length).toBe(3);
    expect(l?.items[2]).toMatchObject({ task: true, checked: true });
    expect(text((l?.items[0]?.c[0] as Extract<Node, { t: "p" }>).c)).toBe("un");
  });

  it("marks bold, emphasis and strike", () => {
    const [p] = parse("**gras** *it* ~~barré~~") as Extract<Node, { t: "p" }>[];
    expect(p?.c.map((x) => x.t)).toEqual(["strong", "text", "em", "text", "del"]);
  });

  it("keeps fenced code and its language", () => {
    expect(parse("```rust\nfn main() {}\n```")).toEqual([{ t: "code", lang: "rust", v: "fn main() {}" }]);
  });

  it("makes a path in a code span or a link open the file", () => {
    const [p] = parse("Voir `src/lib.rs:42` et [le test](tests/a.ts), pas `cargo test`.") as Extract<
      Node,
      { t: "p" }
    >[];
    expect(p?.c).toContainEqual({ t: "code", v: "src/lib.rs:42", path: "src/lib.rs" });
    expect(p?.c).toContainEqual(expect.objectContaining({ t: "link", path: "tests/a.ts" }));
    expect(p?.c).toContainEqual({ t: "code", v: "cargo test", path: null });
    expect(pathOf("a/b.tsx:3:1")).toBe("a/b.tsx");
  });

  it("turns injected HTML and unsafe links into text", () => {
    const nodes = parse('<script>alert(1)</script>\n\nok <img src=x onerror="y"> [x](javascript:alert(1))');
    const flat = JSON.stringify(nodes);
    expect(flat).not.toContain('"t":"link"');
    for (const n of nodes) {
      expect(n.t).toBe("p");
      for (const x of (n as Extract<Node, { t: "p" }>).c) expect(["text", "strong", "em"]).toContain(x.t);
    }
    expect(flat).toContain("<script>");
  });
});
