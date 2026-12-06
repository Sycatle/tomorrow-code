import { describe, expect, it } from "vitest";
import type { SessionDetail } from "./gen/SessionDetail";
import { applyDetailDelta } from "./sessionState";

const empty = (): SessionDetail => ({
  seq: 1,
  head: {
    id: "s",
    title: "",
    state: "working",
    branch: "",
    project: "",
    ticket: null,
    context_pct: 0,
    cache_pct: 0,
    cost: "",
    budget_pct: null,
    model: "",
    account: "",
    permission: "ask",
    worktree: "",
    journal: "",
    host: "",
    auto_unavailable: null,
    version: "",
    standing: null,
  },
  turns: [{ id: "t", user: { text: "", at: 0, attachments: [] }, blocks: [], recap: null }],
  team: [],
  todos: [],
  files: [],
  context: { total_k: 0, free_k: 0, compaction_k: 0, groups: [], pins: [] },
  queued: [],
  waiting: null,
  mission: [],
  tasks: [],
  commands: [],
  history: [],
  asks: [],
  permissions: [],
});

describe("applyDetailDelta", () => {
  it("appends then replaces a block", () => {
    const d = empty();
    applyDetailDelta(d, {
      seq: 2,
      change: { op: "block_set", turn: "t", index: 0, block: { block: "text", text: "a" } },
    });
    applyDetailDelta(d, {
      seq: 3,
      change: { op: "block_set", turn: "t", index: 0, block: { block: "text", text: "b" } },
    });
    expect(d.turns[0]?.blocks).toEqual([{ block: "text", text: "b" }]);
  });

  it("refuses a gap", () => {
    const d = empty();
    expect(applyDetailDelta(d, { seq: 5, change: { op: "waiting_set", waiting: null } })).toBe(false);
  });
});
