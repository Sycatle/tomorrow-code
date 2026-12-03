// Faux daemon pour le développement du front : même contrat que `tmrw-web`, données factices.
// Usage : node dev/server.ts [--scenario default|load|empty] [--latency ms] [--tick ms]
import { readFileSync } from "node:fs";
import { createServer, type ServerResponse } from "node:http";
import { parseArgs } from "node:util";
import type { CapacityReport } from "../src/gen/CapacityReport.ts";
import type { Change } from "../src/gen/Change.ts";
import type { Command } from "../src/gen/Command.ts";
import type { Delivery } from "../src/gen/Delivery.ts";
import type { Delta } from "../src/gen/Delta.ts";
import type { DetailChange } from "../src/gen/DetailChange.ts";
import type { DetailDelta } from "../src/gen/DetailDelta.ts";
import type { Extensions } from "../src/gen/Extensions.ts";
import type { ObjectiveDetail } from "../src/gen/ObjectiveDetail.ts";
import type { Pairing } from "../src/gen/Pairing.ts";
import type { PullRequests } from "../src/gen/PullRequests.ts";
import type { Reply } from "../src/gen/Reply.ts";
import type { SessionDetail } from "../src/gen/SessionDetail.ts";
import type { Snapshot } from "../src/gen/Snapshot.ts";
import type { SystemReport } from "../src/gen/SystemReport.ts";
import { applyDetailChange } from "../src/sessionState.ts";
import { attachTerminals, files, git, preview, readFile, saveFile, search, tree } from "./code.ts";
import { DISCOVERY, projectFrom, WELCOME } from "./project.ts";
import { extra, makeDecision, makeSession, type Scenario, snapshot } from "./scenarios.ts";
import { detailFor, liveScript } from "./session.ts";
import { setSetting, settingsDoc } from "./settings.ts";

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
    case "project_upsert":
      upsert(state.projects, change.value);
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

// Session detail: one numbered stream per session. The main session ("sse") plays a live turn.
interface DetailStream {
  detail: SessionDetail;
  log: DetailDelta[];
  clients: Set<ServerResponse>;
}
const details = new Map<string, DetailStream>();

function detailStream(id: string): DetailStream | undefined {
  let d = details.get(id);
  if (d) return d;
  const session = state.sessions.find((x) => x.id === id);
  if (!session) return undefined;
  d = { detail: detailFor(session), log: [], clients: new Set() };
  details.set(id, d);
  if (id === "sse") {
    for (const { at, change } of liveScript()) {
      setTimeout(() => {
        const stream = d as DetailStream;
        const delta: DetailDelta = { seq: stream.detail.seq + 1, change };
        applyDetailChange(stream.detail, change);
        stream.detail.seq = delta.seq;
        stream.log.push(delta);
        for (const c of stream.clients) c.write(`id: ${delta.seq}\ndata: ${JSON.stringify(delta)}\n\n`);
      }, at);
    }
  }
  return d;
}

const revoked = new Set<string>();
const forgotten = new Set<string>();
const sandbox = { mode: "auto_allow", strict: false, excluded: ["docker:*"] } as {
  mode: "auto_allow" | "regular" | "off";
  strict: boolean;
  excluded: string[];
};

/** A stand-in for the QR code the daemon draws: deterministic noise with the three corner marks. */
function fakeQr(): string {
  const n = 25;
  let seed = 7;
  const rnd = () => (seed = (seed * 9301 + 49297) % 233280) / 233280;
  const finder = (x: number, y: number) => (x < 7 && y < 7) || (x >= n - 7 && y < 7) || (x < 7 && y >= n - 7);
  let cells = "";
  for (let y = 0; y < n; y++)
    for (let x = 0; x < n; x++)
      if (!finder(x, y) && rnd() > 0.52) cells += `<rect x="${x}" y="${y}" width="1" height="1"/>`;
  const f = (x: number, y: number) =>
    `<rect x="${x}" y="${y}" width="7" height="7"/><rect x="${x + 1}" y="${y + 1}" width="5" height="5" fill="#fff"/><rect x="${x + 2}" y="${y + 2}" width="3" height="3"/>`;
  return `<svg viewBox="0 0 ${n} ${n}" shape-rendering="crispEdges" fill="#09090b">${f(0, 0)}${f(n - 7, 0)}${f(0, n - 7)}${cells}</svg>`;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

const server = createServer(async (req, res) => {
  if (latency) await sleep(latency);
  const url = new URL(req.url ?? "/", "http://x");
  if (url.pathname === "/api/snapshot") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(state));
  } else if (url.pathname === "/api/objective") {
    const o = state.objectives.find((x) => x.id === url.searchParams.get("id"));
    if (!o) {
      res.statusCode = 404;
      res.end();
      return;
    }
    const tickets = extra.tickets.filter((t) => t.objective === o.id);
    const detail: ObjectiveDetail = {
      objective: o,
      levers: o.health === "at_risk" ? (extra.levers[o.id] ?? []) : [],
      tickets,
      more_done: Math.max(0, o.done - tickets.filter((t) => t.state === "done").length),
      feed: state.feed.filter((f) => f.objective === o.id),
    };
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(detail));
  } else if (url.pathname === "/api/bilan" || url.pathname === "/api/history") {
    const j = JSON.parse(readFileSync(new URL("./fixtures/journal.json", import.meta.url), "utf8"));
    const t = Math.floor(Date.now() / 1000);
    res.setHeader("content-type", "application/json");
    if (url.pathname === "/api/bilan") {
      const b = j.bilan[url.searchParams.get("period") ?? "week"] ?? j.bilan.week;
      res.end(
        JSON.stringify({
          ...b,
          from: t + b.from,
          to: t + b.to,
          projects: j.projects,
          delivered: j.delivered.map((d: { at: number }) => ({ ...d, at: t + d.at })),
          stuck: j.stuck,
          drift: j.drift,
        }),
      );
    } else {
      const q = (url.searchParams.get("q") ?? "").toLowerCase();
      const stateFilter = url.searchParams.get("state") ?? "";
      const repo = url.searchParams.get("repo") ?? "";
      const day0 = new Date().setHours(0, 0, 0, 0) / 1000;
      const days = j.history
        .map((d: { day: number; items: Record<string, unknown>[] }) => ({
          day: day0 + d.day,
          items: d.items
            .filter(
              (i) =>
                (!stateFilter || i.state === stateFilter) &&
                (!repo || i.project === repo) &&
                (!q || `${i.title} ${i.result}`.toLowerCase().includes(q)),
            )
            .map((i) => ({ ...i, at: t + (i.at as number) })),
        }))
        .filter((d: { items: unknown[] }) => d.items.length > 0);
      const hits = q
        ? j.journal
            .filter((h: { text: string; session: string }) =>
              `${h.text} ${h.session}`.toLowerCase().includes(q),
            )
            .map((h: { at: number }) => ({ ...h, at: t + h.at }))
        : [];
      res.end(JSON.stringify({ days, hits }));
    }
  } else if (url.pathname === "/api/prs") {
    const prs = JSON.parse(
      readFileSync(new URL("./fixtures/prs.json", import.meta.url), "utf8"),
    ) as PullRequests;
    const t = Math.floor(Date.now() / 1000);
    prs.items = prs.items.map((p) => ({ ...p, created_at: t + p.created_at }));
    prs.auto_merge = prs.auto_merge.map((a) => ({ ...a, since: t + a.since }));
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(prs));
  } else if (url.pathname === "/api/delivery") {
    const del = JSON.parse(
      readFileSync(new URL("./fixtures/delivery.json", import.meta.url), "utf8"),
    ) as Delivery;
    const t = Math.floor(Date.now() / 1000);
    del.waiting_since = del.waiting_since === null ? null : t + del.waiting_since;
    del.timeline = del.timeline.map((e) => ({ ...e, at: t + e.at }));
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(del));
  } else if (url.pathname === "/api/extensions") {
    const raw = JSON.parse(
      readFileSync(new URL("./fixtures/extensions.json", import.meta.url), "utf8"),
    ) as Extensions & { off: Record<string, string[]> };
    const p = url.searchParams.get("p") ?? "";
    const mine = (x: { scope: string }) =>
      x.scope === "user" || x.scope.startsWith("plugin:") || (p !== "" && x.scope === p);
    const off = new Set(raw.off[p] ?? []);
    const items = raw.items.filter(mine).map((x) => ({ ...x, enabled: !off.has(x.name) }));
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ items, suggestion: p === "tomorrow-code" ? raw.suggestion : null }));
  } else if (url.pathname === "/api/settings") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(settingsDoc(state, url.searchParams.get("scope") ?? "global")));
  } else if (url.pathname === "/api/system") {
    const sys = JSON.parse(
      readFileSync(new URL("./fixtures/system.json", import.meta.url), "utf8"),
    ) as SystemReport;
    const t = Math.floor(Date.now() / 1000);
    sys.devices = sys.devices.filter((d) => !revoked.has(d.name)).map((d) => ({ ...d, seen: t + d.seen }));
    sys.hosts = sys.hosts
      .filter((h) => !forgotten.has(h.host))
      .map((h) => ({ ...h, last_seen: h.last_seen === null ? null : t + h.last_seen }));
    sys.audit = sys.audit.map((a) => ({ ...a, at: t + a.at }));
    if (sys.sandbox) sys.sandbox = { ...sys.sandbox, ...sandbox };
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(sys));
  } else if (url.pathname === "/api/pairing") {
    res.setHeader("content-type", "application/json");
    res.end(
      JSON.stringify({
        code: "483920",
        expires_at: Math.floor(Date.now() / 1000) + 299,
        qr_svg: fakeQr(),
      } satisfies Pairing),
    );
  } else if (url.pathname === "/api/starters") {
    const all = JSON.parse(readFileSync(new URL("./fixtures/starters.json", import.meta.url), "utf8")) as {
      project: string;
    }[];
    const p = url.searchParams.get("p") ?? "";
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(p ? all.filter((x) => x.project === p) : all));
  } else if (url.pathname === "/api/upload" && req.method === "POST") {
    let size = 0;
    for await (const chunk of req) size += (chunk as Buffer).length;
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ id: `att-${Date.now().toString(36)}-${size}` }));
  } else if (url.pathname === "/api/discover" || url.pathname === "/api/welcome") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(url.pathname === "/api/welcome" ? WELCOME : DISCOVERY));
  } else if (url.pathname === "/api/tree") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(tree(url.searchParams.get("dir") ?? "")));
  } else if (url.pathname === "/api/file") {
    try {
      res.setHeader("content-type", "application/json");
      res.end(JSON.stringify(readFile(url.searchParams.get("path") ?? "")));
    } catch {
      res.statusCode = 404;
      res.end();
    }
  } else if (url.pathname === "/api/preview") {
    try {
      res.setHeader("content-type", "application/json");
      res.end(JSON.stringify(preview(url.searchParams.get("path") ?? "")));
    } catch {
      res.statusCode = 404;
      res.end();
    }
  } else if (url.pathname === "/api/files") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(files()));
  } else if (url.pathname === "/api/search") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(search(url.searchParams.get("q") ?? "")));
  } else if (url.pathname === "/api/git") {
    const p = url.searchParams.get("p") ?? "";
    const sess = state.sessions
      .filter((x) => x.project === p && x.state !== "queued")
      .slice(0, 4)
      .map((x) => ({ session: x.id, branch: x.branch, title: x.title, state: x.state }));
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(git(sess)));
  } else if (url.pathname === "/api/capacity") {
    const report = JSON.parse(
      readFileSync(new URL("./fixtures/capacity.json", import.meta.url), "utf8"),
    ) as CapacityReport;
    const t = Math.floor(Date.now() / 1000);
    report.days = report.days.map((d) => ({ ...d, day: t + d.day }));
    report.full_at = report.full_at === null ? null : t + report.full_at;
    report.accounts = report.accounts.map((a) => ({
      ...a,
      resets_at: a.resets_at === null ? null : t + a.resets_at,
    }));
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(report));
  } else if (url.pathname === "/api/tickets") {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(extra.tickets));
  } else if (url.pathname === "/api/session") {
    const stream = detailStream(url.searchParams.get("id") ?? "");
    if (!stream) {
      res.statusCode = 404;
      res.end();
      return;
    }
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(stream.detail));
  } else if (url.pathname === "/api/session/events") {
    const stream = detailStream(url.searchParams.get("id") ?? "");
    if (!stream) {
      res.statusCode = 404;
      res.end();
      return;
    }
    const since = Number(url.searchParams.get("since") ?? stream.detail.seq);
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    res.write(": open\n\n");
    for (const d of stream.log) if (d.seq > since) res.write(`id: ${d.seq}\ndata: ${JSON.stringify(d)}\n\n`);
    stream.clients.add(res);
    req.on("close", () => stream.clients.delete(res));
  } else if (url.pathname === "/api/events") {
    const since = Number(url.searchParams.get("since") ?? req.headers["last-event-id"] ?? state.seq);
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    res.write(": open\n\n");
    for (const d of log) if (d.seq > since) res.write(`id: ${d.seq}\ndata: ${JSON.stringify(d)}\n\n`);
    clients.add(res);
    req.on("close", () => clients.delete(res));
  } else if (url.pathname === "/api/commands" && req.method === "POST") {
    let body = "";
    for await (const chunk of req) body += chunk;
    const cmd = JSON.parse(body) as Command;
    if (cmd.cmd === "session" && cmd.command.type === "enqueue") {
      const { text, after_turn } = cmd.command;
      const stream = detailStream(cmd.session);
      if (stream && after_turn) {
        const change: DetailChange = {
          op: "queued_set",
          queued: [...stream.detail.queued, { id: stream.detail.seq + 1, text, after_turn }],
        };
        const delta: DetailDelta = { seq: stream.detail.seq + 1, change };
        applyDetailChange(stream.detail, change);
        stream.detail.seq = delta.seq;
        stream.log.push(delta);
        for (const c of stream.clients) c.write(`id: ${delta.seq}\ndata: ${JSON.stringify(delta)}\n\n`);
      }
    }
    if (cmd.cmd === "save_file") saveFile(cmd.path, cmd.text);
    if (cmd.cmd === "add_project")
      emit({ op: "project_upsert", value: projectFrom(cmd.host, cmd.project, state.projects) });
    if (cmd.cmd === "revoke_device") revoked.add(cmd.name);
    if (cmd.cmd === "forget_host") forgotten.add(cmd.host);
    if (cmd.cmd === "set_sandbox_mode") sandbox.mode = cmd.mode;
    if (cmd.cmd === "set_sandbox_strict") sandbox.strict = cmd.strict;
    if (cmd.cmd === "exclude_sandbox_command" && !sandbox.excluded.includes(cmd.pattern))
      sandbox.excluded.push(cmd.pattern);
    if (cmd.cmd === "set_setting") setSetting(cmd.scope, cmd.key, cmd.value);
    if (cmd.cmd === "reset_setting") setSetting(cmd.scope, cmd.key, null);
    if (cmd.cmd === "connect_source") {
      const p = state.projects.find((x) => x.id === cmd.project);
      if (p)
        emit({
          op: "project_upsert",
          value: { ...p, ticket_source: cmd.source, tickets: cmd.source === "none" ? 0 : 6 },
        });
    }
    if (cmd.cmd === "resolve_decision" || cmd.cmd === "snooze_decision")
      emit({ op: "decision_remove", id: cmd.id });
    else if (["pause_session", "resume_session", "start_now", "retry", "move_up"].includes(cmd.cmd)) {
      const id = (cmd as { id: string }).id;
      const x = state.sessions.find((v) => v.id === id);
      const next = {
        pause_session: "paused",
        resume_session: "working",
        start_now: "working",
        retry: "working",
      } as const;
      if (x && cmd.cmd !== "move_up")
        emit({ op: "session_upsert", value: { ...x, state: next[cmd.cmd as keyof typeof next] } });
    } else if (cmd.cmd === "set_autopilot_global")
      emit({ op: "settings_set", value: { ...state.settings, autopilot: cmd.enabled } });
    else if (cmd.cmd === "set_auto_switch")
      emit({ op: "settings_set", value: { ...state.settings, auto_switch: cmd.enabled } });
    else if (cmd.cmd === "set_autopilot") {
      const o = state.objectives.find((x) => x.id === cmd.objective);
      if (o) emit({ op: "objective_upsert", value: { ...o, autopilot: cmd.mode } });
    }
    res.statusCode = 204;
    res.end();
  } else if (url.pathname === "/api/__dev/drop") {
    for (const c of clients) c.end();
    res.end("dropped");
  } else {
    res.statusCode = 404;
    res.end();
  }
});
attachTerminals(server);
server.listen(Number(values.port), "127.0.0.1", () =>
  console.log(`faux daemon sur http://127.0.0.1:${values.port} (${values.scenario})`),
);
