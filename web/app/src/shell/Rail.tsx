import { createMemo, createResource, For, type JSX, Show } from "solid-js";
import { send, state } from "../data";
import { projectName } from "../format";
import type { Project } from "../gen/Project";
import type { ProjectProposal } from "../gen/ProjectProposal";
import type { ProjectRegistry } from "../gen/ProjectRegistry";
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

async function loadRegistry(): Promise<ProjectRegistry | null> {
  try {
    const res = await fetch("/api/projects");
    return res.ok ? ((await res.json()) as ProjectRegistry) : null;
  } catch {
    return null;
  }
}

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

  // The registry, read again when the projects of the Vue change or a proposal is answered.
  const [registry, { refetch }] = createResource(() => state.projects.length + 1, loadRegistry);
  /** The projects of the Vue under the name of their group; those without one last. */
  const grouped = createMemo((): [string, Project[]][] => {
    const reg = registry();
    const groupOf = new Map<string, string>();
    for (const p of reg?.projects ?? []) {
      const group = reg?.groups.find((g) => g.id === p.group);
      if (group) for (const copy of p.copies) groupOf.set(copy.path, group.name);
    }
    const out = new Map<string, Project[]>();
    for (const p of state.projects) {
      const name = groupOf.get(p.path) ?? groupOf.get(p.id) ?? "";
      out.set(name, [...(out.get(name) ?? []), p]);
    }
    return [...out.entries()].sort(([a], [b]) => (a === "" ? 1 : b === "" ? -1 : a.localeCompare(b)));
  });
  const answer = async (proposal: ProjectProposal, accept: boolean) => {
    await send({ cmd: "answer_proposal", key: proposal.key, accept });
    void refetch();
  };
  const projectRow = (p: Project) => (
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
  );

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
              <For each={grouped()}>
                {([group, projects]) => (
                  <>
                    <Show when={group}>
                      <div class="nav-sub">{group}</div>
                    </Show>
                    <For each={projects}>{(p) => projectRow(p)}</For>
                  </>
                )}
              </For>
              <Show when={(registry()?.proposals.length ?? 0) > 0}>
                <div class="nav-grp">{t("nav.proposals")}</div>
                <For each={registry()?.proposals}>
                  {(proposal) => (
                    <div class="prop" title={proposal.members.join("\n") || (proposal.folder ?? "")}>
                      <Icon name={proposal.group ? "layers" : "folder"} />
                      <span class="txt">
                        {proposal.group
                          ? t("nav.proposal_group", { name: proposal.name, n: proposal.members.length })
                          : proposal.name}
                      </span>
                      <button
                        type="button"
                        class="btn icon"
                        title={t("nav.accept")}
                        onClick={() => answer(proposal, true)}
                      >
                        <Icon name="check" />
                      </button>
                      <button
                        type="button"
                        class="btn icon"
                        title={t("nav.refuse")}
                        onClick={() => answer(proposal, false)}
                      >
                        <Icon name="x" />
                      </button>
                    </div>
                  )}
                </For>
              </Show>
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
