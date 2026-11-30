import { createMemo, createRoot } from "solid-js";
import { state } from "../data";
import { project } from "../router";

/** Keeps only what belongs to the project in scope; all projects when none is selected. */
export const inScope = (p: string | null | undefined): boolean => !project() || p === project();

const derived = createRoot(() => ({
  currentProject: createMemo(() => state.projects.find((p) => p.id === project())),
  waiting: createMemo(() => state.decisions.filter((d) => inScope(d.project)).length),
  working: createMemo(() => state.sessions.filter((s) => s.state === "working" && inScope(s.project)).length),
  goals: createMemo(() => state.objectives.filter((o) => o.done < o.total && inScope(o.project)).length),
}));

export const currentProject = derived.currentProject;
export const inScopeCounts = { waiting: derived.waiting, working: derived.working, goals: derived.goals };
