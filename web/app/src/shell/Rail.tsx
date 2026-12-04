import { For, type JSX, Show } from "solid-js";
import { state } from "../data";
import { projectName } from "../format";
import { t } from "../i18n";
import { BUILD, GLOBAL, GLOBAL_ONLY_IN_PROJECT, NEW_SESSION, type Page, PILOT } from "../nav";
import { href, path, project } from "../router";
import { cycleTheme } from "../theme";
import { setNewProjectOpen, setPaletteOpen } from "../ui";
import { ContextMenu } from "./ContextMenu";
import { Icon } from "./Icon";
import { Mark } from "./Mark";
import { currentProject, inScopeCounts } from "./scope";

/** Detail pages light up the entry of their parent (spec 4.2). */
const PARENT: Record<string, string> = {
  "/session": "/sessions",
  "/objectif": "/objectifs",
  "/livraison": "/pull-requests",
};
const current = (page: Page) => ((PARENT[path()] ?? path()) === page.path ? "page" : undefined);

function Link(props: { page: Page; label?: string; to?: string; right?: JSX.Element }) {
  const label = () => props.label ?? t(props.page.label);
  return (
    <a href={props.to ?? href(props.page.path)} aria-current={current(props.page)} title={label()}>
      <Icon name={props.page.icon} />
      <span class="txt">{label()}</span>
      {props.right}
    </a>
  );
}

const nn = (n: number | string): JSX.Element => (n ? <span class="nn">{n}</span> : null);

export function Rail() {
  const projectTag = (id: string) => {
    const p = state.projects.find((x) => x.id === id);
    if (!p) return null;
    if (p.mode === "night") return t("tag.night");
    return p.autonomy === "cautious" ? t("tag.cautious") : null;
  };
  const runs = (id: string) => state.sessions.filter((s) => s.project === id && s.state === "working").length;
  const waits = (id: string) =>
    state.sessions.filter((s) => s.project === id && s.state === "waiting").length;
  const tickets = () =>
    currentProject() ? currentProject()?.tickets : state.projects.reduce((n, p) => n + p.tickets, 0);

  return (
    <nav class="rail" aria-label={t("nav.main_aria")}>
      <div class="brand">
        <Mark />
      </div>
      <ContextMenu />
      <div class="nav">
        <div class="nav-grp">{t("nav.pilot")}</div>
        <Link page={PILOT[0] as Page} right={<span class="count">{inScopeCounts.waiting() || ""}</span>} />
        <Link page={PILOT[1] as Page} right={nn(inScopeCounts.goals())} />
        <Link page={PILOT[2] as Page} right={nn(tickets() ?? 0)} />
        <Link
          page={PILOT[3] as Page}
          right={
            <Show when={inScopeCounts.working() > 0}>
              <span class="rn">{inScopeCounts.working()}</span>
            </Show>
          }
        />
        <Show
          when={currentProject()}
          fallback={
            <>
              <div class="nav-grp">{t("nav.projects")}</div>
              <For each={state.projects}>
                {(p) => (
                  <a class="proj" href={href("/", p.id)} title={p.id}>
                    <span class={`pdot p${p.color}`} />
                    <span class="txt">{projectName(p.id)}</span>
                    <Show when={waits(p.id) > 0}>
                      <span class="pa" title={t("ctx.waiting_n", { n: waits(p.id) })} />
                    </Show>
                    <Show
                      when={runs(p.id) > 0}
                      fallback={
                        <Show when={projectTag(p.id)}>
                          <span class="tg">{projectTag(p.id)}</span>
                        </Show>
                      }
                    >
                      <span class="pr">{runs(p.id)}</span>
                    </Show>
                  </a>
                )}
              </For>
              <a
                class="add"
                href="#new-project"
                title={t("nav.new_project")}
                onClick={(e) => {
                  e.preventDefault();
                  setNewProjectOpen(true);
                }}
              >
                <Icon name="plus" />
                <span class="txt">{t("nav.new_project")}</span>
              </a>
            </>
          }
        >
          {(p) => (
            <>
              <div class="nav-grp">{t("nav.build")}</div>
              <Link page={BUILD[0] as Page} right={nn(p().ahead ? `↑${p().ahead}` : "")} />
              <Link page={BUILD[1] as Page} right={nn(p().pull_requests)} />
              <Link page={BUILD[2] as Page} right={nn(p().extensions)} />
              <div class="nav-grp">{t("nav.project")}</div>
              <Link page={GLOBAL[1] as Page} label={t("nav.project_journal")} />
              <Link page={GLOBAL[2] as Page} label={t("nav.project_settings")} />
            </>
          )}
        </Show>
      </div>
      <div class="rail-sys">
        <Show when={project()}>
          <div class="nav-grp">{t("nav.global")}</div>
        </Show>
        <For each={GLOBAL.filter((p) => !project() || GLOBAL_ONLY_IN_PROJECT.includes(p.id))}>
          {(p) => <Link page={p} />}
        </For>
      </div>
      <div class="rail-foot">
        <a class="btn primary" href={href(NEW_SESSION.path)} title={`${t("nav.new_session")} (n)`}>
          <Icon name="plus" />
          <span class="txt">{t("nav.new_session")}</span>
        </a>
        <div class="row-btns">
          <button
            class="btn"
            type="button"
            title={t("nav.palette_title")}
            style="flex:1"
            onClick={() => setPaletteOpen(true)}
          >
            <Icon name="search" />
            <span class="txt">{t("nav.search")}</span>
            <kbd class="kbd-hint">⌃K</kbd>
          </button>
          <button class="btn icon" type="button" title={t("nav.theme")} onClick={cycleTheme}>
            <Icon name="contrast" />
          </button>
        </div>
      </div>
    </nav>
  );
}
