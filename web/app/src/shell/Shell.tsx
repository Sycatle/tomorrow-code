import {
  type Component,
  createEffect,
  lazy,
  Match,
  onCleanup,
  onMount,
  Show,
  Suspense,
  Switch,
} from "solid-js";
import { loadState, online, waiting, working } from "../data";
import { loadStrings, type Namespace, t } from "../i18n";
import { ALL_PAGES } from "../nav";
import View from "../pages/view/View";
import { pushOffered } from "../push";
import { navigate, path } from "../router";
import { cycleTheme } from "../theme";
import {
  keysOpen,
  newProjectOpen,
  paletteOpen,
  setContextOpen,
  setKeysOpen,
  setMoreOpen,
  setPaletteOpen,
} from "../ui";
import { Ask } from "./Ask";
import { Banners } from "./Banners";
import { setFavicon } from "./favicon";
import { KeyHelp } from "./KeyHelp";
import { MoreSheet } from "./MoreSheet";

import { Rail } from "./Rail";
import { TabBar } from "./TabBar";
import { Toasts } from "./Toasts";

const Palette = lazy(() => import("./Palette"));
const NewProject = lazy(() =>
  Promise.all([loadStrings("onboarding"), import("./NewProject")]).then(([, m]) => m),
);
const Stub = lazy(() => import("../pages/Stub"));
const PushOffer = lazy(() => import("./PushOffer"));
/** A lazy page: its code and its strings arrive together. */
const page = (ns: Namespace | Namespace[], load: () => Promise<{ default: Component }>) =>
  lazy(() => Promise.all([loadStrings(ns), load()]).then(([, m]) => m));
const Sessions = page("sessions", () => import("../pages/sessions/Sessions"));
const SessionPage = page("session", () => import("../pages/session/SessionPage"));
const Tickets = page(["tickets", "goals"], () => import("../pages/tickets/Tickets"));
const Capacite = page(["capacity", "onboarding"], () => import("../pages/capacite/Capacite"));
const Journal = page(["journal", "onboarding"], () => import("../pages/journal/Journal"));
const Artifacts = page([], () => import("../pages/artifacts/Artifacts"));
const Prs = page("prs", () => import("../pages/prs/Prs"));
const DeliveryPage = page("prs", () => import("../pages/delivery/Delivery"));
const ExtensionsPage = page("extensions", () => import("../pages/extensions/Extensions"));
const Reglages = page(["settings", "extensions", "goals"], () => import("../pages/reglages/Reglages"));
const Systeme = page(["system", "goals", "onboarding"], () => import("../pages/systeme/Systeme"));
const Nouvelle = page("newSession", () => import("../pages/nouvelle/Nouvelle"));
const Code = page("code", () => import("../pages/code/Code"));
const Objectifs = page(["goals", "onboarding"], () => import("../pages/objectifs/Objectifs"));
const Objectif = page("goals", () => import("../pages/objectif/Objectif"));

const typing = (el: EventTarget | null) =>
  el instanceof HTMLElement && (el.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName));

function useShortcuts() {
  let chord = 0;
  const onKey = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      setPaletteOpen(true);
      return;
    }
    if (e.key === "Escape") {
      setKeysOpen(false);
      setPaletteOpen(false);
      setMoreOpen(false);
      setContextOpen(false);
      return;
    }
    if (typing(e.target) || e.ctrlKey || e.metaKey || e.altKey) return;
    if (chord && Date.now() - chord < 800) {
      chord = 0;
      const page = ALL_PAGES.find((p) => p.key === e.key);
      if (page) {
        e.preventDefault();
        navigate(page.path);
      }
      return;
    }
    if (e.key === "?") {
      e.preventDefault();
      setKeysOpen(!keysOpen());
    } else if (e.key === "g") chord = Date.now();
    else if (e.key === "n") {
      e.preventDefault();
      navigate("/nouvelle");
    }
  };
  onMount(() => document.addEventListener("keydown", onKey));
  onCleanup(() => document.removeEventListener("keydown", onKey));
}

/** Living indicators: tab title, icon badge and favicon follow the waiting decisions and working agents. */
function useIndicators() {
  createEffect(() => {
    document.title = waiting() > 0 ? t("doc.title_waiting", { n: waiting() }) : t("app.name");
    const nav = navigator as Navigator & {
      setAppBadge?: (n?: number) => Promise<void>;
      clearAppBadge?: () => Promise<void>;
    };
    if (waiting() > 0) void nav.setAppBadge?.(waiting());
    else void nav.clearAppBadge?.();
  });
  createEffect(() => setFavicon(working() > 0));
  // Skeleton loading: the real layout stays, its blocks turn into shimmering placeholders until the first snapshot.
  createEffect(() => {
    document.body.classList.toggle("etat-chargement", loadState() === "loading");
    document.body.classList.toggle("etat-erreur", loadState() === "error");
    document.body.classList.toggle("offline", loadState() === "ready" && !online());
  });
}

export function Shell() {
  useShortcuts();
  useIndicators();
  return (
    <div class="app">
      <Rail />
      <div class="main">
        <Banners />
        <Show when={pushOffered()}>
          <Suspense>
            <PushOffer />
          </Suspense>
        </Show>
        <Suspense fallback={<main class="page" />}>
          <Switch fallback={<Stub />}>
            <Match when={path() === "/"}>
              <View />
            </Match>
            <Match when={path() === "/sessions"}>
              <Sessions />
            </Match>
            <Match when={path() === "/session"}>
              <SessionPage />
            </Match>
            <Match when={path() === "/tickets"}>
              <Tickets />
            </Match>
            <Match when={path() === "/capacite"}>
              <Capacite />
            </Match>
            <Match when={path() === "/journal"}>
              <Journal />
            </Match>
            <Match when={path() === "/artifacts"}>
              <Artifacts />
            </Match>
            <Match when={path() === "/pull-requests"}>
              <Prs />
            </Match>
            <Match when={path() === "/livraison"}>
              <DeliveryPage />
            </Match>
            <Match when={path() === "/extensions"}>
              <ExtensionsPage />
            </Match>
            <Match when={path() === "/reglages"}>
              <Reglages />
            </Match>
            <Match when={path() === "/systeme"}>
              <Systeme />
            </Match>
            <Match when={path() === "/nouvelle"}>
              <Nouvelle />
            </Match>
            <Match when={path() === "/code"}>
              <Code />
            </Match>
            <Match when={path() === "/objectifs"}>
              <Objectifs />
            </Match>
            <Match when={path() === "/objectif"}>
              <Objectif />
            </Match>
          </Switch>
        </Suspense>
        <TabBar />
      </div>
      <MoreSheet />
      <KeyHelp />
      <Show when={paletteOpen()}>
        <Palette />
      </Show>
      <Show when={newProjectOpen()}>
        <Suspense>
          <NewProject />
        </Suspense>
      </Show>
      <Ask />
      <Toasts />
    </div>
  );
}
