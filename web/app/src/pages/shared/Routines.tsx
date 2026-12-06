import { For, Show } from "solid-js";
import { send, state } from "../../data";
import { age, clock, dayClock } from "../../format";
import type { Routine } from "../../gen/Routine";
import { t } from "../../i18n";
import { href, project } from "../../router";
import { Icon } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import "./routines.css";

const scoped = () => state.routines.filter((r) => inScope(r.project));
const failed = (r: Routine) => r.runs[0]?.outcome === "failed";

/** The three next fires, then the routines whose last run failed: the block of the Vue. */
export function Planned() {
  const next = () =>
    scoped()
      .filter((r) => r.next_fire !== null)
      .sort((a, b) => (a.next_fire ?? 0) - (b.next_fire ?? 0))
      .slice(0, 3);
  const broken = () => scoped().filter(failed);
  return (
    <Show when={scoped().length > 0}>
      <section class="sec routines" aria-labelledby="h-plan">
        <div class="sec-h">
          <h2 id="h-plan">{t("plan.title")}</h2>
          <a class="r" href={href("/sessions?f=planned")}>
            {t("plan.all")}
          </a>
        </div>
        <div class="box">
          <For each={next()}>
            {(r) => (
              <div class="rt">
                <span class="rt-when">{dayClock(r.next_fire ?? 0)}</span>
                <span class="rt-what">{r.prompt.split("\n")[0]}</span>
                <small>{r.cron}</small>
              </div>
            )}
          </For>
          <For each={broken()}>
            {(r) => (
              <div class="rt bad">
                <span class="rt-when">{t("plan.failed")}</span>
                <a class="rt-what" href={href(`/session?s=${r.runs[0]?.session}`)}>
                  {r.prompt.split("\n")[0]}
                </a>
                <small>{age(r.runs[0]?.at ?? 0)}</small>
              </div>
            )}
          </For>
        </div>
      </section>
    </Show>
  );
}

/** Every routine with its last runs, outcome and cost, and its actions: the filter of Sessions. */
export function RoutineList() {
  return (
    <Show when={scoped().length > 0} fallback={<p class="muted">{t("plan.none")}</p>}>
      <For each={scoped()}>
        {(r) => (
          <section class="box routines">
            <div class="rt head">
              <b class="rt-what">{r.prompt.split("\n")[0]}</b>
              <small>
                {r.cron} · {r.project}
              </small>
              <span class="rt-act">
                <button
                  class="btn sm ghost"
                  type="button"
                  onClick={() => void send({ cmd: "run_routine", id: r.id })}
                >
                  <Icon name="zap" /> {t("plan.run")}
                </button>
                <button
                  class="btn sm ghost"
                  type="button"
                  onClick={() => void send({ cmd: "pause_routine", id: r.id, paused: !r.paused })}
                >
                  {r.paused ? t("plan.resume") : t("plan.pause")}
                </button>
                <button
                  class="btn sm ghost"
                  type="button"
                  onClick={() => void send({ cmd: "delete_routine", id: r.id })}
                >
                  {t("plan.delete")}
                </button>
              </span>
            </div>
            <Show when={r.next_fire !== null}>
              <div class="rt">
                <span class="rt-when">{t("plan.next")}</span>
                <span class="rt-what">{dayClock(r.next_fire ?? 0)}</span>
              </div>
            </Show>
            <For each={r.runs.slice(0, 5)}>
              {(run) => (
                <div class="rt" classList={{ bad: run.outcome === "failed" }}>
                  <span class="rt-when">{clock(run.at)}</span>
                  <a class="rt-what" href={href(`/session?s=${run.session}`)}>
                    {t(`plan.o.${run.outcome}`)}
                  </a>
                  <small>{(run.cost_cents / 100).toFixed(2)} $</small>
                </div>
              )}
            </For>
          </section>
        )}
      </For>
    </Show>
  );
}
