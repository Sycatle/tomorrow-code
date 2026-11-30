import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { state } from "../data";
import { locale, setLocale, t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { navigate } from "../router";
import { cycleTheme } from "../theme";
import { paletteOpen, setPaletteOpen, toast } from "../ui";
import { Icon } from "./Icon";
import type { IconName } from "./icons";

interface Entry {
  group: string;
  label: string;
  icon: IconName;
  run: () => void;
}

export function Palette() {
  const [query, setQuery] = createSignal("");
  const [index, setIndex] = createSignal(0);
  const close = () => setPaletteOpen(false);

  const entries = createMemo<Entry[]>(() => [
    ...ALL_PAGES.map((p) => ({
      group: t("palette.pages"),
      label: t(p.label),
      icon: p.icon,
      run: () => navigate(p.path),
    })),
    ...state.projects.map((p) => ({
      group: t("palette.projects"),
      label: p.id,
      icon: "folder" as const,
      run: () => navigate("/", { project: p.id }),
    })),
    {
      group: t("palette.actions"),
      label: t("nav.new_session"),
      icon: "plus",
      run: () => navigate("/nouvelle"),
    },
    { group: t("palette.actions"), label: t("nav.theme"), icon: "contrast", run: cycleTheme },
    {
      group: t("palette.actions"),
      label: `${t("nav.language")} · ${locale() === "fr" ? "English" : "Français"}`,
      icon: "more",
      run: () => void setLocale(locale() === "fr" ? "en" : "fr"),
    },
    ...state.sessions.slice(0, 200).map((s) => ({
      group: t("palette.sessions"),
      label: s.title,
      icon: "layers" as const,
      run: () => navigate(`/sessions?s=${s.id}`),
    })),
    ...state.accounts.map((a) => ({
      group: t("palette.accounts"),
      label: t("palette.switch_to", { name: a.name }),
      icon: "gauge" as const,
      run: () => toast(t("palette.switched", { name: a.name })),
    })),
  ]);
  const results = createMemo(() => {
    const q = query().trim().toLowerCase();
    return (q ? entries().filter((e) => e.label.toLowerCase().includes(q)) : entries().slice(0, 14)).slice(
      0,
      40,
    );
  });
  createEffect(() => {
    results();
    setIndex(0);
  });

  const choose = (e: Entry) => {
    close();
    e.run();
  };
  const onKey = (ev: KeyboardEvent) => {
    const n = results().length;
    if (ev.key === "Escape") close();
    else if (ev.key === "ArrowDown") {
      ev.preventDefault();
      setIndex((i) => (i + 1) % Math.max(n, 1));
    } else if (ev.key === "ArrowUp") {
      ev.preventDefault();
      setIndex((i) => (i - 1 + n) % Math.max(n, 1));
    } else if (ev.key === "Enter") {
      const e = results()[index()];
      if (e) choose(e);
    }
  };

  return (
    <Show when={paletteOpen()}>
      <div class="scrim" onClick={close}>
        <div
          class="palette"
          role="dialog"
          aria-modal="true"
          onClick={(e) => e.stopPropagation()}
          onKeyDown={onKey}
        >
          <input
            type="text"
            placeholder={t("palette.placeholder")}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
            ref={(el) => queueMicrotask(() => el.focus())}
            aria-label={t("nav.search")}
          />
          <div class="results" role="listbox">
            <For each={results()} fallback={<div class="ctx-empty">{t("palette.empty")}</div>}>
              {(e, i) => (
                <>
                  <Show when={i() === 0 || results()[i() - 1]?.group !== e.group}>
                    <div class="nav-grp">{e.group}</div>
                  </Show>
                  <button
                    type="button"
                    role="option"
                    aria-selected={index() === i()}
                    classList={{ on: index() === i() }}
                    onMouseMove={() => setIndex(i())}
                    onClick={() => choose(e)}
                  >
                    <Icon name={e.icon} />
                    {e.label}
                  </button>
                </>
              )}
            </For>
          </div>
        </div>
      </div>
    </Show>
  );
}
