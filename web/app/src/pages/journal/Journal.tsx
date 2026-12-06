import { createMemo, createResource, createSignal, For, Show } from "solid-js";
import { isEmpty, state } from "../../data";
import { clock, dayClock, duration, longDay, plainDate } from "../../format";
import type { Bilan } from "../../gen/Bilan";
import type { BilanPeriod } from "../../gen/BilanPeriod";
import type { History } from "../../gen/History";
import type { SessionState } from "../../gen/SessionState";
import type { Key } from "../../i18n";
import { locale, t } from "../../i18n";
import { Bold } from "../../rich";
import { href, navigate, project } from "../../router";
import { Icon } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { toast } from "../../ui";
import { EmptyBig } from "../shared/EmptyBig";
import "./journal.css";

const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const PERIODS: BilanPeriod[] = ["day", "week", "month"];
const STUCK_ST = { failed: "bad", drift: "pause", waiting: "att" } as const;

async function loadBilan(period: BilanPeriod): Promise<Bilan | null> {
  const res = await fetch(`/api/bilan?period=${period}`);
  return res.ok ? ((await res.json()) as Bilan) : null;
}

async function loadHistory(p: { q: string; state: string; repo: string }): Promise<History | null> {
  const res = await fetch(`/api/history?${new URLSearchParams(p)}`);
  return res.ok ? ((await res.json()) as History) : null;
}

const delta = (a: number, b: number) => (b ? Math.round(((a - b) / b) * 100) : 0);
const hours = (secs: number) => (secs >= 36000 ? `${Math.round(secs / 3600)} h` : duration(secs));
/** The gap of the cost to its estimate, signed, in percent. */
const gap = (cost: number, estimate: number) => {
  const d = delta(cost, estimate);
  return `${d > 0 ? "+" : ""}${d} %`;
};
const money = (cents: number) =>
  `${new Intl.NumberFormat(locale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(cents / 100)} $`;

function Mark(props: { text: string; needle: string }) {
  const parts = () => {
    const n = props.needle.trim();
    if (!n) return [props.text];
    const re = new RegExp(`(${n.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`, "gi");
    return props.text.split(re);
  };
  return <For each={parts()}>{(p, i) => (i() % 2 === 1 ? <mark>{p}</mark> : p)}</For>;
}

function BilanView() {
  const [period, setPeriod] = createSignal<BilanPeriod>("week");
  const [bilan] = createResource(period, loadBilan);
  const [md, setMd] = createSignal<string | null>(null);
  const label = (b: Bilan) =>
    b.period === "day"
      ? longDay(b.to)
      : b.period === "week"
        ? `${plainDate(b.from)} → ${plainDate(b.to)}`
        : new Intl.DateTimeFormat(locale(), { month: "long" }).format(b.to * 1000);
  const kpis = (b: Bilan) =>
    [
      { k: t("journal.k.shipped"), v: String(b.shipped), d: delta(b.shipped, b.shipped_prev), upGood: true },
      {
        k: t("journal.k.agent"),
        v: hours(b.agent_secs),
        d: delta(b.agent_secs, b.agent_secs_prev),
        upGood: true,
      },
      {
        k: t("journal.k.human"),
        v: hours(b.human_secs),
        d: -Math.abs(delta(b.human_secs, b.human_secs_prev)),
        upGood: false,
      },
      {
        k: t("journal.k.capacity"),
        v: `${b.capacity_pct} %`,
        d: delta(b.capacity_pct, b.capacity_pct_prev),
        upGood: null,
      },
    ].map((x) => ({ ...x, cls: x.upGood === null || !x.d ? "flat" : x.d > 0 === x.upGood ? "up" : "down" }));
  const markdown = (b: Bilan) =>
    `# ${t("journal.md.title", { range: label(b) })}\n\n- ${t("journal.k.shipped")} : ${b.shipped} (${b.shipped_prev})\n- ${t("journal.k.agent")} : ${hours(b.agent_secs)}\n- ${t("journal.k.human")} : ${hours(b.human_secs)}\n- ${t("journal.k.capacity")} : ${b.capacity_pct} %\n- ${t("journal.md.fixed", { n: b.fixed, total: b.fixed + b.failures })}\n\n## ${t("journal.shipped")}\n\n${b.delivered.map((d) => `- ${d.title} (${d.detail})`).join("\n")}\n\n## ${t("journal.stuck")}\n\n${b.stuck.map((s) => `- ${s.title}`).join("\n")}\n`;

  return (
    <section>
      <div class="b-top">
        <div class="seg sm" role="group" aria-label={t("journal.period")}>
          <For each={PERIODS}>
            {(p) => (
              <button type="button" aria-pressed={period() === p} onClick={() => setPeriod(p)}>
                {t(`journal.p.${p}` as Key)}
              </button>
            )}
          </For>
        </div>
        <span class="muted" style="font-size:var(--fs-sm)">
          {bilan() ? t("journal.compared", { range: label(bilan() as Bilan) }) : ""}
        </span>
        <span class="sp" />
        <button
          class="btn sm"
          type="button"
          disabled={!bilan()}
          onClick={() => {
            const b = bilan();
            if (!b) return;
            const text = markdown(b);
            void navigator.clipboard?.writeText(text).catch(() => {});
            setMd(text);
          }}
        >
          {t("journal.export")}
        </button>
      </div>
      <Show when={bilan()}>
        {(b) => (
          <>
            <p class="b-say">
              <b class="ok">{t("journal.say.shipped", { n: b().shipped })}</b>{" "}
              {t("journal.say.before", { n: b().shipped_prev })}, {t("journal.say.for")}{" "}
              <b>{hours(b().human_secs)}</b> {t("journal.say.of_you")}.{" "}
              <Bold text={t("journal.say.fixed", { n: b().fixed, total: b().fixed + b().failures })} />{" "}
              <Show when={b().drift}>{(d) => <Bold text={d()} class="warn" />}</Show>
            </p>
            <div class="b-kpis">
              <For each={kpis(b())}>
                {(k) => (
                  <div class="b-kpi">
                    <span class="k">{k.k}</span>
                    <b>{k.v}</b>
                    <span class={`d ${k.cls}`}>
                      {k.d > 0 ? "+" : ""}
                      {k.d} %
                    </span>
                  </div>
                )}
              </For>
            </div>
            <div class="b-sec">
              <div class="label">{t("journal.by_project")}</div>
              <div class="list">
                <For each={b().projects.filter((p) => inScope(p.project))}>
                  {(p) => (
                    <div class="b-pj">
                      <span class="nm">
                        <span class={`pdot p${state.projects.find((x) => x.id === p.project)?.color ?? 0}`} />
                        {p.project}
                      </span>
                      <span class="sq" title={t("journal.sq", { ok: p.ok, bad: p.bad, open: p.open })}>
                        <For each={Array.from({ length: p.ok })}>{() => <i />}</For>
                        <For each={Array.from({ length: p.bad })}>{() => <i class="bad" />}</For>
                        <For each={Array.from({ length: p.open })}>{() => <i class="open" />}</For>
                      </span>
                      <small class="muted">{p.note}</small>
                    </div>
                  )}
                </For>
              </div>
            </div>
            <div class="b-sec">
              <div class="label">{t("journal.shipped")}</div>
              <div class="list">
                <For each={b().delivered}>
                  {(d) => (
                    <a class="b-row" href={href("/pull-requests")} style="color:inherit;text-decoration:none">
                      <span class="st ok" />
                      <span>
                        <b class="strong" style="font-weight:500">
                          {d.title}
                        </b>
                        <small>{d.detail}</small>
                      </span>
                      <span class="num">
                        {new Intl.DateTimeFormat(locale(), { weekday: "short" }).format(d.at * 1000)}
                      </span>
                    </a>
                  )}
                </For>
              </div>
            </div>
            <div class="b-sec">
              <div class="label">{t("journal.stuck")}</div>
              <div class="list">
                <For each={b().stuck}>
                  {(s) => (
                    <div class="b-row">
                      <span class={`st ${STUCK_ST[s.kind]}`} />
                      <span>
                        <b class="strong" style="font-weight:500">
                          {s.title}
                        </b>
                        <small>{s.detail}</small>
                      </span>
                      <span />
                    </div>
                  )}
                </For>
              </div>
            </div>
          </>
        )}
      </Show>
      <Show when={md()}>
        {(text) => (
          <div class="scrim" onClick={(e) => e.target === e.currentTarget && setMd(null)}>
            <div class="palette" style="padding:14px" role="dialog" aria-label={t("journal.md.aria")}>
              <div style="display:flex;align-items:center;margin-bottom:10px">
                <b class="strong">{t("journal.md.head")}</b>
                <span class="muted" style="margin-left:8px;font-size:var(--fs-xs)">
                  {t("journal.md.copied")}
                </span>
                <span style="flex:1" />
                <button class="btn ghost icon sm" type="button" onClick={() => setMd(null)}>
                  <Icon name="x" />
                </button>
              </div>
              <pre class="code md-prev">{text()}</pre>
              <div style="display:flex;gap:8px;margin-top:10px">
                <button class="btn sm" type="button" onClick={() => setMd(null)}>
                  {t("queue.close")}
                </button>
                <span style="flex:1" />
                <button
                  class="btn primary sm"
                  type="button"
                  onClick={() => {
                    setMd(null);
                    toast(t("journal.md.sent"));
                  }}
                >
                  {t("journal.md.ntfy")}
                </button>
              </div>
            </div>
          </div>
        )}
      </Show>
    </section>
  );
}

function SessionsView() {
  const [q, setQ] = createSignal("");
  const [st, setSt] = createSignal("");
  const [repo, setRepo] = createSignal(project());
  const [history] = createResource(() => ({ q: q().trim(), state: st(), repo: repo() }), loadHistory);
  const label = (ts: number) => {
    const d = new Date(ts * 1000);
    const today = new Date();
    const diff = Math.round(
      (new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime() -
        new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()) /
        86400000,
    );
    return diff === 0 ? t("journal.today") : diff === 1 ? t("journal.yesterday") : longDay(ts);
  };
  const FILTERS: [string, Key][] = [
    ["", "journal.f.all"],
    ["done", "journal.f.done"],
    ["failed", "journal.f.failed"],
    ["paused", "journal.f.paused"],
  ];
  const h = () => history();
  return (
    <section>
      <div class="searchbar">
        <Icon name="search" />
        <input
          class="input"
          type="search"
          placeholder={t("journal.search_ph")}
          aria-label={t("journal.search")}
          value={q()}
          onInput={(e) => setQ(e.currentTarget.value)}
        />
        <kbd class="hide-sm">/</kbd>
      </div>
      <div class="filters">
        <div class="chips" role="group" aria-label={t("journal.state")}>
          <For each={FILTERS}>
            {([v, key]) => (
              <button class="chip" type="button" aria-pressed={st() === v} onClick={() => setSt(v)}>
                {t(key)}
              </button>
            )}
          </For>
        </div>
        <span class="sp" />
        <select
          class="select"
          aria-label={t("journal.repo")}
          value={repo()}
          onChange={(e) => setRepo(e.currentTarget.value)}
        >
          <option value="">{t("journal.all_repos")}</option>
          <For each={state.projects}>{(p) => <option value={p.id}>{p.id}</option>}</For>
        </select>
      </div>
      <Show when={(h()?.hits.length ?? 0) > 0}>
        <div>
          <div class="label">
            {t("journal.in_journal")} <span class="n">{h()?.hits.length}</span>
          </div>
          <div class="list">
            <For each={h()?.hits}>
              {(hit) => (
                <a class="hit" href={href("/sessions")}>
                  <span class="where">
                    <span class="tag">{hit.kind}</span>
                    <span class="strong">{hit.session}</span>
                    <span>{dayClock(hit.at)}</span>
                  </span>
                  <span class="snip">
                    <Mark text={hit.text} needle={q()} />
                  </span>
                </a>
              )}
            </For>
          </div>
          <div style="height:24px" />
        </div>
      </Show>
      <div>
        <For
          each={h()?.days}
          fallback={
            <Show when={!history.loading}>
              <div class="card empty">
                <b>{t("journal.none")}</b>
                {t("journal.none_hint")}
              </div>
            </Show>
          }
        >
          {(d, i) => (
            <>
              <div class="label" style={{ "margin-top": i() === 0 ? "0" : "20px" }}>
                {label(d.day)} <span class="n">{d.items.length}</span>
              </div>
              <div class="list">
                <For each={d.items}>
                  {(it) => (
                    <a
                      class="item"
                      href={href(it.state === "done" ? "/pull-requests" : `/session?s=${it.id}`)}
                    >
                      <span class={`st ${ST[it.state]}`} />
                      <span class="t">
                        <b>
                          <Mark text={it.title} needle={q()} />
                        </b>
                        <small>
                          <Mark text={it.result} needle={q()} />
                        </small>
                      </span>
                      <span class="meta">
                        <span class="tag mono hide-sm">{it.project}</span>
                        <span class="num hide-sm">
                          {money(it.cost_cents)}
                          <Show when={it.estimate_cents}>
                            {(est) => (
                              <small title={t("journal.estimate")}>
                                {" "}
                                / ~{money(est())} ({gap(it.cost_cents, est())})
                              </small>
                            )}
                          </Show>
                        </span>
                        <span class="num">{clock(it.at)}</span>
                        <Show when={it.state === "paused"}>
                          <button
                            class="btn sm"
                            type="button"
                            onClick={(e) => {
                              e.preventDefault();
                              toast(t("journal.resumed"), { ms: 1500 });
                              setTimeout(() => navigate(`/session?s=${it.id}`), 900);
                            }}
                          >
                            {t("journal.resume")}
                          </button>
                        </Show>
                      </span>
                    </a>
                  )}
                </For>
              </div>
            </>
          )}
        </For>
      </div>
    </section>
  );
}

export default function Journal() {
  const [tab, setTab] = createSignal<"bilan" | "sessions">("bilan");
  const sessionsSeen = createMemo(() => tab() === "sessions");
  return (
    <main class="page read pg-journal">
      <header class="page-head">
        <div>
          <h1>{t("nav.journal")}</h1>
          <p>{isEmpty() ? t("onb.nothing") : t("journal.sub")}</p>
        </div>
      </header>
      <Show
        when={!isEmpty()}
        fallback={
          <>
            <EmptyBig
              title={t("empty.journal")}
              text={t("empty.journal_d")}
              actions={[{ label: t("empty.journal_act"), run: () => navigate("/nouvelle") }]}
            />
          </>
        }
      >
        <div class="seg jtabs" role="tablist">
          <button type="button" aria-pressed={tab() === "bilan"} onClick={() => setTab("bilan")}>
            {t("journal.tab.bilan")}
          </button>
          <button type="button" aria-pressed={tab() === "sessions"} onClick={() => setTab("sessions")}>
            {t("journal.tab.sessions")}
          </button>
        </div>
        <Show when={tab() === "bilan"}>
          <BilanView />
        </Show>
        <Show when={sessionsSeen()}>
          <SessionsView />
        </Show>
      </Show>
    </main>
  );
}
