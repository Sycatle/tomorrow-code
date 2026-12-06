import { createMemo, createResource, createRoot } from "solid-js";
import { state } from "../data";
import type { ProjectGroup } from "../gen/ProjectGroup";
import type { ProjectRegistry } from "../gen/ProjectRegistry";
import { project } from "../router";

async function loadRegistry(): Promise<ProjectRegistry | null> {
  try {
    const res = await fetch("/api/projects");
    return res.ok ? ((await res.json()) as ProjectRegistry) : null;
  } catch {
    return null;
  }
}

const derived = createRoot(() => {
  // The registry, read again when the projects of the Vue change or a group is changed.
  const [registry, { refetch }] = createResource(() => state.projects.length + 1, loadRegistry);
  const currentGroup = createMemo(() => registry()?.groups.find((g) => g.id === project()));
  /** The folders of the projects of the group in scope (the ids of the Vue) and its own folder. */
  const groupPaths = createMemo(() => {
    const group = currentGroup();
    if (!group) return null;
    const ids = new Set(group.projects);
    const paths = (registry()?.projects ?? [])
      .filter((p) => ids.has(p.id))
      .flatMap((p) => p.copies.map((c) => c.path));
    return new Set(group.folder ? [...paths, group.folder] : paths);
  });
  return { registry, refetch, currentGroup, groupPaths };
});

export const registry = derived.registry;
export const refetchRegistry = (): void => void derived.refetch();
export const currentGroup = derived.currentGroup;

/** The group of the project `id` of the Vue (its folder), if any. */
export const groupOf = (id: string): ProjectGroup | undefined => {
  const reg = registry();
  const p = reg?.projects.find((x) => x.id === id || x.copies.some((c) => c.path === id));
  return p?.group ? reg?.groups.find((g) => g.id === p.group) : undefined;
};

/** Keeps only what belongs to the project or group in scope; all projects when none is selected. */
export const inScope = (p: string | null | undefined): boolean =>
  !project() || p === project() || (!!p && !!derived.groupPaths()?.has(p));

const counts = createRoot(() => ({
  currentProject: createMemo(() => state.projects.find((p) => p.id === project())),
  waiting: createMemo(() => state.decisions.filter((d) => inScope(d.project)).length),
  working: createMemo(() => state.sessions.filter((s) => s.state === "working" && inScope(s.project)).length),
  goals: createMemo(() => state.objectives.filter((o) => o.done < o.total && inScope(o.project)).length),
}));

export const currentProject = counts.currentProject;
export const inScopeCounts = { waiting: counts.waiting, working: counts.working, goals: counts.goals };
