import { createMemo, createResource, For, Show } from "solid-js";
import { send, state } from "../../data";
import { clock, plainDate, ticketRef } from "../../format";
import type { Autopilot } from "../../gen/Autopilot";
import type { ObjectiveDetail } from "../../gen/ObjectiveDetail";
import type { SessionState } from "../../gen/SessionState";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { Lazy } from "../../lazy";
import { href, param } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { tip } from "../../tip";
import { toast } from "../../ui";
import { TicketRepos } from "../shared/TicketRepos";
import "./objectif.css";

const CLASS = { on_track: "ok", at_risk: "risk", blocked: "blocked" } as const;
const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const GROUPS: { state: SessionState; label: Key }[] = [
  { state: "waiting", label: "goal.g.att" },
  { state: "working", label: "goal.g.run" },
  { state: "paused", label: "goal.g.pause" },
  { state: "queued", label: "goal.g.wait" },
  { state: "done", label: "goal.g.ok" },
];
const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);

async function load(id: string): Promise<ObjectiveDetail | null> {
  const res = await fetch(`/api/objective?id=${encodeURIComponent(id)}`);
  return res.ok ? ((await res.json()) as ObjectiveDetail) : null;
}

export default function Objectif() {
  const [detail] = createResource(() => param("o") ?? "", load);
  // The list in the snapshot stays live (pilot, health); the detail only adds levers, tickets and feed.
  const live = createMemo(
    () => state.objectives.find((o) => o.id === (param("o") ?? "")) ?? detail()?.objective,
  );
  const o = live;
  const project = () => state.projects.find((p) => p.id === o()?.project);

  const pace = () => o()?.pace ?? [];
  const avg = () => (pace().length ? sum(pace()) / pace().length : 0);
  const before = () => sum(pace().slice(0, 7)) / 7;
  const now = () => sum(pace().slice(7)) / 7;
  const fmt = (n: number) => n.toFixed(1).replace(".", ",");
  const pct = () => ((o()?.done ?? 0) / Math.max(o()?.total ?? 1, 1)) * 100;
  const mx = () => Math.max(2, ...pace());
  const bw = () => 700 / Math.max(pace().length, 1);

  const autoLabel = (a: Autopilot) => t(`goal.auto.${a}` as Key);
  const toggle = () => {
    const x = o();
    if (!x) return;
    const was = x.autopilot;
    const mode: Autopilot = was === "manual" ? "auto" : "manual";
    void send({ cmd: "set_autopilot", objective: x.id, mode });
    toast(mode === "auto" ? t("goal.pilot_on") : t("goal.pilot_off"), {
      undo: () => void send({ cmd: "set_autopilot", objective: x.id, mode: was }),
    });
  };

  const ticketsBy = (s: SessionState) => (detail()?.tickets ?? []).filter((x) => x.state === s);
  const remaining = () => (o()?.total ?? 0) - (o()?.done ?? 0);
  const inherited = (key: string) => !(o()?.envelope.modified ?? []).includes(key);
  const rule = (key: string, label: Key, value: string) => (
    <div class="row">
      <span>{t(label)}</span>
      <span>{value}</span>
      <span class={`inh ${inherited(key) ? "" : "mod"}`}>
        {inherited(key) ? t("goal.inherited", { from: o()?.project ?? "" }) : t("goal.modified")}
      </span>
    </div>
  );

  return (
    <div class="pg-objectif" style="display:contents">
      <Show
        when={o()}
        fallback={
          <main class="page read">
            <div class="box">
              <div class="calm">
                <span>{detail.loading ? t("state.loading") : t("goal.missing")}</span>
              </div>
            </div>
          </main>
        }
      >
        {(obj) => (
          <main class={`page read ${CLASS[obj().health]}`}>
            <a class="crumb" href={href("/objectifs")}>
              <Icon name="left" />
              {t("nav.goals")}
            </a>
            <div class="o-top">
              <span class={`pdot p${project()?.color ?? 0}`} />
              {obj().project}
              <Show when={project()?.github}>
                {" "}
                · <Logo name="github" />
                <span>GitHub</span>
              </Show>
            </div>
            <div class="o-h">
              <h1>{obj().name}</h1>
              <span class={`badge ${CLASS[obj().health]}`}>{t(`health.${obj().health}` as Key)}</span>
              <button class="auto" type="button" aria-pressed={obj().autopilot !== "manual"} onClick={toggle}>
                <span class="sw" />
                <span>{autoLabel(obj().autopilot)}</span>
              </button>
            </div>
            <p class="say">
              <b>{t("goal.say.tickets", { done: obj().done, total: obj().total })}</b>{" "}
              <Show when={obj().health === "at_risk"}>
                {t("goal.say.risk_pre")} <b class="sig-warn">{plainDate(obj().forecast ?? 0)}</b>{" "}
                {t("goal.say.risk_mid")} <b>{plainDate(obj().due)}</b> :{" "}
                {t("goal.say.pace", { before: fmt(before()), now: fmt(now()) })}
              </Show>
              <Show when={obj().health === "blocked"}>
                <b class="sig-bad">{t("health.blocked")}</b> : {obj().reason}. {t("goal.say.blocked")}{" "}
                <a class="btn sm" href={href("/")}>
                  {t("goal.answer")}
                </a>
              </Show>
              <Show when={obj().health === "on_track"}>
                <Show when={obj().forecast} fallback={t("goal.say.no_due")}>
                  {t("goal.say.ok_pre")} <b class="sig-ok">{plainDate(obj().forecast ?? 0)}</b>
                  <Show when={obj().due}>{t("goal.say.ok_due", { due: plainDate(obj().due) })}</Show>.
                </Show>{" "}
                <Show when={obj().agents > 0}>
                  <span class="sig-run">
                    {obj().agents === 1
                      ? t("goals.agents_one", { n: 1 })
                      : t("goals.agents", { n: obj().agents })}
                    .
                  </span>
                </Show>
              </Show>
            </p>
            <div class="pb">
              <Show when={obj().health === "at_risk"}>
                <i class="fc" style={{ width: `${Math.min(100, pct() + 22)}%` }} />
              </Show>
              <i style={{ width: `${pct()}%` }} />
            </div>

            <Show when={(detail()?.levers.length ?? 0) > 0}>
              <section class="sec">
                <div class="sec-h">
                  <h2>{t("goal.levers")}</h2>
                  <span class="r">{t("goal.levers_hint")}</span>
                </div>
                <div class="levers">
                  <For each={detail()?.levers}>
                    {(l, k) => (
                      <div class="lever">
                        <b>{l.label}</b>
                        <small>{l.note}</small>
                        <span class="res">
                          <span class={`num ${k() ? "mid" : ""}`}>{l.result}</span>
                          <button
                            class={`btn sm ${k() ? "" : "primary"}`}
                            type="button"
                            onClick={() => {
                              void send({ cmd: "apply_lever", objective: obj().id, lever: k() });
                              toast(t("goal.lever_applied", { result: l.result }), {
                                undo: () => toast(t("goal.lever_undone")),
                              });
                            }}
                          >
                            {t("goal.apply")}
                          </button>
                        </span>
                      </div>
                    )}
                  </For>
                </div>
              </section>
            </Show>

            <section class="sec">
              <div class="sec-h">
                <h2>{t("goal.pace")}</h2>
                <span class="r">{t("goal.pace_avg", { n: fmt(avg()) })}</span>
              </div>
              <div class="pace">
                <svg
                  viewBox="0 0 700 70"
                  preserveAspectRatio="none"
                  role="img"
                  aria-label={t("goal.pace_aria")}
                >
                  <For each={pace()}>
                    {(v, k) => {
                      const h = (v / mx()) * 60;
                      return (
                        <g
                          data-tip={tip(t("goal.days_ago", { n: pace().length - 1 - k() }), [
                            [t("goal.closed"), String(v)],
                          ])}
                        >
                          <rect x={k() * bw()} y="0" width={bw()} height="70" fill="transparent" />
                          <rect
                            x={k() * bw() + 4}
                            y={68 - h}
                            width={bw() - 8}
                            height={Math.max(2, h)}
                            rx="3"
                            fill={
                              v
                                ? k() >= 7 && obj().health === "at_risk"
                                  ? "var(--warn)"
                                  : "var(--ok)"
                                : "var(--border)"
                            }
                          />
                        </g>
                      );
                    }}
                  </For>
                  <line
                    x1="0"
                    x2="700"
                    y1={68 - (avg() / mx()) * 60}
                    y2={68 - (avg() / mx()) * 60}
                    stroke="var(--muted)"
                    stroke-dasharray="4 4"
                    stroke-width="1"
                  />
                </svg>
                <div class="ax">
                  <span>{t("goal.ago14")}</span>
                  <span>{t("goal.ago7")}</span>
                  <span>{t("goals.today")}</span>
                </div>
              </div>
            </section>

            <Lazy height={420}>
              <section class="sec">
                <div class="sec-h">
                  <h2>{t("goal.tickets")}</h2>
                  <span class="r">{t("goal.remaining", { n: remaining() })}</span>
                </div>
                <div class="list">
                  <For each={GROUPS}>
                    {(g) => (
                      <Show when={ticketsBy(g.state).length > 0}>
                        <div class="tg">
                          {t(g.label)}
                          <span class="n">{ticketsBy(g.state).length}</span>
                        </div>
                        <For each={ticketsBy(g.state)}>
                          {(tk) => {
                            const s = () => state.sessions.find((x) => x.id === tk.session);
                            const sub = () =>
                              s()
                                ? s()?.status
                                : g.state === "queued"
                                  ? obj().autopilot !== "manual"
                                    ? t("goal.autopilot_next")
                                    : t("goal.to_launch")
                                  : "";
                            return (
                              <a
                                class="tk"
                                href={
                                  g.state === "waiting"
                                    ? href("/")
                                    : tk.session
                                      ? href(`/session?s=${tk.session}`)
                                      : "#"
                                }
                              >
                                <span class={`st ${ST[g.state]}`} />
                                <span class="id">{ticketRef(tk.id)}</span>
                                <span class="tx">
                                  <b>{tk.title}</b>
                                  <Show when={sub()}>
                                    <small>{sub()}</small>
                                  </Show>
                                  <TicketRepos tk={tk} />
                                </span>
                                <span class="tag mono">
                                  <Logo name="github" />
                                  {tk.source}
                                </span>
                              </a>
                            );
                          }}
                        </For>
                      </Show>
                    )}
                  </For>
                  <Show when={(detail()?.more_done ?? 0) > 0}>
                    <button class="more-done" type="button">
                      {t("goal.more_done", { n: detail()?.more_done ?? 0 })}
                    </button>
                  </Show>
                </div>
              </section>
            </Lazy>

            <Lazy height={340}>
              <section class="sec">
                <div class="sec-h">
                  <h2>{t("goal.rules")}</h2>
                  <span class="r">{t("goal.rules_hint")}</span>
                  <a class="btn sm" href={href(`/reglages?s=o:${obj().id}`)} style="margin-left:12px">
                    {t("goal.tune")}
                  </a>
                </div>
                <div class="env">
                  {rule("max_agents", "goal.r.agents", t("goal.r.at_most", { n: obj().envelope.max_agents }))}
                  {rule("accounts", "goal.r.accounts", obj().envelope.accounts)}
                  {rule(
                    "slot",
                    "goal.r.pilot",
                    obj().autopilot === "night"
                      ? t("goal.r.night")
                      : obj().autopilot === "manual"
                        ? t("goal.r.off")
                        : t("goal.r.anytime"),
                  )}
                  {rule("autonomy", "goal.r.autonomy", t(`cmp.level.${obj().envelope.autonomy}` as Key))}
                  {rule("mine", "goal.r.mine", obj().envelope.always_mine.join(", "))}
                  <Show when={obj().envelope.learned}>
                    <div class="row learned">
                      <span>
                        <Icon name="check" />
                        {t("goal.learned")}
                      </span>
                      <span>{obj().envelope.learned}</span>
                      <a class="inh" href={href("/reglages")}>
                        {t("goal.revert")}
                      </a>
                    </div>
                  </Show>
                </div>
              </section>
            </Lazy>

            <Lazy height={160}>
              <section class="sec">
                <div class="sec-h">
                  <h2>{t("goal.feed")}</h2>
                </div>
                <div class="feed">
                  <For
                    each={detail()?.feed}
                    fallback={
                      <div class="fd">
                        <span class="num">—</span>
                        <span class="hdot att" />
                        <span>{t("goal.no_event")}</span>
                      </div>
                    }
                  >
                    {(f) => (
                      <div class="fd">
                        <span class="num">{clock(f.at)}</span>
                        <span class={`hdot ${f.kind === "waiting" ? "att" : f.kind}`} />
                        <span>{f.text}</span>
                      </div>
                    )}
                  </For>
                </div>
              </section>
            </Lazy>
          </main>
        )}
      </Show>
    </div>
  );
}
