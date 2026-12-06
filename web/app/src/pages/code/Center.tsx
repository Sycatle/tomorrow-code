import { createResource, For, lazy, Match, Show, Suspense, Switch } from "solid-js";
import { state } from "../../data";
import { duration, nowSecs } from "../../format";
import type { DiffLine } from "../../gen/DiffLine";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { SessionState } from "../../gen/SessionState";
import { t } from "../../i18n";
import { href } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { toast } from "../../ui";
import { Unverified, unverifiedTodo } from "../session/Feed";
import { sessionOf } from "./Tree";
import type { Program, Tab, Workspace } from "./workspace";

const Editor = lazy(() => import("./Editor"));
const Terminal = lazy(() => import("./Terminal"));

const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};

const base = (path: string) => path.slice(path.lastIndexOf("/") + 1);
const sessionTitle = (id: string) => state.sessions.find((s) => s.id === id)?.title ?? id;

export function ProgramIcon(props: { program: Program }) {
  return (
    <Switch fallback={<Icon name="terminal" />}>
      <Match when={props.program === "claude"}>
        <Logo name="claude" />
      </Match>
      <Match when={props.program === "codex"}>
        <Logo name="openai" />
      </Match>
    </Switch>
  );
}

function TabIcon(props: { tab: Tab }) {
  const tab = () => props.tab;
  return (
    <Switch fallback={<Icon name="bot" />}>
      <Match when={tab().kind === "file"}>
        <Icon name="file" />
      </Match>
      <Match when={tab().kind === "term"}>
        <ProgramIcon program={(tab() as Extract<Tab, { kind: "term" }>).program} />
      </Match>
      <Match when={tab().kind === "diff"}>
        <Icon name="branch" />
      </Match>
    </Switch>
  );
}

function tabName(tab: Tab): string {
  if (tab.kind === "file") return base(tab.path);
  if (tab.kind === "term") return tab.title;
  const title = sessionTitle(tab.session);
  return tab.kind === "diff" ? `${title} ↔` : title.split(" ").slice(0, 3).join(" ");
}

const otherGroup = (ws: Workspace) => (ws.groups.length > 1 ? 1 - ws.focus() : ws.focus());

function FileView(props: { path: string; ws: Workspace; onSave: (path: string) => void }) {
  const ws = props.ws;
  const buffer = () => {
    const b = ws.buffers[props.path];
    return b === "missing" ? null : b;
  };
  const parts = () => props.path.split("/");
  const agent = () => state.sessions.find((s) => s.id === sessionOf(props.path));
  return (
    <>
      <div class="crumbs">
        <For each={parts()}>
          {(p, i) => (
            <>
              {i() === parts().length - 1 ? <b>{p}</b> : <span>{p}</span>}
              {i() < parts().length - 1 && <span>›</span>}
            </>
          )}
        </For>
      </div>
      <Show when={agent()}>
        {(a) => (
          <div class="agent-note">
            <span class="d" />
            <span>
              <b>{a().title}</b> {t("code.agent_note")}
            </span>
            <span class="sp" />
            <button
              type="button"
              onClick={() => ws.show({ kind: "diff", id: `d:${a().id}`, session: a().id }, otherGroup(ws))}
            >
              {t("code.see_theirs")}
            </button>
          </div>
        )}
      </Show>
      <Show
        when={buffer()}
        fallback={
          <div class="wait-v">
            {ws.buffers[props.path] === "missing" ? t("code.missing") : t("code.loading")}
          </div>
        }
      >
        {(b) => (
          <Suspense fallback={<div class="wait-v">{t("code.loading")}</div>}>
            <Editor
              path={props.path}
              buffer={b()}
              at={ws.line()?.path === props.path ? ws.line() : null}
              onChange={(text) => ws.setText(props.path, text)}
              onSave={() => props.onSave(props.path)}
              onCursor={(l, c) => ws.setCursor([l, c])}
            />
          </Suspense>
        )}
      </Show>
    </>
  );
}

function TermView(props: {
  tab: Extract<Tab, { kind: "term" }>;
  ws: Workspace;
  project: string;
  host: string;
}) {
  const tab = () => props.tab;
  return (
    <div class="term-v">
      <div class="term-h">
        <ProgramIcon program={tab().program} />
        <b>{tab().program}</b>
        <span class="meta">
          {props.host}
          <Show when={tab().session}>
            {(s) => (
              <>
                {" · "}
                {t("code.attached")}{" "}
                <a href={href(`/session?s=${s()}`, props.project)}>{sessionTitle(s())}</a>
              </>
            )}
          </Show>
        </span>
        <span class="badge run" title={t("code.persistent_tip")}>
          {t("code.persistent")}
        </span>
      </div>
      <Suspense>
        <Terminal id={tab().id} program={tab().program} project={props.project} />
      </Suspense>
    </div>
  );
}

async function loadDetail(id: string): Promise<SessionDetail | null> {
  const res = await fetch(`/api/session?id=${encodeURIComponent(id)}`);
  return res.ok ? ((await res.json()) as SessionDetail) : null;
}

const KIND: Record<DiffLine["kind"], string> = { context: "c", added: "a", removed: "d" };

function DiffView(props: { session: string; ws: Workspace; project: string }) {
  const [detail] = createResource(() => props.session, loadDetail);
  const parts = () =>
    (detail()?.turns ?? []).flatMap((turn) =>
      turn.blocks.flatMap((b) => (b.block === "step" ? b.step.body.filter((p) => p.part === "diff") : [])),
    );
  const total = () => {
    const files = detail()?.files ?? [];
    return [files.reduce((n, f) => n + f.added, 0), files.reduce((n, f) => n + f.removed, 0)] as const;
  };
  const head = () => detail()?.head;
  return (
    <>
      <div class="diff-bar">
        <Icon name="branch" />
        <span class="mono">{state.projects.find((p) => p.id === props.project)?.branch}</span>
        <span>↔</span>
        <span class="mono">{head()?.branch}</span>
        <span class="sp" />
        <span class="mono">
          <span class="ok">+{total()[0]}</span> <span class="bad">−{total()[1]}</span>
        </span>
        <a class="btn sm" href={href(`/session?s=${props.session}`, props.project)}>
          {t("code.open_session")}
        </a>
      </div>
      <div class="diff-v">
        <Show when={parts().length} fallback={<div class="c">{t("code.no_diff")}</div>}>
          <For each={parts()}>
            {(p) =>
              p.part === "diff" && (
                <>
                  <div class="h">{p.hunk}</div>
                  <For each={p.lines}>{(l) => <div class={KIND[l.kind]}>{l.text}</div>}</For>
                </>
              )
            }
          </For>
        </Show>
      </div>
    </>
  );
}

function SessionView(props: {
  id: string;
  ws: Workspace;
  project: string;
  open: (program: Program, session: string) => void;
}) {
  const s = () => state.sessions.find((x) => x.id === props.id);
  const [detail] = createResource(() => props.id, loadDetail);
  return (
    <Show when={s()}>
      {(x) => (
        <div class="sess-v">
          <h3>{x().title}</h3>
          <p class="muted" style={{ margin: "0 0 14px" }}>
            <span class={`st ${ST[x().state]}`} /> {x().status} · {x().branch} ·{" "}
            {x().state === "queued" ? "—" : duration((x().ended_at ?? nowSecs()) - x().started_at)}
          </p>
          <For each={detail()?.todos ?? []}>
            {(todo) => (
              <div class="ev">
                <span class="num" />
                <span class={`st ${ST[todo.state]}`} />
                <span>{todo.text}</span>
                <Show when={unverifiedTodo(todo)}>
                  <Unverified />
                </Show>
              </div>
            )}
          </For>
          <div style={{ display: "flex", gap: "8px", "margin-top": "16px" }}>
            <button class="btn sm" type="button" onClick={() => props.open("claude", x().id)}>
              <Icon name="terminal" />
              {t("code.open_term")}
            </button>
            <button
              class="btn sm"
              type="button"
              onClick={() =>
                props.ws.show({ kind: "diff", id: `d:${x().id}`, session: x().id }, otherGroup(props.ws))
              }
            >
              {t("code.see_diff")}
            </button>
            <a class="btn sm" href={href(`/session?s=${x().id}`, props.project)}>
              {t("code.story")}
            </a>
          </div>
        </div>
      )}
    </Show>
  );
}

function Empty() {
  return (
    <div class="empty-v">
      <div>
        {t("code.empty")}
        <div class="k">
          <span>
            <kbd>⌃P</kbd> {t("code.empty_open")}
          </span>
          <span>
            <kbd>⌃`</kbd> {t("code.empty_term")}
          </span>
          <span>
            <kbd>⌃\</kbd> {t("code.empty_split")}
          </span>
        </div>
      </div>
    </div>
  );
}

export function Center(props: {
  ws: Workspace;
  project: string;
  host: string;
  onSave: (path: string) => void;
  openTerminal: (program: Program, session: string | null) => void;
}) {
  const ws = props.ws;
  const close = (id: string, g: number) => {
    if (ws.tabs[id]?.kind === "term") toast(t("code.term_hidden", { host: props.host }), { ms: 3500 });
    ws.close(id, g);
  };
  return (
    <main class="center" style={{ "--groups": ws.groups.length }} onFocusIn={() => undefined}>
      <For each={ws.groups}>
        {(group, g) => (
          <section class="grp" onFocusIn={() => ws.setFocus(g())} onPointerDown={() => ws.setFocus(g())}>
            <div class="tabs" role="tablist">
              <For each={group.list}>
                {(id) => {
                  const tab = () => ws.tabs[id];
                  const dirty = () => tab()?.kind === "file" && ws.dirty((tab() as { path: string }).path);
                  return (
                    <Show when={tab()}>
                      {(tb) => (
                        <div
                          class={`tab-i ${id === group.active ? "on" : ""}`}
                          role="tab"
                          title={tb().kind === "file" ? (tb() as { path: string }).path : tabName(tb())}
                          onClick={() => {
                            ws.show(tb(), g());
                          }}
                        >
                          <TabIcon tab={tb()} />
                          <span>{tabName(tb())}</span>
                          {tb().kind === "term" && <span class="live" />}
                          <Show
                            when={dirty()}
                            fallback={
                              <button
                                class="x"
                                type="button"
                                title={t("code.close")}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  close(id, g());
                                }}
                              >
                                ×
                              </button>
                            }
                          >
                            <span class="dirty" title={t("code.unsaved")} />
                          </Show>
                        </div>
                      )}
                    </Show>
                  );
                }}
              </For>
              <span class="tools">
                <button
                  class="ib"
                  type="button"
                  title={t("code.split")}
                  onClick={() => {
                    ws.setFocus(g());
                    ws.split();
                  }}
                >
                  <svg viewBox="0 0 24 24" aria-hidden="true">
                    <rect x="3" y="4" width="18" height="16" rx="2" />
                    <path d="M12 4v16" />
                  </svg>
                </button>
              </span>
            </div>
            <div class="view">
              <Show when={group.active ? ws.tabs[group.active] : undefined} keyed fallback={<Empty />}>
                {(tab) => (
                  <Switch>
                    <Match when={tab.kind === "file"}>
                      <FileView path={(tab as { path: string }).path} ws={ws} onSave={props.onSave} />
                    </Match>
                    <Match when={tab.kind === "term"}>
                      <TermView
                        tab={tab as Extract<Tab, { kind: "term" }>}
                        ws={ws}
                        project={props.project}
                        host={props.host}
                      />
                    </Match>
                    <Match when={tab.kind === "diff"}>
                      <DiffView
                        session={(tab as { session: string }).session}
                        ws={ws}
                        project={props.project}
                      />
                    </Match>
                    <Match when={tab.kind === "session"}>
                      <SessionView
                        id={(tab as { session: string }).session}
                        ws={ws}
                        project={props.project}
                        open={props.openTerminal}
                      />
                    </Match>
                  </Switch>
                )}
              </Show>
            </div>
          </section>
        )}
      </For>
    </main>
  );
}
