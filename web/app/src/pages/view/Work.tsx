import { createMemo, For, Show } from "solid-js";
import { send, state } from "../../data";
import { duration, nowSecs, plainDate, progressGauge, progressWaits } from "../../format";
import type { Autopilot } from "../../gen/Autopilot";
import type { Health } from "../../gen/Health";
import type { Objective } from "../../gen/Objective";
import type { SegmentKind } from "../../gen/SegmentKind";
import type { SessionState } from "../../gen/SessionState";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { href } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { toast } from "../../ui";

const ACTIVE = new Set<SessionState>(["working", "queued", "paused"]);
const SHOWN_SESSIONS = 3;
const EXPANDED_GOALS = 2;
const SHOWN_GOALS = 4;
const ORDER: Record<SessionState, number> = {
  working: 0,
  queued: 1,
  paused: 2,
  failed: 3,
  done: 4,
  waiting: 5,
};
const RANK: Record<Health, number> = { blocked: 0, at_risk: 1, on_track: 2 };
const LANE = 2 * 3600;
const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const SG: Record<SegmentKind, string> = { run: "work", wait: "queue", pause: "pause", attention: "att" };
const HEALTH_CLASS: Record<Health, string> = { on_track: "ok", at_risk: "risk", blocked: "blocked" };

const short = (o: Objective) => o.name.split(" :")[0]?.split(" (")[0] ?? o.name;
// A "night" objective keeps its slot: turning the pilot off remembers the mode it comes back to.
const previous = new Map<string, Autopilot>();

function toggle(o: Objective): void {
  const was = o.autopilot;
  const on = was === "manual";
  const mode: Autopilot = on ? (previous.get(o.id) ?? "auto") : "manual";
  if (!on) previous.set(o.id, was);
  void send({ cmd: "set_autopilot", objective: o.id, mode });
  toast(on ? t("work.pilot_on", { name: short(o) }) : t("work.pilot_off", { name: short(o) }), {
    undo: () => void send({ cmd: "set_autopilot", objective: o.id, mode: was }),
  });
}

function Goal(props: { o: Objective; expanded: boolean }) {
  const o = () => props.o;
  const pct = () => (o().done / Math.max(o().total, 1)) * 100;
  const dot = () => state.projects.find((p) => p.id === o().project);
  // The sessions of an objective that are not waiting for the human, the busiest first.
  const all = createMemo(() =>
    state.sessions
      .filter((s) => s.objective === o().id && ACTIVE.has(s.state))
      .sort((a, b) => ORDER[a.state] - ORDER[b.state]),
  );
  const sessions = createMemo(() => (props.expanded ? all().slice(0, SHOWN_SESSIONS) : []));
  const hidden = () => all().length - sessions().length;
  const count = (st: SessionState) => all().filter((x) => x.state === st).length;
  const when = () =>
    o().health === "blocked"
      ? (o().reason ?? "")
      : o().forecast
        ? t("work.fin", { eta: plainDate(o().forecast ?? 0), due: plainDate(o().due) })
        : t("work.no_due");
  const x = (ts: number) => Math.max(0, ((ts - (nowSecs() - LANE)) / LANE) * 100);
  return (
    <div class={`ob ${HEALTH_CLASS[o().health]}`}>
      <a class="ob-h" href={href(`/objectif?o=${o().id}`)}>
        <span class="nm">
          <b>{o().name}</b>
          <small>
            <Show when={dot()}>{(p) => <span class={`pdot p${p().color}`} />}</Show>
            <span>{o().project}</span>·
            <Show
              when={o().source === "milestone"}
              fallback={
                <>
                  <Icon name="file" />
                  <span>docs/backlog.md</span>
                </>
              }
            >
              <Logo name="github" />
              <span>milestone</span>
            </Show>
          </small>
        </span>
        <span class="pg">
          <span class="row">
            <span class="h">{t(`health.${o().health}` as Key)}</span>
            <span class="num">
              {o().done}/{o().total}
            </span>
          </span>
          <span class="pb">
            <Show when={o().health === "at_risk"}>
              <i class="fc" style={{ width: `${Math.min(100, pct() + 22)}%` }} />
            </Show>
            <i style={{ width: `${pct()}%` }} />
          </span>
          <span class="row muted">
            <span>{when()}</span>
          </span>
        </span>
        <button
          class="au"
          type="button"
          aria-pressed={o().autopilot !== "manual"}
          title={t("work.pilot")}
          onClick={(e) => {
            e.preventDefault();
            toggle(o());
          }}
        >
          <span class="sw" />
          {t(`autopilot.${o().autopilot}` as Key)}
        </button>
      </a>
      <For each={sessions()}>
        {(s) => (
          <a class="ob-s" href={href(`/session?s=${s.id}`)}>
            <span class={`st ${ST[s.state]}`} />
            <span class="tx">
              {s.title}
              <small>
                <Show when={s.host}>{(h) => `${h()} · `}</Show>
                {s.status}
                <Show when={s.progress}>
                  {(p) => (
                    <>
                      {s.status ? " · " : ""}
                      {[progressGauge(p()), progressWaits(p())].filter(Boolean).join(" · ")}
                    </>
                  )}
                </Show>
              </small>
            </span>
            <span class="lane">
              <For each={s.segments}>
                {(g) => (
                  <i
                    class={`sg ${SG[g.kind]}`}
                    style={{
                      left: `${x(g.from)}%`,
                      width: `${Math.max(1, x(g.to ?? nowSecs()) - x(g.from))}%`,
                    }}
                  />
                )}
              </For>
            </span>
            <span class="num">{duration(nowSecs() - s.started_at)}</span>
          </a>
        )}
      </For>
      <Show when={hidden() > 0}>
        <a class="ob-more" href={href(`/sessions?o=${o().id}`)}>
          {t("work.sessions_more", {
            n: hidden(),
            run: count("working"),
            wait: count("queued"),
            pause: count("paused"),
          })}
        </a>
      </Show>
    </div>
  );
}

export function Work() {
  const goals = createMemo(() =>
    state.objectives
      .filter(
        (o) =>
          inScope(o.project) && o.done < o.total && (o.autopilot !== "manual" || o.health !== "on_track"),
      )
      .sort((a, b) => RANK[a.health] - RANK[b.health]),
  );
  return (
    <section class="sec" aria-labelledby="h-w">
      <div class="sec-h">
        <h2 id="h-w">{t("work.title")}</h2>
        <span class="n">{goals().length}</span>
        <a class="r" href={href("/objectifs")}>
          {t("work.calendar")}
        </a>
      </div>
      <div class="box">
        <For each={goals().slice(0, SHOWN_GOALS)}>
          {(o, i) => <Goal o={o} expanded={i() < EXPANDED_GOALS} />}
        </For>
        <Show when={goals().length > SHOWN_GOALS}>
          <a class="ob-more" href={href("/objectifs")}>
            {t("work.goals_more", { n: goals().length - SHOWN_GOALS })}
          </a>
        </Show>
      </div>
    </section>
  );
}
