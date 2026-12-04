import { createMemo, createResource, For, Show } from "solid-js";
import { state } from "../../data";
import { projectName } from "../../format";
import type { Starter } from "../../gen/Starter";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { href, param, project } from "../../router";
import { Icon } from "../../shell/Icon";
import type { IconName } from "../../shell/icons";
import { Resume } from "../shared/Resume";
import { Composer, pick } from "../view/Composer";
import "./nouvelle.css";

const LEVELS = ["cautious", "balanced", "autonomous"] as const;
const STARTER_ICON: Record<Starter["kind"], IconName> = { paused: "pause", ticket: "target", failed: "x" };

async function load(p: string): Promise<Starter[]> {
  const res = await fetch(`/api/starters?p=${encodeURIComponent(p)}`);
  return res.ok ? ((await res.json()) as Starter[]) : [];
}

export default function Nouvelle() {
  const [starters] = createResource(() => project(), load);
  const hour = new Date().getHours();
  const target = () => state.projects[pick.proj];
  const level = () => LEVELS[pick.level] ?? "balanced";
  const inherited = () =>
    target() &&
    pick.level === ({ cautious: 0, balanced: 1, autonomous: 2 }[target()?.autonomy ?? "balanced"] ?? 1);
  const used = () => state.sessions.filter((s) => s.project === target()?.id && s.state === "working").length;
  const full = () => !!target() && used() >= (target()?.slots ?? 0);
  const running = () =>
    state.sessions.filter((s) => s.state === "working" && (!project() || s.project === project())).length;
  const waiting = createMemo(
    () => state.decisions.filter((d) => !project() || d.project === project()).length,
  );
  const scoped = () => state.projects.find((p) => p.id === project());
  const sorted = () => {
    const all = starters() ?? [];
    return project() ? all : all.filter((_, i) => i % 2 === 0).slice(0, 4);
  };
  const fill = (s: Starter) => {
    const ta = document.querySelector<HTMLTextAreaElement>(".pg-nouvelle textarea");
    if (!ta) return;
    ta.value = s.text;
    ta.dispatchEvent(new Event("input", { bubbles: true }));
    ta.focus();
  };

  return (
    <div class="pg-nouvelle" style="display:contents">
      <main class="page home">
        <div class="hello">
          <h1>
            {hour >= 5 && hour < 18 ? t("new.hello_day") : t("new.hello_evening")}.{" "}
            <span>{t("page.new.q")}</span>
          </h1>
          <p>
            <Show when={scoped()} fallback={<span class="strong">{t("ctx.all")}</span>}>
              {(p) => (
                <>
                  <span class={`pdot p${p().color}`} /> <span class="strong">{projectName(p().id)}</span>
                </>
              )}
            </Show>{" "}
            · {t("new.running", { n: running() })} ·{" "}
            <a href={href("/")}>{t("new.waiting", { n: waiting() })}</a>
          </p>
        </div>

        <Composer variant="new" seed={() => param("q") ?? ""} />
        <div class="what-next" classList={{ full: full() }}>
          <Show
            when={full()}
            fallback={
              <>
                <Icon name="right" />
                <span>
                  {t(`cmp.level.${level()}` as Key)}
                  {inherited() ? t("new.project_setting") : t("new.this_session")} ·{" "}
                  {t(`new.next.${level()}` as Key)}
                </span>
              </>
            }
          >
            <Icon name="pause" />
            <span>
              {t("new.full", { cap: target()?.slots ?? 0, project: target()?.id ?? "" })}{" "}
              <a href={href(`/reglages?s=${target()?.id}`)}>{t("new.change_cap")}</a>
            </span>
          </Show>
        </div>

        <Resume project={target()?.id ?? project()} />
        <div class="starters">
          <For each={sorted()}>
            {(s) => (
              <button class="starter" type="button" onClick={() => fill(s)}>
                <small>
                  <Icon name={STARTER_ICON[s.kind]} />
                  {s.tag}
                </small>
                <b>{s.title}</b>
                <span>
                  <Show when={!project()}>
                    <span class={`pdot p${state.projects.find((p) => p.id === s.project)?.color ?? 0}`} />{" "}
                    {projectName(s.project)} ·{" "}
                  </Show>
                  {s.sub}
                </span>
              </button>
            )}
          </For>
        </div>
        <div class="tips">
          <span>
            <kbd>@</kbd> {t("new.tip_file")}
          </span>
          <span>
            <kbd>/</kbd> {t("new.tip_cmd")}
          </span>
          <span>{t("new.tip_drop")}</span>
          <span>
            <kbd>↵</kbd> {t("new.tip_send")} · <kbd>⇧</kbd>
            <kbd>↵</kbd> {t("new.tip_line")}
          </span>
        </div>
      </main>
    </div>
  );
}
