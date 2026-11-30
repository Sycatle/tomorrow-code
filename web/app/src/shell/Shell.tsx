import { createEffect, lazy, onCleanup, onMount, Suspense } from "solid-js";
import { loadState, waiting, working } from "../data";
import { t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { navigate, path } from "../router";
import { cycleTheme } from "../theme";
import { setContextOpen, setMoreOpen, setPaletteOpen } from "../ui";
import { Banners } from "./Banners";
import { setFavicon } from "./favicon";
import { MoreSheet } from "./MoreSheet";
import { Palette } from "./Palette";
import { Rail } from "./Rail";
import { TabBar } from "./TabBar";
import { Toasts } from "./Toasts";

const Stub = lazy(() => import("../pages/Stub"));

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
      setPaletteOpen(false);
      setMoreOpen(false);
      setContextOpen(false);
      return;
    }
    if (typing(e.target) || e.ctrlKey || e.metaKey || e.altKey) return;
    if (chord && Date.now() - chord < 1000) {
      chord = 0;
      const page = ALL_PAGES.find((p) => p.key === e.key);
      if (page) {
        e.preventDefault();
        navigate(page.path);
      }
      return;
    }
    if (e.key === "g") chord = Date.now();
    else if (e.key === "n") {
      e.preventDefault();
      navigate("/nouvelle");
    } else if (e.key === "t" && e.shiftKey) cycleTheme();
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
}

export function Shell() {
  useShortcuts();
  useIndicators();
  return (
    <div class="app" classList={{ loading: loadState() === "loading" }}>
      <Rail />
      <main class="main" classList={{ offline: loadState() === "error" }}>
        <Banners />
        <Suspense
          fallback={
            <div class="page">
              <div class="skeleton">
                <i />
                <i />
                <i />
              </div>
            </div>
          }
        >
          <Stub />
        </Suspense>
      </main>
      <TabBar />
      <MoreSheet />
      <Palette />
      <Toasts />
      <span class="sr">{path()}</span>
    </div>
  );
}
