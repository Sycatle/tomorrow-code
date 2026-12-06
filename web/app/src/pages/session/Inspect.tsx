import { createMemo, createSignal, For, Match, onCleanup, onMount, Show, Switch } from "solid-js";
import { send } from "../../data";
import type { Block } from "../../gen/Block";
import type { Mate } from "../../gen/Mate";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { Step } from "../../gen/Step";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { Icon } from "../../shell/Icon";
import { ask, toast } from "../../ui";
import { Proofs, Unverified, unverifiedTodo } from "./Feed";
import { Rich } from "./Rich";
import { Part, splitSides } from "./Step";

export type Overlay = "inspect" | "plan" | "review" | "rewind";

/** One line of the narrative: the prompt of a turn, or one of its blocks. */
interface Item {
  turn: number;
  /** Position among the blocks of the turn, `-1` for the prompt. */
  at: number;
  user: boolean;
  step?: Step;
  block?: Block;
  text: string;
}

const stepPath = (s: Step): string | null =>
  (s.body.find((p) => p.part === "open_file") as { path: string } | undefined)?.path ?? null;

const stepText = (s: Step): string =>
  [
    s.title,
    ...s.body.map((p) =>
      "text" in p ? p.text : p.part === "diff" ? p.lines.map((l) => l.text).join("\n") : "",
    ),
  ]
    .filter(Boolean)
    .join("\n");

function items(d: SessionDetail): Item[] {
  const out: Item[] = [];
  d.turns.forEach((turn, i) => {
    out.push({ turn: i, at: -1, user: true, text: turn.user.text });
    turn.blocks.forEach((block, at) => {
      const step = block.block === "step" ? block.step : undefined;
      const text =
        block.block === "text" || block.block === "intent"
          ? block.text
          : step
            ? stepText(step)
            : block.block === "findings"
              ? block.findings.map((f) => `${f.file}:${f.line ?? ""} ${f.summary}`).join("\n")
              : t("session.insp.interrupted");
      out.push({ turn: i, at, user: false, step, block, text });
    });
  });
  return out;
}

const failed = (it: Item) => it.step?.status === "failed";

const Head = (props: { title: string; onClose: () => void; children?: unknown }) => (
  <div class="sheet-head">
    <code>{props.title}</code>
    {props.children as never}
    <button class="btn ghost icon" type="button" title={t("session.close_preview")} onClick={props.onClose}>
      <Icon name="x" />
    </button>
  </div>
);

function Inspect(props: {
  d: SessionDetail;
  onClose: () => void;
  onOpen: (o: Overlay, turn: number) => void;
}) {
  const all = createMemo(() => items(props.d));
  const [cur, setCur] = createSignal(Math.max(0, all().length - 1));
  const [opened, setOpened] = createSignal<Set<string>>(new Set());
  const key = (it: Item) => `${it.turn}:${it.at}`;
  const isOpen = (it: Item) => (it.step ? opened().has(key(it)) !== (it.step.status === "failed") : false);
  const toggle = (it: Item) =>
    setOpened((s) => {
      const n = new Set(s);
      n.has(key(it)) ? n.delete(key(it)) : n.add(key(it));
      return n;
    });
  const item = () => all()[cur()] as Item | undefined;
  const move = (to: number) => {
    const c = Math.min(Math.max(to, 0), all().length - 1);
    setCur(c);
    queueMicrotask(() => document.querySelector(".insp-cur")?.scrollIntoView({ block: "nearest" }));
  };
  const turnStart = (turn: number) => all().findIndex((it) => it.turn === turn && it.user);
  const nextFail = (dir: 1 | -1) => {
    for (let i = cur() + dir; i >= 0 && i < all().length; i += dir)
      if (failed(all()[i] as Item)) return move(i);
  };
  const keys = (e: KeyboardEvent) => {
    const el = e.target as HTMLElement;
    if (["INPUT", "TEXTAREA"].includes(el.tagName) || e.ctrlKey || e.metaKey || e.altKey) return;
    const it = item();
    switch (e.key) {
      case "Escape":
      case "o":
        return props.onClose();
      case "j":
        return move(cur() + 1);
      case "k":
        return move(cur() - 1);
      case "]":
        return move(turnStart((it?.turn ?? 0) + 1) < 0 ? all().length - 1 : turnStart((it?.turn ?? 0) + 1));
      case "[":
        return move(turnStart(it && it.user ? it.turn - 1 : (it?.turn ?? 0)));
      case "n":
        return nextFail(1);
      case "N":
        return nextFail(-1);
      case "Enter":
        return it && toggle(it);
      case "y":
        if (it) void navigator.clipboard?.writeText(it.text).then(() => toast(t("session.insp.copied")));
        return;
      case "e": {
        const path = it?.step && stepPath(it.step);
        return path ? navigate(`/code?file=${encodeURIComponent(path)}`) : undefined;
      }
      case "r": {
        const text = it && props.d.turns[it.turn]?.user.text;
        if (text) {
          void send({ cmd: "session", session: props.d.head.id, command: { type: "prompt", text } });
          toast(t("session.insp.rerun"));
        }
        return;
      }
      case "d":
        return it && props.onOpen("review", it.turn);
    }
  };
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="sheet-scrim">
      <div class="sheet insp" role="dialog" aria-label={t("session.insp.title")}>
        <Head title={t("session.insp.title")} onClose={props.onClose} />
        <div class="insp-list">
          <For each={all()}>
            {(it, i) => (
              <div
                class="insp-row"
                classList={{ "insp-cur": i() === cur(), user: it.user, bad: failed(it) }}
                onClick={() => setCur(i())}
              >
                <Switch>
                  <Match when={it.user}>
                    <b>{t("session.you")}</b> <span>{it.text}</span>
                  </Match>
                  <Match when={it.step}>
                    {(s) => (
                      <>
                        <button class="raw-toggle" type="button" onClick={() => toggle(it)}>
                          {isOpen(it) ? "▾" : "▸"} {s().title}
                        </button>
                        <Show when={s().summary}>
                          <span class="num muted"> {s().summary}</span>
                        </Show>
                        <Show when={isOpen(it)}>
                          <div class="body">
                            <For each={s().body}>{(p) => <Part p={p} />}</For>
                          </div>
                        </Show>
                      </>
                    )}
                  </Match>
                  <Match when={true}>
                    <Rich text={it.text} />
                  </Match>
                </Switch>
              </div>
            )}
          </For>
        </div>
        <div class="insp-help muted">{t("session.insp.help")}</div>
      </div>
    </div>
  );
}

/** The edits of one turn, file by file, two columns, each hunk revertible. */
function Review(props: { d: SessionDetail; turn: number; onClose: () => void }) {
  const turn = () => props.d.turns[props.turn];
  const edits = () => {
    const out: { path: string; hunks: Extract<Block, { block: "step" }>["step"]["body"] }[] = [];
    for (const b of turn()?.blocks ?? []) {
      if (b.block !== "step") continue;
      const diffs = b.step.body.filter((p) => p.part === "diff");
      if (diffs.length) out.push({ path: stepPath(b.step) ?? b.step.title, hunks: diffs });
    }
    return out;
  };
  const revert = (path: string, hunk: number | null) => {
    void send({ cmd: "session", session: props.d.head.id, command: { type: "revert", path, hunk } });
    toast(t("session.review.reverted", { path }));
  };
  const comment = async () => {
    const text = await ask(t("session.review.comment"));
    if (text) void send({ cmd: "session", session: props.d.head.id, command: { type: "prompt", text } });
  };
  const keys = (e: KeyboardEvent) => e.key === "Escape" && props.onClose();
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="sheet-scrim">
      <div class="sheet wide" role="dialog" aria-label={t("session.review.title")}>
        <Head title={t("session.review.title")} onClose={props.onClose}>
          <button class="btn sm" type="button" onClick={comment}>
            {t("session.review.tell")}
          </button>
        </Head>
        <div class="insp-list">
          <Show when={edits().length} fallback={<div class="calm">{t("session.review.none")}</div>}>
            <For each={edits()}>
              {(f) => (
                <section class="review-file">
                  <div class="sheet-head">
                    <code>{f.path}</code>
                    <button class="btn sm" type="button" onClick={() => revert(f.path, null)}>
                      {t("session.review.revert_file")}
                    </button>
                  </div>
                  <For each={f.hunks}>
                    {(h, n) => {
                      const hunk = h as Extract<typeof h, { part: "diff" }>;
                      const [l, r] = splitSides(hunk.lines);
                      return (
                        <>
                          <div class="insp-hunk">
                            <span class="hunk">{hunk.hunk}</span>
                            <button class="btn sm ghost" type="button" onClick={() => revert(f.path, n())}>
                              {t("session.review.revert_hunk")}
                            </button>
                          </div>
                          <div class="split">
                            <For each={[l, r]}>
                              {(side) => (
                                <div>
                                  <For each={side}>{([c, h2]) => <span class={c}>{h2}</span>}</For>
                                </div>
                              )}
                            </For>
                          </div>
                        </>
                      );
                    }}
                  </For>
                </section>
              )}
            </For>
          </Show>
        </div>
      </div>
    </div>
  );
}

/** Plan, team and the closing figures of the session; a teammate opens full screen with input and stop. */
function Plan(props: { d: SessionDetail; onClose: () => void }) {
  const [mate, setMate] = createSignal<Mate | null>(null);
  const [line, setLine] = createSignal("");
  const cmd = (id: string, command: { type: "interrupt" } | { type: "prompt"; text: string }) =>
    void send({ cmd: "session", session: id, command });
  const keys = (e: KeyboardEvent) => {
    if (e.key !== "Escape" && !(e.key === "t" && (e.target as HTMLElement).tagName !== "INPUT")) return;
    mate() ? setMate(null) : props.onClose();
  };
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  const done = () => props.d.todos.filter((x) => x.state === "done").length;
  const added = () => props.d.files.reduce((n, f) => n + f.added, 0);
  const removed = () => props.d.files.reduce((n, f) => n + f.removed, 0);
  return (
    <div class="sheet-scrim">
      <div class="sheet" role="dialog" aria-label={t("session.plan.title")}>
        <Head
          title={mate() ? (mate()?.name ?? "") : t("session.plan.title")}
          onClose={() => (mate() ? setMate(null) : props.onClose())}
        />
        <div class="insp-list">
          <Show
            when={!mate()}
            fallback={
              <>
                <p>{mate()?.what}</p>
                <p class="muted num">{mate()?.role}</p>
                <For
                  each={(props.d.tasks ?? []).filter((x) => x.kind === "agent" && x.name === mate()?.name)}
                >
                  {(x) => (
                    <div class="insp-row">
                      <span
                        class={`st ${x.state === "working" ? "run" : x.state === "failed" ? "bad" : "ok"}`}
                      />{" "}
                      {x.label}
                      <pre class="muted" style="white-space:pre-wrap">
                        {x.report || t("session.tasks_running")}
                      </pre>
                    </div>
                  )}
                </For>
                <div class="row">
                  <input
                    class="input"
                    value={line()}
                    placeholder={t("session.plan.tell")}
                    onInput={(e) => setLine(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && line().trim()) {
                        cmd((mate() as Mate).id, { type: "prompt", text: line() });
                        setLine("");
                      }
                    }}
                  />
                  <button
                    class="btn"
                    type="button"
                    onClick={() => cmd((mate() as Mate).id, { type: "interrupt" })}
                  >
                    <Icon name="stop" /> {t("session.stop")}
                  </button>
                </div>
              </>
            }
          >
            <div class="label">
              {t("session.todos")} · {done()}/{props.d.todos.length}
            </div>
            <For each={props.d.todos} fallback={<div class="muted">{t("session.plan.empty")}</div>}>
              {(x) => (
                <div class="insp-row">
                  <span class={`st ${x.state === "done" ? "ok" : x.state === "working" ? "run" : "wait"}`} />{" "}
                  {x.text}
                  <Show when={unverifiedTodo(x)}>
                    {" "}
                    <Unverified />
                  </Show>
                  <Proofs proofs={x.proofs} project={props.d.head.project} />
                </div>
              )}
            </For>
            <div class="label">{t("session.team")}</div>
            <For each={props.d.team} fallback={<div class="muted">{t("session.plan.no_team")}</div>}>
              {(m) => (
                <button class="insp-row raw-toggle" type="button" onClick={() => setMate(m)}>
                  <b>{m.name}</b> {m.what} <span class="muted num">{m.role}</span>
                  <Show when={m.time}>
                    <span class="num"> {m.time}</span>
                  </Show>
                </button>
              )}
            </For>
            <div class="label">{t("session.plan.bilan")}</div>
            <div class="insp-row">
              {t("session.recap_files", { n: props.d.files.length })} · +{added()} −{removed()} ·{" "}
              {props.d.head.cost}
            </div>
          </Show>
        </div>
      </div>
    </div>
  );
}

/** Double Escape: pick the prompt to go back to, with or without the files. */
function Rewind(props: { d: SessionDetail; onClose: () => void }) {
  const [sel, setSel] = createSignal(0);
  const prompts = () => [...props.d.turns].reverse();
  const go = (code: boolean, conversation = true) => {
    const back = sel() + 1;
    void send({
      cmd: "session",
      session: props.d.head.id,
      command: { type: "rewind", back, conversation, code_since: code ? back : null },
    });
    toast(t("session.rewind.done"));
    props.onClose();
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Escape") props.onClose();
    else if (e.key === "j" || e.key === "ArrowDown") setSel(Math.min(sel() + 1, prompts().length - 1));
    else if (e.key === "k" || e.key === "ArrowUp") setSel(Math.max(sel() - 1, 0));
    else if (e.key === "Enter") go(!e.shiftKey);
  };
  onMount(() => document.addEventListener("keydown", keys));
  onCleanup(() => document.removeEventListener("keydown", keys));
  return (
    <div class="sheet-scrim">
      <div class="sheet" role="dialog" aria-label={t("session.rewind.title")}>
        <Head title={t("session.rewind.title")} onClose={props.onClose} />
        <div class="insp-list">
          <For each={prompts()}>
            {(turn, i) => (
              <button
                class="insp-row raw-toggle"
                classList={{ "insp-cur": i() === sel() }}
                type="button"
                onClick={() => setSel(i())}
              >
                {turn.user.text}
              </button>
            )}
          </For>
        </div>
        <div class="row" style="padding:12px 16px">
          <button class="btn primary" type="button" onClick={() => go(true)}>
            {t("session.rewind.both")}
          </button>
          <button class="btn" type="button" onClick={() => go(false)}>
            {t("session.rewind.conv")}
          </button>
          <button class="btn" type="button" onClick={() => go(true, false)}>
            {t("session.rewind.code")}
          </button>
        </div>
      </div>
    </div>
  );
}

export function Overlays(props: {
  d: SessionDetail;
  mode: Overlay | null;
  onMode: (m: Overlay | null) => void;
}) {
  const [turn, setTurn] = createSignal(0);
  const close = () => props.onMode(null);
  return (
    <Switch>
      <Match when={props.mode === "inspect"}>
        <Inspect
          d={props.d}
          onClose={close}
          onOpen={(o, n) => {
            setTurn(n);
            props.onMode(o);
          }}
        />
      </Match>
      <Match when={props.mode === "review"}>
        <Review d={props.d} turn={Math.min(turn(), props.d.turns.length - 1)} onClose={close} />
      </Match>
      <Match when={props.mode === "plan"}>
        <Plan d={props.d} onClose={close} />
      </Match>
      <Match when={props.mode === "rewind"}>
        <Rewind d={props.d} onClose={close} />
      </Match>
    </Switch>
  );
}
