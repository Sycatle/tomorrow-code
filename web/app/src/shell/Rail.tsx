import { For, Show } from "solid-js";
import { state } from "../data";
import { t } from "../i18n";
import { BUILD, GLOBAL, GLOBAL_ONLY_IN_PROJECT, NEW_SESSION, type Page, PILOT } from "../nav";
import { href, path, project } from "../router";
import { cycleTheme } from "../theme";
import { setPaletteOpen } from "../ui";
import { ContextMenu } from "./ContextMenu";
import { Icon } from "./Icon";
import { Logo } from "./Logo";
import { currentProject, inScopeCounts } from "./scope";

const current = (page: Page) => (path() === page.path ? "page" : undefined);

function Link(props: { page: Page; right?: () => unknown }) {
  return (
    <a href={href(props.page.path)} aria-current={current(props.page)} title={t(props.page.label)}>
      <Icon name={props.page.icon} />
      <span class="txt">{t(props.page.label)}</span>
      {props.right?.() as never}
    </a>
  );
}

export function Rail() {
  const counts = inScopeCounts;
  const right = (page: Page) => {
    switch (page.id) {
      case "view":
        return () => <span class="count">{counts.waiting() || ""}</span>;
      case "goals":
        return () => <span class="nn">{counts.goals()}</span>;
      case "sessions":
        return () => (
          <Show when={counts.working() > 0}>
            <span class="rn">{counts.working()}</span>
          </Show>
        );
      default:
        return undefined;
    }
  };

  return (
    <aside class="rail">
      <div class="brand">
        <Logo />
      </div>
      <ContextMenu />
      <nav class="nav">
        <div class="nav-grp">{t("nav.pilot")}</div>
        <For each={PILOT}>{(p) => <Link page={p} right={right(p)} />}</For>
        <Show
          when={currentProject()}
          fallback={
            <>
              <div class="nav-grp">{t("nav.projects")}</div>
              <For each={state.projects}>
                {(p) => (
                  <a class="proj" href={href("/", p.id)} title={p.id}>
                    <span class={`pdot p${p.color}`} />
                    <span class="txt">{p.id}</span>
                    <Show when={state.decisions.some((d) => d.project === p.id)}>
                      <span class="pa" />
                    </Show>
                  </a>
                )}
              </For>
            </>
          }
        >
          <div class="nav-grp">{t("nav.build")}</div>
          <For each={BUILD}>{(p) => <Link page={p} />}</For>
          <div class="nav-grp">{t("nav.project")}</div>
          <a href={href("/journal")} aria-current={path() === "/journal" ? "page" : undefined}>
            <Icon name="history" />
            <span class="txt">{t("nav.project_journal")}</span>
          </a>
          <a href={href("/reglages")} aria-current={path() === "/reglages" ? "page" : undefined}>
            <Icon name="settings" />
            <span class="txt">{t("nav.project_settings")}</span>
          </a>
        </Show>
      </nav>
      <div class="rail-sys nav">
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
            title="Ctrl-K"
            onClick={() => setPaletteOpen(true)}
            style="flex:1"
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
    </aside>
  );
}
