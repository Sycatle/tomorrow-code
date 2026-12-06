import { createResource, For, Show } from "solid-js";
import { send, state } from "../../data";
import { age, projectName } from "../../format";
import type { PrState } from "../../gen/PrState";
import type { PullRequest } from "../../gen/PullRequest";
import type { PullRequests } from "../../gen/PullRequests";
import type { Key } from "../../i18n";
import { locale, t } from "../../i18n";
import { href, project } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { inScope } from "../../shell/scope";
import { toast } from "../../ui";
import "./prs.css";

const GROUPS: { state: PrState; label: Key; hint: Key }[] = [
  { state: "ready", label: "prs.g.ready", hint: "prs.g.ready_hint" },
  { state: "review", label: "prs.g.review", hint: "prs.g.review_hint" },
  { state: "blocked", label: "prs.g.blocked", hint: "prs.g.blocked_hint" },
  { state: "draft", label: "prs.g.draft", hint: "prs.g.draft_hint" },
];
const CLASS: Record<PrState, string> = { ready: "ready", review: "review", blocked: "red", draft: "draft" };
const number = (n: number) => new Intl.NumberFormat(locale()).format(n);
const CHECK: Record<string, string> = { ok: "ok", bad: "bad", running: "run", todo: "" };

async function load(): Promise<PullRequests> {
  const res = await fetch("/api/prs");
  return res.ok ? ((await res.json()) as PullRequests) : { items: [], auto_merge: [] };
}

function Row(props: { pr: PullRequest }) {
  const pr = () => props.pr;
  const pj = () => state.projects.find((p) => p.id === pr().project);
  const to = () => href(`/livraison?pr=${pr().number}`);
  return (
    <div class={`pr ${CLASS[pr().state]}`}>
      <Icon name={pr().state === "blocked" ? "x" : "pr"} />
      <span class="tx">
        <b>
          <a href={to()}>{pr().title}</a>
        </b>
        <small>
          <span class="mono">#{pr().number}</span>
          <Show when={!project()}>
            <span>
              <span class={`pdot p${pj()?.color ?? 0}`} />
              {projectName(pr().project)}
            </span>
          </Show>
          <span class="mono">{pr().branch} → main</span>
          <Show when={pr().ticket}>
            <span>{pr().ticket}</span>
          </Show>
          <span>{pr().author}</span>
          <span class="diff">
            <span class="sig-ok">+{number(pr().added)}</span>{" "}
            <span class="sig-bad">−{number(pr().removed)}</span>
          </span>
          <span>{age(pr().created_at) || t("drawer.now")}</span>
        </small>
      </span>
      <span class="acts">
        <Show when={pr().state === "ready"}>
          <button
            class="btn sm primary"
            type="button"
            onClick={() => {
              void send({ cmd: "merge_pr", number: pr().number });
              toast(t("prs.merged", { n: pr().number }), { undo: () => toast(t("prs.merge_undone")) });
            }}
          >
            {t("prs.merge")}
          </button>
          <a class="btn sm" href={to()}>
            {t("prs.see")}
          </a>
        </Show>
        <Show when={pr().state === "blocked"}>
          <button
            class="btn sm"
            type="button"
            onClick={() => {
              void send({ cmd: "retry_pr", number: pr().number });
              toast(t("prs.retry_done", { n: pr().number }));
            }}
          >
            {t("prs.retry")}
          </button>
        </Show>
        <Show when={pr().state === "review"}>
          <a class="btn sm primary" href={to()}>
            {t("prs.review")}
          </a>
        </Show>
        <Show when={pr().state === "draft"}>
          <a class="btn sm ghost" href={href(`/session?s=${pr().session}`)}>
            {t("prs.session")}
          </a>
        </Show>
      </span>
      <span class="checks">
        <For each={pr().checks}>{(c) => <span class={`ck ${CHECK[c.state]}`}>{c.label}</span>}</For>
      </span>
    </div>
  );
}

export default function Prs() {
  const [data] = createResource(load);
  const items = () => (data()?.items ?? []).filter((p) => inScope(p.project));
  const ready = () => items().filter((p) => p.state === "ready").length;
  const scoped = () => state.projects.find((p) => p.id === project());
  const granted = () => (data()?.auto_merge ?? []).filter((a) => inScope(a.project));
  return (
    <main class="page pg-prs">
      <header class="page-head">
        <div>
          <h1>{t("nav.prs")}</h1>
          <p>
            {ready() === 1
              ? t("prs.sub_one", { n: items().length })
              : t("prs.sub", { n: items().length, ready: ready() })}
          </p>
        </div>
        <div class="actions">
          <Show when={!scoped() || scoped()?.github}>
            <a class="btn ghost" href="#">
              <Logo name="github" />
              {scoped()?.github ? t("prs.open_github") : "GitHub"}
            </a>
          </Show>
        </div>
      </header>
      <Show when={granted()[0]}>
        {(a) => (
          <div class="auto">
            <Icon name="check" />
            <span>
              <b>{t("prs.auto_title")}</b> {t("prs.auto_text", { project: a().project })}
            </span>
            <a class="btn sm ghost" href={href("/reglages")}>
              {t("prs.tune")}
            </a>
          </div>
        )}
      </Show>
      <div>
        <For each={GROUPS}>
          {(g) => {
            const xs = () => items().filter((p) => p.state === g.state);
            return (
              <Show when={xs().length > 0}>
                <div class="grp-h">
                  <b>{t(g.label)}</b>
                  <span class="muted">{xs().length}</span>
                  <small>{t(g.hint)}</small>
                </div>
                <div class="list">
                  <For each={xs()}>{(p) => <Row pr={p} />}</For>
                </div>
              </Show>
            );
          }}
        </For>
        <Show when={items().length === 0 && !data.loading}>
          <div class="card empty">
            <b>{t("prs.none")}</b>
            {scoped() && !scoped()?.github ? t("prs.none_local") : t("prs.none_hint")}
          </div>
        </Show>
      </div>
    </main>
  );
}
