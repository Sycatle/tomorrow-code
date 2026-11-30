import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { state } from "../data";
import { locale, setLocale, t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { navigate } from "../router";
import { applyTheme, THEMES } from "../theme";
import { paletteOpen, setPaletteOpen, toast } from "../ui";

interface Entry {
  group: string;
  label: string;
  hint: string;
  run: () => void;
}

export default function Palette() {
  const [query, setQuery] = createSignal("");
  const [index, setIndex] = createSignal(0);
  const close = () => setPaletteOpen(false);
  let input: HTMLInputElement | undefined;

  const entries = createMemo<Entry[]>(() => [
    ...ALL_PAGES.filter((p) => p.id !== "new").map((p) => ({
      group: t("palette.go"),
      label: t(p.label),
      hint: p.key ? `g ${p.key}` : "",
      run: () => navigate(p.path),
    })),
    ...state.projects.map((p) => ({
      group: t("palette.projects"),
      label: p.id,
      hint: p.path,
      run: () => navigate("/", { project: p.id }),
    })),
    { group: t("palette.actions"), label: t("nav.new_session"), hint: "n", run: () => navigate("/nouvelle") },
    {
      group: t("palette.actions"),
      label: t("palette.pair"),
      hint: t("palette.pair_hint"),
      run: () => navigate("/systeme"),
    },
    ...THEMES.map((th) => ({
      group: t("palette.actions"),
      label: t("palette.theme", { name: t(`theme.${th}` as const) }),
      hint: "",
      run: () => applyTheme(th),
    })),
    {
      group: t("palette.actions"),
      label: t("palette.language", { name: locale() === "fr" ? "English" : "Français" }),
      hint: "",
      run: () => void setLocale(locale() === "fr" ? "en" : "fr"),
    },
    ...state.sessions.map((s) => ({
      group: t("palette.sessions"),
      label: s.title,
      hint: s.status,
      run: () => navigate(`/session?s=${s.id}`),
    })),
    ...state.accounts.map((a) => ({
      group: t("palette.accounts"),
      label: t("palette.switch_to", { name: a.name }),
      hint: `${a.provider} · ${a.plan}`,
      run: () => toast(t("palette.switched", { name: a.name })),
    })),
  ]);
  const results = createMemo(() => {
    const q = query().trim().toLowerCase();
    return q
      ? entries().filter((e) => `${e.label} ${e.hint} ${e.group}`.toLowerCase().includes(q))
      : entries();
  });
  createEffect(() => {
    if (paletteOpen()) {
      setQuery("");
      setIndex(0);
      queueMicrotask(() => input?.focus());
    }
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
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      setIndex((i) => (i + (ev.key === "ArrowDown" ? 1 : -1) + n) % Math.max(n, 1));
    } else if (ev.key === "Enter") {
      const e = results()[index()];
      if (e) choose(e);
    }
  };

  return (
    <div
      class="scrim"
      id="palette"
      hidden={!paletteOpen()}
      onClick={(e) => e.target === e.currentTarget && close()}
    >
      <div class="palette" role="dialog" aria-label={t("palette.aria")}>
        <input
          ref={input}
          type="text"
          placeholder={t("palette.placeholder")}
          aria-label={t("nav.search")}
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
          onKeyDown={onKey}
        />
        <ul role="listbox">
          <Show when={paletteOpen()}>
            <For each={results()} fallback={<li class="empty">{t("palette.empty")}</li>}>
              {(e, i) => (
                <>
                  <Show when={i() === 0 || results()[i() - 1]?.group !== e.group}>
                    <li class="grp">{e.group}</li>
                  </Show>
                  <li
                    class="opt"
                    role="option"
                    aria-selected={index() === i()}
                    onMouseMove={() => setIndex(i())}
                    onClick={() => choose(e)}
                  >
                    {e.label}
                    <small>{e.hint}</small>
                  </li>
                </>
              )}
            </For>
          </Show>
        </ul>
        <div class="foot">
          <span>
            <kbd>↑</kbd> <kbd>↓</kbd> {t("palette.nav")}
          </span>
          <span>
            <kbd>↵</kbd> {t("palette.open")}
          </span>
          <span>
            <kbd>Échap</kbd> {t("palette.close")}
          </span>
        </div>
      </div>
    </div>
  );
}
