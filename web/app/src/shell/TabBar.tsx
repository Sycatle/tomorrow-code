import { Show } from "solid-js";
import { t } from "../i18n";
import { NEW_SESSION } from "../nav";
import { href, path } from "../router";
import { setMoreOpen } from "../ui";
import { Icon } from "./Icon";
import { inScopeCounts } from "./scope";

const cur = (p: string) => (path() === p ? "page" : undefined);

export function TabBar() {
  return (
    <nav class="tabbar" aria-label={t("nav.tabs_aria")}>
      <a class="tab" href={href("/")} aria-current={cur("/")}>
        <Icon name="dash" />
        {t("nav.view")}
        <Show when={inScopeCounts.waiting() > 0}>
          <span class="count">{inScopeCounts.waiting()}</span>
        </Show>
      </a>
      <a
        class="tab"
        href={href("/sessions")}
        aria-current={path() === "/sessions" || path() === "/session" ? "page" : undefined}
      >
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
      <button
        class="tab"
        type="button"
        style="border:0;background:none;font:inherit;font-size:11px"
        onClick={() => setMoreOpen(true)}
      >
        <Icon name="more" />
        {t("nav.more")}
      </button>
    </nav>
  );
}
