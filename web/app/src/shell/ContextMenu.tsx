import { createMemo, createSignal, For, Show } from "solid-js";
import { state } from "../data";
import { t } from "../i18n";
import { href, navigate, project } from "../router";
import { contextOpen, setContextOpen } from "../ui";
import { GithubMark, Icon } from "./Icon";
import { currentProject } from "./scope";

const dotClass = (color: number) => `p${color}`;

export function ContextMenu() {
  const [query, setQuery] = createSignal("");
  const online = createMemo(() => state.hosts.filter((h) => h.online).length);
  const groups = createMemo(() =>
    state.hosts
      .map((host) => ({
        host,
        projects: state.projects.filter((p) => p.host === host.id && p.id.includes(query().toLowerCase())),
      }))
      .filter((g) => g.projects.length > 0 || !query()),
  );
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
        onClick={() => setContextOpen(!contextOpen())}
      >
        <span class="dots">
          <Show
            when={currentProject()}
            fallback={<For each={state.projects}>{(p) => <span class={`pdot ${dotClass(p.color)}`} />}</For>}
          >
            {(p) => <span class={`pdot ${dotClass(p().color)}`} />}
          </Show>
        </span>
        <span class="name">
          <b>{currentProject()?.id ?? t("ctx.all")}</b>
          <small>
            {currentProject()
              ? `${state.hosts.find((h) => h.id === currentProject()?.host)?.name ?? ""} · ${currentProject()?.branch}`
              : t("ctx.summary", { projects: state.projects.length, hosts: online() })}
          </small>
        </span>
        <Icon name="sel" />
      </button>
      <Show when={contextOpen()}>
        <div class="ctx-menu" role="menu">
          <input
            class="ctx-q"
            type="search"
            placeholder={t("ctx.filter")}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
            ref={(el) => queueMicrotask(() => el.focus())}
          />
          <button type="button" role="menuitem" classList={{ on: !project() }} onClick={() => pick("")}>
            <span class="l">
              <b>{t("ctx.all")}</b>
            </span>
            <Show when={!project()}>
              <Icon name="check" />
            </Show>
          </button>
          <For each={groups()} fallback={<div class="ctx-empty">{t("ctx.none")}</div>}>
            {(g) => (
              <>
                <div class="ctx-h">
                  <span class="dot" classList={{ off: !g.host.online }} />
                  {g.host.name}
                  <small>{g.host.detail}</small>
                </div>
                <For each={g.projects}>
                  {(p) => (
                    <button
                      type="button"
                      role="menuitem"
                      disabled={!g.host.online}
                      classList={{ on: project() === p.id }}
                      onClick={() => pick(p.id)}
                    >
                      <span class={`pdot ${dotClass(p.color)}`} />
                      <span class="l">
                        <b>{p.id}</b>
                        <small>{p.path}</small>
                      </span>
                      <Show when={p.github}>
                        <GithubMark />
                      </Show>
                      <Show when={project() === p.id}>
                        <Icon name="check" />
                      </Show>
                    </button>
                  )}
                </For>
              </>
            )}
          </For>
          <div class="ctx-foot">
            <button type="button">
              <Icon name="plus" />
              {t("ctx.new_project")}
            </button>
            <a href={href("/systeme")} onClick={() => setContextOpen(false)}>
              <Icon name="server" />
              {t("ctx.hosts")}
            </a>
          </div>
        </div>
      </Show>
    </>
  );
}
