import type { ProgressLine } from "./gen/ProgressLine";
import { locale, t } from "./i18n";

/** "tomorrow-code" for "/home/me/Workspace/tomorrow-code": a project as people name it. */
export const projectName = (id: string): string => id.split("/").filter(Boolean).pop() ?? id;

/** "#182" for "backlog:/p/docs/backlog.md #182", nothing for a fingerprint: the short reference of a ticket. */
export const ticketRef = (id: string): string => {
  const last = id.split(" ").pop() ?? id;
  return last.startsWith("fp:") ? "" : last;
};

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;

/** "j" in French, "d" in English: the unit of days. */
export const dayUnit = (): string => (locale() === "fr" ? "j" : "d");

export const nowSecs = (): number => Math.floor(Date.now() / 1000);

/** "14 min", "10 s": the estimated time of a decision. */
export const estimate = (secs: number): string =>
  secs < MIN ? `${secs} s` : `${Math.round(secs / MIN)} min`;

/** "il y a 14 min" without the prefix: the caller adds it in its language. */
export function age(ts: number, now = nowSecs()): string {
  const d = Math.max(0, now - ts);
  if (d < MIN) return "";
  if (d < HOUR) return `${Math.round(d / MIN)} min`;
  if (d < DAY) return `${Math.round(d / HOUR)} h`;
  return `${Math.round(d / DAY)} ${dayUnit()}`;
}

/** "3 min 12 s", "41 s": a duration down to the second. */
export function exact(secs: number): string {
  const m = Math.floor(secs / MIN);
  const rest = secs % MIN;
  return m ? `${m} min ${rest} s` : `${rest} s`;
}

/** "2 minutes ago", "yesterday": a relative time in the active language. */
export function ago(ts: number, now = nowSecs()): string {
  const diff = ts - now;
  const abs = Math.abs(diff);
  const rtf = new Intl.RelativeTimeFormat(locale(), { numeric: "auto", style: "short" });
  if (abs < MIN) return rtf.format(0, "second");
  if (abs < HOUR) return rtf.format(Math.round(diff / MIN), "minute");
  if (abs < DAY) return rtf.format(Math.round(diff / HOUR), "hour");
  return rtf.format(Math.round(diff / DAY), "day");
}

/** "38 min", "2 h 14", "—". */
export function duration(secs: number): string {
  if (secs <= 0) return "—";
  const m = Math.round(secs / MIN);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  const rest = m % 60;
  return rest ? `${h} h ${String(rest).padStart(2, "0")}` : `${h} h`;
}

const fmt = (opts: Intl.DateTimeFormatOptions) => (ts: number) =>
  new Intl.DateTimeFormat(locale(), opts).format(ts * 1000);

export const shortDate = (ts: number): string => fmt({ day: "numeric", month: "short" })(ts);
/** "14 déc": the short date without the abbreviation dot, as used inside sentences. */
export const plainDate = (ts: number): string => shortDate(ts).replace(/\.$/, "");
export const longDay = (ts: number): string => fmt({ weekday: "long", day: "numeric", month: "long" })(ts);
export const clock = (ts: number): string => fmt({ hour: "2-digit", minute: "2-digit", hour12: false })(ts);
/** Time left before `ts`: "0 h 41", "3 j 6 h". */
export function remaining(ts: number, now = nowSecs()): string {
  const d = Math.max(0, ts - now);
  const days = Math.floor(d / DAY);
  const hours = Math.floor((d % DAY) / HOUR);
  const mins = Math.floor((d % HOUR) / MIN);
  return days ? `${days} ${dayUnit()} ${hours} h` : `${hours} h ${mins}`;
}

export const weekdayLong = (ts: number): string => fmt({ weekday: "long" })(ts);
export const weekday = (ts: number): string => fmt({ weekday: "short" })(ts);

/** "yesterday 19:40" in the active language. */
export function dayClock(ts: number, now = nowSecs()): string {
  const days = Math.round((startOfDay(ts) - startOfDay(now)) / DAY);
  const rel = new Intl.RelativeTimeFormat(locale(), { numeric: "auto" }).format(days, "day");
  return `${rel} ${clock(ts)}`;
}

export function startOfDay(ts: number): number {
  const d = new Date(ts * 1000);
  d.setHours(0, 0, 0, 0);
  return Math.floor(d.getTime() / 1000);
}

export { DAY, HOUR, MIN };

/** "3 agents · 2/5 · ETA 25 min": the pushed state of a session, without what waits. */
export const progressGauge = (p: ProgressLine): string =>
  [
    p.agents > 0 ? t("progress.agents", { n: p.agents }) : "",
    p.total > 0 ? `${p.finished}/${p.total}` : "",
    p.eta_min != null ? `ETA ${p.eta_min} min` : "",
  ]
    .filter(Boolean)
    .join(" · ");

/** "rien n'attend", "1 question attend": what the pushed state waits for. */
export const progressWaits = (p: ProgressLine): string =>
  p.waiting === 0
    ? t("progress.nothing")
    : t(p.question ? "progress.question" : "progress.permission", { n: p.waiting });
