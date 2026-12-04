import { For, Show } from "solid-js";
import { state } from "../../data";
import type { QuotaPace } from "../../gen/QuotaPace";
import type { SessionDetail } from "../../gen/SessionDetail";
import { t } from "../../i18n";
import { href } from "../../router";

/** Amber from 70 %, orange from 85 %, red from 95 %, as the footer of the TUI. */
export const gaugeLevel = (pct: number) => (pct >= 95 ? "bad" : pct >= 85 ? "hot" : pct >= 70 ? "warn" : "");

function hour(epoch: number) {
  return new Date(epoch * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function Gauge(props: { label: string; pct: number; mark?: number; note?: string }) {
  return (
    <span class={`gauge ${gaugeLevel(props.pct)}`} title={props.note}>
      {props.label}
      <span class="bar">
        <i style={{ width: `${Math.min(100, props.pct)}%` }} />
        <Show when={props.mark !== undefined}>
          <b class="mark" style={{ left: `${Math.min(100, props.mark ?? 0)}%` }} />
        </Show>
      </span>
      <b>{props.pct} %</b>
      <Show when={props.note}>
        <small>{props.note}</small>
      </Show>
    </span>
  );
}

const paceNote = (q: QuotaPace) =>
  q.limit_at !== null && q.limit_at > 0 ? `${t("session.limit_at")} ${hour(q.limit_at)}` : undefined;

/** `/usage`: each window of the subscription with the use, the expected pace and the limit date. */
export function UsageCard(props: { quota: QuotaPace[] }) {
  return (
    <div class="usage-card">
      <For each={props.quota} fallback={<small>{t("session.usage.none")}</small>}>
        {(q) => (
          <div>
            <Gauge label={q.window} pct={q.used_pct} mark={q.expected_pct} note={paceNote(q)} />
            <small>
              {t("session.usage.expected")} {q.expected_pct} % · {t("session.usage.reset")} {hour(q.reset)}
            </small>
          </div>
        )}
      </For>
    </div>
  );
}

/** The foot of the input: mode, effort, the gauges of the context and of the windows, the keys. */
export function Foot(props: { d: SessionDetail; effort?: string }) {
  const others = () => state.sessions.filter((x) => x.state === "waiting" && x.id !== props.d.head.id).length;
  return (
    <div class="foot">
      <span class={`mode ${props.d.head.permission}`}>
        {t(`session.footmode.${props.d.head.permission}` as never)}
        <Show when={props.effort}> · {props.effort}</Show>
      </span>
      <Gauge label={t("session.context_pct")} pct={props.d.head.context_pct} />
      <For each={props.d.quota ?? []}>
        {(q) => <Gauge label={q.window} pct={q.used_pct} mark={q.expected_pct} note={paceNote(q)} />}
      </For>
      <span class="keys">
        {props.d.permissions.length || props.d.asks.length
          ? t("session.keys_waiting")
          : props.d.head.state === "working"
            ? t("session.keys_working")
            : t("session.keys")}
      </span>
      <Show when={others() > 0}>
        <a class="waits" href={href("/")}>
          {t("session.waiting_others", { n: others() })}
        </a>
      </Show>
    </div>
  );
}
