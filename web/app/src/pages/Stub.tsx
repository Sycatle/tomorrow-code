import { Show } from "solid-js";
import { isEmpty } from "../data";
import { t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { path } from "../router";

/** Placeholder of the pages not built yet: title, the question the page answers, and the empty state. */
export default function Stub() {
  const page = () => ALL_PAGES.find((p) => p.path === path());
  return (
    <main class="page">
      <header class="page-head">
        <div>
          <h1>{page() ? t(page()?.label ?? "nav.view") : t("page.missing")}</h1>
          <Show when={page()}>{(p) => <p>{t(p().question)}</p>}</Show>
        </div>
      </header>
      <div class="box">
        <div class="calm">
          <span>{isEmpty() ? t("state.empty") : t("page.coming")}</span>
        </div>
      </div>
    </main>
  );
}
