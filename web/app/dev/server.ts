// Faux daemon pour le développement du front : même contrat que `tmrw-web`, données factices.
// Usage : node dev/server.ts [--scenario default|load|empty] [--latency ms] [--tick ms]
import { createServer, type ServerResponse } from "node:http";
import { parseArgs } from "node:util";
import type { Change } from "../src/gen/Change.ts";
import type { Command } from "../src/gen/Command.ts";
import type { Delta } from "../src/gen/Delta.ts";
import type { Reply } from "../src/gen/Reply.ts";
import type { Snapshot } from "../src/gen/Snapshot.ts";
import { makeDecision, makeSession, type Scenario, snapshot } from "./scenarios.ts";

const { values } = parseArgs({
  options: {
    scenario: { type: "string", default: "default" },
    latency: { type: "string", default: "0" },
    tick: { type: "string", default: "1000" },
    port: { type: "string", default: "8787" },
  },
});
const latency = Number(values.latency);
const state: Snapshot = snapshot(values.scenario as Scenario, 1);
const log: Delta[] = [];
const clients = new Set<ServerResponse>();
let next = 1000;

function emit(change: Change): void {
  const delta: Delta = { seq: state.seq + 1, change };
  state.seq = delta.seq;
  applyLocal(change);
  log.push(delta);
  if (log.length > 500) log.shift();
  for (const c of clients) c.write(`id: ${delta.seq}\ndata: ${JSON.stringify(delta)}\n\n`);
}

function applyLocal(change: Change): void {
  const upsert = <T extends { id: string }>(list: T[], v: T) => {
    const i = list.findIndex((x) => x.id === v.id);
    if (i < 0) list.push(v);
    else list[i] = v;
  };
  switch (change.op) {
    case "decision_upsert":
      upsert(state.decisions, change.value);
      break;
    case "decision_remove":
      state.decisions = state.decisions.filter((d) => d.id !== change.id);
      break;
    case "session_upsert":
      upsert(state.sessions, change.value);
      break;
    case "session_remove":
      state.sessions = state.sessions.filter((s) => s.id !== change.id);
      break;
    case "objective_upsert":
      upsert(state.objectives, change.value);
      break;
    case "account_upsert":
      upsert(state.accounts, change.value);
      break;
    case "feed_add":
      state.feed.unshift(change.value);
      break;
    case "delivered_add":
      state.delivered.unshift(change.value);
      break;
    case "settings_set":
      state.settings = change.value;
      break;
  }
}

const tick = Number(values.tick);
if (tick > 0) {
  setInterval(() => {
    const r = Math.random();
    if (r < 0.7 && state.sessions.length) {
      const s = state.sessions[Math.floor(Math.random() * state.sessions.length)];
      if (s)
        emit({ op: "session_upsert", value: { ...s, status: `étape ${Math.floor(Math.random() * 99)}` } });
    } else if (r < 0.9) emit({ op: "decision_upsert", value: makeDecision(next++) });
    else emit({ op: "session_upsert", value: makeSession(next++) });
  }, tick);
}

const QUESTION = /^(o[uù] en est|qu.est-ce|combien|co[uû]t|montre|pause|where|what|how)/i;

function reply(text: string, project: string | null): Reply {
  if (QUESTION.test(text.trim()))
    return {
      reply: "answer",
      text: `Réponse simulée à : ${text}`,
      actions: [{ label: "Ouvrir", primary: true, command: null }],
    };
  if (!project) return { reply: "ask_project" };
  return { reply: "started", session: "s-new" };
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

createServer(async (req, res) => {
  if (latency) await sleep(latency);
  const url = new URL(req.url ?? "/", "http://x");
  if (url.pathname === "/snapshot") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(state));
  } else if (url.pathname === "/events") {
    const since = Number(url.searchParams.get("since") ?? req.headers["last-event-id"] ?? state.seq);
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    res.write(": open\n\n");
    for (const d of log) if (d.seq > since) res.write(`id: ${d.seq}\ndata: ${JSON.stringify(d)}\n\n`);
    clients.add(res);
    req.on("close", () => clients.delete(res));
  } else if (url.pathname === "/commands" && req.method === "POST") {
    let body = "";
    for await (const chunk of req) body += chunk;
    const cmd = JSON.parse(body) as Command;
    if (cmd.cmd === "resolve_decision" || cmd.cmd === "snooze_decision")
      emit({ op: "decision_remove", id: cmd.id });
    else if (cmd.cmd === "set_autopilot_global")
      emit({ op: "settings_set", value: { ...state.settings, autopilot: cmd.enabled } });
    else if (cmd.cmd === "set_auto_switch")
      emit({ op: "settings_set", value: { ...state.settings, auto_switch: cmd.enabled } });
    else if (cmd.cmd === "set_autopilot") {
      const o = state.objectives.find((x) => x.id === cmd.objective);
      if (o) emit({ op: "objective_upsert", value: { ...o, autopilot: cmd.mode } });
    }
    res.statusCode = 204;
    res.end();
  } else if (url.pathname === "/__dev/drop") {
    for (const c of clients) c.end();
    res.end("dropped");
  } else {
    res.statusCode = 404;
    res.end();
  }
}).listen(Number(values.port), "127.0.0.1", () =>
  console.log(`faux daemon sur http://127.0.0.1:${values.port} (${values.scenario})`),
);
