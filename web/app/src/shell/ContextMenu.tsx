import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { state } from "../data";
import { projectName } from "../format";
import type { Project } from "../gen/Project";
import type { Session } from "../gen/Session";
import { t } from "../i18n";
import { href, navigate, project } from "../router";
import { contextOpen, setContextOpen, setNewProjectOpen } from "../ui";
import { Icon, Logo } from "./Icon";
import { currentGroup, currentProject, registry } from "./scope";

const dot = (p: Project) => `pdot p${p.color}`;

/** Whether the folder `path` is a project of the group `id`. */
const groupHas = (id: string, path: string): boolean =>
  !!registry()?.projects.some((p) => p.group === id && p.copies.some((c) => c.path === path));

/** Agents working and decisions waiting, as the small counters of the menu. */
function Stat(props: { sessions: Session[] }) {
  const running = () => props.sessions.filter((s) => s.state === "working").length;
  const waiting = () => props.sessions.filter((s) => s.state === "waiting").length;
  return (
    <span class="st-n">
      <Show when={waiting() > 0}>
        <span class="pa" title={t("ctx.waiting_n", { n: waiting() })} />
      </Show>
      <Show when={running() > 0}>
        <span class="pr" title={t("ctx.working_n", { n: running() })}>
          {running()}
        </span>
      </Show>
    </span>
  );
}

export function ContextMenu() {
  const [query, setQuery] = createSignal("");
  // A click anywhere else closes the menu.
  const onDown = (e: MouseEvent) => {
    if (contextOpen() && !(e.target as Element).closest(".ctx, .ctx-menu")) setContextOpen(false);
  };
  onMount(() => document.addEventListener("mousedown", onDown));
  onCleanup(() => document.removeEventListener("mousedown", onDown));
  const host = (p: Project) => state.hosts.find((h) => h.id === p.host) ?? state.hosts[0];
  const online = createMemo(() => state.hosts.filter((h) => h.online).length);
  const pick = (id: string) => {
    setContextOpen(false);
    navigate(location.pathname, { project: id });
  };

  return (
    <>
      <button
        class="ctx"
        type="button"
        aria-haspopup="menu"
        aria-expanded={contextOpen()}
        title={t("ctx.title")}
        onClick={() => setContextOpen(!contextOpen())}
      >
        <Show
          when={currentProject()}
          fallback={
            <span class="dots" classList={{ [`p${currentGroup()?.color ?? 0}`]: !!currentGroup() }}>
              <For each={state.projects}>{(p) => <span class={dot(p)} />}</For>
            </span>
          }
        >
          {(p) => <span class={dot(p())} />}
        </Show>
        <span class="name">
          <b>
            {currentProject()
              ? projectName(currentProject()?.id ?? "")
              : (currentGroup()?.name ?? t("ctx.all"))}
          </b>
          <small>
            {currentProject()
              ? [host(currentProject() as Project)?.name, currentProject()?.branch]
                  .filter(Boolean)
                  .join(" · ")
              : t("ctx.summary", { projects: state.projects.length, hosts: online() })}
          </small>
        </span>
        <Icon name="sel" />
      </button>
      <div class="ctx-menu" role="menu" hidden={!contextOpen()}>
        <input
          class="ctx-q"
          type="text"
          placeholder={t("ctx.filter")}
          aria-label={t("ctx.filter_aria")}
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <button
          type="button"
          role="menuitem"
          data-proj=""
          class={currentProject() || currentGroup() ? "" : "on"}
          onClick={() => pick("")}
        >
          <span class="dots">
            <For each={state.projects}>{(p) => <span class={dot(p)} />}</For>
          </span>
          <span class="l">
            <b>{t("ctx.all")}</b>
          </span>
          <Stat sessions={state.sessions} />
          <Show when={!currentProject() && !currentGroup()}>
            <Icon name="check" />
          </Show>
        </button>
        <For each={registry()?.groups ?? []}>
          {(g) => (
            <button
              type="button"
              role="menuitem"
              data-proj={g.id}
              class={currentGroup()?.id === g.id ? "on" : ""}
              hidden={!!query() && !g.name.toLowerCase().includes(query().toLowerCase())}
              onClick={() => pick(g.id)}
            >
              <span class={`pdot p${g.color ?? 0}`} />
              <span class="l">
                <b>{g.name}</b>
                <small>{t("ctx.group_n", { n: g.projects.length })}</small>
              </span>
              <Stat sessions={state.sessions.filter((s) => groupHas(g.id, s.project))} />
              <Show when={currentGroup()?.id === g.id}>
                <Icon name="check" />
              </Show>
            </button>
          )}
        </For>
        <For each={state.hosts}>
          {(h) => {
            const list = () => state.projects.filter((p) => p.host === h.id);
            return (
              <>
                <div class="ctx-h">
                  <span class="dot" classList={{ off: !h.online }} />
                  {h.name}
                  <small>{h.detail}</small>
                </div>
                <For each={list()} fallback={<div class="ctx-empty">{t("ctx.none")}</div>}>
                  {(p) => (
                    <button
                      type="button"
                      role="menuitem"
                      data-proj={p.id}
                      class={currentProject()?.id === p.id ? "on" : ""}
                      disabled={!h.online}
                      hidden={!!query() && !p.id.includes(query().toLowerCase())}
                      onClick={() => pick(p.id)}
                    >
                      <span class={dot(p)} />
                      <span class="l">
                        <b>{projectName(p.id)}</b>
                        <small>{p.path}</small>
                      </span>
                      <Show when={p.github}>
                        <Logo name="github" class="gh" />
                      </Show>
                      <Stat sessions={state.sessions.filter((s) => s.project === p.id)} />
                      <Show when={currentProject()?.id === p.id}>
                        <Icon name="check" />
                      </Show>
                      <a
                        class="ctx-open"
                        href={href("/code", p.id)}
                        title={t("ctx.open_project")}
                        onClick={() => setContextOpen(false)}
                      >
                        <Icon name="folder" />
                      </a>
                    </button>
                  )}
                </For>
              </>
            );
          }}
        </For>
        <div class="ctx-foot">
          <button
            type="button"
            onClick={() => {
              setContextOpen(false);
              setNewProjectOpen(true);
            }}
          >
            <Icon name="plus" />
            {t("nav.new_project")}
          </button>
          <a href={href("/systeme")} onClick={() => setContextOpen(false)}>
            <Icon name="server" />
            {t("ctx.hosts")}
          </a>
        </div>
      </div>
    </>
  );
}
