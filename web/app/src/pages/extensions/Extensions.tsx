import { createMemo, createResource, createSignal, For, onCleanup, Show } from "solid-js";
import { send } from "../../data";
import type { Extension } from "../../gen/Extension";
import type { ExtensionKind } from "../../gen/ExtensionKind";
import type { Extensions } from "../../gen/Extensions";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { href, project } from "../../router";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";
import "./extensions.css";

const SECTIONS: { kind: ExtensionKind; title: Key; prefix: string; hint: Key }[] = [
  { kind: "skill", title: "ext.skills", prefix: "/", hint: "ext.skills_hint" },
  { kind: "agent", title: "ext.agents", prefix: "@", hint: "ext.agents_hint" },
  { kind: "mcp", title: "ext.mcp", prefix: "", hint: "ext.mcp_hint" },
  { kind: "hook", title: "ext.hooks", prefix: "", hint: "ext.hooks_hint" },
  { kind: "instruction", title: "ext.instructions", prefix: "", hint: "ext.instructions_hint" },
  { kind: "plugin", title: "ext.plugins", prefix: "", hint: "ext.plugins_hint" },
];

/** The live state of an MCP server, from `/api/v1/mcp`. */
type McpState = {
  name: string;
  status: string;
  restarting?: { attempt: number; next_in_s: number | null };
  error?: string;
};

async function loadMcp(): Promise<Record<string, McpState>> {
  const res = await fetch("/api/v1/mcp").catch(() => null);
  if (!res?.ok) return {};
  const servers = (await res.json()) as McpState[];
  return Object.fromEntries(servers.map((s) => [s.name, s]));
}

function mcpLabel(s: McpState): string {
  if (s.restarting) {
    const { attempt, next_in_s } = s.restarting;
    return next_in_s == null
      ? t("ext.mcp_restarting", { n: attempt })
      : t("ext.mcp_restarting_next", { n: attempt, s: next_in_s });
  }
  return s.status === "failed" ? t("ext.mcp_down") : t("ext.mcp_connected");
}

async function load(p: string): Promise<Extensions> {
  const res = await fetch(`/api/extensions?p=${encodeURIComponent(p)}`);
  return res.ok ? ((await res.json()) as Extensions) : { items: [], suggestion: null };
}

/** The cost of a skill in the prompt: its listing line, about four characters a token. */
const tokens = (x: Extension): number => Math.ceil((x.name.length + x.description.length) / 4);

function source(x: Extension): string {
  if (x.scope === "user") return "~/.claude";
  if (x.scope.startsWith("plugin:")) return x.scope.replace("plugin:", "plugin ");
  return t("ext.repo_dir");
}

function Row(props: {
  x: Extension;
  prefix: string;
  onToggle: (on: boolean) => void;
  mcp?: McpState;
  onRestart?: () => void;
}) {
  const x = () => props.x;
  const isRepo = () => !!project() && x().scope === project();
  return (
    <div class="xr" classList={{ off: !x().enabled }}>
      <span class="nm">
        <b>
          {props.prefix}
          {x().name}
        </b>
        <Show when={isRepo()}>
          <span class="tg repo">{t("ext.repo")}</span>
        </Show>
        <Show when={x().model}>
          <span class="tg">{x().model}</span>
        </Show>
        <Show
          when={props.mcp?.status === "connected" || props.mcp?.status === "failed" || props.mcp?.restarting}
        >
          <span class="tg" title={props.mcp?.error}>
            {mcpLabel(props.mcp!)}
          </span>
          <Show when={props.mcp?.status !== "connected"}>
            <button class="btn sm" type="button" onClick={() => props.onRestart?.()}>
              {t("ext.mcp_restart")}
            </button>
          </Show>
        </Show>
        <small>{x().description}</small>
      </span>
      <Show when={x().kind === "skill"}>
        <span class="use">~{tokens(x())} tok</span>
      </Show>
      <Show when={x().tokens_7d != null}>
        <span class="use">
          <b>{(x().tokens_7d ?? 0).toLocaleString()}</b> {t("ext.tokens_7d")}
        </span>
      </Show>
      <span class="src">
        <Show when={isRepo()} fallback={source(x())}>
          <a href={href("/code")}>{source(x())}</a>
        </Show>
      </span>
      <span class="use">
        <Show when={x().uses_7d} fallback="—">
          <b>{x().uses_7d}</b> {t("ext.uses")}
        </Show>
      </span>
      <button
        class="sw-btn"
        type="button"
        aria-pressed={x().enabled}
        title={project() ? t("ext.active_here") : t("ext.active_everywhere")}
        onClick={() => props.onToggle(!x().enabled)}
      >
        <span class="sw" />
      </button>
    </div>
  );
}

export default function ExtensionsPage() {
  const [data, { mutate }] = createResource(() => project(), load);
  const [mcp, { refetch: refetchMcp }] = createResource(loadMcp);
  const timer = setInterval(() => void refetchMcp(), 3000);
  onCleanup(() => clearInterval(timer));
  const restart = (name: string) => {
    void fetch(`/api/v1/mcp/${encodeURIComponent(name)}/connect`, { method: "POST" }).then(() =>
      refetchMcp(),
    );
  };
  const [query, setQuery] = createSignal("");
  const items = () => data()?.items ?? [];
  const found = (x: Extension) => {
    const q = query().trim().toLowerCase();
    return !q || x.name.toLowerCase().includes(q) || x.description.toLowerCase().includes(q);
  };
  const repoCount = createMemo(() => items().filter((x) => !!project() && x.scope === project()).length);
  const toggle = (x: Extension, on: boolean) => {
    mutate((d) => (d ? { ...d, items: d.items.map((y) => (y === x ? { ...y, enabled: on } : y)) } : d));
    void send({ cmd: "set_extension", name: x.name, project: project() || null, enabled: on });
    toast(
      on
        ? t("ext.on", {
            name: x.name,
            where: project() ? t("ext.in", { p: project() }) : t("ext.everywhere"),
          })
        : t("ext.off", {
            name: x.name,
            where: project() ? t("ext.in", { p: project() }) : t("ext.everywhere"),
          }),
      {
        undo: () => toggle({ ...x, enabled: on }, !on),
      },
    );
  };
  return (
    <main class="page pg-extensions">
      <header class="page-head">
        <div>
          <h1>{t("nav.extensions")}</h1>
          <p>
            {project()
              ? t("ext.sub_project", { n: items().length, repo: repoCount() })
              : t("ext.sub_global", { n: items().length })}
          </p>
        </div>
        <div class="actions">
          <button class="btn" type="button" onClick={() => toast(t("ext.discover_hint"))}>
            {t("ext.discover")}
          </button>
        </div>
      </header>
      <input
        class="input"
        type="search"
        placeholder={t("ext.search")}
        aria-label={t("ext.search")}
        value={query()}
        onInput={(e) => setQuery(e.currentTarget.value)}
      />
      <Show when={data()?.suggestion}>
        {(s) => (
          <div class="sugg">
            <Icon name="wand" />
            <span>
              <b>{s().title}</b>
              <small>{s().detail}</small>
            </span>
            <button class="btn sm" type="button" onClick={() => toast(t("ext.hook_added"))}>
              {t("ext.create_hook")}
            </button>
          </div>
        )}
      </Show>
      <div>
        <For each={SECTIONS}>
          {(sec) => {
            const xs = () => items().filter((x) => x.kind === sec.kind && found(x));
            return (
              <Show when={xs().length > 0}>
                <section class="sec">
                  <div class="sec-h">
                    <b>{t(sec.title)}</b>
                    <span class="muted">{xs().length}</span>
                    <small>{t(sec.hint)}</small>
                  </div>
                  <div class="list">
                    <For each={xs()}>
                      {(x) => (
                        <Row
                          x={x}
                          prefix={sec.prefix}
                          onToggle={(on) => toggle(x, on)}
                          mcp={sec.kind === "mcp" ? mcp()?.[x.name] : undefined}
                          onRestart={() => restart(x.name)}
                        />
                      )}
                    </For>
                  </div>
                </section>
              </Show>
            );
          }}
        </For>
      </div>
    </main>
  );
}
