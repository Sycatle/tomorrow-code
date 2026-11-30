// Backend of the Code page for development: the real files of this repository, read from disk.
import { execFileSync, spawn } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import type { IncomingMessage } from "node:http";
import { extname, join, resolve } from "node:path";
import type { Duplex } from "node:stream";
import { WebSocketServer } from "ws";
import type { FileContent } from "../src/gen/FileContent.ts";
import type { FileHits } from "../src/gen/FileHits.ts";
import type { FilePreview } from "../src/gen/FilePreview.ts";
import type { GitChange } from "../src/gen/GitChange.ts";
import type { GitMark } from "../src/gen/GitMark.ts";
import type { GitState } from "../src/gen/GitState.ts";
import type { TreeEntry } from "../src/gen/TreeEntry.ts";

// web/app/dev → repository root
export const ROOT = resolve(new URL("../../..", import.meta.url).pathname);
const HIDDEN = new Set([".git", "target", "node_modules", "dist", ".DS_Store"]);

function safe(path: string): string {
  const full = resolve(ROOT, path);
  if (full !== ROOT && !full.startsWith(`${ROOT}/`)) throw new Error("path outside the project");
  return full;
}

let cached: { at: number; marks: Map<string, GitMark> } | null = null;

function gitStatus(): Map<string, GitMark> {
  if (cached && Date.now() - cached.at < 3000) return cached.marks;
  const marks = new Map<string, GitMark>();
  try {
    const out = execFileSync("git", ["status", "--porcelain=v1", "-uall"], {
      cwd: ROOT,
      encoding: "utf8",
      maxBuffer: 8 << 20,
    });
    for (const line of out.split("\n")) {
      if (line.length < 4) continue;
      const code = line.slice(0, 2);
      const path = line.slice(3);
      marks.set(
        path,
        code.includes("D")
          ? "deleted"
          : code === "??"
            ? "untracked"
            : code.includes("A")
              ? "added"
              : "modified",
      );
    }
  } catch {
    // not a git repository: no marks
  }
  cached = { at: Date.now(), marks };
  return marks;
}

export function tree(dir: string): TreeEntry[] {
  const base = safe(dir);
  const marks = gitStatus();
  const entries = readdirSync(base, { withFileTypes: true })
    .filter((e) => !HIDDEN.has(e.name))
    .map((e): TreeEntry => {
      const path = dir ? `${dir}/${e.name}` : e.name;
      const under = [...marks.entries()].find(([p]) =>
        e.isDirectory() ? p.startsWith(`${path}/`) : p === path,
      );
      return {
        name: e.name,
        path,
        dir: e.isDirectory(),
        git: under ? (e.isDirectory() ? "modified" : under[1]) : null,
        session: null,
      };
    });
  return entries.sort((a, b) => Number(b.dir) - Number(a.dir) || a.name.localeCompare(b.name));
}

const LANGUAGE: Record<string, string> = {
  ".rs": "rust",
  ".ts": "typescript",
  ".tsx": "typescript",
  ".js": "typescript",
  ".mjs": "typescript",
  ".json": "json",
  ".md": "markdown",
  ".toml": "toml",
  ".sh": "shell",
  ".css": "text",
  ".html": "text",
};

export function readFile(path: string): FileContent {
  const full = safe(path);
  if (!existsSync(full) || statSync(full).isDirectory()) throw new Error("not a file");
  if (statSync(full).size > 2_000_000)
    return { path, text: "// File too large to open here.", language: "text" };
  return { path, text: readFileSync(full, "utf8"), language: LANGUAGE[extname(full)] ?? "text" };
}

/** A window around what git says changed in the file; a file git sees unchanged gets a made-up window, for the design. */
export function preview(path: string): FilePreview {
  const lines = readFile(path).text.split("\n");
  const changed: number[] = [];
  try {
    const out = execFileSync("git", ["diff", "-U0", "HEAD", "--", path], { cwd: ROOT, encoding: "utf8" });
    for (const m of out.matchAll(/^@@ -\S+ \+(\d+)(?:,(\d+))? @@/gm))
      for (let i = 0; i < Math.max(1, Number(m[2] ?? 1)); i++) changed.push(Number(m[1]) + i);
  } catch {
    // not tracked: no marks
  }
  if (!changed.length) changed.push(...Array.from({ length: 9 }, (_, i) => 12 + i));
  const start = Math.max(1, (changed[0] ?? 1) - 8);
  const end = Math.min(lines.length, (changed[changed.length - 1] ?? start) + 8);
  return { path, start, lines: lines.slice(start - 1, end), changed };
}

export function saveFile(path: string, text: string): void {
  writeFileSync(safe(path), text);
}

function walk(dir: string, out: string[], limit = 4000): void {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    if (HIDDEN.has(e.name) || out.length >= limit) continue;
    const path = dir ? `${dir}/${e.name}` : e.name;
    if (e.isDirectory()) walk(path, out, limit);
    else out.push(path);
  }
}

export function search(q: string): FileHits[] {
  if (q.length < 2) return [];
  const needle = q.toLowerCase();
  const files: string[] = [];
  walk("", files);
  const results: FileHits[] = [];
  for (const path of files) {
    if (!LANGUAGE[extname(path)] && !path.endsWith("CLAUDE.md")) continue;
    let text: string;
    try {
      text = readFileSync(join(ROOT, path), "utf8");
    } catch {
      continue;
    }
    const hits = text
      .split("\n")
      .flatMap((line, i) =>
        line.toLowerCase().includes(needle) ? [{ line: i + 1, text: line.trim().slice(0, 160) }] : [],
      )
      .slice(0, 8);
    if (hits.length) results.push({ path, hits });
    if (results.length >= 30) break;
  }
  return results;
}

export function files(): string[] {
  const out: string[] = [];
  walk("", out);
  return out;
}

export function git(
  sessions: {
    session: string;
    branch: string;
    title: string;
    state: GitState["worktrees"][number]["state"];
  }[],
): GitState {
  const marks = gitStatus();
  let branch = "main";
  try {
    branch =
      execFileSync("git", ["branch", "--show-current"], { cwd: ROOT, encoding: "utf8" }).trim() || "HEAD";
  } catch {
    // ignore
  }
  const changes: GitChange[] = [...marks.entries()]
    .slice(0, 200)
    .map(([path, mark]) => ({ mark, path, note: null }));
  return { branch, ahead: 0, changes, worktrees: sessions };
}

/** Terminals: a real shell on a pseudo-terminal (util-linux `script`), over a WebSocket on /api/terminal. */
export function attachTerminals(server: {
  on: (e: "upgrade", cb: (req: IncomingMessage, socket: Duplex, head: Buffer) => void) => void;
}): void {
  const wss = new WebSocketServer({ noServer: true });
  server.on("upgrade", (req, socket, head) => {
    if (!req.url?.startsWith("/api/terminal")) return socket.destroy();
    wss.handleUpgrade(req, socket, head, (ws) => {
      const shell = spawn("script", ["-qfc", "bash -i", "/dev/null"], {
        cwd: ROOT,
        env: { ...process.env, TERM: "xterm-256color" },
      });
      shell.stdout.on("data", (d) => ws.send(d));
      shell.stderr.on("data", (d) => ws.send(d));
      ws.on("message", (m) => {
        const text = m.toString();
        if (text.startsWith("\u0000resize:")) return; // size is left to the shell's defaults in development
        shell.stdin.write(text);
      });
      ws.on("close", () => shell.kill());
      shell.on("exit", () => ws.close());
    });
  });
}
