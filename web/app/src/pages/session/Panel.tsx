import { createEffect, For, Show } from "solid-js";
import { send } from "../../data";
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
        <Show when={props.m.role === "coéquipier"} fallback={<span class="who">{props.m.name}</span>}>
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

function Tasks(props: { session: string; tasks: BackgroundTask[] }) {
  const running = () => props.tasks.filter((x) => x.ended_at === null).length;
  const took = (x: BackgroundTask) =>
    `${Math.max(0, (x.ended_at ?? Math.floor(Date.now() / 1000)) - x.started_at)} s`;
  const cls = (x: BackgroundTask) =>
    x.state === "working" ? "run" : x.state === "failed" ? "bad" : x.state === "paused" ? "pause" : "ok";
  return (
    <section>
      <div class="label">
        {t("session.tasks")} <span class="n">{running()}</span>
      </div>
      <For each={props.tasks}>
        {(x) => (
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
              </div>
            )}
          </For>
        </div>
      </section>
      <Show when={(props.d.mission?.length ?? 0) > 0}>
        <Mission session={props.d.head.id} nodes={props.d.mission ?? []} />
      </Show>
      <Show when={(props.d.tasks?.length ?? 0) > 0}>
        <Tasks session={props.d.head.id} tasks={props.d.tasks ?? []} />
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
