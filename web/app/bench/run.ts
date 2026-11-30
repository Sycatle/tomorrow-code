// Banc du front : build servi par `vite preview`, faux daemon en charge (50 sessions, 36 décisions), Chrome headless.
// Usage : pnpm bench            compare à bench/baseline/web.json (échec si une cible ou la base est dépassée)
//         pnpm bench baseline   refait la base
import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { brotliCompressSync } from "node:zlib";

const BASELINE = "../../bench/baseline/web.json";
const RUNS = 5;
const TARGETS = { fcp_ms: 300, lcp_ms: 300, long_tasks: 0, js_kb: 40, css_kb: 14 };
const REGRESSION = 1.05;
const GUARDED = ["js_kb", "css_kb", "heap_mb", "dom_nodes"] as const;

type Metrics = Record<keyof typeof TARGETS | "heap_mb" | "dom_nodes", number>;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const children: ChildProcess[] = [];
const run = (cmd: string, args: string[]) => {
  const p = spawn(cmd, args, { stdio: "ignore" });
  children.push(p);
  return p;
};
const median = (xs: number[]) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)] as number;

function initialSizes(): { js_kb: number; css_kb: number } {
  const html = readFileSync("dist/index.html", "utf8");
  const refs = [...html.matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g)].map((m) => m[1] as string);
  const seen = new Set<string>();
  const queue = refs.filter((r) => r.endsWith(".js"));
  while (queue.length > 0) {
    const url = queue.pop() as string;
    if (seen.has(url)) continue;
    seen.add(url);
    for (const m of readFileSync(join("dist", url), "utf8").matchAll(
      /(?:from|import)\s*["']\.\/([^"']+\.js)["']/g,
    ))
      queue.push(`/assets/${m[1]}`);
  }
  const kb = (urls: string[]) =>
    urls.reduce((n, u) => n + brotliCompressSync(readFileSync(join("dist", u))).length, 0) / 1024;
  return { js_kb: kb([...seen]), css_kb: kb(refs.filter((r) => r.endsWith(".css"))) };
}

async function measureOnce(port: number): Promise<Omit<Metrics, "js_kb" | "css_kb">> {
  const chrome = spawn(
    "google-chrome",
    [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=/tmp/tmrw-bench-${port}`,
      "--window-size=1440,900",
      "about:blank",
    ],
    { stdio: process.env.BENCH_DEBUG ? "inherit" : "ignore" },
  );
  try {
    for (let i = 0; i < 150; i++) {
      try {
        await fetch(`http://127.0.0.1:${port}/json/version`);
        break;
      } catch {
        await sleep(100);
      }
    }
    const tabs = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()) as {
      type: string;
      webSocketDebuggerUrl: string;
    }[];
    const ws = new WebSocket(tabs.find((t) => t.type === "page")?.webSocketDebuggerUrl as string);
    await new Promise((r) => {
      ws.onopen = r;
    });
    let id = 0;
    const pending = new Map<
      number,
      (m: { result?: { result?: { value?: unknown }; usedSize?: number } }) => void
    >();
    ws.onmessage = (e) => {
      const m = JSON.parse(String(e.data));
      pending.get(m.id)?.(m);
    };
    const send = (method: string, params: object = {}) =>
      new Promise<{ result?: { result?: { value?: unknown }; usedSize?: number } }>((resolve) => {
        const i = ++id;
        pending.set(i, resolve);
        ws.send(JSON.stringify({ id: i, method, params }));
      });
    await send("Page.enable");
    await send("Emulation.setDeviceMetricsOverride", {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await send("Page.addScriptToEvaluateOnNewDocument", {
      source: `window.__m = { lcp: 0, long: 0 };
        new PerformanceObserver((l) => { for (const e of l.getEntries()) window.__m.lcp = e.startTime; }).observe({ type: "largest-contentful-paint", buffered: true });
        new PerformanceObserver((l) => { window.__m.long += l.getEntries().length; }).observe({ type: "longtask", buffered: true });`,
    });
    // First load warms the browser: a fresh headless Chrome delays its first frame by ~300 ms, which says nothing about the app.
    const url = "http://127.0.0.1:5198/?p=tomorrow-code";
    await send("Page.navigate", { url });
    await sleep(1500);
    await send("Page.navigate", { url: "about:blank" });
    await send("Page.navigate", { url });
    await sleep(2500);
    await send("HeapProfiler.collectGarbage");
    const heap = await send("Runtime.getHeapUsage");
    const value = (await send("Runtime.evaluate", {
      expression: `JSON.stringify({ fcp: performance.getEntriesByName("first-contentful-paint")[0]?.startTime ?? 0, lcp: window.__m.lcp, long: window.__m.long, nodes: document.getElementsByTagName("*").length })`,
      returnByValue: true,
    })) as { result?: { result?: { value?: string } } };
    const m = JSON.parse(value.result?.result?.value ?? "{}") as {
      fcp: number;
      lcp: number;
      long: number;
      nodes: number;
    };
    return {
      fcp_ms: m.fcp,
      lcp_ms: m.lcp,
      long_tasks: m.long,
      heap_mb: (heap.result?.usedSize ?? 0) / 1e6,
      dom_nodes: m.nodes,
    };
  } finally {
    chrome.kill();
    await sleep(300);
  }
}

const mode = process.argv[2];
let failure = false;
try {
  run("node", ["dev/server.ts", "--scenario", "load", "--tick", "50"]);
  run("pnpm", ["exec", "vite", "preview", "--host", "127.0.0.1", "--port", "5198", "--strictPort"]);
  await sleep(2500);
  const samples: Omit<Metrics, "js_kb" | "css_kb">[] = [];
  for (let i = 0; i < RUNS; i++) samples.push(await measureOnce(9400 + i));
  const pick = (k: keyof (typeof samples)[number]) => median(samples.map((s) => s[k]));
  const metrics: Metrics = {
    ...initialSizes(),
    fcp_ms: pick("fcp_ms"),
    lcp_ms: pick("lcp_ms"),
    long_tasks: pick("long_tasks"),
    heap_mb: pick("heap_mb"),
    dom_nodes: pick("dom_nodes"),
  };
  const rounded = Object.fromEntries(Object.entries(metrics).map(([k, v]) => [k, Math.round(v * 100) / 100]));
  console.table(rounded);
  if (mode === "baseline") {
    mkdirSync(dirname(BASELINE), { recursive: true });
    writeFileSync(BASELINE, `${JSON.stringify(rounded, null, 2)}\n`);
    console.log(`base écrite : ${BASELINE}`);
  } else {
    for (const [k, limit] of Object.entries(TARGETS)) {
      if (((metrics as Record<string, number>)[k] as number) > limit) {
        console.error(`cible dépassée : ${k} = ${rounded[k]} (max ${limit})`);
        failure = true;
      }
    }
    if (existsSync(BASELINE)) {
      const base = JSON.parse(readFileSync(BASELINE, "utf8")) as Record<string, number>;
      for (const k of GUARDED) {
        if (metrics[k] > (base[k] as number) * REGRESSION) {
          console.error(`régression > 5 % : ${k} ${base[k]} -> ${rounded[k]}`);
          failure = true;
        }
      }
    } else console.warn("pas de base : `pnpm bench baseline`");
  }
} finally {
  for (const c of children) c.kill();
}
process.exit(failure ? 1 : 0);
