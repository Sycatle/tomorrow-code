import {
  createEffect,
  createMemo,
  createSignal,
  For,
  lazy,
  on,
  onCleanup,
  onMount,
  Show,
  Suspense,
} from "solid-js";
import { send } from "../../data";
import { progressGauge, progressWaits } from "../../format";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { SessionState } from "../../gen/SessionState";
import { t } from "../../i18n";
import { Lazy } from "../../lazy";
import { NEW_SESSION } from "../../nav";
import { href, param } from "../../router";
import { Icon } from "../../shell/Icon";
import { setSessionCommands, toast } from "../../ui";
import { Resume } from "../shared/Resume";
import { AskForm } from "./AskForm";
import { Queued, SessionComposer, Team } from "./Dock";
import { exitSession } from "./exit";
import { exportSession } from "./exportText";
import { ExitCard, Masthead, TurnView } from "./Feed";
import { type Overlay, Overlays } from "./Inspect";
import { Panel } from "./Panel";
import { PermissionCard } from "./PermissionCard";
import { diffOpen, panelAsk, previewPath, setDiffOpen, setPreviewPath } from "./previewState";
import { askRename } from "./rename";
import { createSessionDetail } from "./store";
import "./session.css";

const ST: Record<SessionState, string> = {
  waiting: "att",
  working: "run",
  queued: "wait",
  paused: "pause",
  done: "ok",
  failed: "bad",
};
const PANEL_KEY = "tmrw-panel";
const DiffSheet = lazy(() => import("./DiffSheet").then((m) => ({ default: m.DiffSheet })));
const Preview = lazy(() => import("./Preview"));

/** The share of the budget spent, once it is worth showing: from 50 %. */
const budgetShown = (pct: number | null) => (pct !== null && pct >= 50 ? pct : null);
/** Amber from 85 %, red from 100 %, as the footer of the TUI. */
const budgetClass = (pct: number) => (pct >= 100 ? "bad" : pct >= 85 ? "warn" : "");

export default function SessionPage() {
  const session = createSessionDetail(() => param("s") ?? "");
  onCleanup(() => session.dispose());
  const d = () => session.detail();
  createEffect(() =>
    setSessionCommands(d()?.commands.map((c) => ({ name: c.name, summary: c.summary })) ?? []),
  );
  onCleanup(() => setSessionCommands([]));

  const [panelOpen, setPanelOpen] = createSignal(
    (() => {
      try {
        return innerWidth >= 1280 && localStorage.getItem(PANEL_KEY) !== "0";
      } catch {
        return innerWidth >= 1280;
      }
    })(),
  );
  const setPanel = (open: boolean) => {
    setPanelOpen(open);
    try {
      localStorage.setItem(PANEL_KEY, open ? "1" : "0");
    } catch {}
  };

  createEffect(on(panelAsk, (n) => n > 0 && setPanel(true), { defer: true }));

  // The tab bar gives way to the input on this page (mockup rule on `body[data-page="session"]`).
  onMount(() => {
    document.body.dataset.page = "session";
    onCleanup(() => delete document.body.dataset.page);
  });

  // Follow the stream while the reader is at the bottom; leave the scroll alone otherwise.
  let feed: HTMLDivElement | undefined;
  let stick = true;
  const onScroll = () => {
    if (feed) stick = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 120;
  };
  const turnsKey = createMemo(() =>
    d() ? JSON.stringify([d()?.turns.length, d()?.turns.at(-1)?.blocks.length, d()?.waiting?.what]) : "",
  );
  createEffect(
    on(turnsKey, () => queueMicrotask(() => stick && feed && (feed.scrollTop = feed.scrollHeight))),
  );

  const [overlay, setOverlay] = createSignal<Overlay | null>(null);
  let lastEsc = 0;
  const onKey = (e: KeyboardEvent) => {
    if (overlay()) return;
    const el = e.target as HTMLElement;
    if (
      ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName) ||
      el.isContentEditable ||
      e.ctrlKey ||
      e.metaKey
    )
      return;
    if (e.key === "p") setPanel(!panelOpen());
    else if (e.key === "o") setOverlay("inspect");
    else if (e.key === "t") setOverlay("plan");
    else if (e.key === "Escape" && d()?.head.state === "working") interrupt();
    else if (e.key === "Escape") {
      if (e.timeStamp - lastEsc < 600) setOverlay("rewind");
      lastEsc = e.timeStamp;
    }
  };
  onMount(() => document.addEventListener("keydown", onKey));
  onCleanup(() => document.removeEventListener("keydown", onKey));

  const [picked, setPicked] = createSignal("");
  const grabSelection = () => setPicked(window.getSelection()?.toString().trim() ?? "");
  const pin = () => {
    const id = d()?.head.id;
    if (!id || !picked()) return;
    void send({ cmd: "session", session: id, command: { type: "pin", text: picked() } });
    toast(t("session.pinned"));
    window.getSelection()?.removeAllRanges();
    setPicked("");
  };
  const interrupt = () => {
    const id = d()?.head.id;
    if (!id) return;
    void send({ cmd: "session", session: id, command: { type: "interrupt" } });
    toast(t("session.t.interrupted"));
  };
  const undoTurn = () => {
    const id = d()?.head.id;
    if (!id) return;
    void send({ cmd: "session", session: id, command: { type: "undo" } });
    toast(t("session.t.undone"));
  };

  const [menu, setMenu] = createSignal(false);
  const closeMenu = (e: MouseEvent) => {
    if (!(e.target as Element).closest(".s-more")) setMenu(false);
  };
  onMount(() => document.addEventListener("click", closeMenu));
  onCleanup(() => document.removeEventListener("click", closeMenu));
  /** The header actions without an icon: buttons on a wide screen, the "…" menu on a phone. */
  const actions = (detail: SessionDetail) => [
    { label: t("session.insp.btn"), title: t("session.insp.title"), run: () => setOverlay("inspect") },
    { label: t("session.review.btn"), title: t("session.review.title"), run: () => setOverlay("review") },
    { label: t("session.export"), title: t("session.export_title"), run: () => exportSession(detail) },
    { label: t("session.exit"), title: t("session.exit_title"), run: () => exitSession(detail) },
  ];

  return (
    <>
      <div class="pg-session" style="display:contents">
        <Show
          when={d()}
          fallback={
            <main class="page">
              <Show
                when={session.load() === "loading"}
                fallback={
                  <div class="box">
                    <div class="calm">
                      <span>{session.load() === "missing" ? t("session.missing") : t("state.error")}</span>
                    </div>
                  </div>
                }
              >
                <div class="box" style="min-height:64px" />
                <div class="box" style="min-height:160px;margin-top:12px" />
              </Show>
            </main>
          }
        >
          {(detail) => (
            <div class="sess" classList={{ "with-panel": panelOpen() }}>
              <div class="s-col">
                <header class="s-head">
                  <div class="s-title">
                    <a class="btn ghost icon" href={href("/")} title={t("nav.view")}>
                      <Icon name="left" />
                    </a>
                    <span class={`st ${ST[detail().head.state]}`} />
                    <h1
                      title={t("session.rename_title")}
                      onDblClick={() => askRename(detail().head.id, detail().head.title)}
                    >
                      {detail().head.title}
                    </h1>
                    <span class="s-acts">
                      <a class="btn" href={href(NEW_SESSION.path)} title={t("session.new_title")}>
                        <Icon name="plus" />
                        <span class="txt-sm">{t("session.new")}</span>
                      </a>
                      <button class="btn" type="button" title={t("session.undo_title")} onClick={undoTurn}>
                        <Icon name="undo" />
                        <span class="txt-sm">{t("session.undo")}</span>
                      </button>
                    </span>
                    <button
                      class="btn"
                      type="button"
                      title={t("session.stop_title")}
                      disabled={detail().head.state !== "working"}
                      onClick={interrupt}
                    >
                      <Icon name="stop" />
                      <span class="txt-sm">{t("session.stop")}</span>
                    </button>
                    <span class="s-acts">
                      <For each={actions(detail())}>
                        {(a) => (
                          <button class="btn" type="button" title={a.title} onClick={a.run}>
                            <span class="txt-sm">{a.label}</span>
                          </button>
                        )}
                      </For>
                    </span>
                    <span class="s-more">
                      <button
                        class="btn icon"
                        type="button"
                        aria-haspopup="menu"
                        aria-expanded={menu()}
                        title={t("session.more")}
                        onClick={() => setMenu(!menu())}
                      >
                        <Icon name="more" />
                      </button>
                      <div class="s-dd" role="menu" hidden={!menu()} onClick={() => setMenu(false)}>
                        <a role="menuitem" href={href(NEW_SESSION.path)}>
                          {t("session.new")}
                        </a>
                        <button role="menuitem" type="button" onClick={undoTurn}>
                          {t("session.undo")}
                        </button>
                        <For each={actions(detail())}>
                          {(a) => (
                            <button role="menuitem" type="button" onClick={a.run}>
                              {a.label}
                            </button>
                          )}
                        </For>
                      </div>
                    </span>
                    <button
                      class="btn icon"
                      type="button"
                      title={t("session.panel_btn")}
                      onClick={() => setPanel(!panelOpen())}
                    >
                      <Icon name="panel" />
                    </button>
                  </div>
                  <Show when={detail().progress}>
                    {(p) => (
                      <p class="s-progress">
                        <span class="muted">{progressGauge(p())}</span>
                        <Show when={progressGauge(p())}> · </Show>
                        <span classList={{ muted: p().waiting === 0 }}>
                          {p().waiting > 0 ? <b>{progressWaits(p())}</b> : progressWaits(p())}
                        </span>
                      </p>
                    )}
                  </Show>
                  <div class="s-meta">
                    <span class="tag mono">
                      <Icon name="branch" />
                      {detail().head.branch}
                    </span>
                    <span class="tag mono hide-m">{detail().head.project}</span>
                    <Show when={detail().head.ticket}>
                      <a class="tag mono hide-m" href={href("/tickets")} style="text-decoration:none">
                        {detail().head.ticket}
                      </a>
                    </Show>
                    <span class="sb">
                      <span>
                        {t("session.context_pct")} <b>{detail().head.context_pct} %</b>
                      </span>
                      <span>
                        {t("session.cache_pct")} <b>{detail().head.cache_pct} %</b>
                      </span>
                      <span>
                        {t("session.cost")} <b>{detail().head.cost}</b>
                        <Show when={budgetShown(detail().head.budget_pct)}>
                          {(pct) => (
                            <>
                              {" · "}
                              <b class={budgetClass(pct())}>{pct()} %</b> {t("session.budget")}
                            </>
                          )}
                        </Show>
                      </span>
                    </span>
                  </div>
                </header>

                <div class="feed" ref={feed} onScroll={onScroll} onMouseUp={grabSelection}>
                  <Masthead d={detail()} />
                  <Show when={detail().head.state === "done" || detail().head.state === "failed"}>
                    <ExitCard d={detail()} />
                  </Show>
                  <Show when={detail().turns.length === 0}>
                    <Resume
                      project={detail().head.project}
                      checkout={detail().checkout}
                      exclude={detail().head.id}
                    />
                  </Show>
                  <For each={detail().turns}>
                    {(turn, i) => {
                      const view = (
                        <TurnView
                          turn={turn}
                          session={detail().head.id}
                          project={detail().head.project}
                          last={i() === detail().turns.length - 1}
                          waiting={detail().waiting}
                          back={detail().turns.length - i()}
                        />
                      );
                      // Older turns are built when scrolled to: a long session opens on its last turns.
                      return i() < detail().turns.length - 2 ? <Lazy height={420}>{view}</Lazy> : view;
                    }}
                  </For>
                  <Queued d={detail()} />
                </div>

                <Show when={picked()}>
                  <button class="btn pin-sel" type="button" onClick={pin}>
                    {t("session.pin")}
                  </button>
                </Show>
                <div class="dock">
                  <div class="dock-in">
                    <Team team={detail().team} />
                    <PermissionCard d={detail()} />
                    <AskForm d={detail()} />
                    <SessionComposer d={detail()} />
                  </div>
                </div>
              </div>
              <Show when={panelOpen()}>
                <div class="panel-veil" onClick={() => setPanel(false)} />
              </Show>
              <Panel d={detail()} open={panelOpen()} onClose={() => setPanel(false)} />
            </div>
          )}
        </Show>
      </div>
      <Show when={d()}>{(detail) => <Overlays d={detail()} mode={overlay()} onMode={setOverlay} />}</Show>
      <Show when={diffOpen() && d()}>
        {(detail) => (
          <Suspense>
            <DiffSheet d={detail()} onClose={() => setDiffOpen(false)} />
          </Suspense>
        )}
      </Show>
      <Show when={previewPath()}>
        {(path) => (
          <Suspense>
            <Preview path={path()} onClose={() => setPreviewPath(null)} />
          </Suspense>
        )}
      </Show>
    </>
  );
}
