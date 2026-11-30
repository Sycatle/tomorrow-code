import { createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { HOUR, nowSecs } from "../../format";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";
import { labels, period, periods, setPeriod, summary } from "./period";

const lastVisit = Number(localStorage.getItem("tmrw.lastVisit") ?? 0);

export function PeriodMenu() {
  const [open, setOpen] = createSignal(false);
  const [hi, setHi] = createSignal(0);
  let root: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;

  const show = (on: boolean) => {
    setOpen(on);
    if (on)
      setHi(
        Math.max(
          0,
          periods().findIndex((p) => p.id === period()),
        ),
      );
  };
  const pick = (i: number) => {
    const p = periods()[i];
    if (!p) return;
    setPeriod(p.id);
    show(false);
    button?.focus();
  };
  const onDown = (e: MouseEvent) => {
    if (!root?.contains(e.target as Node)) show(false);
  };
  onMount(() => document.addEventListener("mousedown", onDown));
  onCleanup(() => document.removeEventListener("mousedown", onDown));

  const onKey = (e: KeyboardEvent) => {
    if (!open()) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        show(true);
      }
      return;
    }
    const n = periods().length;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setHi((i) => (i + (e.key === "ArrowDown" ? 1 : -1) + n) % n);
    } else if (e.key === "Enter") {
      e.preventDefault();
      pick(hi());
    } else if (/^[1-4]$/.test(e.key)) {
      e.preventDefault();
      pick(Number(e.key) - 1);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      show(false);
      button?.focus();
    }
  };

  const absent = () => (lastVisit > 0 ? Math.round((nowSecs() - lastVisit) / HOUR) : 18);

  return (
    <div class="per" ref={root} onKeyDown={onKey}>
      <button
        class="per-b"
        type="button"
        ref={button}
        aria-haspopup="listbox"
        aria-expanded={open()}
        onClick={() => show(!open())}
      >
        <Icon name="calendar" />
        <span class="l">
          <b>{summary() ? labels(summary() as NonNullable<ReturnType<typeof summary>>).seg : ""}</b>
          <small>{summary() ? labels(summary() as NonNullable<ReturnType<typeof summary>>).range : ""}</small>
        </span>
        <Icon name="down" class="chev" />
      </button>
      <div class="per-m" role="listbox" aria-label={t("per.aria")} hidden={!open()}>
        <For each={periods()}>
          {(p, i) => {
            const l = () => labels(p);
            return (
              <>
                <Show when={i() === 2}>
                  <div class="sep" />
                </Show>
                <div
                  class="o"
                  classList={{ hi: hi() === i() }}
                  role="option"
                  tabindex="-1"
                  aria-selected={period() === p.id}
                  onMouseMove={() => setHi(i())}
                  onClick={() => pick(i())}
                >
                  <Icon name={p.id === "since_visit" ? "history" : "calendar"} />
                  <span class="l">
                    <b>
                      {l().seg}
                      <Show when={p.id === "since_visit"}>
                        <span class="nw">{t("per.absence", { h: absent() })}</span>
                      </Show>
                    </b>
                    <small>
                      {l().range} · {l().sum}
                    </small>
                  </span>
                  <kbd>{i() + 1}</kbd>
                  <Show when={period() === p.id} fallback={<span class="ck" />}>
                    <Icon name="check" class="ck" />
                  </Show>
                </div>
              </>
            );
          }}
        </For>
        <div class="ft">{t("per.footer")}</div>
      </div>
    </div>
  );
}
