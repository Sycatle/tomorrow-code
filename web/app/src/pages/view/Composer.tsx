import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { createStore } from "solid-js/store";
import { ask, state } from "../../data";
import type { Autonomy } from "../../gen/Autonomy";
import type { Reply } from "../../gen/Reply";
import { t } from "../../i18n";
import type { Key } from "../../i18n/fr";
import { navigate, project } from "../../router";
import { Icon, ProviderLogo } from "../../shell/Icon";
import type { IconName } from "../../shell/icons";
import { toast } from "../../ui";

const WS = "workspace";
const LEVEL_INDEX: Record<Autonomy, number> = { cautious: 0, balanced: 1, autonomous: 2 };
const LEVELS: { label: Key; note: Key }[] = [
  { label: "cmp.level.cautious", note: "cmp.level.cautious_note" },
  { label: "cmp.level.balanced", note: "cmp.level.balanced_note" },
  { label: "cmp.level.autonomous", note: "cmp.level.autonomous_note" },
];

interface Option {
  label: string;
  note?: string;
  icon?: IconName;
  logo?: string;
}
interface PillDef {
  id: string;
  icon: IconName;
  title: string;
  options: Option[];
}

const short = (name: string) => name.split(" :")[0]?.split(" (")[0] ?? name;
const QUESTION =
  /^(o[uù] en est|pause|reprends?|bascule|qu.est-ce|combien|co[uû]t|montre|lance #\d+|where|what|how many|pause|resume)/i;
const WORKSPACE = /tous les projets|workspace|partout|chaque projet|all projects|everywhere/i;

type Answer = { text: string; reply: Reply; original: string } | null;

export function Composer() {
  const [pick, setPick] = createStore({ proj: 0, obj: 0, level: 1, acc: 0, model: 0, when: 0 });
  const [text, setText] = createSignal("");
  const [open, setOpen] = createSignal(false);
  const [pop, setPop] = createSignal<{
    for: string;
    items: (Option & { i: number; active: boolean; grp?: string; pid: string })[];
    left: number;
  } | null>(null);
  const [popSel, setPopSel] = createSignal(0);
  const [answer, setAnswer] = createSignal<Answer>(null);
  const [files, setFiles] = createSignal<string[]>([]);
  let form: HTMLFormElement | undefined;
  let field: HTMLTextAreaElement | undefined;
  let fileInput: HTMLInputElement | undefined;

  const projects = createMemo<{ id: string; opt: Option }[]>(() => [
    { id: "", opt: { label: t("cmp.deduced"), note: t("cmp.deduced_note"), icon: "wand" } },
    ...state.projects.map((p) => ({ id: p.id, opt: { label: p.id, note: p.path } })),
    { id: WS, opt: { label: t("cmp.workspace"), note: t("cmp.workspace_note"), icon: "layers" as const } },
  ]);
  const scopedIndex = () =>
    Math.max(
      0,
      projects().findIndex((p) => p.id === project()),
    );
  const selectedProject = () => projects()[pick.proj]?.id ?? "";

  const objectives = createMemo<Option[]>(() => [
    { label: t("cmp.obj_none"), note: t("cmp.obj_none_note") },
    ...state.objectives
      .filter((o) => o.project === (selectedProject() || project()) && o.done < o.total)
      .map((o) => ({ label: short(o.name), note: `${o.done}/${o.total}` })),
  ]);
  const accounts = createMemo<Option[]>(() => [
    { label: t("cmp.acc_auto"), note: "Router" },
    ...state.accounts.map((a) => ({ label: a.name, note: a.plan, logo: a.provider })),
  ]);
  const pills = createMemo<PillDef[]>(() => [
    { id: "proj", icon: "folder", title: t("cmp.pill.project"), options: projects().map((p) => p.opt) },
    { id: "obj", icon: "target", title: t("cmp.pill.goal"), options: objectives() },
    {
      id: "level",
      icon: "shield",
      title: t("cmp.pill.autonomy"),
      options: LEVELS.map((l) => ({ label: t(l.label), note: t(l.note) })),
    },
    { id: "acc", icon: "user", title: t("cmp.pill.account"), options: accounts() },
  ]);
  const more = createMemo<PillDef[]>(() => [
    {
      id: "model",
      icon: "more",
      title: t("cmp.more.model"),
      options: [
        { label: t("cmp.more.router") },
        { label: "opus-5.5" },
        { label: "sonnet-5.5" },
        { label: "gpt-5.3-codex" },
      ],
    },
    {
      id: "when",
      icon: "more",
      title: t("cmp.more.when"),
      options: [{ label: t("cmp.more.now") }, { label: t("cmp.more.night") }],
    },
  ]);

  // Start on the project in scope, with its autonomy level.
  let initialised = false;
  createEffect(() => {
    if (initialised || state.projects.length === 0) return;
    initialised = true;
    setPick("proj", scopedIndex());
    const p = state.projects.find((x) => x.id === project());
    if (p) setPick("level", LEVEL_INDEX[p.autonomy]);
  });

  const guessed = createMemo(() => {
    const value = text().trim().toLowerCase();
    if (!value) return "";
    if (WORKSPACE.test(value)) return WS;
    return state.projects.find((p) => value.includes(p.id.toLowerCase()))?.id ?? "";
  });
  const projNow = () => selectedProject() || guessed() || project();
  const projLabel = (id: string) => (id === WS ? t("cmp.workspace") : id);

  const pillLabel = (def: PillDef) => {
    if (def.id === "proj" && !selectedProject())
      return guessed() ? `${projLabel(guessed())} · ${t("cmp.deduced_tag")}` : t("cmp.deduced");
    return def.options[pick[def.id as keyof typeof pick]]?.label ?? "";
  };
  const pillIcon = (def: PillDef): IconName =>
    def.options[pick[def.id as keyof typeof pick]]?.icon ?? def.icon;

  const will = () => {
    const value = text().trim();
    if (!value) return null;
    if (QUESTION.test(value)) return { icon: "bot" as const, body: <span>{t("cmp.will_answer")}</span> };
    const p = projNow();
    if (!p) return { icon: "help" as const, body: <span>{t("cmp.will_ask")}</span> };
    return {
      icon: "right" as const,
      body: (
        <span>
          {t("cmp.will_run_pre")} <b>{p === WS ? t("cmp.workspace_lower") : p}</b> ·{" "}
          {t(LEVELS[pick.level]?.label ?? "cmp.level.balanced").toLowerCase()} · {accounts()[pick.acc]?.label}
        </span>
      ),
    };
  };

  const grow = () => {
    if (!field) return;
    field.style.height = "auto";
    field.style.height = `${Math.min(field.scrollHeight, 240)}px`;
  };

  const shut = () => {
    if (!text().trim() && files().length === 0 && !pop() && !form?.contains(document.activeElement))
      setOpen(false);
  };

  const openPop = (def: PillDef | PillDef[], id: string, anchor: HTMLElement) => {
    if (pop()?.for === id) return setPop(null);
    const defs = Array.isArray(def) ? def : [def];
    const items = defs.flatMap((d) =>
      d.options.map((o, i) => ({
        ...o,
        i,
        pid: d.id,
        grp: Array.isArray(def) ? d.title : undefined,
        active: i === pick[d.id as keyof typeof pick],
      })),
    );
    const fr = form?.getBoundingClientRect();
    const ar = anchor.getBoundingClientRect();
    setPopSel(
      Math.max(
        0,
        items.findIndex((x) => x.active),
      ),
    );
    setPop({
      for: id,
      items,
      left: Math.max(0, Math.min(ar.left - (fr?.left ?? 0), (fr?.width ?? 400) - 280)),
    });
  };
  const choose = (it: { pid: string; i: number; label: string }) => {
    setPick(it.pid as keyof typeof pick, it.i);
    if (it.pid === "proj") {
      setPick("obj", 0);
      const p = state.projects.find((x) => x.id === projects()[it.i]?.id);
      if (p) setPick("level", LEVEL_INDEX[p.autonomy]);
    }
    if (it.pid === "model" || it.pid === "when")
      toast(`${more().find((m) => m.id === it.pid)?.title} : ${it.label}`, { ms: 1800 });
    setPop(null);
  };

  const go = async (value: string, p: string) => {
    const reply = await ask({ cmd: "intent", text: value, project: p || null });
    if (!reply) return toast(t("composer.error"));
    if (reply.reply === "started") {
      toast(t("composer.started"));
      navigate(`/sessions?s=${reply.session}`);
    } else setAnswer({ text: value, reply, original: value });
  };
  const submit = (value: string) => {
    const v = value.trim();
    if (!v && files().length === 0) return field?.focus();
    setText("");
    setFiles([]);
    if (field) field.style.height = "";
    void go(v, QUESTION.test(v) ? "" : projNow());
  };

  const onSlash = (e: KeyboardEvent) => {
    const el = e.target as HTMLElement;
    if (e.key === "/" && !["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName) && !el.isContentEditable) {
      e.preventDefault();
      field?.focus();
    }
  };
  const onDown = (e: MouseEvent) => {
    if (!form?.contains(e.target as Node)) {
      setPop(null);
      setTimeout(shut, 0);
    }
  };
  onMount(() => {
    document.addEventListener("keydown", onSlash);
    document.addEventListener("mousedown", onDown);
  });
  onCleanup(() => {
    document.removeEventListener("keydown", onSlash);
    document.removeEventListener("mousedown", onDown);
  });

  const suggestions = () =>
    (project()
      ? (["sugg.q1", "sugg.lance", "sugg.pause"] as const)
      : (["sugg.q1", "sugg.deps", "sugg.pause", "sugg.cost"] as const)
    ).map((k) => t(k));

  return (
    <div class="intent">
      <div>
        <form
          class="cmp compact below"
          classList={{ open: open() }}
          ref={form}
          novalidate
          onSubmit={(e) => {
            e.preventDefault();
            submit(text());
          }}
          onFocusIn={() => setOpen(true)}
          onFocusOut={() => setTimeout(shut, 150)}
        >
          <div class="cmp-att" hidden={files().length === 0}>
            <For each={files()}>
              {(name) => (
                <span class="atch">
                  <span class="att-ico">
                    <Icon name="file" />
                  </span>
                  <span class="att-name">
                    <b>{name}</b>
                  </span>
                </span>
              )}
            </For>
          </div>
          <svg class="i cmp-lead" viewBox="0 0 24 24" aria-hidden="true">
            <path d="m9 18 6-6-6-6" />
          </svg>
          <kbd class="cmp-k">/</kbd>
          <textarea
            ref={field}
            rows="1"
            placeholder={t("cmp.placeholder")}
            aria-label={t("cmp.aria")}
            value={text()}
            onInput={(e) => {
              setText(e.currentTarget.value);
              grow();
            }}
            onKeyDown={(e) => {
              if (pop()) {
                const n = pop()?.items.length ?? 1;
                if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                  e.preventDefault();
                  return setPopSel((i) => (i + (e.key === "ArrowDown" ? 1 : -1) + n) % n);
                }
                if (e.key === "Enter" || e.key === "Tab") {
                  e.preventDefault();
                  const it = pop()?.items[popSel()];
                  return it && choose(it);
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  e.stopPropagation();
                  return setPop(null);
                }
              }
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                form?.requestSubmit();
              }
            }}
          />
          <div class="cmp-bar">
            <button class="ib" type="button" title={t("cmp.attach")} onClick={() => fileInput?.click()}>
              <Icon name="clip" />
            </button>
            <input
              type="file"
              multiple
              hidden
              ref={fileInput}
              onChange={(e) => {
                setFiles((f) => [...f, ...[...(e.currentTarget.files ?? [])].map((x) => x.name)]);
                e.currentTarget.value = "";
              }}
            />
            <For each={pills()}>
              {(def) => (
                <button
                  class="pill"
                  type="button"
                  data-pill={def.id}
                  title={def.title}
                  onClick={(e) => openPop(def, def.id, e.currentTarget)}
                >
                  <Icon name={pillIcon(def)} />
                  <span>{pillLabel(def)}</span>
                  <Icon name="down" class="chev" />
                </button>
              )}
            </For>
            <button
              class="pill pill-more"
              type="button"
              title={t("cmp.more.title")}
              onClick={(e) => openPop(more(), "more", e.currentTarget)}
            >
              <Icon name="more" />
            </button>
            <span class="sp" />
            <button class="ib" type="button" title={t("cmp.mic")} disabled>
              <Icon name="mic" />
            </button>
            <button class="btn primary icon send" type="submit" title={t("cmp.send")}>
              <Icon name="up" />
            </button>
          </div>
          <div class="cmp-pop" role="listbox" hidden={!pop()} style={{ left: `${pop()?.left ?? 0}px` }}>
            <Show when={pop()}>
              {(p) => (
                <For each={p().items}>
                  {(it, i) => (
                    <>
                      <Show when={it.grp && p().items[i() - 1]?.grp !== it.grp}>
                        <div class="grp">{it.grp}</div>
                      </Show>
                      <div
                        class="opt"
                        role="option"
                        aria-selected={popSel() === i()}
                        onMouseDown={(e) => {
                          e.preventDefault();
                          choose(it);
                        }}
                      >
                        <Show when={it.icon}>{(ic) => <Icon name={ic()} />}</Show>
                        <Show when={it.logo}>
                          <ProviderLogo provider={it.logo ?? ""} />
                        </Show>
                        <span class="l">{it.label}</span>
                        <Show when={it.note}>
                          <small>{it.note}</small>
                        </Show>
                        <Show when={it.active}>
                          <Icon name="check" class="ck" />
                        </Show>
                      </div>
                    </>
                  )}
                </For>
              )}
            </Show>
          </div>
        </form>
      </div>
      <div class="will">
        <Show when={will()}>
          {(w) => (
            <>
              <Icon name={w().icon} />
              {w().body}
            </>
          )}
        </Show>
      </div>
      <div class="sugg">
        <For each={suggestions()}>
          {(s) => (
            <button type="button" onClick={() => submit(s)}>
              {s}
            </button>
          )}
        </For>
      </div>
      <div class="answer" hidden={!answer()}>
        <Show when={answer()}>
          {(a) => (
            <>
              <div class="top">
                <Icon name="bot" />
                <span>{a().original}</span>
                <button
                  class="btn ghost icon sm x"
                  type="button"
                  title={t("composer.close")}
                  onClick={() => setAnswer(null)}
                >
                  <Icon name="x" />
                </button>
              </div>
              <Show
                when={
                  a().reply.reply === "answer" ? (a().reply as Extract<Reply, { reply: "answer" }>) : null
                }
                fallback={
                  <>
                    <p>{t("cmp.which_project")}</p>
                    <div class="acts">
                      <For each={state.projects}>
                        {(p) => (
                          <button
                            class="btn sm"
                            type="button"
                            onClick={() => {
                              setAnswer(null);
                              void go(a().original, p.id);
                            }}
                          >
                            <span class={`pdot p${p.color}`} />
                            {p.id}
                          </button>
                        )}
                      </For>
                      <button
                        class="btn sm"
                        type="button"
                        onClick={() => {
                          setAnswer(null);
                          void go(a().original, WS);
                        }}
                      >
                        <Icon name="layers" />
                        {t("cmp.workspace")}
                      </button>
                    </div>
                  </>
                }
              >
                {(r) => (
                  <>
                    <p>{r().text}</p>
                    <div class="acts">
                      <For each={r().actions}>
                        {(act) => (
                          <button
                            class="btn sm"
                            classList={{ primary: act.primary }}
                            type="button"
                            onClick={() => setAnswer(null)}
                          >
                            {act.label}
                          </button>
                        )}
                      </For>
                    </div>
                  </>
                )}
              </Show>
            </>
          )}
        </Show>
      </div>
    </div>
  );
}
