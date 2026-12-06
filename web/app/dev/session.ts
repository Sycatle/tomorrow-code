import type { Block } from "../src/gen/Block.ts";
import type { DetailChange } from "../src/gen/DetailChange.ts";
import type { DetailDelta } from "../src/gen/DetailDelta.ts";
import type { Mate } from "../src/gen/Mate.ts";
import type { Session } from "../src/gen/Session.ts";
import type { SessionDetail } from "../src/gen/SessionDetail.ts";
import type { Step } from "../src/gen/Step.ts";
import type { Todo } from "../src/gen/Todo.ts";
import type { Turn } from "../src/gen/Turn.ts";

const now = () => Math.floor(Date.now() / 1000);

const mates = (state: "waiting" | "working" | "done", wire: string): Mate[] => [
  {
    id: "main",
    name: "agent",
    what: "",
    state: "working",
    time: null,
    role: "opus-5.5 · high",
    parent: null,
  },
  {
    id: "explore",
    name: "explore",
    what: state === "waiting" ? "va chercher les autres décodeurs SSE" : wire,
    state: state === "waiting" ? "queued" : state,
    time: null,
    role: "haiku-5.5 · lecture seule",
    parent: "main",
  },
  {
    id: "tests",
    name: "tests",
    what: state === "waiting" ? "attend le correctif pour lancer la suite" : "suite complète",
    state: state === "waiting" ? "queued" : state,
    time: null,
    role: "sonnet-5.5 · cargo test",
    parent: "main",
  },
  {
    id: "revue",
    name: "revue",
    what: state === "waiting" ? "confrontera le diff à l'ADR 0017" : "ADR 0017 : aucun écart",
    state: state === "waiting" ? "queued" : state,
    time: null,
    role: "sonnet-5.5 · ADR 0017",
    parent: "main",
  },
  {
    id: "lint",
    name: "clippy",
    what: "",
    state: state === "done" ? "done" : "queued",
    time: null,
    role: "outil, lancé par la revue",
    parent: "revue",
  },
];

const todos = (stage: number): Todo[] => [
  { text: "Trouver où les blocs sont perdus", state: "done", proofs: [] },
  { text: "Garder le reste du tampon", state: "done", proofs: [{ kind: "commit", sha: "4f67f8b2" }] },
  {
    text: "Test des blocs coupés",
    state: "done",
    proofs: [
      {
        kind: "check",
        command: "cargo test -p tmrw-provider",
        exit_code: 0,
        excerpt: "test result: ok. 41 passed",
      },
    ],
  },
  { text: "Cas UTF-8 coupé", state: stage === 0 ? "working" : "done", proofs: [] },
  {
    text: "clippy sur le workspace",
    state: stage === 0 ? "queued" : stage === 1 ? "working" : "done",
    proofs: [],
  },
];

const wireDiff: Step = {
  id: "s5",
  kind: "edit",
  title: "Edit `gemini/wire.rs`",
  summary: null,
  added: 8,
  removed: 3,
  status: "done",
  body: [
    {
      part: "diff",
      hunk: "@@ -131,9 +131,14 @@ impl SseDecoder",
      lines: [
        { kind: "context", text: "     let end = match self.buf.iter().rposition(|b| *b == b'\\n') {" },
        { kind: "removed", text: "-        Some(i) => i," },
        { kind: "added", text: "+        Some(i) => i + 1," },
        { kind: "added", text: "+        // Pas de fin de ligne : le bloc continue au chunk suivant." },
        { kind: "context", text: "         None => return Vec::new()," },
        { kind: "context", text: "     };" },
        { kind: "removed", text: "-    self.buf.clear();" },
        { kind: "removed", text: "-    let ready = self.buf.clone();" },
        { kind: "added", text: "+    let rest = self.buf.split_off(end);" },
        { kind: "added", text: "+    let ready = std::mem::replace(&mut self.buf, rest);" },
      ],
    },
  ],
};

const turn1 = (t0: number): Turn => ({
  id: "t1",
  user: {
    text: "Les blocs `thought` de Gemini disparaissent quand le stream coupe au milieu. Corrige et ajoute un test.",
    at: t0 - 780,
    attachments: [],
  },
  blocks: [
    { block: "intent", text: "Trouve où le décodeur perd les blocs coupés." },
    {
      block: "step",
      step: {
        id: "s1",
        kind: "reasoning",
        title: "Raisonnement",
        summary: "14 s",
        added: null,
        removed: null,
        status: "done",
        body: [
          {
            part: "text",
            text: "Le symptôme n'apparaît qu'avec des chunks longs : le tampon est probablement vidé avant que le bloc soit complet. Je commence par les appels à `decode`.",
          },
          { part: "raw", text: "thinking_tokens: 1 204 · signature: 9f3c…e1" },
        ],
      },
    },
    {
      block: "step",
      step: {
        id: "s2",
        kind: "grep",
        title: 'Grep `"thought"` dans `crates/tmrw-provider`',
        summary: "9 résultats",
        added: null,
        removed: null,
        status: "done",
        body: [{ part: "text", text: "3 dans `gemini/wire.rs`, 4 dans `gemini/mod.rs`, 2 dans les tests." }],
      },
    },
    {
      block: "step",
      step: {
        id: "s3",
        kind: "read",
        title: "Read `gemini/wire.rs`",
        summary: "212 lignes",
        added: null,
        removed: null,
        status: "done",
        body: [
          { part: "text", text: "Le décodeur SSE de Gemini : un tampon, une boucle sur les lignes `data:`." },
          { part: "open_file", path: "crates/tmrw-provider/src/gemini/wire.rs" },
        ],
      },
    },
    {
      block: "text",
      text: "Le décodeur vide son tampon à chaque événement : un bloc `thought` coupé sur deux chunks est perdu. Je garde le reste du tampon jusqu'au chunk suivant.",
    },
    { block: "step", step: wireDiff },
    {
      block: "step",
      step: {
        id: "s6",
        kind: "edit",
        title: "Edit `tests/gemini.rs` · test `thought_split_across_chunks`",
        summary: null,
        added: 34,
        removed: null,
        status: "done",
        body: [
          {
            part: "text",
            text: "Coupe un bloc `thought` à chaque octet possible et vérifie que le texte reconstitué est identique.",
          },
        ],
      },
    },
    {
      block: "step",
      step: {
        id: "s7",
        kind: "bash",
        title: "Bash `cargo test -p tmrw-provider`",
        summary: "41 verts · 38 s",
        added: null,
        removed: null,
        status: "done",
        body: [
          {
            part: "terminal",
            lines: [
              { kind: "plain", text: "running 41 tests" },
              { kind: "ok", text: "test gemini::thought_split_across_chunks ... ok" },
              { kind: "ok", text: "test gemini::stream_text_only ... ok" },
              ...Array.from({ length: 16 }, (_, i) => ({
                kind: "ok" as const,
                text: `test gemini::case_${i} ... ok`,
              })),
              { kind: "ok", text: "test result: ok. 41 passed; 0 failed" },
            ],
          },
        ],
      },
    },
    {
      block: "text",
      text: "## Bilan\n\nLe décodeur garde le reste du tampon (`gemini/wire.rs:88`) :\n\n| Élément | Valeur | Note |\n|---|---:|---|\n| Tests | **41** | tous verts |\n| Couverture | **93 %** | ~~88 %~~ avant |\n\n- un bloc `thought` coupé est recollé ;\n- le test `thought_split_across_chunks` le couvre.\n\n```rust\nfn keep_tail(buf: &mut String) -> usize {\n    // garde la fin incomplète\n    buf.len()\n}\n```",
    },
  ],
  recap: {
    files: 2,
    tests: "41 tests verts",
    secs: 192,
    cost: "1 % de 5 h",
    proofs: [
      {
        kind: "check",
        command: "cargo test -p tmrw-provider",
        exit_code: 0,
        excerpt: "test result: ok. 41 passed",
      },
    ],
  },
});

const turn2 = (t0: number): Turn => ({
  id: "t2",
  user: {
    text: "Vérifie aussi le cas où le chunk coupe au milieu d'un caractère UTF-8, puis lance clippy.",
    at: t0 - 60,
    attachments: [],
  },
  blocks: [],
  recap: null,
});

export function detailFor(s: Session): SessionDetail {
  const t0 = now();
  const isMain = s.id === "sse";
  return {
    seq: 1,
    mission: [],
    tasks: [],
    commands: [],
    history: [],
    asks: [],
    permissions: [],
    head: {
      id: s.id,
      budget_pct: null,
      auto_unavailable: null,
      standing: null,
      version: "0.4.0-dev+demo",
      title: s.title,
      state: s.state,
      branch: s.branch,
      project: s.project,
      ticket: s.ticket,
      context_pct: 46,
      cache_pct: 91,
      cost: "3 % de 5 h",
      model: "opus-5.5 · high",
      account: s.account,
      permission: "ask",
      worktree: `~/.tmrw/wt/${s.branch.replaceAll("/", "-")}`,
      journal: "sess_01JDQ7…4KX",
      host: "atlas",
    },
    turns: isMain ? [turn1(t0), turn2(t0)] : [{ ...turn1(t0), id: "t1" }],
    team: mates("waiting", ""),
    todos: todos(0),
    files: [
      { path: "crates/tmrw-provider/src/gemini/wire.rs", added: 8, removed: 3 },
      { path: "crates/tmrw-provider/tests/gemini.rs", added: 34, removed: 0 },
    ],
    context: {
      total_k: 200,
      free_k: 108,
      compaction_k: 40,
      pins: ["Les commits n'ont jamais de ligne Co-Authored-By."],
      groups: [
        {
          name: "Système",
          class: 0,
          items: [
            { name: "prompt système", k: 5 },
            { name: "CLAUDE.md", k: 3 },
          ],
        },
        {
          name: "Outils",
          class: 1,
          items: [
            { name: "définitions d'outils", k: 9 },
            { name: "MCP chrome-devtools", k: 3 },
          ],
        },
        {
          name: "Historique",
          class: 2,
          items: [
            { name: "tour 1", k: 26 },
            { name: "tour 2", k: 15 },
          ],
        },
        {
          name: "Fichiers lus",
          class: 3,
          items: [
            { name: "gemini/wire.rs", k: 11 },
            { name: "gemini/mod.rs", k: 8 },
            { name: "tests/gemini.rs", k: 7 },
            { name: "autres", k: 5 },
          ],
        },
      ],
    },
    queued: [],
    waiting: isMain ? { what: "lit ta demande", since: t0 } : null,
  };
}

/** The live turn of the main session, as timed changes. */
export function liveScript(): { at: number; change: DetailChange }[] {
  const t = (id: string, index: number, block: Block): DetailChange => ({
    op: "block_set",
    turn: id,
    index,
    block,
  });
  const step = (s: Step): Block => ({ block: "step", step: s });
  return [
    {
      at: 1500,
      change: { op: "waiting_set", waiting: { what: "cherche les décodeurs UTF-8", since: now() } },
    },
    {
      at: 2500,
      change: t("t2", 0, {
        block: "intent",
        text: "Vérifie la coupure au milieu d'un caractère UTF-8, puis lance clippy.",
      }),
    },
    {
      at: 2600,
      change: {
        op: "team_set",
        team: mates("working", "va chercher les autres décodeurs SSE").map((m) =>
          m.id === "explore" ? { ...m, state: "working" as const } : m,
        ),
      },
    },
    {
      at: 3500,
      change: t(
        "t2",
        1,
        step({
          id: "u1",
          kind: "grep",
          title: "Grep `from_utf8` dans `crates/tmrw-provider`",
          summary: null,
          added: null,
          removed: null,
          status: "running",
          body: [],
        }),
      ),
    },
    {
      at: 5000,
      change: t(
        "t2",
        1,
        step({
          id: "u1",
          kind: "grep",
          title: "Grep `from_utf8` dans `crates/tmrw-provider`",
          summary: "5 résultats",
          added: null,
          removed: null,
          status: "done",
          body: [
            {
              part: "text",
              text: "2 dans `gemini/wire.rs`, 3 dans les tests. Le décodeur garde déjà la fin invalide (`keep_tail`).",
            },
          ],
        }),
      ),
    },
    {
      at: 5600,
      change: t("t2", 2, {
        block: "text",
        text: "Le cas est couvert par `keep_tail`, mais aucun test ne coupe au milieu d'un caractère multi-octets. J'en ajoute un.",
      }),
    },
    {
      at: 7000,
      change: t(
        "t2",
        3,
        step({
          id: "u2",
          kind: "edit",
          title: "Edit `tests/gemini.rs` · test `utf8_split_across_chunks`",
          summary: null,
          added: 18,
          removed: null,
          status: "done",
          body: [
            { part: "text", text: "Coupe « é » et « 日 » à chaque octet et vérifie le texte reconstitué." },
          ],
        }),
      ),
    },
    {
      at: 7100,
      change: {
        op: "files_set",
        files: [
          { path: "crates/tmrw-provider/src/gemini/wire.rs", added: 8, removed: 3 },
          { path: "crates/tmrw-provider/tests/gemini.rs", added: 52, removed: 0 },
        ],
      },
    },
    { at: 7200, change: { op: "todos_set", todos: todos(1) } },
    {
      at: 8200,
      change: t(
        "t2",
        4,
        step({
          id: "u3",
          kind: "bash",
          title: "Bash `cargo clippy --workspace --all-targets -- -D warnings`",
          summary: null,
          added: null,
          removed: null,
          status: "running",
          body: [{ part: "terminal", lines: [{ kind: "plain", text: "    Checking tmrw-provider v0.0.0" }] }],
        }),
      ),
    },
    {
      at: 11000,
      change: t(
        "t2",
        4,
        step({
          id: "u3",
          kind: "bash",
          title: "Bash `cargo clippy --workspace --all-targets -- -D warnings`",
          summary: "aucun avertissement · 34 s",
          added: null,
          removed: null,
          status: "done",
          body: [
            {
              part: "terminal",
              lines: [
                { kind: "plain", text: "    Checking tmrw-provider v0.0.0" },
                { kind: "ok", text: "    Finished `dev` profile in 33.8s" },
              ],
            },
          ],
        }),
      ),
    },
    { at: 11200, change: { op: "todos_set", todos: todos(2) } },
    { at: 11300, change: { op: "team_set", team: mates("done", "décodeurs SSE relus") } },
    {
      at: 11500,
      change: {
        op: "recap_set",
        turn: "t2",
        recap: { files: 1, tests: "clippy sans avertissement", secs: 41, cost: "1 % de 5 h", proofs: [] },
      },
    },
    { at: 11600, change: { op: "waiting_set", waiting: null } },
  ];
}

export type { DetailDelta };
