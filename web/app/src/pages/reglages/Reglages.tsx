import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  For,
  onCleanup,
  onMount,
  Show,
} from "solid-js";
import { send, state } from "../../data";
import type { Extension } from "../../gen/Extension";
import type { Extensions } from "../../gen/Extensions";
import type { Setting } from "../../gen/Setting";
import type { SettingsDoc } from "../../gen/SettingsDoc";
import type { SettingValue } from "../../gen/SettingValue";
import { t } from "../../i18n";
import { Bold } from "../../rich";
import { href, navigate, param } from "../../router";
import { Icon, ProviderLogo } from "../../shell/Icon";
import type { IconName } from "../../shell/icons";
import { toast } from "../../ui";
import { NoSource } from "../shared/NoSource";
import "./reglages.css";

async function load(scope: string): Promise<SettingsDoc | null> {
  const res = await fetch(`/api/settings?scope=${encodeURIComponent(scope)}`);
  return res.ok ? ((await res.json()) as SettingsDoc) : null;
}

const num = (v: SettingValue): number => (v.t === "number" ? v.v : 0);
const list = (v: SettingValue): string[] => (v.t === "list" ? v.v : []);
const text = (v: SettingValue): string =>
  v.t === "text" ? v.v : v.t === "bool" ? String(v.v) : v.t === "number" ? String(v.v) : "";

function ExtTable(props: { project: string }) {
  const [tab, setTab] = createSignal<"skill" | "agent" | "mcp">("skill");
  const [data, { mutate }] = createResource(
    () => props.project,
    async (p) => {
      const res = await fetch(`/api/extensions?p=${encodeURIComponent(p)}`);
      return res.ok ? ((await res.json()) as Extensions) : { items: [], suggestion: null };
    },
  );
  const rows = () => (data()?.items ?? []).filter((x) => x.kind === tab());
  const count = (k: string) => (data()?.items ?? []).filter((x) => x.kind === k).length;
  const toggle = (x: Extension) => {
    const on = !x.enabled;
    mutate((d) => (d ? { ...d, items: d.items.map((y) => (y === x ? { ...y, enabled: on } : y)) } : d));
    void send({ cmd: "set_extension", name: x.name, project: props.project || null, enabled: on });
    toast(
      on
        ? t("ext.on", {
            name: x.name,
            where: props.project ? t("ext.in", { p: props.project }) : t("ext.everywhere"),
          })
        : t("ext.off", {
            name: x.name,
            where: props.project ? t("ext.in", { p: props.project }) : t("ext.everywhere"),
          }),
      { ms: 2000 },
    );
  };
  return (
    <div style="width:100%">
      <div class="ext-k seg sm" role="group">
        <For each={["skill", "agent", "mcp"] as const}>
          {(k) => (
            <button type="button" aria-pressed={tab() === k} onClick={() => setTab(k)}>
              {{ skill: "Skills", agent: "Agents", mcp: "MCP" }[k]} <span class="muted">{count(k)}</span>
            </button>
          )}
        </For>
      </div>
      <table class="ext-t">
        <tbody>
          <For each={rows()}>
            {(x) => (
              <tr>
                <td class="nm">
                  {tab() === "skill" ? "/" : tab() === "agent" ? "@" : ""}
                  {x.name}
                </td>
                <td class="ds">
                  {x.description}
                  {x.model ? ` · ${x.model}` : ""}
                </td>
                <td class="src">
                  {x.scope === "user" ? (
                    <>
                      <Icon name="user" />
                      ~/.claude
                    </>
                  ) : x.scope.startsWith("plugin:") ? (
                    <>
                      <Icon name="ext" />
                      {x.scope.slice(7)}
                    </>
                  ) : (
                    <>
                      <span class={`pdot p${state.projects.find((p) => p.id === x.scope)?.color ?? 0}`} />{" "}
                      {x.scope}/.claude
                    </>
                  )}
                </td>
                <td>
                  <button class="sw-btn" type="button" aria-pressed={x.enabled} onClick={() => toggle(x)}>
                    <span class="sw" />
                  </button>
                </td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

function Control(props: { s: Setting; scope: string; set: (v: SettingValue) => void; label: string }) {
  const s = () => props.s;
  const c = () => s().control;
  const [pct, setPct] = createSignal(num(s().value));
  const bool = () => s().value.t === "bool" && (s().value as { v: boolean }).v;
  return (
    <>
      {c().kind === "switch" && (
        <button
          class="sw-btn"
          type="button"
          aria-pressed={bool()}
          onClick={() => props.set({ t: "bool", v: !bool() })}
        >
          <span class="sw" />
          {bool() ? t("settings.yes") : t("settings.no")}
        </button>
      )}
      {c().kind === "seg" && (
        <div class="seg sm" role="group">
          <For each={c().options}>
            {(o) => (
              <button
                type="button"
                aria-pressed={text(s().value) === o}
                onClick={() => props.set({ t: "text", v: o })}
              >
                {o}
              </button>
            )}
          </For>
        </div>
      )}
      {c().kind === "select" && (
        <select value={text(s().value)} onChange={(e) => props.set({ t: "text", v: e.currentTarget.value })}>
          <For each={c().options}>{(o) => <option selected={text(s().value) === o}>{o}</option>}</For>
        </select>
      )}
      {c().kind === "text" && (
        <input
          class={`input ${c().mono ? "mono" : ""}`}
          value={text(s().value)}
          spellcheck={false}
          onChange={(e) => props.set({ t: "text", v: e.currentTarget.value })}
        />
      )}
      {c().kind === "number" &&
        (() => {
          const auto = () => s().value.t === "auto";
          const shown = () => (auto() ? (c().auto ?? 0) : num(s().value));
          const step = (d: number) =>
            props.set({
              t: "number",
              v: Math.min(c().max ?? 1e9, Math.max(c().min ?? 0, shown() + d * (c().step ?? 1))),
            });
          return (
            <>
              <Show when={c().auto != null}>
                <button
                  class="auto-chip"
                  type="button"
                  aria-pressed={auto()}
                  title={t("settings.auto_title")}
                  onClick={() => props.set(auto() ? { t: "number", v: c().auto ?? 0 } : { t: "auto" })}
                >
                  auto
                </button>
              </Show>
              <span class="num-in">
                <button type="button" aria-label={t("settings.less")} onClick={() => step(-1)}>
                  −
                </button>
                <output class={auto() ? "auto" : ""}>
                  {auto() ? `≤ ${shown()}` : shown()}
                  {c().unit ? ` ${c().unit}` : ""}
                </output>
                <button type="button" aria-label={t("settings.more")} onClick={() => step(1)}>
                  +
                </button>
              </span>
            </>
          );
        })()}
      {c().kind === "percent" && (
        <span class="pct">
          <input
            type="range"
            min="0"
            max="100"
            step="5"
            value={pct()}
            aria-label={props.label}
            onInput={(e) => setPct(Number(e.currentTarget.value))}
            onChange={(e) => props.set({ t: "number", v: Number(e.currentTarget.value) })}
          />
          <output>{pct()} %</output>
        </span>
      )}
      {c().kind === "tags" && (
        <span class="tags">
          <For each={list(s().value)}>
            {(tag, i) => (
              <span class="tag">
                {tag}
                <button
                  type="button"
                  title={t("settings.remove")}
                  onClick={() => props.set({ t: "list", v: list(s().value).filter((_, j) => j !== i()) })}
                >
                  ×
                </button>
              </span>
            )}
          </For>
          <button
            class="tag add"
            type="button"
            onClick={() => props.set({ t: "list", v: [...list(s().value), t("settings.new_value")] })}
          >
            + {t("settings.add")}
          </button>
        </span>
      )}
      {c().kind === "link" && (
        <a class="btn sm" href={href(c().link ?? "/")}>
          {text(s().value) || t("settings.open")}
        </a>
      )}
      {c().kind === "order" &&
        (() => {
          const order = () => list(s().value);
          const rest = () => state.accounts.map((a) => a.name).filter((n) => !order().includes(n));
          const move = (i: number, d: number) => {
            const a = [...order()];
            const j = i + d;
            if (j < 0 || j >= a.length) return;
            [a[i], a[j]] = [a[j] as string, a[i] as string];
            props.set({ t: "list", v: a });
          };
          return (
            <div class="order">
              <ol>
                <For each={order()}>
                  {(n, i) => {
                    const a = () => state.accounts.find((x) => x.name === n);
                    return (
                      <li>
                        <span class="k">{i() + 1}</span>
                        <ProviderLogo provider={a()?.provider ?? ""} />
                        <span>
                          {n}{" "}
                          <small>
                            {a()?.provider} · {a()?.plan}
                          </small>
                        </span>
                        <small>
                          {(() => {
                            const u = a()?.usage;
                            return u
                              ? u.kind === "subscription"
                                ? `${u.window_5h} % · 5 h`
                                : u.kind === "api"
                                  ? `${u.spent_cents / 100} / ${u.budget_cents / 100} $`
                                  : `${u.used} / ${u.limit} req.`
                              : "";
                          })()}
                        </small>
                        <span class="mv">
                          <button type="button" title={t("settings.up")} onClick={() => move(i(), -1)}>
                            ↑
                          </button>
                          <button type="button" title={t("settings.down")} onClick={() => move(i(), 1)}>
                            ↓
                          </button>
                          <button
                            type="button"
                            title={t("settings.remove_scope")}
                            onClick={() => props.set({ t: "list", v: order().filter((_, j) => j !== i()) })}
                          >
                            ×
                          </button>
                        </span>
                      </li>
                    );
                  }}
                </For>
              </ol>
              <Show when={rest().length > 0}>
                <span class="tags" style="margin-top:4px">
                  <For each={rest()}>
                    {(n) => (
                      <button
                        class="tag add"
                        type="button"
                        onClick={() => props.set({ t: "list", v: [...order(), n] })}
                      >
                        + {n}
                      </button>
                    )}
                  </For>
                </span>
              </Show>
            </div>
          );
        })()}
      {c().kind === "extensions" && (
        <ExtTable
          project={
            props.scope === "global"
              ? ""
              : props.scope.startsWith("o:")
                ? (state.objectives.find((o) => o.id === props.scope.slice(2))?.project ?? "")
                : props.scope
          }
        />
      )}
    </>
  );
}

export default function Reglages() {
  const [scope, setScope] = createSignal(param("s") ?? param("p") ?? "global");
  const [doc, { refetch, mutate }] = createResource(scope, load);
  const [query, setQuery] = createSignal("");
  const [view, setView] = createSignal<"form" | "file">("form");
  const [active, setActive] = createSignal("");
  let searchEl: HTMLInputElement | undefined;

  const q = () => query().trim().toLowerCase();
  const sections = createMemo(() =>
    (doc()?.sections ?? [])
      .map((sec) => ({
        ...sec,
        rows: sec.items.filter(
          (it) =>
            !q() ||
            `${it.label} ${it.hint} ${it.control.options.join(" ")} ${it.key}`.toLowerCase().includes(q()) ||
            sec.name.toLowerCase().includes(q()),
        ),
      }))
      .filter((sec) => sec.rows.length > 0),
  );
  const scopeName = (id: string) =>
    doc()
      ?.scopes.find((s) => s.id === id)
      ?.label.trim() ?? id;

  const apply = (s: Setting, value: SettingValue) => {
    void send({ cmd: "set_setting", scope: scope(), key: s.key, value }).then(() => refetch());
    toast(
      `${s.label || t("settings.extension")} : ${value.t === "bool" ? (value.v ? t("settings.yes") : t("settings.no")) : value.t === "list" ? t("settings.updated") : value.t === "auto" ? "auto" : String(value.v)}${scope() === "global" ? "" : ` · ${scopeName(scope())}`}`,
      { ms: 2200 },
    );
  };
  const reset = (s: Setting) => {
    void send({ cmd: "reset_setting", scope: scope(), key: s.key }).then(() => refetch());
    toast(t("settings.reset_done"), { ms: 1800 });
  };

  const spy = () => {
    const secs = [...document.querySelectorAll<HTMLElement>(".pg-reglages .grp")];
    let on = secs[0]?.id ?? "";
    for (const sec of secs) if (sec.getBoundingClientRect().top < 120) on = sec.id;
    setActive(on);
  };
  onMount(() => {
    addEventListener("scroll", spy, { passive: true });
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "/" && !(e.target as HTMLElement).closest("input, textarea, select")) {
        e.preventDefault();
        searchEl?.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    onCleanup(() => {
      removeEventListener("scroll", spy);
      document.removeEventListener("keydown", onKey);
    });
  });
  createEffect(() => {
    if (doc()) queueMicrotask(spy);
  });
  void mutate;

  return (
    <main class="page pg-reglages">
      <header class="page-head">
        <div>
          <h1>{t("nav.settings")}</h1>
          <p>{t("settings.sub")}</p>
        </div>
        <div class="actions">
          <div class="seg" role="group" aria-label={t("settings.view")}>
            <button type="button" aria-pressed={view() === "form"} onClick={() => setView("form")}>
              {t("settings.form")}
            </button>
            <button type="button" aria-pressed={view() === "file"} onClick={() => setView("file")}>
              {t("settings.file")}
            </button>
          </div>
        </div>
      </header>

      <div class="rg-top">
        <label class="rg-q">
          <svg class="i" viewBox="0 0 24 24" aria-hidden="true">
            <circle cx="11" cy="11" r="7" />
            <path d="m21 21-4.3-4.3" />
          </svg>
          <input
            ref={searchEl}
            type="search"
            placeholder={t("settings.search_ph")}
            aria-label={t("settings.search")}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
        </label>
        <label class="scope-sel">
          {t("settings.scope")}
          <select
            value={scope()}
            onChange={(e) => {
              setScope(e.currentTarget.value);
              navigate(`/reglages?s=${encodeURIComponent(e.currentTarget.value)}`, {
                replace: true,
                project: e.currentTarget.value.startsWith("o:")
                  ? undefined
                  : e.currentTarget.value === "global"
                    ? ""
                    : e.currentTarget.value,
              });
            }}
          >
            <For each={doc()?.scopes ?? []}>
              {(s) => (
                <option value={s.id} selected={s.id === scope()}>
                  {s.label}
                </option>
              )}
            </For>
          </select>
        </label>
        <Show when={doc()}>
          {(d) => (
            <p class="scope-note">
              <Show
                when={d().scope.id !== "global"}
                fallback={
                  <>
                    {t("settings.global_note")} <b class="mono">{d().scope.file}</b>
                  </>
                }
              >
                <Bold text={t("settings.inherits", { from: scopeName(d().scope.parent ?? "global") })} /> ·{" "}
                {d().scope.modified > 0 ? (
                  <span class="sig-run">{t("settings.modified_here", { n: d().scope.modified })}</span>
                ) : (
                  t("settings.nothing_here")
                )}{" "}
                · <b class="mono">{d().scope.file}</b>
              </Show>
            </p>
          )}
        </Show>
      </div>

      <div class="rg">
        <nav class="rg-nav" aria-label={t("settings.sections")}>
          <Show when={view() === "form"}>
            <For each={doc()?.sections ?? []}>
              {(sec) => {
                const visible = () => sections().some((x) => x.id === sec.id);
                const n = () => sec.items.filter((it) => it.modified).length;
                return (
                  <a
                    href={`#${sec.id}`}
                    hidden={!visible()}
                    classList={{ on: active() === sec.id }}
                    onClick={(e) => {
                      e.preventDefault();
                      document.getElementById(sec.id)?.scrollIntoView({ behavior: "smooth" });
                    }}
                  >
                    <Icon name={sec.icon as IconName} />
                    {sec.name}
                    <Show when={scope() !== "global" && n() > 0}>
                      <span class="n" title={t("settings.modified_title")}>
                        {n()}
                      </span>
                    </Show>
                  </a>
                );
              }}
            </For>
          </Show>
        </nav>
        <div>
          <Show when={view() === "file"}>
            <div class="file-head">
              <Icon name="file" />
              <span class="mono">{doc()?.scope.file}</span>
              <span class="sp" style="flex:1" />
              <span>{t("settings.file_hint")}</span>
            </div>
            <pre class="code file">{doc()?.toml}</pre>
          </Show>
          <Show when={view() === "form"}>
            <Show when={doc()?.needs_ticket_source}>
              {(p) => (
                <div class="card" style="padding:14px 16px;margin-bottom:16px">
                  <b class="strong">{t("settings.pilot_needs")}</b>
                  <p class="muted" style="margin:4px 0 10px">
                    {t("settings.pilot_needs_text", { project: p() })}
                  </p>
                  <NoSource
                    project={
                      state.projects.find((x) => x.id === p()) as NonNullable<
                        ReturnType<typeof state.projects.find>
                      >
                    }
                  />
                </div>
              )}
            </Show>
            <For
              each={sections()}
              fallback={
                <Show when={doc()}>
                  <div class="empty-q">{t("settings.no_match", { q: query() })}</div>
                </Show>
              }
            >
              {(sec) => (
                <section class="grp" id={sec.id}>
                  <h2>
                    <Icon name={sec.icon as IconName} />
                    {sec.name}
                  </h2>
                  <Show when={sec.desc}>
                    <p>{sec.desc}</p>
                  </Show>
                  <div class="box">
                    <For each={sec.rows}>
                      {(s) => (
                        <div class={`st-row ${s.wide ? "wide" : ""}`}>
                          <Show when={s.label}>
                            <div class="lb">
                              <b>{s.label}</b>
                              <Show when={s.hint}>
                                <small>{s.hint}</small>
                              </Show>
                              <Show when={scope() !== "global"}>
                                {s.modified ? (
                                  <span class="inh mod">
                                    {t("settings.modified_inline")} ·{" "}
                                    <button type="button" onClick={() => reset(s)}>
                                      {t("settings.reset")}
                                    </button>
                                  </span>
                                ) : (
                                  <span class="inh">
                                    {t("settings.inherited", {
                                      from: s.from === "default" ? "Global" : scopeName(s.from),
                                    })}
                                  </span>
                                )}
                              </Show>
                            </div>
                          </Show>
                          <div class="ct">
                            <Control s={s} scope={scope()} label={s.label} set={(v) => apply(s, v)} />
                          </div>
                        </div>
                      )}
                    </For>
                  </div>
                </section>
              )}
            </For>
          </Show>
        </div>
      </div>
    </main>
  );
}
