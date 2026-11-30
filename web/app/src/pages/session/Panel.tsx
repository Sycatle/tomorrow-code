import { For, Show } from "solid-js";
import type { ContextMap } from "../../gen/ContextMap";
import type { Mate } from "../../gen/Mate";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { SessionState } from "../../gen/SessionState";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { Icon } from "../../shell/Icon";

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
        <span class="who">{props.m.name}</span>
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

function ContextView(props: { c: ContextMap }) {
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
    </>
  );
}

export function Panel(props: { d: SessionDetail; open: boolean; onClose: () => void }) {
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
              <button type="button" onClick={() => navigate(`/code?file=${encodeURIComponent(f.path)}`)}>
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
        <ContextView c={props.d.context} />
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
