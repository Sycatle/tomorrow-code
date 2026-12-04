import { createMemo } from "solid-js";
import { state, working } from "../../data";
import { queue } from "../../decisions";
import { duration } from "../../format";
import { t } from "../../i18n";
import { inScope } from "../../shell/scope";
import { summary } from "./period";
import { Spark } from "./Spark";

export function Kpis() {
  const s = summary;
  const goalsWorking = createMemo(
    () =>
      new Set(
        state.sessions.filter((x) => x.state === "working" && inScope(x.project)).map((x) => x.objective),
      ).size,
  );
  const minutes = createMemo(() =>
    Math.max(1, Math.round(queue().reduce((n, d) => n + d.estimate_secs, 0) / 60)),
  );
  const topAccount = createMemo(() => {
    let best: { name: string; pct: number } | undefined;
    for (const a of state.accounts)
      if (a.usage.kind === "subscription" && (!best || a.usage.window_5h > best.pct))
        best = { name: a.name, pct: a.usage.window_5h };
    return best;
  });
  const repaired = () => {
    const p = s();
    if (!p) return "";
    const base = p.repaired === 1 ? t("kpi.repaired_one", { n: 1 }) : t("kpi.repaired", { n: p.repaired });
    return p.id === "since_visit" ? `${base} · ${t("kpi.agent_night", { d: duration(p.agent_secs) })}` : base;
  };
  const quotaTitle = () =>
    s()?.id === "since_visit"
      ? t("kpi.quota_visit")
      : s()?.id === "month"
        ? t("kpi.quota_month")
        : t("kpi.quota");
  const quotaValue = () =>
    s()?.id === "since_visit" ? `+${s()?.quota_pct} pts` : `${s()?.quota_pct ?? 0} %`;
  const quotaNote = () => {
    switch (s()?.id) {
      case "since_visit":
        return t("kpi.quota_note_visit");
      case "week":
        return t("kpi.quota_note_week");
      case "month":
        return t("kpi.quota_note_month");
      default:
        return topAccount()
          ? t("kpi.quota_note_today", { name: topAccount()?.name ?? "", pct: topAccount()?.pct ?? 0 })
          : "";
    }
  };

  const spend = () => {
    const p = s();
    if (!p || p.cache_hit_pct === null || p.cache_hit_pct === undefined) return "";
    const usd = `$${(p.cost_micro_usd / 1_000_000).toFixed(2)}`;
    return t("kpi.spend", { usd, pct: p.cache_hit_pct });
  };

  return (
    <div class="kpis">
      <div class="kpi ok">
        <span class="k">
          <span class="d" />
          {t("kpi.delivered")}
        </span>
        <span class="v">
          <b>{s()?.delivered ?? 0}</b>
          <Spark values={s()?.delivered_trend ?? [0, 0]} label={t("kpi.delivered")} />
        </span>
        <span class="n">{repaired()}</span>
      </div>
      <div class="kpi run">
        <span class="k">
          <span class="d" />
          {t("kpi.working")}
        </span>
        <span class="v">
          <b>{working()}</b>
          <Spark values={[...(s()?.agents_trend ?? [0]), working()]} label={t("kpi.working")} />
        </span>
        <span class="n">{t("kpi.working_sub", { n: goalsWorking() })}</span>
      </div>
      <div class="kpi att">
        <span class="k">
          <span class="d" />
          {t("kpi.waiting")}
        </span>
        <span class="v">
          <b>{queue().length}</b>
        </span>
        <span class="n">
          {queue().length ? t("kpi.waiting_sub", { min: minutes() }) : t("kpi.waiting_none")}
        </span>
      </div>
      <div class="kpi warn">
        <span class="k">
          <span class="d" />
          {quotaTitle()}
        </span>
        <span class="v">
          <b>{quotaValue()}</b>
          <Spark values={s()?.quota_trend ?? [0, 0]} label={quotaTitle()} />
        </span>
        <span class="n">{[quotaNote(), spend()].filter(Boolean).join(" · ")}</span>
      </div>
    </div>
  );
}
