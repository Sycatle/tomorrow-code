// Fumée de bout en bout : faux daemon + Vite + Obscura (CDP). Prérequis : `obscura` dans le PATH.
// Usage : node e2e/smoke.ts [--scenario load]
import { type ChildProcess, spawn } from "node:child_process";
import { parseArgs } from "node:util";

const { values } = parseArgs({ options: { scenario: { type: "string", default: "default" } } });
const children: ChildProcess[] = [];
const run = (cmd: string, args: string[]) => {
  const p = spawn(cmd, args, { stdio: "ignore" });
  children.push(p);
  return p;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function waitFor(url: string): Promise<void> {
  for (let i = 0; i < 50; i++) {
    try {
      await fetch(url);
      return;
    } catch {
      await sleep(200);
    }
  }
  throw new Error(`${url} ne répond pas`);
}

run("node", ["dev/server.ts", "--scenario", values.scenario ?? "default", "--tick", "0"]);
run("pnpm", ["exec", "vite", "--host", "127.0.0.1", "--port", "5199", "--strictPort"]);
run("obscura", ["serve", "--port", "9444", "--allow-private-network"]);

let failure: unknown;
try {
  await Promise.all([
    waitFor("http://127.0.0.1:8787/api/snapshot"),
    waitFor("http://127.0.0.1:5199/"),
    waitFor("http://127.0.0.1:9444/json/version"),
  ]);
  const version = (await (await fetch("http://127.0.0.1:9444/json/version")).json()) as {
    webSocketDebuggerUrl: string;
  };
  const ws = new WebSocket(version.webSocketDebuggerUrl);
  await new Promise((r) => {
    ws.onopen = r;
  });
  let id = 0;
  const pending = new Map<number, (m: { result?: unknown }) => void>();
  ws.onmessage = (e) => {
    const m = JSON.parse(String(e.data));
    pending.get(m.id)?.(m);
  };
  const send = (method: string, params: object = {}, sessionId?: string) =>
    new Promise<{ result?: { targetId?: string; sessionId?: string; result?: { value?: unknown } } }>(
      (resolve) => {
        const i = ++id;
        pending.set(i, resolve as (m: { result?: unknown }) => void);
        ws.send(JSON.stringify({ id: i, method, params, sessionId }));
      },
    );
  const target = await send("Target.createTarget", { url: "about:blank" });
  const attached = await send("Target.attachToTarget", { targetId: target.result?.targetId, flatten: true });
  const sid = attached.result?.sessionId;
  await send("Page.enable", {}, sid);
  await send("Page.navigate", { url: "http://127.0.0.1:5199/" }, sid);
  await sleep(2500);
  const evaluate = async (expression: string) =>
    (await send("Runtime.evaluate", { expression, returnByValue: true }, sid)).result?.result?.value;
  const rail = String(await evaluate("document.querySelector('.rail')?.innerText ?? ''"));
  console.log(rail.replaceAll("\n", " | "));
  if (!/Overview/.test(rail)) throw new Error("menu absent");
  if (await evaluate("!!document.querySelector('.banner')")) throw new Error("bandeau hors ligne affiché");
  const count = Number(await evaluate("document.querySelector('.nav .count')?.textContent ?? 0"));
  if (count < 1) throw new Error("aucune décision comptée dans le menu");
  await evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true }))");
  await sleep(200);
  if (!(await evaluate("!document.querySelector('#palette')?.hidden")))
    throw new Error("la palette ne s'ouvre pas");
  await evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
  const rows = Number(await evaluate("document.querySelectorAll('.qr').length"));
  if (rows < 1) throw new Error("la file T'attend est vide");
  const first = await evaluate("document.querySelector('.qr')?.dataset.id");
  await evaluate("document.querySelector('.qr .btn.primary')?.click()");
  await sleep(450);
  // Under load the next decision takes the freed place, so the count may stay at 7: the first row changes.
  if ((await evaluate("document.querySelector('.qr')?.dataset.id")) === first)
    throw new Error("décision non retirée");
  if (!(await evaluate("!!document.querySelector('#toast button')")))
    throw new Error("pas de toast d'annulation");
  await evaluate("document.querySelector('#toast button')?.click()");
  await sleep(450);
  if ((await evaluate("document.querySelector('.qr')?.dataset.id")) !== first)
    throw new Error("annulation sans effet");
  await evaluate("document.querySelector('.qr')?.click()");
  await sleep(150);
  if (!(await evaluate("!document.querySelector('.drawer-scrim')?.hidden")))
    throw new Error("le tiroir ne s'ouvre pas");
  if (values.scenario === "load") {
    // Heavy load (145 decisions, 120 sessions): the Vue stays bounded whatever the volume.
    const stats = JSON.parse(
      String(
        await evaluate(
          "JSON.stringify({ qr: document.querySelectorAll('.qr').length, obs: document.querySelectorAll('.ob-s').length, ob: document.querySelectorAll('.ob').length, nodes: document.getElementsByTagName('*').length })",
        ),
      ),
    ) as { qr: number; obs: number; ob: number; nodes: number };
    console.log("charge", stats);
    if (stats.qr > 7) throw new Error(`T'attend affiche ${stats.qr} lignes (max 7)`);
    if (stats.obs > 6) throw new Error(`Travail affiche ${stats.obs} sessions (max 6)`);
    if (stats.ob > 4) throw new Error(`Travail affiche ${stats.ob} objectifs (max 4)`);
    if (stats.nodes > 1200) throw new Error(`${stats.nodes} nœuds DOM sur la Vue (max 1200)`);
  }
  // Sessions page and the live session page.
  await send("Page.navigate", { url: "http://127.0.0.1:5199/sessions" }, sid);
  await sleep(1500);
  if (Number(await evaluate("document.querySelectorAll('.ses').length")) < 5)
    throw new Error("la liste des sessions est vide");
  for (const [path, selector, label] of [
    ["/tickets", ".tr", "Tickets"],
    ["/capacite", ".acc .gauge", "Capacité"],
    ["/journal", ".b-kpi", "Journal"],
    ["/pull-requests", ".pr", "Pull requests"],
    ["/livraison?pr=93", ".decide", "Livraison"],
    ["/extensions", ".xr", "Extensions"],
    ["/reglages", ".st-row", "Réglages"],
    ["/systeme", ".host", "Système"],
    ["/nouvelle", ".starter", "Nouvelle session"],
    ["/code?p=tomorrow-code", ".pg-code .tn", "Code"],
    ["/?etat=vide", ".onb .ob-step", "Bienvenue"],
    ["/objectifs?etat=vide", ".empty-big", "Objectifs vide"],
  ] as const) {
    await send("Page.navigate", { url: `http://127.0.0.1:5199${path}` }, sid);
    await sleep(1800);
    if (Number(await evaluate(`document.querySelectorAll('${selector}').length`)) < 1)
      throw new Error(`${label} est vide`);
  }
  await send("Page.navigate", { url: "http://127.0.0.1:5199/objectifs" }, sid);
  await sleep(1500);
  if (Number(await evaluate("document.querySelectorAll('.oc').length")) < 3)
    throw new Error("la liste des objectifs est vide");
  await send("Page.navigate", { url: "http://127.0.0.1:5199/objectif?o=t2" }, sid);
  await sleep(1500);
  if (Number(await evaluate("document.querySelectorAll('.tk').length")) < 3)
    throw new Error("l'objectif n'affiche pas ses tickets");
  await send("Page.navigate", { url: "http://127.0.0.1:5199/session?s=sse" }, sid);
  await sleep(2500);
  if (Number(await evaluate("document.querySelectorAll('.turn').length")) < 2)
    throw new Error("la session n'affiche pas ses tours");
  if (!(await evaluate("!!document.querySelector('details.z')")))
    throw new Error("aucune étape dans le récit");
  // The live turn (deltas over SSE) is checked in Chrome: Obscura 0.2.7 opens an EventSource but never delivers its messages.
  if (!(await evaluate("document.querySelectorAll('.recap').length >= 1")))
    throw new Error("le premier tour n'a pas de bilan");
  const manifest = await fetch("http://127.0.0.1:5199/manifest.webmanifest");
  if (!manifest.ok) throw new Error("manifest absent");
  console.log("ok");
} catch (e) {
  failure = e;
} finally {
  for (const c of children) c.kill();
}
if (failure) {
  console.error(failure);
  process.exit(1);
}
process.exit(0);
