import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { send, state } from "../../data";
import {
  flashed,
  heldCount,
  isLeaving,
  queue,
  releaseHeld,
  resolve,
  SIMPLE_KINDS,
  setReading,
  settle,
  snooze,
} from "../../decisions";
import { estimate } from "../../format";
import type { Decision } from "../../gen/Decision";
import { t } from "../../i18n";
import type { Key } from "../../i18n/fr";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";
import { openDecision, setOpenDecision } from "./Drawer";

const ROW = 61;
const TOP_DESKTOP = 7;
const TOP_PHONE = 5;
const BOUND_ROWS = 8;
const OVERSCAN = 4;
const LOTS: Record<string, [Key, Key]> = {
  permission: ["lot.permission", "lot.permission_do"],
  question: ["lot.question", "lot.question_do"],
  delivery: ["lot.delivery", "lot.delivery_do"],
  budget: ["lot.budget", "lot.budget_do"],
};

type FilterId = "all" | "delivery" | "permission" | "question" | "outside";
const FILTERS: FilterId[] = ["all", "delivery", "permission", "question", "outside"];
const matches = (f: FilterId, d: Decision) =>
  f === "all" || (f === "outside" ? d.outside_envelope : d.kind === f);

const projDot = (id: string | null) => {
  const p = state.projects.find((x) => x.id === id);
  return p ? <span class={`pdot p${p.color}`} /> : null;
};

const phoneQuery = matchMedia("(max-width: 640px)");
const [phone, setPhone] = createSignal(phoneQuery.matches);
phoneQuery.addEventListener("change", (e) => setPhone(e.matches));

export const [focus, setFocus] = createSignal(-1);
const [picked, setPicked] = createSignal<ReadonlySet<string>>(new Set());
const [anchor, setAnchor] = createSignal<string | null>(null);
const [expanded, setExpanded] = createSignal(false);
const [full, setFull] = createSignal(false);
const [filter, setFilter] = createSignal<FilterId>("all");

const filtered = createMemo(() => queue().filter((d) => matches(filter(), d)));
const counts = createMemo(
  () =>
    Object.fromEntries(FILTERS.map((f) => [f, queue().filter((d) => matches(f, d)).length])) as Record<
      FilterId,
      number
    >,
);
const topCount = () => (phone() ? TOP_PHONE : TOP_DESKTOP);
/** Rows shown in the compact list: all of them when a filter is on, otherwise the highest impact ones. */
const compact = createMemo(() => (filter() === "all" ? queue().slice(0, topCount()) : filtered()));
const rest = createMemo(() => (filter() === "all" && !expanded() ? queue().slice(topCount()) : []));
/** Rows the keyboard walks through, in screen order. */
const visible = createMemo(() => (expanded() || filter() !== "all" ? filtered() : compact()));

const toggle = (id: string) =>
  setPicked((s) => {
    const next = new Set(s);
    if (!next.delete(id)) next.add(id);
    return next;
  });

function Row(props: { q: Decision; index: number }) {
  const q = () => props.q;
  return (
    <div
      class="qr"
      classList={{
        sel: picked().has(q().id),
        focus: props.index === focus(),
        leaving: isLeaving(q().id),
        flash: flashed() === q().id,
      }}
      data-id={q().id}
      onClick={(e) => {
        const target = e.target as HTMLElement;
        if (target.closest(".lead")) {
          e.preventDefault();
          if (e.shiftKey && anchor()) rangeTo(q().id);
          else toggle(q().id);
          setAnchor(q().id);
        } else if (target.closest("[data-act]") && SIMPLE_KINDS.has(q().kind)) resolve([q()]);
        else setOpenDecision(q().id);
      }}
    >
      <span class="lead">
        <span class="st att" />
        <input class="ck" type="checkbox" checked={picked().has(q().id)} aria-label={t("queue.select")} />
      </span>
      <span class="tx">
        <b>{q().title}</b>
        <small>
          {projDot(q().project)}
          <span>{q().context}</span>
        </small>
      </span>
      <span class="meta">
        <span class={`imp ${q().signal}`}>{q().impact_label}</span>
        <span class="num">{estimate(q().estimate_secs)}</span>
      </span>
      <button
        class="btn sm"
        classList={{ primary: props.index === 0 && filter() === "all" }}
        type="button"
        data-act
      >
        {q().action}
      </button>
    </div>
  );
}

/** Selects every row between the anchor and the given one. */
function rangeTo(id: string): void {
  const list = visible();
  const a = list.findIndex((d) => d.id === anchor());
  const b = list.findIndex((d) => d.id === id);
  if (a < 0 || b < 0) {
    toggle(id);
    return;
  }
  const [from, to] = a < b ? [a, b] : [b, a];
  setPicked((s) => new Set([...s, ...list.slice(from, to + 1).map((d) => d.id)]));
}

/** Virtualized list: only the visible rows and a few more exist in the DOM, whatever the queue length. */
function VirtualList(props: { items: Decision[]; height: number; scroller?: (el: HTMLDivElement) => void }) {
  const [top, setTop] = createSignal(0);
  let el: HTMLDivElement | undefined;
  const total = () => props.items.length * ROW;
  const start = () => Math.max(0, Math.floor(top() / ROW) - OVERSCAN);
  const end = () => Math.min(props.items.length, Math.ceil((top() + props.height) / ROW) + OVERSCAN);
  const below = () => Math.max(0, props.items.length - Math.ceil((top() + props.height) / ROW));

  // The keyboard focus stays in view.
  createEffect(() => {
    const i = focus();
    if (!el || i < 0) return;
    const y = i * ROW;
    if (y < el.scrollTop) el.scrollTop = y;
    else if (y + ROW > el.scrollTop + props.height) el.scrollTop = y + ROW - props.height;
  });

  return (
    <div class="vlist-wrap">
      <div
        class="vlist"
        ref={(node) => {
          el = node;
          props.scroller?.(node);
        }}
        style={{ height: `${Math.min(total(), props.height)}px` }}
        onScroll={(e) => setTop(e.currentTarget.scrollTop)}
        tabindex="-1"
      >
        <div style={{ height: `${total()}px`, position: "relative" }}>
          <div style={{ transform: `translateY(${start() * ROW}px)` }}>
            <For each={props.items.slice(start(), end())}>
              {(q, i) => <Row q={q} index={start() + i()} />}
            </For>
          </div>
        </div>
      </div>
      <Show when={below() > 0}>
        <div class="vlist-more" aria-hidden="true">
          <span>{t("queue.more_below", { n: below() })}</span>
        </div>
      </Show>
    </div>
  );
}

function Chips() {
  return (
    <div class="q-chips" role="group" aria-label={t("queue.title")}>
      <For each={FILTERS}>
        {(f) => (
          <button
            type="button"
            class="chip"
            classList={{ on: filter() === f }}
            aria-pressed={filter() === f}
            disabled={counts()[f] === 0 && f !== "all"}
            onClick={() => setFilter(f)}
          >
            {t(`queue.filter.${f}` as Key)} <span class="num">{counts()[f]}</span>
          </button>
        )}
      </For>
    </div>
  );
}

function Lots() {
  const lots = createMemo(() => {
    const groups = new Map<string, Decision[]>();
    for (const d of rest()) groups.set(d.kind, [...(groups.get(d.kind) ?? []), d]);
    return [...groups.entries()];
  });
  const openAll = () => (phone() ? setFull(true) : setExpanded(true));
  return (
    <div class="lots">
      <div class="lots-h">
        <b>{t("lots.more", { n: rest().length })}</b>
        <span>{t("lots.similar")}</span>
        <button class="btn ghost sm" type="button" onClick={openAll}>
          {t("lots.all")}
        </button>
      </div>
      <For each={lots()}>
        {([kind, list]) => {
          const L = LOTS[kind] ?? (["lot.other", "lot.other_do"] as [Key, Key]);
          const ids = [...new Set(list.map((d) => d.project).filter(Boolean))] as string[];
          return (
            <div class="lot">
              <span class="lot-n">{list.length}</span>
              <span class="tx">
                <b>{t(L[0])}</b>
                <small>
                  <For each={ids}>{(id) => projDot(id)}</For> {ids.join(", ")} ·{" "}
                  {list
                    .slice(0, 2)
                    .map((d) => d.title.split(" : ")[0])
                    .join(", ")}
                  …
                </small>
              </span>
              <button class="btn sm" type="button" onClick={() => resolve(list)}>
                {t(L[1])} {list.length}
              </button>
            </div>
          );
        }}
      </For>
      <div class="lot-tip">
        <Icon name="shield" />
        <span>
          {t("lots.rule_pre", { n: rest().filter((d) => d.kind === "permission").length })}{" "}
          <button
            type="button"
            class="lnk"
            onClick={() => toast(t("lots.rule_added"), { undo: () => toast(t("lots.rule_removed")) })}
          >
            {t("lots.rule_link")}
          </button>{" "}
          {t("lots.rule_post")}
        </span>
      </div>
    </div>
  );
}

export function Queue() {
  const [hover, setHover] = createSignal(false);
  // The queue is "being read" while the pointer is on it, a row has focus or a selection is in progress.
  createEffect(() => setReading(hover() || focus() >= 0 || picked().size > 0));

  const onKey = (e: KeyboardEvent) => {
    const el = e.target as HTMLElement;
    if (el.closest("input:not(.ck), textarea, select") || e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key === "Escape") {
      if (full()) setFull(false);
      else if (openDecision()) setOpenDecision(null);
      else if (picked().size) setPicked(new Set<string>());
      return;
    }
    if (openDecision()) return;
    const list = visible();
    const current = list[focus()];
    if (e.key === "j" || e.key === "k") {
      e.preventDefault();
      setFocus((f) => Math.max(0, Math.min(list.length - 1, f + (e.key === "j" ? 1 : -1))));
    } else if (e.key === "Enter" && current) setOpenDecision(current.id);
    else if (e.key === "X" && current) {
      rangeTo(current.id);
    } else if (e.key === "x" && current) {
      toggle(current.id);
      setAnchor(current.id);
    } else if (e.key === "a" && current && current.kind !== "delivery") resolve([current]);
  };
  onMount(() => document.addEventListener("keydown", onKey));
  onCleanup(() => document.removeEventListener("keydown", onKey));

  const boundedHeight = () => BOUND_ROWS * ROW;
  const bounded = () => (expanded() || filter() !== "all") && !phone();

  return (
    <>
      <section class="sec" aria-labelledby="h-q">
        <div class="sec-h">
          <h2 id="h-q">{t("queue.title")}</h2>
          <span class="n">{queue().length || ""}</span>
          <span class="r hide-sm">
            <kbd>J</kbd> <kbd>K</kbd> {t("queue.hint_browse")} · <kbd>↵</kbd> {t("queue.hint_open")} ·{" "}
            <kbd>X</kbd> {t("queue.hint_select")} · <kbd>A</kbd> {t("queue.hint_accept")}
          </span>
        </div>
        <Show when={queue().length > topCount()}>
          <Chips />
        </Show>
        <Show when={heldCount() > 0}>
          <button class="new-pill" type="button" onClick={releaseHeld}>
            <Icon name="up" />
            {t("queue.new_n", { n: heldCount() })}
          </button>
        </Show>
        <div
          class="box"
          classList={{ selecting: picked().size > 0, virt: bounded() }}
          onPointerEnter={() => setHover(true)}
          onPointerLeave={() => setHover(false)}
        >
          <Show
            when={queue().length > 0}
            fallback={
              <div class="calm">
                <Icon name="check" />
                <span>{t("queue.calm")}</span>
              </div>
            }
          >
            <Show
              when={bounded()}
              fallback={<For each={compact()}>{(q, i) => <Row q={q} index={i()} />}</For>}
            >
              <Show
                when={filtered().length > 0}
                fallback={
                  <div class="calm">
                    <span>{t("queue.filtered_none")}</span>
                  </div>
                }
              >
                <VirtualList items={filtered()} height={boundedHeight()} />
              </Show>
            </Show>
            <Show when={rest().length > 0}>
              <Lots />
            </Show>
            <Show when={expanded()}>
              <div class="lots-h">
                <span />
                <button
                  class="btn ghost sm"
                  type="button"
                  onClick={() => {
                    setExpanded(false);
                    setFilter("all");
                  }}
                >
                  {t("queue.collapse")}
                </button>
              </div>
            </Show>
          </Show>
        </div>
      </section>
      <Show when={full()}>
        <div class="drawer-scrim" onClick={(e) => e.target === e.currentTarget && setFull(false)}>
          <aside class="drawer full" role="dialog" aria-label={t("queue.full")}>
            <div class="dr-h">
              <b>{t("queue.full")}</b>
              <span class="n num">{queue().length}</span>
              <span class="sp" />
              <button
                class="btn ghost icon sm"
                type="button"
                title={t("queue.close")}
                onClick={() => setFull(false)}
              >
                <Icon name="x" />
              </button>
            </div>
            <Chips />
            <div class="dr-b full-list">
              <VirtualList items={filtered()} height={Math.max(240, innerHeight - 190)} />
            </div>
          </aside>
        </div>
      </Show>
    </>
  );
}

const selection = createMemo(() => queue().filter((d) => picked().has(d.id)));

/** Floating bar of the grouped actions, shown while decisions are selected. */
export function Bulk() {
  const run = (kind: "yes" | "later") => {
    const list = selection();
    setPicked(new Set<string>());
    if (kind === "yes")
      settle(list, t("bulk.accepted", { n: list.length }), (d) =>
        send({ cmd: "resolve_decision", id: d.id, choice: null, note: null }),
      );
    else snooze(list);
  };
  return (
    <div class="bulk" role="toolbar" aria-label={t("bulk.aria")} hidden={picked().size === 0}>
      <b>{t("bulk.n", { n: picked().size })}</b>
      <button class="btn primary sm" type="button" onClick={() => run("yes")}>
        {t("bulk.yes")}
      </button>
      <button class="btn sm" type="button" onClick={() => run("later")}>
        {t("queue.later")}
      </button>
      <button class="btn ghost sm" type="button" onClick={() => setPicked(new Set<string>())}>
        {t("bulk.clear")}
      </button>
    </div>
  );
}
