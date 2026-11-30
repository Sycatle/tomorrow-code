import { createSignal, For, Index, onCleanup, Show } from "solid-js";
import { createStore } from "solid-js/store";
import { send, state } from "../../data";
import type { FileHits } from "../../gen/FileHits";
import type { GitMark } from "../../gen/GitMark";
import type { GitState } from "../../gen/GitState";
import type { TreeEntry } from "../../gen/TreeEntry";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";
import type { Workspace } from "./workspace";

const LETTER: Record<GitMark, string> = { modified: "M", untracked: "U", added: "A", deleted: "D" };
const ST = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
} as const;

async function fetchJson<T>(url: string, fallback: T): Promise<T> {
  const res = await fetch(url);
  return res.ok ? ((await res.json()) as T) : fallback;
}

/** The directories read so far: a folder's children are fetched when it opens. */
const [dirs, setDirs] = createStore<Record<string, TreeEntry[]>>({});
const asked = new Set<string>();
function read(dir: string): void {
  if (asked.has(dir)) return;
  asked.add(dir);
  void fetchJson<TreeEntry[]>(`/api/tree?dir=${encodeURIComponent(dir)}`, []).then((rows) =>
    setDirs(dir, rows),
  );
}

/** The session that modifies this file in its worktree, once its folder has been read. */
export const sessionOf = (path: string): string | null =>
  dirs[path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : ""]?.find((e) => e.path === path)
    ?.session ?? null;

function Nodes(props: { dir: string; depth: number; ws: Workspace }) {
  read(props.dir);
  return (
    <For each={dirs[props.dir]}>
      {(e) => {
        const pad = () => ({ "padding-left": `${6 + props.depth * 12}px` });
        const letter = () => (e.git ? LETTER[e.git] : "");
        const open = () => e.dir && props.ws.openDirs().has(e.path);
        const agent = () => state.sessions.find((s) => s.id === e.session);
        return (
          <>
            <Show
              when={e.dir}
              fallback={
                <div
                  class={`tn ${letter()} ${props.ws.activePath() === e.path ? "on" : ""}`}
                  style={pad()}
                  title={agent() ? `${agent()?.title}` : e.path}
                  onClick={() => props.ws.openFile(e.path)}
                >
                  <span />
                  <Icon name="file" class="fi" />
                  <span class="nm">{e.name}</span>
                  {e.session ? (
                    <span class="ag" />
                  ) : (
                    letter() && <span class={`gs ${letter()}`}>{letter()}</span>
                  )}
                </div>
              }
            >
              <div
                class={`tn dir ${open() ? "open" : ""} ${letter()}`}
                style={pad()}
                onClick={() => props.ws.toggleDir(e.path)}
              >
                <Icon name="right" class="car" />
                <Icon name="folder" class="fi" />
                <span class="nm">{e.name}</span>
                {letter() && <span class={`gs ${letter()}`}>{letter()}</span>}
              </div>
            </Show>
            <Show when={open()}>
              <Nodes dir={e.path} depth={props.depth + 1} ws={props.ws} />
            </Show>
          </>
        );
      }}
    </For>
  );
}

export function Files(props: { ws: Workspace }) {
  return <Nodes dir="" depth={0} ws={props.ws} />;
}

function Mark(props: { text: string; q: string }) {
  const i = () => props.text.toLowerCase().indexOf(props.q.toLowerCase());
  return (
    <Show when={props.q && i() >= 0} fallback={props.text}>
      {props.text.slice(0, i())}
      <mark>{props.text.slice(i(), i() + props.q.length)}</mark>
      {props.text.slice(i() + props.q.length)}
    </Show>
  );
}

export function SearchPane(props: { ws: Workspace; onOpen: () => void }) {
  const [q, setQ] = createSignal("");
  const [hits, setHits] = createSignal<FileHits[]>([]);
  let timer = 0;
  let seq = 0;
  const run = (value: string) => {
    setQ(value);
    clearTimeout(timer);
    if (value.trim().length < 2) return setHits([]);
    timer = window.setTimeout(async () => {
      const mine = ++seq;
      const rows = await fetchJson<FileHits[]>(`/api/search?q=${encodeURIComponent(value)}`, []);
      if (mine === seq) setHits(rows);
    }, 200);
  };
  onCleanup(() => clearTimeout(timer));
  return (
    <>
      <input
        class="sr-in"
        placeholder={t("code.search_ph")}
        spellcheck={false}
        value={q()}
        ref={(el) => queueMicrotask(() => el.focus())}
        onInput={(e) => run(e.currentTarget.value)}
      />
      <Show when={q().trim().length >= 2 && !hits().length}>
        <div class="sr-f">{t("code.no_hit")}</div>
      </Show>
      <For each={hits()}>
        {(f) => (
          <>
            <div class="sr-f">
              <Icon name="file" />
              <b>{f.path}</b>
              <span>{f.hits.length}</span>
            </div>
            <Index each={f.hits.slice(0, 8)}>
              {(h) => (
                <span
                  class="sr-h"
                  onClick={() => {
                    props.ws.openFile(f.path, h().line);
                    props.onOpen();
                  }}
                >
                  <Mark text={h().text.trim()} q={q()} />
                </span>
              )}
            </Index>
          </>
        )}
      </For>
    </>
  );
}

export function GitPane(props: {
  ws: Workspace;
  project: string;
  git: GitState | null | undefined;
  refetch: () => void;
  onOpen: () => void;
}) {
  const git = () => props.git;
  const [msg, setMsg] = createSignal("");
  const commit = async () => {
    const branch = git()?.branch ?? "";
    if (!msg().trim() || !(await send({ cmd: "commit", project: props.project, message: msg().trim() })))
      return;
    toast(t("code.committed", { branch }));
    setMsg("");
    props.refetch();
  };
  return (
    <Show when={git()}>
      {(g) => (
        <>
          <div class="commit">
            <textarea
              placeholder={t("code.commit_ph")}
              value={msg()}
              onInput={(e) => setMsg(e.currentTarget.value)}
            />
            <div class="row">
              <button class="btn primary sm" type="button" disabled={!msg().trim()} onClick={commit}>
                {t("code.commit")}
              </button>
            </div>
          </div>
          <div class="label" style={{ margin: "0 2px 4px" }}>
            {t("code.changes", { branch: g().branch })}
          </div>
          <div class="git-l">
            <Show when={!g().changes.length}>
              <div class="muted" style={{ padding: "4px 6px" }}>
                {t("code.clean")}
              </div>
            </Show>
            <For each={g().changes}>
              {(c) => (
                <div
                  class={`tn ${LETTER[c.mark]}`}
                  onClick={() => {
                    if (!c.path.endsWith("/")) {
                      props.ws.openFile(c.path);
                      props.onOpen();
                    }
                  }}
                >
                  <span class={`gs ${LETTER[c.mark]}`}>{LETTER[c.mark]}</span>
                  <span class="nm">
                    {c.path}
                    {c.note && <small>{c.note}</small>}
                  </span>
                  <span />
                </div>
              )}
            </For>
          </div>
          <Show when={g().worktrees.length}>
            <div class="label" style={{ margin: "14px 2px 4px" }}>
              {t("code.worktrees")}
            </div>
            <div class="git-l">
              <For each={g().worktrees}>
                {(w) => (
                  <div
                    class="tn"
                    onClick={() =>
                      props.ws.show({ kind: "session", id: `s:${w.session}`, session: w.session })
                    }
                  >
                    <span class={`st ${ST[w.state]}`} />
                    <span class="nm">
                      {w.branch}
                      <small>{w.title}</small>
                    </span>
                    <span />
                  </div>
                )}
              </For>
            </div>
          </Show>
        </>
      )}
    </Show>
  );
}
