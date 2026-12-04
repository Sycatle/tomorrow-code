import { describe, expect, it } from "vitest";
import type { Decision } from "./gen/Decision";
import type { Snapshot } from "./gen/Snapshot";
import { applyDelta } from "./state";

const decision = (id: string, impact: number): Decision => ({
  id,
  kind: "question",
  title: id,
  context: "",
  impact,
  impact_label: "",
  signal: "good",
  estimate_secs: 10,
  created_at: 0,
  action: "Répondre",
  objective: null,
  project: null,
  outside_envelope: false,
  detail: { kind: "permission", command: "", note: "", proposal: null },
});

const empty = (): Snapshot => ({
  seq: 1,
  hosts: [],
  projects: [],
  decisions: [],
  sessions: [],
  objectives: [],
  accounts: [],
  feed: [],
  delivered: [],
  periods: [],
  capacity: [],
  routines: [],
  settings: { autopilot: true, auto_switch: true, quiet_hours: null },
});

describe("applyDelta", () => {
  it("orders decisions by impact", () => {
    const s = empty();
    applyDelta(s, { seq: 2, change: { op: "decision_upsert", value: decision("a", 1) } });
    applyDelta(s, { seq: 3, change: { op: "decision_upsert", value: decision("b", 5) } });
    expect(s.decisions.map((d) => d.id)).toEqual(["b", "a"]);
    expect(s.seq).toBe(3);
  });

  it("ignores an old delta and refuses a gap", () => {
    const s = empty();
    expect(applyDelta(s, { seq: 1, change: { op: "decision_remove", id: "x" } })).toBe(true);
    expect(applyDelta(s, { seq: 5, change: { op: "decision_remove", id: "x" } })).toBe(false);
    expect(s.seq).toBe(1);
  });
});
