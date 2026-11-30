import { createMemo, createRoot, createSignal } from "solid-js";
import { state } from "../../data";
import { dayClock, HOUR, longDay, nowSecs, shortDate } from "../../format";
import type { PeriodId } from "../../gen/PeriodId";
import type { PeriodSummary } from "../../gen/PeriodSummary";
import { t } from "../../i18n";

const VISIT = "tmrw.lastVisit";
const ABSENCE = 12 * HOUR;

const lastVisit = Number(localStorage.getItem(VISIT) ?? 0);
const stamp = () => localStorage.setItem(VISIT, String(nowSecs()));
window.addEventListener("pagehide", stamp);
document.addEventListener("visibilitychange", () => document.hidden && stamp());

// The period is never remembered: every visit starts on "Today".
export const [period, setPeriod] = createSignal<PeriodId>("today");

/** Summaries the daemon computed; "since your visit" only exists after an absence. */
export const periods = createRoot(() =>
  createMemo(() =>
    state.periods.filter(
      (p) => p.id !== "since_visit" || (lastVisit > 0 ? nowSecs() - lastVisit > ABSENCE : true),
    ),
  ),
);

export const summary = createRoot(() =>
  createMemo<PeriodSummary | undefined>(() => periods().find((p) => p.id === period()) ?? periods()[0]),
);

export const fromTs = createRoot(() => createMemo(() => summary()?.from ?? 0));

/** Texts of a period: page title, line under it, segment label, short range and sum. */
export function labels(p: PeriodSummary) {
  const range =
    p.id === "today"
      ? shortDate(p.to)
      : p.id === "since_visit"
        ? dayClock(p.from)
        : `${shortDate(p.from)} → ${shortDate(p.to)}`;
  const sub =
    p.id === "today"
      ? longDay(p.to)
      : p.id === "since_visit"
        ? `${dayClock(p.from)} → ${t("per.now")}`
        : `${shortDate(p.from)} → ${shortDate(p.to)}`;
  const sum =
    p.id === "since_visit"
      ? t("per.sum_visit", { n: p.delivered, r: p.repaired })
      : t("per.sum", { n: p.delivered });
  return { title: t(`per.${p.id}.title` as const), seg: t(`per.${p.id}.seg` as const), range, sub, sum };
}
