import type { Account } from "../src/gen/Account.ts";
import type { Decision } from "../src/gen/Decision.ts";
import type { DecisionKind } from "../src/gen/DecisionKind.ts";
import type { Host } from "../src/gen/Host.ts";
import type { Objective } from "../src/gen/Objective.ts";
import type { Project } from "../src/gen/Project.ts";
import type { Session } from "../src/gen/Session.ts";
import type { SessionState } from "../src/gen/SessionState.ts";
import type { Snapshot } from "../src/gen/Snapshot.ts";

export type Scenario = "default" | "load" | "empty";

const NOW = Math.floor(Date.now() / 1000);
const KINDS: DecisionKind[] = ["delivery", "scoping", "budget", "drift", "trust", "permission", "question"];
const STATES: SessionState[] = ["waiting", "working", "working", "queued", "paused", "done"];
const PROJECTS = ["tomorrow-code", "sycode-v1", "lowpoly-engine"];

const hosts = (): Host[] => [
  { id: "atlas", name: "atlas", detail: "cette machine", online: true },
  { id: "vps", name: "build-host", detail: "Tailscale · 34 ms", online: true },
  { id: "lab", name: "lab-arm", detail: "hors ligne depuis 2 j", online: false },
];

const projects = (): Project[] => [
  {
    id: "tomorrow-code",
    host: "atlas",
    path: "~/Workspace/tomorrow-code",
    github: true,
    color: 1,
    branch: "main",
    mode: null,
  },
  {
    id: "sycode-v1",
    host: "atlas",
    path: "~/Workspace/sycode-v1",
    github: true,
    color: 2,
    branch: "main",
    mode: null,
  },
  {
    id: "lowpoly-engine",
    host: "vps",
    path: "~/lowpoly-labs/engine",
    github: false,
    color: 3,
    branch: "dev",
    mode: "night",
  },
];

export const accounts = (): Account[] => [
  {
    id: "perso",
    name: "perso",
    provider: "Anthropic",
    plan: "Max 20×",
    usage: {
      kind: "subscription",
      window_5h: 87,
      window_5h_resets_at: NOW + 2460,
      window_7d: 58,
      window_7d_resets_at: NOW + 281000,
    },
  },
  {
    id: "pro",
    name: "pro",
    provider: "Anthropic",
    plan: "Max 5×",
    usage: {
      kind: "subscription",
      window_5h: 23,
      window_5h_resets_at: NOW + 11500,
      window_7d: 31,
      window_7d_resets_at: NOW + 180000,
    },
  },
  {
    id: "openai",
    name: "openai-api",
    provider: "OpenAI",
    plan: "Clé API",
    usage: { kind: "api", spent_cents: 1840, budget_cents: 5000 },
  },
  {
    id: "gemini",
    name: "gemini",
    provider: "Google",
    plan: "Gemini CLI",
    usage: { kind: "daily", used: 312, limit: 1000 },
  },
];

export function makeDecision(i: number): Decision {
  const kind = KINDS[i % KINDS.length] as DecisionKind;
  return {
    id: `d${i}`,
    kind,
    title: `Décision ${i} (${kind})`,
    context: "Contexte de la décision",
    impact: 1000 - i,
    impact_label: i % 3 === 0 ? "bloque un objectif" : "débloque un ticket",
    signal: i % 3 === 0 ? "bad" : i % 3 === 1 ? "warn" : "good",
    estimate_secs: 10 + (i % 6) * 30,
    created_at: NOW - i * 120,
    action: "Répondre",
    objective: `o${i % 5}`,
    project: PROJECTS[i % 3] ?? null,
    outside_envelope: i % 7 === 0,
  };
}

export function makeSession(i: number): Session {
  return {
    id: `s${i}`,
    title: `Session ${i}`,
    project: PROJECTS[i % 3] as string,
    branch: `feat/s${i}`,
    state: STATES[i % STATES.length] as SessionState,
    status: "lance les tests",
    account: i % 2 ? "pro" : "perso",
    started_at: NOW - i * 300,
    objective: `o${i % 5}`,
    ticket: `#${100 + i}`,
  };
}

const objective = (i: number): Objective => ({
  id: `o${i}`,
  project: PROJECTS[i % 3] as string,
  name: `Objectif ${i}`,
  done: i * 2,
  total: 12,
  health: i === 2 ? "blocked" : i === 1 ? "at_risk" : "on_track",
  due: NOW + (i + 3) * 86400,
  forecast: i === 1 ? NOW + 9 * 86400 : null,
  autopilot: i === 3 ? "night" : "auto",
  agents: i % 3,
  reason: i === 2 ? "3 questions de cadrage" : null,
});

export function snapshot(scenario: Scenario, seq: number): Snapshot {
  if (scenario === "empty")
    return {
      seq,
      hosts: hosts(),
      projects: [],
      decisions: [],
      sessions: [],
      objectives: [],
      accounts: accounts(),
    };
  const [d, s] = scenario === "load" ? [36, 50] : [4, 9];
  return {
    seq,
    hosts: hosts(),
    projects: projects(),
    decisions: Array.from({ length: d }, (_, i) => makeDecision(i)),
    sessions: Array.from({ length: s }, (_, i) => makeSession(i)),
    objectives: Array.from({ length: 5 }, (_, i) => objective(i)),
    accounts: accounts(),
  };
}
