import { Show } from "solid-js";
import { t } from "../i18n";
import { NEW_SESSION, PILOT } from "../nav";
import { href, path } from "../router";
import { moreOpen, setMoreOpen } from "../ui";
import { Icon } from "./Icon";
import { inScopeCounts } from "./scope";

const cur = (p: string) => (path() === p ? "page" : undefined);

export function TabBar() {
  const view = PILOT[0];
  const sessions = PILOT[3];
  return (
    <nav class="tabbar" aria-label="Navigation">
      <a class="tab" href={href("/")} aria-current={cur("/")}>
        <Icon name={view?.icon ?? "dash"} />
        {t("nav.view")}
        <Show when={inScopeCounts.waiting() > 0}>
          <span class="count">{inScopeCounts.waiting()}</span>
        </Show>
      </a>
      <a class="tab" href={href(sessions?.path ?? "/sessions")} aria-current={cur("/sessions")}>
        <Icon name="layers" />
        {t("nav.sessions")}
      </a>
      <a class="tab new" href={href(NEW_SESSION.path)} aria-current={cur(NEW_SESSION.path)}>
        <span class="plus-box">
          <Icon name="plus" />
        </span>
        {t("nav.launch")}
      </a>
      <a class="tab" href={href("/journal")} aria-current={cur("/journal")}>
        <Icon name="history" />
        {t("nav.journal")}
      </a>
      <button class="tab" type="button" aria-expanded={moreOpen()} onClick={() => setMoreOpen(true)}>
        <Icon name="more" />
        {t("nav.more")}
      </button>
    </nav>
  );
}
