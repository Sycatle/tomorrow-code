import { createMemo, createResource, createSignal, For, Show } from "solid-js";
import { send, state } from "../../data";
import { ago, projectName, ticketRef } from "../../format";
import type { SessionState } from "../../gen/SessionState";
import type { Ticket } from "../../gen/Ticket";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { Lazy } from "../../lazy";
import { Code } from "../../rich";
import { href, project } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { toast } from "../../ui";
import { NoSource } from "../shared/NoSource";
import { TicketRepos } from "../shared/TicketRepos";
import "./tickets.css";

const PAGE = 25;
const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const GROUPS: { state: SessionState; label: Key }[] = [
  { state: "waiting", label: "tickets.g.att" },
  { state: "working", label: "tickets.g.run" },
  { state: "paused", label: "tickets.g.pause" },
  { state: "queued", label: "tickets.g.todo" },
  { state: "done", label: "tickets.g.ok" },
];
const short = (name: string) => name.split(" :")[0]?.split(" (")[0] ?? name;

async function load(): Promise<Ticket[]> {
  const res = await fetch("/api/tickets");
  return res.ok ? ((await res.json()) as Ticket[]) : [];
}

function Row(props: { tk: Ticket; onChange: () => void }) {
  const tk = () => props.tk;
  const p = () => state.projects.find((x) => x.id === tk().project);
  const goal = () => state.objectives.find((o) => o.id === tk().objective);
  const session = () => state.sessions.find((s) => s.id === tk().session);
  const who = () =>
    tk().mine ? (
      <span class="who me">
        <Icon name="user" />
        {t("tickets.me")}
      </span>
    ) : session() ? (
      <span class="who">
        <Icon name="bot" />
        {session()?.account}
      </span>
    ) : tk().state === "queued" ? (
      <span class="who">—</span>
    ) : (
      <span class="who">
        <Icon name="bot" />
        {t("tickets.agent")}
      </span>
    );
  return (
    <div class="tr">
      <span class={`st ${ST[tk().state]}`} />
      <span class="id">{ticketRef(tk().id)}</span>
      <span class="tx">
        <b>
          <Code text={tk().title} />
        </b>
        <small>
          <Show when={!project()}>
            <span class={`pdot p${p()?.color ?? 0}`} />
            {projectName(tk().project)}
          </Show>
          <For each={tk().labels}>{(l) => <span class="lb">{l}</span>}</For>
          <TicketRepos tk={tk()} choose onChange={props.onChange} />
          <Show when={tk().source}>
            <span>
              <Show when={/^(issue|PR) /.test(tk().source)} fallback={<Icon name="file" />}>
                <Logo name="github" />
              </Show>
              {tk().source}
            </span>
          </Show>
        </small>
      </span>
      <span class="ob">
        <Show when={goal()} fallback={<span class="muted">{t("tickets.no_goal")}</span>}>
          {short(goal()?.name ?? "")}
        </Show>
      </span>
      {who()}
      <span class="act">
        <Show when={tk().state === "queued" && !tk().mine}>
          <button
            class="btn sm"
            type="button"
            onClick={() => {
              void send({ cmd: "give_to_agent", ticket: tk().id });
              toast(t("tickets.given", { id: tk().id }), { undo: () => toast(t("tickets.undone")) });
            }}
          >
            {t("tickets.give")}
          </button>
        </Show>
        <Show when={session()}>
          <a class="btn sm ghost" href={href(`/session?s=${tk().session}`)}>
            {t("tickets.session")}
          </a>
        </Show>
        <Show when={tk().state === "waiting" && !session()}>
          <a class="btn sm primary" href={href("/")}>
            {t("tickets.decide")}
          </a>
        </Show>
      </span>
    </div>
  );
}

function Group(props: { label: Key; items: Ticket[]; onChange: () => void }) {
  const [shown, setShown] = createSignal(PAGE);
  return (
    <>
      <div class="grp-h">
        <b>{t(props.label)}</b>
        <span class="muted">{props.items.length}</span>
      </div>
      <div class="list">
        <For each={props.items.slice(0, shown())}>{(tk) => <Row tk={tk} onChange={props.onChange} />}</For>
        <Show when={props.items.length > shown()}>
          <button class="more-rows" type="button" onClick={() => setShown(shown() + PAGE)}>
            {t("tickets.more", { n: props.items.length - shown() })}
          </button>
        </Show>
      </div>
    </>
  );
}

export default function Tickets() {
  const [all, { refetch }] = createResource(load);
  const [q, setQ] = createSignal("");
  const [goal, setGoal] = createSignal("");
  const [who, setWho] = createSignal<"all" | "agent" | "me">("all");
  const scoped = () => state.projects.find((p) => p.id === project());
  const projects = () => state.projects.filter((p) => inScope(p.id));
  const visible = createMemo(() =>
    (all() ?? []).filter((tk) => {
      const needle = q().trim().toLowerCase();
      return (
        inScope(tk.project) &&
        (!needle || `${tk.id} ${tk.title} ${tk.labels.join(" ")}`.toLowerCase().includes(needle)) &&
        (!goal() || tk.objective === goal()) &&
        (who() === "all" || (who() === "me" ? tk.mine : !tk.mine))
      );
    }),
  );
  const count = (s: SessionState) =>
    (all() ?? []).filter((tk) => inScope(tk.project) && tk.state === s).length;
  const total = () => (all() ?? []).filter((tk) => inScope(tk.project)).length;

  return (
    <main class="page pg-tickets">
      <header class="page-head">
        <div>
          <h1>{t("nav.tickets")}</h1>
          <p>{t("tickets.sub", { n: total(), todo: count("queued"), done: count("done") })}</p>
        </div>
        <div class="actions">
          <button
            class="btn"
            type="button"
            onClick={() => {
              void send({ cmd: "sync_tickets", project: project() || null });
              toast(t("tickets.synced"));
            }}
          >
            {t("tickets.sync")}
          </button>
          <button
            class="btn primary"
            type="button"
            disabled={scoped()?.ticket_source === "none"}
            onClick={() => toast(scoped()?.github ? t("tickets.new_github") : t("tickets.new_file"))}
          >
            {t("tickets.new")}
          </button>
        </div>
      </header>

      <Show
        when={scoped()?.ticket_source !== "none"}
        fallback={<NoSource project={scoped() as NonNullable<ReturnType<typeof scoped>>} />}
      >
        <div class="src">
          <For each={projects().filter((p) => p.ticket_source !== "none")}>
            {(p) => (
              <span>
                <Show
                  when={p.github}
                  fallback={
                    <>
                      <Icon name="file" />
                      <b title={p.path}>{projectName(p.id)}</b> · {p.backlog_file ?? "docs/backlog.md"} ·{" "}
                      {t("tickets.read_now")}
                    </>
                  }
                >
                  <Logo name="github" />
                  <b>{p.repo}</b> · Issues · {t("tickets.synced_ago", { when: ago(p.synced_at ?? 0) })}
                </Show>
              </span>
            )}
          </For>
        </div>
        <div class="bar-f">
          <input
            class="input"
            type="search"
            placeholder={t("tickets.filter_ph")}
            aria-label={t("tickets.filter")}
            value={q()}
            onInput={(e) => setQ(e.currentTarget.value)}
          />
          <select
            class="select"
            aria-label={t("tickets.goal")}
            value={goal()}
            onChange={(e) => setGoal(e.currentTarget.value)}
          >
            <option value="">{t("tickets.all_goals")}</option>
            <For each={state.objectives.filter((o) => inScope(o.project))}>
              {(o) => <option value={o.id}>{short(o.name)}</option>}
            </For>
          </select>
          <span class="sp" />
          <div class="chips" role="group" aria-label={t("tickets.who")}>
            <button class="chip" type="button" aria-pressed={who() === "all"} onClick={() => setWho("all")}>
              {t("tickets.w.all")}
            </button>
            <button
              class="chip"
              type="button"
              aria-pressed={who() === "agent"}
              onClick={() => setWho("agent")}
            >
              {t("tickets.w.agents")}
            </button>
            <button class="chip" type="button" aria-pressed={who() === "me"} onClick={() => setWho("me")}>
              {t("tickets.w.me")}
            </button>
          </div>
        </div>
        <div>
          <For each={GROUPS}>
            {(g, gi) => {
              const items = () => visible().filter((tk) => tk.state === g.state);
              return (
                <Show when={items().length > 0}>
                  <Show
                    when={gi() >= 2}
                    fallback={<Group label={g.label} items={items()} onChange={refetch} />}
                  >
                    <Lazy height={Math.min(items().length, PAGE) * 56 + 60}>
                      <Group label={g.label} items={items()} onChange={refetch} />
                    </Lazy>
                  </Show>
                </Show>
              );
            }}
          </For>
          <Show when={visible().length === 0 && !all.loading}>
            <div class="card empty">
              <b>{t("tickets.none")}</b>
              {t("tickets.none_hint")}
            </div>
          </Show>
        </div>
        <p class="note">{t("tickets.note")}</p>
      </Show>
    </main>
  );
}
