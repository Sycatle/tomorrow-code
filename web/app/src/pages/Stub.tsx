import { Match, Show, Switch } from "solid-js";
import { isEmpty, loadState } from "../data";
import { t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { path } from "../router";

/** Placeholder of the pages not built yet: title, the question the page answers, and the common states. */
export default function Stub() {
  const page = () => ALL_PAGES.find((p) => p.path === path());
  return (
    <div class="page">
      <header class="page-head">
        <div>
          <h1>{page() ? t(page()?.label ?? "nav.view") : t("page.missing")}</h1>
          <Show when={page()}>{(p) => <p>{t(p().question)}</p>}</Show>
        </div>
      </header>
      <Switch>
        <Match when={loadState() === "loading"}>
          <div class="skeleton" aria-label={t("state.loading")}>
            <i />
            <i />
            <i />
          </div>
        </Match>
        <Match when={isEmpty()}>
          <p class="muted">{t("state.empty")}</p>
        </Match>
        <Match when={true}>
          <p class="muted">{t("page.coming")}</p>
        </Match>
      </Switch>
    </div>
  );
}
