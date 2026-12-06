import { createMemo, createResource, For, type JSX, Show } from "solid-js";
import { send, state } from "../data";
import { projectName } from "../format";
import type { Discovery } from "../gen/Discovery";
import type { Project } from "../gen/Project";
import type { ProjectGroup } from "../gen/ProjectGroup";
import type { ProjectProposal } from "../gen/ProjectProposal";
import { t } from "../i18n";
import { BUILD, GLOBAL, GLOBAL_ONLY_IN_PROJECT, NEW_SESSION, type Page, PILOT } from "../nav";
import { href, path, project } from "../router";
import { cycleTheme } from "../theme";
import { ask, setNewProjectOpen, setPaletteOpen, toast } from "../ui";
import { ContextMenu } from "./ContextMenu";
import { Icon } from "./Icon";
import { Mark } from "./Mark";
import { currentGroup, currentProject, groupOf, inScopeCounts, refetchRegistry, registry } from "./scope";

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

/** The repositories of the org of `group` not cloned yet, each cloned in a click on the first host online. */
function OrgRepos(props: { group: ProjectGroup }) {
  const host = () => (state.hosts.find((h) => h.online) ?? state.hosts[0])?.id ?? "";
  const [found, { refetch }] = createResource(
    (): [string, string] => [host(), props.group.id],
    async ([h, g]): Promise<Discovery | null> => {
      const res = await fetch(
        `/api/discover?host=${encodeURIComponent(h)}&group=${encodeURIComponent(g)}`,
      ).catch(() => null);
      return res?.ok ? ((await res.json()) as Discovery) : null;
    },
  );
  const clone = async (repo: string) => {
    const project = { source: "clone" as const, repo, group: props.group.id };
    if (!(await send({ cmd: "add_project", host: host(), project }))) return;
    toast(t("nav.cloning", { repo }), { ms: 3500 });
    refetch();
  };
  return (
    <Show when={(found()?.repos.length ?? 0) > 0}>
      <div class="nav-grp">{t("nav.org_repos", { org: props.group.org ?? "" })}</div>
      <For each={found()?.repos}>
        {(repo) => (
          <div class="prop" title={repo}>
            <Icon name="folder" />
            <span class="txt mono">{repo.split("/")[1] ?? repo}</span>
            <button type="button" class="btn icon" title={t("nav.clone")} onClick={() => clone(repo)}>
              <Icon name="plus" />
            </button>
          </div>
        )}
      </For>
    </Show>
  );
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

  /** The projects of the Vue under their group; those without one last. */
  const grouped = createMemo((): [ProjectGroup | null, Project[]][] => {
    const out = new Map<string, [ProjectGroup | null, Project[]]>();
    for (const p of state.projects) {
      const group = groupOf(p.id) ?? null;
      const key = group?.id ?? "";
      const entry = out.get(key) ?? [group, []];
      entry[1].push(p);
      out.set(key, entry);
    }
    return [...out.values()].sort(([a], [b]) => (!a ? 1 : !b ? -1 : a.name.localeCompare(b.name)));
  });
  const change = async (command: Parameters<typeof send>[0]) => {
    await send(command);
    refetchRegistry();
  };
  const answer = (proposal: ProjectProposal, accept: boolean) =>
    change({ cmd: "answer_proposal", key: proposal.key, accept });
  /** Sends `command` once the delay to undo is over, like the Inbox. */
  const later = (message: string, command: Parameters<typeof send>[0]) =>
    toast(message, { undo: () => {}, commit: () => void change(command) });
  const rename = async (group: ProjectGroup) => {
    const name = await ask(t("nav.group_rename"), { value: group.name });
    if (name && name !== group.name) void change({ cmd: "rename_group", group: group.id, name });
  };
  const merge = async (group: ProjectGroup) => {
    const others = (registry()?.groups ?? []).filter((g) => g.id !== group.id);
    if (others.length === 0) return;
    const name = await ask(t("nav.group_merge"), { choices: others.map((g) => g.name) });
    const from = others.find((g) => g.name === name);
    if (from)
      later(t("nav.merged", { from: from.name, into: group.name }), {
        cmd: "merge_groups",
        into: group.id,
        from: from.id,
      });
  };
  /** Sends the settings of `group` with `patch` applied; an empty field leaves it to the user. */
  const setGroup = (
    group: ProjectGroup,
    patch: Partial<Pick<ProjectGroup, "color" | "budget_cents" | "slots">>,
  ) =>
    change({
      cmd: "set_group",
      group: group.id,
      color: group.color,
      budget_cents: group.budget_cents,
      slots: group.slots,
      ...patch,
    });
  const number = (text: string): number | null => {
    const n = Number(text);
    return text.trim() && Number.isFinite(n) && n > 0 ? n : null;
  };
  const registered = (p: Project) =>
    registry()?.projects.find((x) => x.id === p.id || x.copies.some((c) => c.path === p.path));
  const detach = (p: Project) => {
    const r = registered(p);
    if (r?.group)
      later(t("nav.detached", { name: projectName(p.id) }), {
        cmd: "detach_project",
        group: r.group,
        project: r.id,
      });
  };
  const archive = (p: Project) => {
    const r = registered(p);
    if (r)
      later(t("nav.archived", { name: projectName(p.id) }), {
        cmd: "archive_project",
        project: r.id,
        archived: true,
      });
  };
  const projectRow = (p: Project) => (
    <div class="proj-row">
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
      <span class="row-acts">
        <Show when={registered(p)?.group}>
          <button type="button" class="btn icon" title={t("nav.detach")} onClick={() => detach(p)}>
            <Icon name="minus" />
          </button>
        </Show>
        <button type="button" class="btn icon" title={t("nav.archive")} onClick={() => archive(p)}>
          <Icon name="archive" />
        </button>
      </span>
    </div>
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
              <Show when={currentGroup()}>
                {(g) => (
                  <div class="grp-set">
                    <div class="nav-grp">{t("nav.group_settings")}</div>
                    <div class="grp-colors" role="radiogroup" aria-label={t("nav.group_color")}>
                      <For each={[1, 2, 3]}>
                        {(c) => (
                          <button
                            type="button"
                            role="radio"
                            aria-checked={g().color === c}
                            class={`pdot p${c}`}
                            title={t("nav.group_color")}
                            onClick={() => setGroup(g(), { color: g().color === c ? null : c })}
                          />
                        )}
                      </For>
                    </div>
                    <label>
                      {t("nav.group_budget")}
                      <input
                        type="number"
                        min="0"
                        step="0.5"
                        value={(g().budget_cents ?? 0) / 100 || ""}
                        onChange={(e) => {
                          const usd = number(e.currentTarget.value);
                          void setGroup(g(), { budget_cents: usd === null ? null : Math.round(usd * 100) });
                        }}
                      />
                    </label>
                    <label>
                      {t("nav.group_slots")}
                      <input
                        type="number"
                        min="1"
                        step="1"
                        value={g().slots ?? ""}
                        onChange={(e) => {
                          const n = number(e.currentTarget.value);
                          void setGroup(g(), { slots: n === null ? null : Math.round(n) });
                        }}
                      />
                    </label>
                    <Show when={g().org}>
                      <OrgRepos group={g()} />
                    </Show>
                  </div>
                )}
              </Show>
              <div class="nav-grp">{t("nav.projects")}</div>
              <For each={grouped()}>
                {([group, projects]) => (
                  <>
                    <Show when={group}>
                      {(g) => (
                        <div class="nav-sub proj-row">
                          <a href={href("/", g().id)} title={g().folder ?? g().org ?? g().name}>
                            <span class={`pdot p${g().color ?? 0}`} />
                            {g().name}
                          </a>
                          <span class="row-acts">
                            <button
                              type="button"
                              class="btn icon"
                              title={t("nav.rename")}
                              onClick={() => rename(g())}
                            >
                              <Icon name="pencil" />
                            </button>
                            <Show when={(registry()?.groups.length ?? 0) > 1}>
                              <button
                                type="button"
                                class="btn icon"
                                title={t("nav.merge")}
                                onClick={() => merge(g())}
                              >
                                <Icon name="layers" />
                              </button>
                            </Show>
                          </span>
                        </div>
                      )}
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
