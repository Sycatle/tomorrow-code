import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { send } from "../../data";
import type { AgentStory } from "../../gen/AgentStory";
import type { Autocompact } from "../../gen/Autocompact";
import type { BackgroundTask } from "../../gen/BackgroundTask";
import type { ContextMap } from "../../gen/ContextMap";
import type { Mate } from "../../gen/Mate";
import type { MissionNode } from "../../gen/MissionNode";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { SessionState } from "../../gen/SessionState";
import { t } from "../../i18n";
import { href } from "../../router";
import { Icon } from "../../shell/Icon";
import { Proofs, Unverified, unverifiedTodo } from "./Feed";
import { setPreviewPath } from "./previewState";

const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};

function Node(props: { m: Mate; all: Mate[] }) {
  const kids = () => props.all.filter((x) => x.parent === props.m.id);
  return (
    <li>
      <div class="node">
        <span class={`st ${ST[props.m.state]}`} />
        <Show when={props.m.role === "teammate"} fallback={<span class="who">{props.m.name}</span>}>
          <a class="who" href={href(`/session?s=${encodeURIComponent(props.m.id)}`)}>
            {props.m.name}
          </a>
        </Show>
        <span class="what">{props.m.role}</span>
      </div>
      <Show when={kids().length > 0}>
        <ul>
          <For each={kids()}>{(k) => <Node m={k} all={props.all} />}</For>
        </ul>
      </Show>
    </li>
  );
}

function ContextView(props: { c: ContextMap; session: string }) {
  const autocompact = (setting: Autocompact) =>
    void send({ cmd: "session", session: props.session, command: { type: "autocompact", setting } });
  const threshold = (e: Event) => {
    const k = Number((e.currentTarget as HTMLInputElement).value);
    if (Number.isFinite(k) && k > 0) autocompact({ quality: Math.round(k * 1000) });
  };
  const used = () => props.c.total_k - props.c.free_k;
  const total = (items: { k: number }[]) => items.reduce((a, i) => a + i.k, 0);
  return (
    <>
      <div class="label">
        {t("session.context")} <span class="sp" />
        <span class="num" style="text-transform:none;letter-spacing:0">
          {used()}k / {props.c.total_k}k
        </span>
      </div>
      <div class="tmap">
        <For each={props.c.groups}>
          {(g) => (
            <div class="col" style={{ flex: `${total(g.items)} 1 0` }}>
              <For each={g.items}>
                {(i) => (
                  <div
                    class={`cell c${g.class}`}
                    style={{ flex: `${i.k} 1 0` }}
                    title={`${i.name} · ${g.name} · ${i.k}k tokens`}
                  >
                    {i.k >= 15 ? i.name : ""}
                  </div>
                )}
              </For>
            </div>
          )}
        </For>
        <div class="col" style={{ flex: `${props.c.free_k} 1 0` }}>
          <div
            class="cell free"
            style="flex:1"
            title={`${t("session.free")} · ${props.c.free_k - props.c.compaction_k}k ${t("session.before_compaction")}`}
          />
        </div>
      </div>
      <Show when={props.c.pins.length}>
        <div class="label">{t("session.pins")}</div>
        <ul class="pins">
          <For each={props.c.pins}>{(pin) => <li>{pin}</li>}</For>
        </ul>
      </Show>
      <div class="muted" style="font-size:var(--fs-xs);display:flex;gap:6px;align-items:center;margin:6px 0">
        {t("session.autocompact")}
        <input
          type="number"
          min="1"
          style="width:64px"
          value={props.c.compaction_k}
          aria-label={t("session.autocompact")}
          onChange={threshold}
        />
        k
        <button class="btn sm ghost" type="button" onClick={() => autocompact("on")}>
          on
        </button>
        <button class="btn sm ghost" type="button" onClick={() => autocompact("off")}>
          off
        </button>
      </div>
    </>
  );
}

const GROUPS = [
  { key: "session.mission_running", states: ["running"] },
  { key: "session.mission_ready", states: ["ready"] },
  { key: "session.mission_waiting", states: ["pending", "waiting_decision", "parked", "failed"] },
  { key: "session.mission_done", states: ["done"] },
] as const;

function Mission(props: { session: string; nodes: MissionNode[] }) {
  const act = (type: "task_pause" | "task_resume" | "task_stop", node: number | null) =>
    void send({
      cmd: "session",
      session: props.session,
      command: node === null ? { type } : { type, node },
    });
  return (
    <section>
      <div class="label">{t("session.mission")}</div>
      <For each={GROUPS}>
        {(group) => {
          const members = () =>
            props.nodes.filter((n) => (group.states as readonly string[]).includes(n.state));
          return (
            <Show when={members().length > 0}>
              <div class="label">
                {t(group.key)} <span class="n">{members().length}</span>
              </div>
              <Show when={group.key !== "session.mission_done"}>
                <For each={members()}>
                  {(n) => (
                    <div class="todo">
                      <span
                        class={`st ${n.state === "running" ? "run" : n.state === "parked" ? "pause" : "wait"}`}
                      />
                      #{n.node} {n.title}
                      <Show when={n.depends_on.length > 0}>
                        <span class="dim"> ← {n.depends_on.map((id) => `#${id}`).join(" ")}</span>
                      </Show>
                      <Show when={n.cost_micro_usd > 0}>
                        <span class="dim"> ${(n.cost_micro_usd / 1_000_000).toFixed(2)}</span>
                      </Show>
                      <Show
                        when={n.state === "parked"}
                        fallback={
                          <button class="btn ghost" type="button" onClick={() => act("task_pause", n.node)}>
                            {t("session.mission_pause")}
                          </button>
                        }
                      >
                        <button class="btn ghost" type="button" onClick={() => act("task_resume", n.node)}>
                          {t("session.mission_resume")}
                        </button>
                      </Show>
                      <button class="btn ghost" type="button" onClick={() => act("task_stop", n.node)}>
                        {t("session.mission_stop")}
                      </button>
                    </div>
                  )}
                </For>
              </Show>
            </Show>
          );
        }}
      </For>
      <button class="btn ghost" type="button" onClick={() => act("task_stop", null)}>
        {t("session.mission_stop_all")}
      </button>
    </section>
  );
}

/** The story of a subagent, asked again on each sign of its life while it is open. */
function Story(props: {
  session: string;
  task: BackgroundTask;
  story: AgentStory | undefined;
  onBack: () => void;
}) {
  createEffect(() => {
    void props.task.seen_at;
    void props.task.ended_at;
    void send({ cmd: "session", session: props.session, command: { type: "agent_view", id: props.task.id } });
  });
  const lines = () => (props.story?.id === props.task.id ? props.story.lines : []);
  return (
    <section>
      <div class="label">
        <button class="btn ghost" type="button" onClick={() => props.onBack()}>
          ← {t("session.tasks")}
        </button>{" "}
        {props.task.name} <span class="dim">{props.task.doing ?? props.task.label}</span>
      </div>
      <Show when={lines().length > 0} fallback={<p class="muted">{t("session.tasks_running")}</p>}>
        <For each={lines()}>
          {(line) => (
            <pre
              class={line.role === "assistant" ? "" : "muted"}
              style="white-space:pre-wrap;font-size:var(--fs-xs);margin:0 0 6px"
            >
              {line.role === "tool" ? `⎿ ${line.text}` : line.role === "user" ? `> ${line.text}` : line.text}
            </pre>
          )}
        </For>
      </Show>
    </section>
  );
}

const QUIET = 60;

function Tasks(props: { session: string; tasks: BackgroundTask[]; story: AgentStory | undefined }) {
  const [open, setOpen] = createSignal<string | null>(null);
  const [now, setNow] = createSignal(Math.floor(Date.now() / 1000));
  const timer = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 1000);
  onCleanup(() => clearInterval(timer));
  const running = () => props.tasks.filter((x) => x.ended_at === null).length;
  const took = (x: BackgroundTask) => `${Math.max(0, (x.ended_at ?? now()) - x.started_at)} s`;
  const cls = (x: BackgroundTask) =>
    x.state === "failed" || x.state === "paused"
      ? "bad"
      : x.state === "done"
        ? "ok"
        : x.asking || now() - (x.seen_at ?? x.started_at) >= QUIET
          ? "stuck"
          : "run";
  const opened = () => props.tasks.find((x) => x.id === open());
  return (
    <Show
      when={opened()}
      fallback={
        <section>
          <div class="label">
            {t("session.tasks")} <span class="n">{running()}</span>
          </div>
          <For each={props.tasks}>
            {(x) => (
              <Show
                when={x.kind === "agent"}
                fallback={
                  <details class="todo">
                    <summary>
                      <span class={`st ${cls(x)}`} />
                      {x.name}{" "}
                      <span class="dim">
                        {x.label} · {took(x)}
                      </span>
                    </summary>
                    <pre class="muted" style="white-space:pre-wrap;font-size:var(--fs-xs)">
                      {x.report || t("session.tasks_running")}
                    </pre>
                  </details>
                }
              >
                <button class={`todo agent-line ${cls(x)}`} type="button" onClick={() => setOpen(x.id)}>
                  <span class={`st ${cls(x)}`} />
                  {x.name}{" "}
                  <span class="dim">
                    {x.doing ?? x.label} · {took(x)}
                    {x.tool ? ` · ${x.tool}` : ""}
                  </span>
                </button>
              </Show>
            )}
          </For>
          <Show when={running() > 0}>
            <button
              class="btn ghost"
              type="button"
              onClick={() =>
                void send({ cmd: "session", session: props.session, command: { type: "stop_background" } })
              }
            >
              {t("session.tasks_stop")}
            </button>
          </Show>
        </section>
      }
    >
      {(task) => (
        <Story session={props.session} task={task()} story={props.story} onBack={() => setOpen(null)} />
      )}
    </Show>
  );
}

export function Panel(props: { d: SessionDetail; open: boolean; onClose: () => void }) {
  createEffect(() => {
    if (props.open)
      void send({ cmd: "session", session: props.d.head.id, command: { type: "mission_view" } });
  });
  const todoClass = (s: SessionState) => (s === "done" ? "done" : s === "working" ? "now" : "");
  return (
    <aside class="panel" aria-label={t("session.panel")} hidden={!props.open}>
      <div class="ph">
        <b>{t("session.panel_title")}</b>
        <button class="btn ghost icon" type="button" title={t("queue.close")} onClick={props.onClose}>
          <Icon name="x" />
        </button>
      </div>
      <section>
        <div class="label">{t("session.todos")}</div>
        <div>
          <For each={props.d.todos}>
            {(todo) => (
              <div class={`todo ${todoClass(todo.state)}`}>
                <span class={`st ${ST[todo.state]}`} />
                {todo.text}
                <Show when={unverifiedTodo(todo)}>
                  {" "}
                  <Unverified />
                </Show>
                <Proofs proofs={todo.proofs} project={props.d.head.project} />
              </div>
            )}
          </For>
        </div>
      </section>
      <Show when={(props.d.mission?.length ?? 0) > 0}>
        <Mission session={props.d.head.id} nodes={props.d.mission ?? []} />
      </Show>
      <Show when={(props.d.tasks?.length ?? 0) > 0}>
        <Tasks session={props.d.head.id} tasks={props.d.tasks ?? []} story={props.d.story} />
      </Show>
      <Show when={props.d.team.length > 0}>
        <section>
          <div class="label">{t("session.team")}</div>
          <ul class="tree">
            <For each={props.d.team.filter((m) => m.parent === null)}>
              {(m) => <Node m={m} all={props.d.team} />}
            </For>
          </ul>
        </section>
      </Show>
      <section>
        <div class="label">
          {t("session.files")} <span class="n">{props.d.files.length}</span>
        </div>
        <div class="files">
          <For each={props.d.files}>
            {(f) => (
              <button type="button" onClick={() => setPreviewPath(f.path)}>
                <code>{f.path}</code>
                <Show when={f.added}>
                  <span class="plus">+{f.added}</span>
                </Show>
                <Show when={f.removed}>
                  <span class="minus">−{f.removed}</span>
                </Show>
              </button>
            )}
          </For>
        </div>
      </section>
      <section>
        <ContextView c={props.d.context} session={props.d.head.id} />
        <p class="muted" style="font-size:var(--fs-xs);margin:0">
          {t("session.cache_note", {
            cache: props.d.head.cache_pct,
            k: props.d.context.total_k - props.d.context.compaction_k,
          })}
        </p>
      </section>
      <section>
        <div class="label">{t("session.details")}</div>
        <div class="kv">
          <span>{t("session.kv.worktree")}</span>
          <span>{props.d.head.worktree}</span>
          <span>{t("session.kv.journal")}</span>
          <span>{props.d.head.journal}</span>
          <span>{t("session.kv.host")}</span>
          <span>{props.d.head.host}</span>
          <span>{t("session.kv.ticket")}</span>
          <span>{props.d.head.ticket ?? "—"}</span>
        </div>
      </section>
    </aside>
  );
}
