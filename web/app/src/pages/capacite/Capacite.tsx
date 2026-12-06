import { createMemo, createResource, createSignal, For, Show } from "solid-js";
import { isEmpty, send, state } from "../../data";
import { duration, remaining, shortDate, weekday, weekdayLong } from "../../format";
import type { Account } from "../../gen/Account";
import type { AccountReport } from "../../gen/AccountReport";
import type { CapacityReport } from "../../gen/CapacityReport";
import { locale, t } from "../../i18n";
import { Bold } from "../../rich";
import { href, navigate } from "../../router";
import { Icon, ProviderLogo } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { hideTip, showTip, tip } from "../../tip";
import { toast } from "../../ui";
import { EmptyBig } from "../shared/EmptyBig";
import "./capacite.css";

const W = 520;
const H = 160;
const PAD = { l: 34, r: 4, t: 8, b: 20 };
const HOT = 85;
const FULL = 95;

async function load(): Promise<CapacityReport | null> {
  const res = await fetch("/api/capacity");
  return res.ok ? ((await res.json()) as CapacityReport) : null;
}

const money = (cents: number) =>
  new Intl.NumberFormat(locale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(cents / 100);

/** Share of a window's time gone, the use at an even pace: what the mark on its bar shows. */
const expected = (resetsAt: number, windowSecs: number, now: number) =>
  Math.round(Math.min(100, Math.max(0, (1 - (resetsAt - now) / windowSecs) * 100)));

function Gauge(props: { label: string; pct: number; right: string; mark?: number }) {
  const cls = () => (props.pct >= FULL ? "full" : props.pct >= HOT ? "hot" : "");
  return (
    <div class="gauge">
      <div class="top">
        <span>{props.label}</span>
        <span class={`num ${cls() ? "warn" : "muted"}`}>{props.right}</span>
      </div>
      <div class={`bar ${cls()}`} style="position:relative;overflow:visible">
        <i style={{ width: `${Math.min(props.pct, 100)}%` }} />
        <Show when={props.mark !== undefined}>
          <b
            class="pace-mark"
            style={{ left: `${props.mark ?? 0}%` }}
            title={t("cap.expected", { pct: props.mark ?? 0 })}
          />
        </Show>
      </div>
    </div>
  );
}

function AccountCard(props: { a: Account; r: AccountReport | undefined; now: number }) {
  const a = () => props.a;
  const r = () => props.r;
  const week = () => r()?.week ?? [];
  const max = () => Math.max(...week(), 1);
  const total = () => {
    const u = a().usage;
    const sum = week().reduce((x, y) => x + y, 0);
    return u.kind === "subscription"
      ? t("cap.week_pct", { n: u.window_7d })
      : u.kind === "api"
        ? `${money(sum)} $`
        : t("cap.requests", { n: sum });
  };
  const when = (ts: number) => remaining(ts);
  const unit = () =>
    a().usage.kind === "subscription"
      ? t("cap.share_week")
      : a().usage.kind === "api"
        ? t("cap.spend")
        : t("cap.requests_label");
  const value = (v: number) =>
    a().usage.kind === "subscription"
      ? `${Math.round(v / 6)} %`
      : a().usage.kind === "api"
        ? `${money(v)} $`
        : String(v);
  return (
    <div class="card acc">
      <div class="acc-head">
        <ProviderLogo provider={a().provider} />
        <b>{a().name}</b>
        <small>
          {a().provider} · {a().plan}
        </small>
        <Show when={r()?.default}>
          <span class="tag">{t("cap.default")}</span>
        </Show>
      </div>
      {(() => {
        const u = a().usage;
        if (u.kind === "subscription")
          return (
            <>
              <Gauge
                label={t("cap.window5")}
                pct={u.window_5h}
                mark={expected(u.window_5h_resets_at, 5 * 3600, props.now)}
                right={t("cap.reset", { pct: u.window_5h, when: when(u.window_5h_resets_at) })}
              />
              <Gauge
                label={t("cap.window7")}
                pct={u.window_7d}
                mark={expected(u.window_7d_resets_at, 7 * 86400, props.now)}
                right={t("cap.reset", { pct: u.window_7d, when: when(u.window_7d_resets_at) })}
              />
              <Show when={r()?.forecast_pct != null}>
                <div class="fc-line">
                  <span>{t("cap.forecast")}</span>
                  <b classList={{ warn: (r()?.forecast_pct ?? 0) >= HOT }}>
                    {Math.min(r()?.forecast_pct ?? 0, 100)} %
                    {(r()?.forecast_pct ?? 0) >= 100 ? ` · ${t("cap.full_thu")}` : ""}
                  </b>
                </div>
              </Show>
            </>
          );
        if (u.kind === "api")
          return (
            <>
              <Gauge
                label={t("cap.month_spend")}
                pct={Math.round((u.spent_cents / Math.max(u.budget_cents, 1)) * 100)}
                right={`${money(u.spent_cents)} / ${u.budget_cents / 100} $`}
              />
              <p class="muted" style="font-size:var(--fs-xs);margin:8px 0 0">
                {t("cap.today_stop", {
                  today: `${money(r()?.today_cents ?? 0)} $`,
                  stop: `${(r()?.stop_cents ?? 0) / 100} $`,
                })}
              </p>
            </>
          );
        return (
          <Gauge
            label={t("cap.requests_today")}
            pct={Math.round((u.used / Math.max(u.limit, 1)) * 100)}
            right={t("cap.daily_reset", { used: u.used, limit: u.limit, when: t("cap.midnight") })}
          />
        );
      })()}
      <div class="hist">
        <div class="top">
          <span>{t("cap.last7")}</span>
          <span class="num">{total()}</span>
        </div>
        <div class="bars">
          <For each={week()}>
            {(v, i) => (
              <i
                classList={{ today: i() === 6 }}
                style={{ height: `${Math.max(3, (v / max()) * 100)}%` }}
                data-tip={tip(
                  `${weekday(props.now - (6 - i()) * 86400)}${i() === 6 ? ` (${t("goals.today")})` : ""}`,
                  [[unit(), value(v)]],
                )}
              />
            )}
          </For>
        </div>
        <div class="days">
          <For each={week()}>{(_, i) => <span>{weekday(props.now - (6 - i()) * 86400)}</span>}</For>
        </div>
      </div>
    </div>
  );
}

function LoadChart(props: { report: CapacityReport }) {
  const days = () => props.report.days;
  const bw = () => (W - PAD.l - PAD.r) / Math.max(days().length, 1);
  const y = (v: number) => H - PAD.b - (v / 100) * (H - PAD.t - PAD.b);
  const colors = () => state.projects.map((p) => `var(--p${p.color})`);
  const label = (k: number) => shortDate(days()[k]?.day ?? 0);
  return (
    <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={t("cap.load_aria")}>
      <g class="grid">
        <For each={[0, 50, 100]}>{(v) => <line x1={PAD.l} x2={W - PAD.r} y1={y(v)} y2={y(v)} />}</For>
      </g>
      <g class="axis">
        <For each={[0, 50, 100]}>
          {(v) => (
            <text x={PAD.l - 6} y={y(v) + 3} text-anchor="end">
              {v} %
            </text>
          )}
        </For>
        <For each={[0, 10, 20, days().length - 1]}>
          {(k) => (
            <text
              x={PAD.l + k * bw() + bw() / 2}
              y={H - 4}
              text-anchor={k ? (k === days().length - 1 ? "end" : "middle") : "start"}
            >
              {k === days().length - 1 ? t("cap.today_short") : label(k)}
            </text>
          )}
        </For>
      </g>
      <For each={days()}>
        {(d, k) => {
          const total = d.shares.reduce((x, v) => x + v, 0);
          let acc = 0;
          return (
            <g
              data-tip={tip(label(k()), [
                ...state.projects.map((p, j) => [p.id, `${d.shares[j] ?? 0} %`] as [string, string]),
                [t("cap.total"), t("goals.of_capacity", { n: total })],
              ])}
            >
              <rect class="hit" x={PAD.l + k() * bw()} y={PAD.t} width={bw()} height={H - PAD.t - PAD.b} />
              <For each={d.shares}>
                {(v, j) => {
                  const y0 = y(acc);
                  acc += v;
                  const y1 = y(acc);
                  return v ? (
                    <rect
                      class="seg-bar"
                      x={PAD.l + k() * bw() + 1}
                      y={y1}
                      width={bw() - 2}
                      height={y0 - y1}
                      rx="1.5"
                      fill={colors()[j()]}
                      opacity={k() === days().length - 1 ? 1 : 0.8}
                    />
                  ) : null;
                }}
              </For>
            </g>
          );
        }}
      </For>
    </svg>
  );
}

function HitChart(props: { report: CapacityReport }) {
  const days = () => props.report.days;
  const lo = 70;
  const hi = 100;
  const x = (k: number) => PAD.l + (k / Math.max(days().length - 1, 1)) * (W - PAD.l - PAD.r);
  const y = (v: number) => H - PAD.b - ((v - lo) / (hi - lo)) * (H - PAD.t - PAD.b);
  const pts = () => days().map((d, k) => `${x(k).toFixed(1)},${y(d.hit_tenths / 10).toFixed(1)}`);
  const [cursor, setCursor] = createSignal<number | null>(null);
  const label = (k: number) => shortDate(days()[k]?.day ?? 0);
  return (
    <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={t("cap.hit_aria")}>
      <g class="grid">
        <For each={[70, 85, 100]}>{(v) => <line x1={PAD.l} x2={W - PAD.r} y1={y(v)} y2={y(v)} />}</For>
      </g>
      <g class="axis">
        <For each={[70, 85, 100]}>
          {(v) => (
            <text x={PAD.l - 6} y={y(v) + 3} text-anchor="end">
              {v} %
            </text>
          )}
        </For>
        <For each={[0, 10, 20, days().length - 1]}>
          {(k) => (
            <text x={x(k)} y={H - 4} text-anchor={k ? (k === days().length - 1 ? "end" : "middle") : "start"}>
              {label(k)}
            </text>
          )}
        </For>
      </g>
      <line class="ref" x1={PAD.l} x2={W - PAD.r} y1={y(85)} y2={y(85)} />
      <text class="ref-label" x={W - PAD.r} y={y(85) - 4} text-anchor="end">
        {t("cap.target85")}
      </text>
      <path
        class="area"
        d={`M${pts()[0]} L${pts().join(" L")} L${x(days().length - 1)},${H - PAD.b} L${x(0)},${H - PAD.b} Z`}
      />
      <polyline class="line" points={pts().join(" ")} />
      <Show when={cursor() !== null}>
        <line class="cross" x1={x(cursor() ?? 0)} x2={x(cursor() ?? 0)} y1={PAD.t} y2={H - PAD.b} />
        <circle
          class="dot"
          cx={x(cursor() ?? 0)}
          cy={y((days()[cursor() ?? 0]?.hit_tenths ?? 0) / 10)}
          r="4"
        />
      </Show>
      <rect
        class="hit"
        x={PAD.l}
        y={PAD.t}
        width={W - PAD.l - PAD.r}
        height={H - PAD.t - PAD.b}
        onPointerMove={(e) => {
          const svg = (e.currentTarget as SVGRectElement).ownerSVGElement as SVGSVGElement;
          const r = svg.getBoundingClientRect();
          const vx = ((e.clientX - r.left) / r.width) * W;
          const k = Math.max(
            0,
            Math.min(
              days().length - 1,
              Math.round(((vx - PAD.l) / (W - PAD.l - PAD.r)) * (days().length - 1)),
            ),
          );
          setCursor(k);
          showTip(
            tip(label(k), [[t("cap.hit_rate"), `${((days()[k]?.hit_tenths ?? 0) / 10).toFixed(1)} %`]]),
            e.clientX,
            e.clientY,
          );
        }}
        onPointerLeave={() => {
          setCursor(null);
          hideTip();
        }}
      />
    </svg>
  );
}

export default function Capacite() {
  const [report] = createResource(load);
  const now = () => Math.floor(Date.now() / 1000);
  const r = () => report();
  const avgLoad = createMemo(() => {
    const d = r()?.days ?? [];
    return d.length
      ? Math.round(d.reduce((s, x) => s + x.shares.reduce((a, b) => a + b, 0), 0) / d.length)
      : 0;
  });
  const avgHit = createMemo(() => {
    const d = r()?.days ?? [];
    return d.length
      ? (d.reduce((s, x) => s + x.hit_tenths, 0) / d.length / 10)
          .toFixed(1)
          .replace(".", locale() === "fr" ? "," : ".")
      : "0";
  });
  const alertAccount = () => state.accounts.find((a) => a.id === r()?.alert?.account);

  return (
    <main class="page pg-capacite">
      <header class="page-head">
        <div>
          <h1>{t("nav.capacity")}</h1>
          <p>{isEmpty() ? t("onb.nothing") : t("cap.sub")}</p>
        </div>
        <div class="actions">
          <a class="btn ghost" href={href("/reglages")}>
            {t("cap.order")}
          </a>
          <button class="btn" type="button" onClick={() => toast(t("cap.add_hint"))}>
            {t("cap.add")}
          </button>
        </div>
      </header>
      <Show
        when={!isEmpty()}
        fallback={
          <>
            <EmptyBig
              title={t("empty.capacity")}
              text={t("empty.capacity_d")}
              actions={[{ label: t("empty.capacity_act"), run: () => navigate("/reglages") }]}
            />
          </>
        }
      >
        <Show when={r()?.alert}>
          {(al) => (
            <div class="card alert">
              <Icon name="alert" />
              <span>
                {t("cap.alert", {
                  name: alertAccount()?.name ?? al().account,
                  pct: al().pct,
                  n: al().sessions,
                  target: al().target,
                  thr: al().threshold,
                })}
              </span>
              <button
                class="btn sm"
                type="button"
                onClick={() => {
                  void send({ cmd: "switch_account", from: al().account, to: al().target });
                  toast(t("cap.switched", { n: al().sessions, target: al().target }), {
                    undo: () => toast(t("tickets.undone")),
                  });
                }}
              >
                {t("cap.switch_now")}
              </button>
            </div>
          )}
        </Show>

        <Show when={r()}>
          {(rep) => (
            <>
              <p class="say">
                {t("cap.say_pre")} <b>{rep().week_pct} %</b> {t("cap.say_mid")}{" "}
                <b class="sig-warn">{rep().forecast_pct} %</b>
                <Show when={rep().full_account}>
                  {" "}
                  {t("cap.say_full", {
                    name: state.accounts.find((a) => a.id === rep().full_account)?.name ?? "",
                    day: weekday(rep().full_at ?? 0),
                  })}
                </Show>
              </p>
              <div class="label">
                {t("cap.accounts")} <span class="n">{state.accounts.length}</span>
              </div>
              <div class="accs">
                <For each={state.accounts}>
                  {(a) => (
                    <AccountCard a={a} r={rep().accounts.find((x) => x.account === a.id)} now={now()} />
                  )}
                </For>
              </div>

              <div class="section">
                <div class="label">{t("cap.by_project")}</div>
                <div class="card projs">
                  <For each={rep().projects.filter((p) => inScope(p.project))}>
                    {(p) => {
                      const pr = () => state.projects.find((x) => x.id === p.project);
                      return (
                        <div class="pj">
                          <span class="nm">
                            <span class={`pdot p${pr()?.color ?? 0}`} />
                            {p.project}
                          </span>
                          <span class="tr">
                            <i style={{ width: `${p.pct}%`, background: `var(--p${pr()?.color ?? 0})` }} />
                          </span>
                          <span class="num">{p.pct} %</span>
                          <small>{p.note}</small>
                        </div>
                      );
                    }}
                  </For>
                </div>
              </div>

              <div class="section">
                <div class="label">{t("cap.last30")}</div>
                <div class="charts">
                  <div class="card card-pad">
                    <div class="chart-head">
                      <b>{t("cap.load_day")}</b>
                      <span class="num">{t("cap.avg", { n: avgLoad() })}</span>
                    </div>
                    <div class="legend" style="margin:-4px 0 8px">
                      <For each={state.projects}>
                        {(p) => (
                          <span>
                            <i style={{ background: `var(--p${p.color})` }} />
                            {p.id}
                          </span>
                        )}
                      </For>
                    </div>
                    <div class="chart">
                      <LoadChart report={rep()} />
                    </div>
                  </div>
                  <div class="card card-pad">
                    <div class="chart-head">
                      <b>{t("cap.hit")}</b>
                      <span class="num">{t("cap.avg_hit", { n: avgHit() })}</span>
                    </div>
                    <div class="chart">
                      <HitChart report={rep()} />
                    </div>
                  </div>
                </div>
              </div>

              <div class="section">
                <div class="label">{t("cap.top")}</div>
                <div class="list tbl">
                  <table>
                    <thead>
                      <tr>
                        <th>{t("cap.th.session")}</th>
                        <th class="col-hide">{t("cap.th.account")}</th>
                        <th class="n">{t("cap.th.share")}</th>
                        <th class="n col-hide">{t("cap.th.duration")}</th>
                        <th class="n col-hide">{t("cap.th.cache")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      <For each={rep().top}>
                        {(s) => (
                          <tr>
                            <td>
                              <a href={href(s.session ? `/session?s=${s.session}` : "/journal")}>{s.title}</a>
                            </td>
                            <td class="col-hide muted">
                              {state.accounts.find((a) => a.id === s.account)?.name ?? s.account}
                            </td>
                            <td class="n">
                              {s.share.kind === "percent" ? (
                                t("cap.share_week_short", { n: s.share.pct })
                              ) : (
                                <>
                                  {money(s.share.cents)} ${" "}
                                  <span class="tag" style="margin-left:4px">
                                    {t("cap.billed")}
                                  </span>
                                </>
                              )}
                            </td>
                            <td class="n col-hide">{duration(s.secs)}</td>
                            <td class="n col-hide">{s.cache_pct} %</td>
                          </tr>
                        )}
                      </For>
                    </tbody>
                  </table>
                </div>
              </div>
            </>
          )}
        </Show>
      </Show>
    </main>
  );
}
