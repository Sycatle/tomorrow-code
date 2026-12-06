import {
  createMemo,
  createResource,
  createSignal,
  For,
  Match,
  onCleanup,
  onMount,
  Show,
  Switch,
} from "solid-js";
import { send, state } from "../data";
import type { Discovery } from "../gen/Discovery";
import type { ProjectRegistry } from "../gen/ProjectRegistry";
import { t } from "../i18n";
import { setNewProjectOpen, toast } from "../ui";
import { Icon, Logo } from "./Icon";
import { currentGroup } from "./scope";

type Tab = "new" | "open" | "clone";
const TABS: Tab[] = ["new", "open", "clone"];

/** The folders of the workspace and the repositories to clone: those of the org of `group` when it has one. */
async function discover([host, group]: [string, string]): Promise<Discovery | null> {
  const linked = group ? `&group=${encodeURIComponent(group)}` : "";
  const res = await fetch(`/api/discover?host=${encodeURIComponent(host)}${linked}`);
  return res.ok ? ((await res.json()) as Discovery) : null;
}

async function groups(): Promise<ProjectRegistry["groups"]> {
  const res = await fetch("/api/projects").catch(() => null);
  return res?.ok ? ((await res.json()) as ProjectRegistry).groups : [];
}

/** The three ways to add a project: a new folder in the workspace, an existing folder, a repository to clone. */
export default function NewProject() {
  const online = () => state.hosts.filter((h) => h.online);
  const [host, setHost] = createSignal(online()[0]?.id ?? state.hosts[0]?.id ?? "");
  const [known] = createResource(groups);
  // The group in scope by default: its folder, its org.
  const [group, setGroup] = createSignal(currentGroup()?.id ?? "");
  const linked = () => (known()?.find((g) => g.id === group())?.org ? group() : "");
  const [found] = createResource((): [string, string] => [host(), linked()], discover);
  const [tab, setTab] = createSignal<Tab>("new");
  const [pick, setPick] = createSignal(0);
  const [name, setName] = createSignal("mon-projet");
  const [git, setGit] = createSignal(true);
  // In a group linked to an org, the new project gets its private repository there.
  const [github, setGithub] = createSignal(!!currentGroup()?.org);
  const [claudeMd, setClaudeMd] = createSignal(true);
  const [folder, setFolder] = createSignal<string | null>(null);
  const [repo, setRepo] = createSignal<string | null>(null);
  let root!: HTMLDivElement;

  const slug = () => name().trim().replace(/\s+/g, "-").toLowerCase() || "mon-projet";
  const workspace = () =>
    known()?.find((g) => g.id === group())?.folder ?? found()?.workspace ?? "~/Workspace";
  const owner = () =>
    known()?.find((g) => g.id === group())?.org ??
    state.projects.find((p) => p.repo)?.repo?.split("/")[0] ??
    "";
  const folders = () => found()?.folders ?? [];
  const repos = () => found()?.repos ?? [];
  const folderValue = () => folder() ?? folders()[pick()]?.path ?? "";
  const repoValue = () => repo() ?? repos()[pick()] ?? repos()[0] ?? "";
  const close = () => setNewProjectOpen(false);
  const select = (next: Tab) => {
    setTab(next);
    setPick(0);
    setFolder(null);
    setRepo(null);
  };

  const go = async () => {
    const g = group() || null;
    const project =
      tab() === "new"
        ? {
            source: "create" as const,
            name: slug(),
            git: git(),
            github: github(),
            claude_md: claudeMd(),
            group: g,
          }
        : tab() === "open"
          ? { source: "open" as const, path: folderValue(), group: g }
          : { source: "clone" as const, repo: repoValue(), group: g };
    if (!(await send({ cmd: "add_project", host: host(), project }))) return;
    toast(t(tab() === "clone" ? "np.cloning" : "np.added"), { ms: 3500 });
    close();
  };

  const keys = (e: KeyboardEvent) => e.key === "Escape" && close();
  onMount(() => {
    document.addEventListener("keydown", keys);
    root.querySelector("input")?.focus();
  });
  onCleanup(() => document.removeEventListener("keydown", keys));

  const goLabel = createMemo(() => t(`np.go_${tab()}` as const));

  return (
    <div class="scrim" ref={root} onClick={(e) => e.target === e.currentTarget && close()}>
      <div class="modal np" role="dialog" aria-label={t("np.title")}>
        <div class="np-h">
          <b>{t("np.title")}</b>
          <button class="btn ghost icon sm" type="button" title={t("np.close")} onClick={close}>
            <Icon name="x" />
          </button>
        </div>
        <div class="seg np-tabs" role="tablist">
          <For each={TABS}>
            {(k) => (
              <button type="button" aria-pressed={tab() === k} onClick={() => select(k)}>
                {t(`np.${k}` as const)}
              </button>
            )}
          </For>
        </div>
        <div class="np-b">
          <Switch>
            <Match when={tab() === "new"}>
              <label class="fld">
                <span>{t("np.name")}</span>
                <input
                  class="input"
                  value={name()}
                  spellcheck={false}
                  onInput={(e) => setName(e.currentTarget.value)}
                />
              </label>
              <p class="np-path mono">
                {workspace()}/{slug()}
              </p>
              <label class="np-opt">
                <input type="checkbox" checked={git()} onChange={(e) => setGit(e.currentTarget.checked)} />{" "}
                {t("np.init_git")}
              </label>
              <label class="np-opt">
                <input
                  type="checkbox"
                  checked={github()}
                  onChange={(e) => setGithub(e.currentTarget.checked)}
                />{" "}
                {t("np.create_gh")}{" "}
                <span class="muted">
                  {t("np.gh_note", { repo: `${owner() ? `${owner()}/` : ""}${slug()}` })}
                </span>
              </label>
              <label class="np-opt">
                <input
                  type="checkbox"
                  checked={claudeMd()}
                  onChange={(e) => setClaudeMd(e.currentTarget.checked)}
                />{" "}
                {t("np.claude_md")}
              </label>
              <p class="np-hint">{t("np.ws_hint")}</p>
            </Match>
            <Match when={tab() === "open"}>
              <label class="fld">
                <span>{t("np.folder")}</span>
                <input
                  class="input mono"
                  value={folderValue()}
                  spellcheck={false}
                  onInput={(e) => setFolder(e.currentTarget.value)}
                />
              </label>
              <div class="np-list">
                <For each={folders()}>
                  {(f, i) => (
                    <button
                      type="button"
                      class={i() === pick() && folder() === null ? "on" : ""}
                      onClick={() => {
                        setPick(i());
                        setFolder(null);
                      }}
                    >
                      <Icon name="folder" />
                      <span class="mono">{f.path}</span>
                    </button>
                  )}
                </For>
              </div>
              <Show when={folders()[pick()] && folder() === null}>
                <div class="label">{t("np.detected")}</div>
                <ul class="np-det">
                  <For each={folders()[pick()]?.detected}>
                    {(d) => (
                      <li class={d.ok ? "ok" : "muted"}>
                        <Icon name={d.ok ? "check" : "minus"} />
                        {d.text}
                      </li>
                    )}
                  </For>
                </ul>
              </Show>
            </Match>
            <Match when={tab() === "clone"}>
              <label class="fld">
                <span>{t("np.repo")}</span>
                <input
                  class="input mono"
                  value={repoValue()}
                  spellcheck={false}
                  onInput={(e) => setRepo(e.currentTarget.value)}
                />
              </label>
              <div class="np-list">
                <For each={repos()}>
                  {(r, i) => (
                    <button
                      type="button"
                      class={i() === pick() && repo() === null ? "on" : ""}
                      title={linked() ? t("np.clone_now") : r}
                      onClick={() => {
                        setPick(i());
                        setRepo(null);
                        // A repository of the org of the group is cloned in one click.
                        if (linked()) void go();
                      }}
                    >
                      <Logo name="github" />
                      <span class="mono">{r}</span>
                    </button>
                  )}
                </For>
              </div>
              <p class="np-path mono">
                {workspace()}/{repoValue().split("/")[1] ?? repoValue()}
              </p>
            </Match>
          </Switch>
        </div>
        <div class="np-f">
          <label class="np-host">
            {t("np.host")}{" "}
            <select value={host()} onChange={(e) => setHost(e.currentTarget.value)}>
              <For each={online()}>{(h) => <option value={h.id}>{h.name}</option>}</For>
            </select>
          </label>
          <Show when={(known()?.length ?? 0) > 0}>
            <label class="np-host">
              {t("np.group")}{" "}
              <select
                value={group()}
                onChange={(e) => {
                  setGroup(e.currentTarget.value);
                  setGithub(!!known()?.find((g) => g.id === e.currentTarget.value)?.org);
                  setPick(0);
                  setRepo(null);
                }}
              >
                <option value="">{t("np.no_group")}</option>
                <For each={known()}>{(g) => <option value={g.id}>{g.name}</option>}</For>
              </select>
            </label>
          </Show>
          <span class="sp" />
          <button class="btn ghost" type="button" onClick={close}>
            {t("np.cancel")}
          </button>
          <button class="btn primary" type="button" disabled={!host()} onClick={go}>
            {goLabel()}
          </button>
        </div>
      </div>
    </div>
  );
}
