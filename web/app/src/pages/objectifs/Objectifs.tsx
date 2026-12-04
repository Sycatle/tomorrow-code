import { createMemo, createSignal, For, Show } from "solid-js";
import { isEmpty, send, state } from "../../data";
import { DAY, nowSecs, plainDate, projectName, shortDate, startOfDay } from "../../format";
import type { Autopilot } from "../../gen/Autopilot";
import type { Health } from "../../gen/Health";
import type { Objective } from "../../gen/Objective";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { href, project, setProject } from "../../router";
import { Icon } from "../../shell/Icon";
import { tip } from "../../tip";
import { setNewProjectOpen, toast } from "../../ui";
import { EmptyBig } from "../shared/EmptyBig";
import { NoSource } from "../shared/NoSource";
import "./objectifs.css";

const RANK: Record<Health, number> = { blocked: 0, at_risk: 1, on_track: 2 };
const CLASS: Record<Health, string> = { on_track: "ok", at_risk: "risk", blocked: "blocked" };
const DAYS = 42;
const TODAY_INDEX = 12;

const short = (o: Objective) => o.name.split(" :")[0]?.split(" (")[0] ?? o.name;
// A "night" objective keeps its slot: turning the pilot off remembers the mode it comes back to.
const previous = new Map<string, Autopilot>();

export function togglePilot(o: Objective): void {
  const was = o.autopilot;
  const on = was === "manual";
  const mode: Autopilot = on ? (previous.get(o.id) ?? "auto") : "manual";
  if (!on) previous.set(o.id, was);
  void send({ cmd: "set_autopilot", objective: o.id, mode });
  toast(on ? t("goals.pilot_on", { name: short(o) }) : t("goals.pilot_off", { name: short(o) }), {
    undo: () => void send({ cmd: "set_autopilot", objective: o.id, mode: was }),
  });
}

function Why(props: { o: Objective }) {
  const o = () => props.o;
  return (
    <>
      <Show when={o().health === "blocked"}>
        <Icon name="alert" />
        {o().reason}
      </Show>
      <Show when={o().health === "at_risk"}>
        <Icon name="zap" />
        {o().lever}
      </Show>
      <Show when={o().health === "on_track"}>
        <Show
          when={o().agents > 0}
          fallback={
            <span class="muted">
              {o().autopilot === "manual" ? t("goals.waiting_launch") : t("goals.next_slot")}
            </span>
          }
        >
          <span class="sig-run">
            {o().agents === 1 ? t("goals.agents_one", { n: 1 }) : t("goals.agents", { n: o().agents })}
          </span>
        </Show>
      </Show>
    </>
  );
}

function Card(props: { o: Objective }) {
  const o = () => props.o;
  const pct = () => (o().done / Math.max(o().total, 1)) * 100;
  const dot = () => state.projects.find((p) => p.id === o().project);
  const dates = () =>
    o().forecast
      ? t("goals.forecast_due", { eta: plainDate(o().forecast ?? 0), due: plainDate(o().due) })
      : o().due
        ? t("goals.due", { due: plainDate(o().due) })
        : t("work.no_due");
  return (
    <a class={`oc ${CLASS[o().health]}`} href={href(`/objectif?o=${o().id}`)}>
      <span class="top">
        <span class={`pdot p${dot()?.color ?? 0}`} />
        <span class="pn">{o().project}</span>
        <button
          class={`au ${o().autopilot !== "manual" ? "on" : ""}`}
          type="button"
          title={t("work.pilot")}
          onClick={(e) => {
            e.preventDefault();
            togglePilot(o());
          }}
        >
          {t(`autopilot.${o().autopilot}` as Key)}
          <span class="sw" />
        </button>
      </span>
      <b>{o().name}</b>
      <span class="pb">
        <Show when={o().health === "at_risk"}>
          <i class="fc" style={{ width: `${Math.min(100, pct() + 22)}%` }} />
        </Show>
        <i style={{ width: `${pct()}%` }} />
      </span>
      <span class="row">
        <span class="h">{t(`health.${o().health}` as Key)}</span>
        <span class="num">{t("goals.tickets", { done: o().done, total: o().total })}</span>
      </span>
      <span class="row">
        <span>{dates()}</span>
      </span>
      <span class="why">
        <Why o={o()} />
      </span>
    </a>
  );
}

/** Calendar: one lane per objective (done, forecast hatched, target) and the daily capacity of the accounts. */
function Calendar(props: { list: Objective[] }) {
  const origin = () => startOfDay(nowSecs()) - TODAY_INDEX * DAY;
  const x = (ts: number) => Math.min(100, Math.max(0, ((ts - origin()) / DAY / DAYS) * 100));
  const today = () => x(nowSecs());
  const tick = (d: number) => origin() + d * DAY;
  const pct = (ts: number) => `${x(ts)}%`;
  const bars = () => state.capacity;
  const cap = () => (bars().length ? 1000 / bars().length : 1);
  return (
    <div class="cal">
      <div class="g-ax">
        <span />
        <span class="tk">
          <For each={[0, 7, 21, 28, 35]}>
            {(d) => <span style={{ left: `${(d / DAYS) * 100}%` }}>{shortDate(tick(d))}</span>}
          </For>
          <span class="today" style={{ left: `${today()}%` }}>
            {t("goals.today")}
          </span>
        </span>
      </div>
      <For each={props.list}>
        {(o) => {
          const doneFrom = () => Math.max(origin(), o.started_at);
          return (
            <a class={`g-row ${CLASS[o.health]}`} href={href(`/objectif?o=${o.id}`)}>
              <span class="n">
                <span class={`pdot p${state.projects.find((p) => p.id === o.project)?.color ?? 0}`} />
                <span>{o.name}</span>
              </span>
              <span class="tr">
                <i class="tod" style={{ left: `${today()}%` }} />
                <i
                  class="done"
                  style={{ left: pct(doneFrom()), width: `${today() - x(doneFrom())}%` }}
                  data-tip={tip(short(o), [[t("goals.done"), `${o.done}/${o.total}`]])}
                />
                <Show when={o.forecast}>
                  <i
                    class="fc"
                    style={{ left: `${today()}%`, width: `${x(o.forecast ?? 0) - today()}%` }}
                    data-tip={tip(short(o), [[t("goals.forecast"), shortDate(o.forecast ?? 0)]])}
                  />
                </Show>
                <Show when={o.due}>
                  <i
                    class={`dl ${o.forecast && o.forecast > o.due ? "late" : ""}`}
                    style={{ left: pct(o.due) }}
                    data-tip={tip(short(o), [[t("goals.target"), shortDate(o.due)]])}
                  />
                </Show>
              </span>
            </a>
          );
        }}
      </For>
      <div class="cap">
        <div class="label">{t("goals.capacity_day")}</div>
        <svg viewBox="0 0 1000 64" preserveAspectRatio="none" role="img" aria-label={t("goals.capacity_day")}>
          <For each={bars()}>
            {(c, i) => {
              const h = (c.pct / 100) * 64;
              return (
                <rect
                  x={i() * cap() + 2}
                  y={64 - h}
                  width={cap() - 5}
                  height={h}
                  rx="2"
                  fill={c.planned ? "var(--border-strong)" : "var(--run)"}
                  opacity={c.planned ? 1 : 0.75}
                  data-tip={tip(shortDate(c.day), [
                    [
                      c.planned ? t("goals.planned") : t("goals.consumed"),
                      t("goals.of_capacity", { n: c.pct }),
                    ],
                  ])}
                />
              );
            }}
          </For>
          <line x1="0" x2="1000" y1="8" y2="8" stroke="var(--warn)" stroke-dasharray="6 5" stroke-width="1" />
        </svg>
      </div>
      <div class="cal-leg">
        <span>
          <i style="background:var(--ok);opacity:.8" />
          {t("goals.leg.done")}
        </span>
        <span>
          <i style="background:var(--hatch);border:1px solid var(--border-strong)" />
          {t("goals.leg.forecast")}
        </span>
        <span>
          <i style="background:var(--strong);width:2px;height:12px" />
          {t("goals.leg.target")}
        </span>
        <span>
          <i style="background:var(--bad);width:2px;height:12px" />
          {t("goals.leg.late")}
        </span>
        <span>
          <i style="background:var(--run);opacity:.75" />
          {t("goals.leg.consumed")}
        </span>
        <span>
          <i style="border-top:1px dashed var(--warn);height:0" />
          {t("goals.leg.cap")}
        </span>
      </div>
    </div>
  );
}

export default function Objectifs() {
  const [view, setView] = createSignal<"cards" | "cal">("cards");
  const [filter, setFilter] = createSignal<"active" | "all">("active");
  const list = createMemo(() =>
    state.objectives
      .filter(
        (o) =>
          (!project() || o.project === project()) &&
          (filter() === "all" || o.autopilot !== "manual" || o.health !== "on_track"),
      )
      .sort((a, b) => RANK[a.health] - RANK[b.health]),
  );
  const scoped = () => state.projects.find((p) => p.id === project());
  const withoutSource = createMemo(() => state.projects.filter((p) => p.ticket_source === "none"));
  const n = (h: Health) => list().filter((o) => o.health === h).length;
  const rhythm = () =>
    Math.round(
      state.objectives
        .filter((o) => !project() || o.project === project())
        .reduce((sum, o) => sum + o.pace.slice(-7).reduce((a, b) => a + b, 0), 0),
    );

  return (
    <main class="page pg-objectifs">
      <header class="page-head">
        <div>
          <h1>{t("nav.goals")}</h1>
          <p>{isEmpty() ? t("onb.nothing") : t("goals.sub", { n: list().length, pace: rhythm() })}</p>
        </div>
        <Show when={!isEmpty()}>
          <div class="actions">
            <div class="seg" role="group" aria-label={t("goals.view")}>
              <button type="button" aria-pressed={view() === "cards"} onClick={() => setView("cards")}>
                {t("goals.cards")}
              </button>
              <button type="button" aria-pressed={view() === "cal"} onClick={() => setView("cal")}>
                {t("goals.calendar")}
              </button>
            </div>
            <button class="btn" type="button" onClick={() => toast(t("goals.new_soon"), { ms: 2000 })}>
              {t("goals.new")}
            </button>
          </div>
        </Show>
      </header>
      <Show
        when={!isEmpty()}
        fallback={
          <>
            <EmptyBig
              title={t("empty.goals")}
              text={t("empty.goals_d")}
              actions={[{ label: t("empty.goals_act"), run: () => setNewProjectOpen(true) }]}
            />
          </>
        }
      >
        <div class="bar-f">
          <div class="chips" role="group" aria-label={t("goals.project")}>
            <button class="chip" type="button" aria-pressed={!project()} onClick={() => setProject("")}>
              {t("ctx.all")}
            </button>
            <For each={state.projects}>
              {(p) => (
                <button
                  class="chip"
                  type="button"
                  aria-pressed={project() === p.id}
                  onClick={() => setProject(p.id)}
                >
                  <span class={`pdot p${p.color}`} />
                  {projectName(p.id)}
                </button>
              )}
            </For>
          </div>
          <span class="sp" />
          <div class="chips" role="group" aria-label={t("goals.filter")}>
            <button
              class="chip"
              type="button"
              aria-pressed={filter() === "active"}
              onClick={() => setFilter("active")}
            >
              {t("goals.active")}
            </button>
            <button
              class="chip"
              type="button"
              aria-pressed={filter() === "all"}
              onClick={() => setFilter("all")}
            >
              {t("goals.all")}
            </button>
          </div>
        </div>

        <Show
          when={scoped()?.ticket_source !== "none"}
          fallback={<NoSource project={scoped() as NonNullable<ReturnType<typeof scoped>>} />}
        >
          <p class="lede">
            <Show when={n("at_risk") + n("blocked") > 0} fallback={<b class="sig-ok">{t("goals.all_ok")}</b>}>
              <b class="sig-ok">{t("goals.n_ok", { n: n("on_track") })}</b>
              <Show when={n("at_risk") > 0}>
                , <b class="sig-warn">{t("goals.n_risk", { n: n("at_risk") })}</b>
              </Show>
              <Show when={n("blocked") > 0}>
                , <b class="sig-bad">{t("goals.n_blocked", { n: n("blocked") })}</b>
              </Show>
              . {t("goals.worst_first")}
            </Show>
          </p>

          <Show when={view() === "cards"} fallback={<Calendar list={list()} />}>
            <div class="cards">
              <For each={list()}>{(o) => <Card o={o} />}</For>
            </div>
          </Show>
          <Show when={!project() && withoutSource().length > 0}>
            <p class="muted" style="margin-top:16px">
              <button class="lnk" type="button" onClick={() => setProject(withoutSource()[0]?.id ?? "")}>
                {withoutSource().length === 1
                  ? t("nosource.one_project")
                  : t("nosource.n_projects", { n: withoutSource().length })}
              </button>
            </p>
          </Show>
        </Show>
      </Show>
    </main>
  );
}
