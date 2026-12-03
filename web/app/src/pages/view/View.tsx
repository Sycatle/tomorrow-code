import { createMemo, lazy, Show, Suspense } from "solid-js";
import { isEmpty, state } from "../../data";
import { loadStrings, t } from "../../i18n";
import { Lazy } from "../../lazy";
import { navigate, project } from "../../router";
import { Icon } from "../../shell/Icon";
import { Composer } from "./Composer";

import { Kpis } from "./Kpis";
import { openDecision } from "./openDecision";
import { PeriodMenu } from "./PeriodMenu";
import { PilotSwitch } from "./PilotSwitch";
import { labels, summary } from "./period";
import { Bulk, Queue } from "./Queue";
import "./view.css";

const Drawer = lazy(() => import("./Drawer"));
const Planned = lazy(() => import("../shared/Routines").then((m) => ({ default: m.Planned })));
const Work = lazy(() => import("./Work").then((m) => ({ default: m.Work })));
const Accounts = lazy(() => import("./Side").then((m) => ({ default: m.Accounts })));
const Feed = lazy(() => import("./Side").then((m) => ({ default: m.Feed })));
const Welcome = lazy(() => Promise.all([loadStrings("onboarding"), import("./Welcome")]).then(([, m]) => m));

export default function View() {
  const scoped = createMemo(() => state.projects.find((p) => p.id === project()));
  const sub = () => (summary() ? labels(summary() as NonNullable<ReturnType<typeof summary>>) : null);
  return (
    <main class="page pg-view">
      <header class="page-head">
        <div>
          <h1>{sub()?.title ?? t("per.today.title")}</h1>
          <p class="head-sub">
            <span>{sub()?.sub ?? ""}</span>
            <Show when={scoped()}>
              {(p) => (
                <span class="scope">
                  <span class={`pdot p${p().color}`} />
                  {p().id}
                  <button type="button" title={t("ctx.all")} onClick={() => navigate("/", { project: "" })}>
                    <Icon name="x" />
                  </button>
                </span>
              )}
            </Show>
          </p>
        </div>
        <div class="actions">
          <PeriodMenu />
          <PilotSwitch />
        </div>
      </header>
      <Show
        when={!isEmpty()}
        fallback={
          <Suspense>
            <Welcome />
          </Suspense>
        }
      >
        <Composer />
        <Kpis />
        <div class="grid">
          <div>
            <Queue />
            <Lazy height={300}>
              <Work />
            </Lazy>
          </div>
          <aside>
            <Planned />
            <Lazy height={260}>
              <Accounts />
            </Lazy>
            <Lazy height={320}>
              <Feed />
            </Lazy>
          </aside>
        </div>
        <Bulk />
        <Show when={openDecision()}>
          <Drawer />
        </Show>
      </Show>
    </main>
  );
}
