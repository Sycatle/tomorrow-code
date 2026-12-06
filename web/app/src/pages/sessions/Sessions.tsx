import { createMemo, createSignal, For, Show } from "solid-js";
import { send, state } from "../../data";
import { duration, nowSecs } from "../../format";
import type { Command } from "../../gen/Command";
import type { Session } from "../../gen/Session";
import type { SessionState } from "../../gen/SessionState";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { Lazy } from "../../lazy";
import { href, navigate, param, project } from "../../router";
import { Icon, ProviderLogo } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { toast } from "../../ui";
import { RoutineList } from "../shared/Routines";
import { slotState } from "./slots";
import "./sessions.css";

const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const GROUPS: { state: SessionState; label: Key; hint: Key }[] = [
  { state: "waiting", label: "sessions.g.att", hint: "sessions.g.att_hint" },
  { state: "working", label: "sessions.g.run", hint: "sessions.g.run_hint" },
  { state: "queued", label: "sessions.g.wait", hint: "sessions.g.wait_hint" },
  { state: "paused", label: "sessions.g.pause", hint: "sessions.g.pause_hint" },
  { state: "failed", label: "sessions.g.bad", hint: "sessions.g.bad_hint" },
  { state: "done", label: "sessions.g.ok", hint: "sessions.g.ok_hint" },
];
const PAGE = 25;
const short = (name: string) => name.split(" :")[0]?.split(" (")[0] ?? name;

function Places() {
  const projects = () => state.projects.filter((p) => inScope(p.id));
  const host = () => state.hosts[0];
  const runs = () => state.sessions.filter((s) => s.state === "working").length;
  return (
    <div class="places">
      <For each={projects()}>
        {(p) => {
          const used = () => state.sessions.filter((s) => s.project === p.id && s.state === "working").length;
          const u = () => Math.min(used(), p.slots);
          const st = () => slotState(used(), p.slots);
          return (
            <div class="pl">
              <b>
                <span class={`pdot p${p.color}`} />
                {p.id}
              </b>
              <Show
                when={st() !== "uncapped"}
                fallback={<span class="num">{t("sessions.uncapped", { n: used() })}</span>}
              >
                <span class="num" classList={{ full: st() === "full" || st() === "over" }}>
                  {t("sessions.places", { u: u(), cap: p.slots })}
                  <Show when={st() === "over"}> · +{used() - p.slots}</Show>
                </span>
                <span class="slots">
                  <For each={Array.from({ length: p.slots })}>
                    {(_, i) => <i classList={{ on: i() < u() }} />}
                  </For>
                </span>
              </Show>
              <a href={href("/reglages")}>
                {st() === "over"
                  ? t("sessions.over", { n: used() - p.slots })
                  : st() === "full"
                    ? t("sessions.full")
                    : t("sessions.tune")}
              </a>
            </div>
          );
        }}
      </For>
      <Show when={host()}>
        {(h) => (
          <div class="pl">
            <b>
              <Icon name="server" />
              {h().name}
            </b>
            <span class="num">{t("sessions.total", { n: runs(), cap: h().slots })}</span>
            <span class="slots">
              <For each={Array.from({ length: h().slots })}>
                {(_, i) => <i classList={{ on: i() < runs() }} />}
              </For>
            </span>
            <a href={href("/systeme")}>{t("sessions.cpu", { n: h().cpu_pct })}</a>
          </div>
        )}
      </Show>
    </div>
  );
}

function Row(props: { s: Session; index: number }) {
  const s = () => props.s;
  const p = () => state.projects.find((x) => x.id === s().project);
  const acc = () => state.accounts.find((a) => a.id === s().account);
  const goal = () => state.objectives.find((o) => o.id === s().objective);
  const why = () =>
    s().state === "paused" || s().state === "queued" ? "warn" : s().state === "failed" ? "bad" : "";
  const dur = () => (s().state === "queued" ? "—" : duration((s().ended_at ?? nowSecs()) - s().started_at));

  const act = (e: Event, kind: Command["cmd"], message: string, inverse?: Command) => {
    e.preventDefault();
    e.stopPropagation();
    void send({ cmd: kind, id: s().id } as Command);
    toast(message, { undo: inverse ? () => void send(inverse) : undefined });
  };
  const open = () => navigate(`/session?s=${s().id}`);

  return (
    <div
      class={`ses ${s().state === "waiting" ? "att" : ""}`}
      role="link"
      tabindex="0"
      data-id={s().id}
      onClick={(e) => !(e.target as HTMLElement).closest("a, button") && open()}
      onKeyDown={(e) => e.key === "Enter" && open()}
    >
      {s().state === "queued" ? (
        <span class="qpos">{props.index + 1}</span>
      ) : (
        <span class={`st ${ST[s().state]}`} />
      )}
      <span class="tx">
        <b>{s().title}</b>
        <small>
          <Show when={p()}>{(x) => <span class={`pdot p${x().color}`} />}</Show>
          {project() ? "" : `${s().project} · `}
          <Show when={s().host}>{(h) => `${h()} · `}</Show>
          {s().ticket ?? ""}
          {goal() ? ` · ${short(goal()?.name ?? "")}` : ""} · <span class={`why ${why()}`}>{s().status}</span>
        </small>
      </span>
      <span class="br" title={t("sessions.worktree")}>
        {s().branch}
      </span>
      <span class="ses-acc">
        <Show when={acc()}>
          {(a) => (
            <>
              <ProviderLogo provider={a().provider} />
              {a().name}
            </>
          )}
        </Show>
      </span>
      <span class="num">{dur()}</span>
      <span class="sa">
        <Show when={s().state === "working"}>
          <button
            class="btn sm ghost"
            type="button"
            onClick={(e) =>
              act(e, "pause_session", t("sessions.m.pause", { title: s().title }), {
                cmd: "resume_session",
                id: s().id,
              })
            }
          >
            {t("sessions.a.pause")}
          </button>
          <a class="btn sm ghost" href={href("/code")}>
            {t("sessions.a.terminal")}
          </a>
        </Show>
        <Show when={s().state === "queued"}>
          <button
            class="btn sm ghost"
            type="button"
            title={t("sessions.a.up_title")}
            onClick={(e) => act(e, "move_up", t("sessions.m.up", { title: s().title }))}
          >
            ↑
          </button>
          <button
            class="btn sm ghost"
            type="button"
            onClick={(e) =>
              act(e, "start_now", t("sessions.m.now", { title: s().title }), {
                cmd: "pause_session",
                id: s().id,
              })
            }
          >
            {t("sessions.a.now")}
          </button>
        </Show>
        <Show when={s().state === "paused"}>
          <button
            class="btn sm"
            type="button"
            onClick={(e) =>
              act(e, "resume_session", t("sessions.m.resume", { title: s().title }), {
                cmd: "pause_session",
                id: s().id,
              })
            }
          >
            {t("sessions.a.resume")}
          </button>
        </Show>
        <Show when={s().state === "failed"}>
          <button
            class="btn sm"
            type="button"
            onClick={(e) =>
              act(e, "retry", t("sessions.m.retry", { title: s().title }), {
                cmd: "pause_session",
                id: s().id,
              })
            }
          >
            {t("sessions.a.retry")}
          </button>
        </Show>
        <Show when={s().state === "waiting"}>
          <a class="btn sm primary" href={href("/")}>
            {t("sessions.a.decide")}
          </a>
        </Show>
      </span>
    </div>
  );
}

export default function Sessions() {
  const [filter, setFilter] = createSignal<SessionState | "all" | "planned">(
    param("f") === "planned" ? "planned" : "all",
  );
  const [account, setAccount] = createSignal("");
  const goal = () => state.objectives.find((o) => o.id === param("o"));
  const scoped = createMemo(() =>
    state.sessions.filter((s) => inScope(s.project) && (!param("o") || s.objective === param("o"))),
  );
  const count = (st: SessionState) => scoped().filter((s) => s.state === st).length;
  const list = createMemo(() =>
    scoped().filter(
      (s) => (filter() === "all" || s.state === filter()) && (!account() || s.account === account()),
    ),
  );

  return (
    <main class="page pg-sessions">
      <header class="page-head">
        <div>
          <h1>{t("nav.sessions")}</h1>
          <p>{t("sessions.sub", { run: count("working"), att: count("waiting"), wait: count("queued") })}</p>
        </div>
        <div class="actions">
          <a class="btn primary" href={href("/nouvelle")}>
            {t("nav.new_session")}
          </a>
        </div>
      </header>

      <Show when={goal()}>
        {(g) => (
          <p class="muted" style="margin:0 0 12px">
            <span class="chip" style="cursor:default">
              {t("sessions.goal_filter", { name: g().name.split(" :")[0] ?? g().name })}
            </span>{" "}
            <a class="lnk" href={href("/sessions")}>
              {t("sessions.clear_filter")}
            </a>
          </p>
        )}
      </Show>
      <Places />

      <div class="bar-f">
        <div class="chips" role="group" aria-label={t("sessions.state")}>
          <button
            class="chip"
            type="button"
            aria-pressed={filter() === "all"}
            onClick={() => setFilter("all")}
          >
            {t("sessions.all")} <span class="muted">{scoped().length}</span>
          </button>
          <For each={GROUPS.filter((g) => count(g.state) > 0)}>
            {(g) => (
              <button
                class="chip"
                type="button"
                aria-pressed={filter() === g.state}
                onClick={() => setFilter(g.state)}
              >
                {t(g.label)} <span class="muted">{count(g.state)}</span>
              </button>
            )}
          </For>
          <Show when={state.routines.length > 0}>
            <button
              class="chip"
              type="button"
              aria-pressed={filter() === "planned"}
              onClick={() => setFilter("planned")}
            >
              {t("plan.filter")} <span class="muted">{state.routines.length}</span>
            </button>
          </Show>
        </div>
        <span class="sp" />
        <select
          class="select"
          aria-label={t("sessions.account")}
          style="width:auto;height:28px;font-size:var(--fs-sm)"
          value={account()}
          onChange={(e) => setAccount(e.currentTarget.value)}
        >
          <option value="">{t("sessions.all_accounts")}</option>
          <For each={state.accounts}>{(a) => <option value={a.id}>{a.name}</option>}</For>
        </select>
      </div>

      <Show when={filter() !== "planned"} fallback={<RoutineList />}>
        <div>
          <For each={GROUPS} fallback={null}>
            {(g, gi) => {
              const xs = () => list().filter((s) => s.state === g.state);
              const [shown, setShown] = createSignal(PAGE);
              const group = (
                <>
                  <div class="grp-h">
                    <b>{t(g.label)}</b>
                    <span class="muted">{xs().length}</span>
                    <small>{t(g.hint)}</small>
                  </div>
                  <div class="list">
                    <For each={xs().slice(0, shown())}>{(s, i) => <Row s={s} index={i()} />}</For>
                    <Show when={xs().length > shown()}>
                      <button class="more-rows" type="button" onClick={() => setShown(shown() + PAGE)}>
                        {t("sessions.more", { n: xs().length - shown() })}
                      </button>
                    </Show>
                  </div>
                </>
              );
              // The first two groups are built at once; the others only when they near the screen.
              return (
                <Show when={xs().length > 0}>
                  <Show when={gi() >= 2} fallback={group}>
                    <Lazy height={Math.min(xs().length, PAGE) * 58 + 60}>{group}</Lazy>
                  </Show>
                </Show>
              );
            }}
          </For>
          <Show when={list().length === 0 && filter() !== "planned"}>
            <div class="card empty">
              <b>{t("sessions.none")}</b>
              {t("sessions.none_hint")}
            </div>
          </Show>
        </div>
      </Show>
    </main>
  );
}
