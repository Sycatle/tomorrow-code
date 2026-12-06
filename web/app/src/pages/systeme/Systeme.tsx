import { createResource, createSignal, For, onCleanup, Show } from "solid-js";
import { ask, isEmpty, send, state } from "../../data";
import { ago, clock, dayUnit, nowSecs, projectName } from "../../format";
import type { Access } from "../../gen/Access";
import type { AuditKind } from "../../gen/AuditKind";
import type { Command } from "../../gen/Command";
import type { HostReport } from "../../gen/HostReport";
import type { Pairing } from "../../gen/Pairing";
import type { Reply } from "../../gen/Reply";
import type { SandboxMode } from "../../gen/SandboxMode";
import type { SandboxReport } from "../../gen/SandboxReport";
import type { SystemReport } from "../../gen/SystemReport";
import type { Key } from "../../i18n";
import { t } from "../../i18n";
import { disablePush, enablePush, pushSupported, testPush } from "../../push";
import { href } from "../../router";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";
import { Rich } from "../session/Rich";
import { EmptyBig } from "../shared/EmptyBig";
import "./systeme.css";

const KIND: Record<AuditKind, [string, string]> = {
  human: ["", "human"],
  judge: ["", "human"],
  rule: ["", "human"],
  deny: ["bad", "block"],
  sandbox: ["bad", "block"],
  secret: ["warn", "data"],
  untrusted: ["warn", "data"],
};
const FILTERS: [string, Key][] = [
  ["all", "sys.f.all"],
  ["block", "sys.f.block"],
  ["human", "sys.f.human"],
  ["data", "sys.f.data"],
];

async function load(): Promise<SystemReport | null> {
  const res = await fetch("/api/system");
  return res.ok ? ((await res.json()) as SystemReport) : null;
}

function Gauge(props: { label: string; pct: number; right: string }) {
  return (
    <div class="gauge">
      <div class="top">
        <span>{props.label}</span>
        <span class={`num ${props.pct >= 85 ? "warn" : "muted"}`}>{props.right}</span>
      </div>
      <div class={`bar ${props.pct >= 95 ? "full" : props.pct >= 85 ? "hot" : ""}`}>
        <i style={{ width: `${props.pct}%` }} />
      </div>
    </div>
  );
}

function days(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const j = dayUnit();
  return d ? (h && d < 10 ? `${d} ${j} ${h} h` : `${d} ${j}`) : `${h} h`;
}

/** `tmrw remote add` through the daemon: the host set up over SSH, the accounts ticked sent. */
function AddOverSsh(p: { done: () => void }) {
  const [host, setHost] = createSignal("");
  const [chosen, setChosen] = createSignal<string[]>([]);
  const [dev, setDev] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [why, setWhy] = createSignal("");
  const submit = async () => {
    const name = host().trim();
    if (!name || busy()) return;
    setBusy(true);
    setWhy("");
    toast(t("sys.ssh_adding", { host: name }));
    // The daemon rejects a failed bootstrap with its cause as the body: shown as is.
    const cause = await fetch("/api/commands", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ cmd: "add_host", host: name, accounts: chosen(), dev: dev() } satisfies Command),
    })
      .then(async (res) => {
        if (!res.ok) return (await res.text()) || String(res.status);
        const reply = (await res.json()) as Reply;
        if (reply.reply === "answer") toast(reply.text);
        return "";
      })
      .catch((e: unknown) => String(e));
    setBusy(false);
    if (cause) {
      setWhy(cause);
      toast(t("sys.ssh_failed", { host: name }));
    } else p.done();
  };
  return (
    <div class="ssh-add">
      <b class="strong">{t("sys.ssh_title")}</b>
      <input
        class="input"
        placeholder={t("sys.ssh_host")}
        value={host()}
        onInput={(e) => setHost(e.currentTarget.value)}
        onKeyDown={(e) => e.key === "Enter" && void submit()}
      />
      <Show when={state.accounts.length > 0}>
        <small>{t("sys.ssh_accounts")}</small>
        <For each={state.accounts}>
          {(a) => (
            <label>
              <input
                type="checkbox"
                checked={chosen().includes(a.id)}
                onChange={(e) =>
                  setChosen(
                    e.currentTarget.checked ? [...chosen(), a.id] : chosen().filter((id) => id !== a.id),
                  )
                }
              />{" "}
              {a.provider}/{a.name}
            </label>
          )}
        </For>
      </Show>
      <label>
        <input type="checkbox" checked={dev()} onChange={(e) => setDev(e.currentTarget.checked)} />{" "}
        {t("sys.ssh_dev")}
      </label>
      <button class="btn sm" type="button" disabled={busy() || !host().trim()} onClick={() => void submit()}>
        {t("sys.ssh_add")}
      </button>
      <Show when={why()}>
        <pre class="code bad">{why()}</pre>
      </Show>
    </div>
  );
}

function Host(props: { h: HostReport; mutate: () => void }) {
  const h = () => props.h;
  const info = () => state.hosts.find((x) => x.id === h().host);
  const projects = () => state.projects.filter((p) => p.host === h().host);
  const online = () => h().last_seen === null;
  const agents = () =>
    state.sessions.filter((s) => projects().some((p) => p.id === s.project) && s.state === "working").length;
  const hot = () => online() && ((h().cpu_pct ?? 0) >= 85 || (h().disk_pct ?? 0) >= 80);
  const head = (
    <div class="h-top">
      <span class={`h-dot ${!online() ? "off" : hot() ? "warn" : ""}`} />
      <b>{info()?.name ?? h().host}</b>
      <small>{info()?.detail}</small>
      <span class="sp" />
      <Show when={online()}>
        <span class={`tag ${h().update_to ? "warn" : ""}`}>
          tmrw {h().version}
          {h().update_to ? ` · ${t("sys.update_avail", { v: h().update_to ?? "" })}` : ""}
        </span>
      </Show>
    </div>
  );
  return (
    <Show
      when={online()}
      fallback={
        <div class="card host off">
          {head}
          <div class="h-off">{t("sys.unreachable", { since: ago(h().last_seen ?? 0) })}</div>
          <div style="display:flex;gap:8px">
            <button
              class="btn sm"
              type="button"
              onClick={() => toast(t("sys.still_down", { name: info()?.name ?? h().host }))}
            >
              {t("state.retry")}
            </button>
            <button
              class="btn sm ghost danger"
              type="button"
              onClick={() => {
                void send({ cmd: "forget_host", host: h().host });
                props.mutate();
                toast(t("sys.forgotten", { name: info()?.name ?? h().host }), {
                  undo: () => toast(t("sys.restored")),
                });
              }}
            >
              {t("sys.forget")}
            </button>
          </div>
        </div>
      }
    >
      <div class="card host">
        {head}
        <div class="h-res">
          <Gauge label={t("sys.cpu")} pct={h().cpu_pct ?? 0} right={`${h().cpu_pct} %`} />
          <Gauge label={t("sys.ram")} pct={h().ram_pct ?? 0} right={h().ram_label ?? ""} />
          <Gauge label={t("sys.disk")} pct={h().disk_pct ?? 0} right={h().disk_label ?? ""} />
        </div>
        <div class="h-meta">
          <span>{t("sys.agents_on", { n: agents(), slots: h().slots })}</span>
          <Show when={h().note}>
            <span>{h().note}</span>
          </Show>
          <span>
            {t("sys.uptime")} <b>{days(h().uptime_secs ?? 0)}</b>
          </span>
          <span>
            {t("sys.journal")} <b>{h().journal_label}</b>
          </span>
          <For each={projects()}>
            {(p) => (
              <span>
                <span class={`pdot p${p.color}`} />
                {projectName(p.id)}
              </span>
            )}
          </For>
        </div>
        <Show when={hot() && h().clean_note}>
          <div class="h-off sig-warn">
            {h().clean_note}{" "}
            <button
              class="btn sm"
              type="button"
              style="margin-left:6px"
              onClick={() => {
                void send({ cmd: "clean_worktrees", host: h().host });
                toast(t("sys.cleaned", { name: info()?.name ?? h().host }));
              }}
            >
              {t("sys.clean")}
            </button>
          </div>
        </Show>
      </div>
    </Show>
  );
}

const MODES: SandboxMode[] = ["auto_allow", "regular", "off"];

function Sandbox(props: { s: SandboxReport; mutate: () => void }) {
  const s = () => props.s;
  const [pattern, setPattern] = createSignal("");
  const act = (cmd: Parameters<typeof send>[0]) => {
    void send(cmd);
    props.mutate();
    toast(t("sys.sb.saved"));
  };
  const ns = () => t(`sys.sb.${s().namespaces}` as Key);
  return (
    <section class="section" id="sandbox">
      <div class="label">
        {t("sys.sandbox")}
        <span class="sp" />
        <code style="text-transform:none;letter-spacing:0">/sandbox</code>
      </div>
      <div class="card">
        <h3>{t("sys.sb.mode")}</h3>
        <div class="chips" role="group" aria-label={t("sys.sb.mode")}>
          <For each={MODES}>
            {(m) => (
              <button
                class="chip"
                type="button"
                aria-pressed={s().mode === m}
                onClick={() => act({ cmd: "set_sandbox_mode", mode: m })}
              >
                {t(`sys.sb.${m}` as Key)}
              </button>
            )}
          </For>
        </div>
        <h3>{t("sys.sb.fallback")}</h3>
        <div class="chips" role="group" aria-label={t("sys.sb.fallback")}>
          <For each={[false, true]}>
            {(strict) => (
              <button
                class="chip"
                type="button"
                aria-pressed={s().strict === strict}
                onClick={() => act({ cmd: "set_sandbox_strict", strict })}
              >
                {t(strict ? "sys.sb.strict" : "sys.sb.allowed")}
              </button>
            )}
          </For>
        </div>
        <h3>{t("sys.sb.excluded")}</h3>
        <p class="muted">
          <Show when={s().excluded.length} fallback={t("sys.sb.none")}>
            <For each={s().excluded}>{(p) => <code style="margin-right:8px">{p}</code>}</For>
          </Show>
        </p>
        <form
          style="display:flex;gap:8px"
          onSubmit={(e) => {
            e.preventDefault();
            const p = pattern().trim();
            if (!p) return;
            act({ cmd: "exclude_sandbox_command", pattern: p });
            setPattern("");
          }}
        >
          <input
            class="input"
            value={pattern()}
            placeholder={t("sys.sb.exclude_ph")}
            aria-label={t("sys.sb.excluded")}
            onInput={(e) => setPattern(e.currentTarget.value)}
          />
          <button class="btn sm" type="submit">
            {t("sys.sb.exclude_btn")}
          </button>
        </form>
        <h3>{t("sys.sb.deps")}</h3>
        <p class="muted">
          {t("sys.sb.bwrap")} :{" "}
          <Show when={s().bwrap} fallback={t("sys.sb.missing")}>
            <code>{s().bwrap}</code>
          </Show>
          <br />
          {t("sys.sb.seccomp")} : {t(s().unix_sockets ? "sys.sb.sockets_on" : "sys.sb.sockets_off")}
          <br />
          {t("sys.sb.ns")} : {ns()}
          <Show when={s().reason}> · {s().reason}</Show>
        </p>
      </div>
    </section>
  );
}

export default function Systeme() {
  const [report, { refetch }] = createResource(load);
  const [adding, setAdding] = createSignal(false);
  const [skip, setSkip] = createSignal(false);
  const empty = () => isEmpty() && !skip();
  const [pair, setPair] = createSignal<Pairing | null>(null);
  const [access] = createResource(async () => {
    const res = await fetch("/api/access");
    return res.ok ? ((await res.json()) as Access) : null;
  });
  const [ttl, setTtl] = createSignal(299);
  const [filter, setFilter] = createSignal("all");
  let timer: ReturnType<typeof setInterval> | undefined;
  onCleanup(() => clearInterval(timer));

  const openPair = async () => {
    const res = await fetch("/api/pairing");
    if (!res.ok) return;
    const p = (await res.json()) as Pairing;
    setPair(p);
    clearInterval(timer);
    timer = setInterval(() => {
      const left = p.expires_at - nowSecs();
      setTtl(left);
      if (left <= 0) {
        clearInterval(timer);
        setPair(null);
      }
    }, 1000);
    setTtl(p.expires_at - nowSecs());
  };
  const events = () =>
    (report()?.audit ?? []).filter((a) => filter() === "all" || KIND[a.kind][1] === filter());

  return (
    <main class="page read pg-systeme">
      <header class="page-head">
        <div>
          <h1>{t("nav.system")}</h1>
          <p>{empty() ? t("onb.nothing") : t("sys.sub")}</p>
        </div>
      </header>
      <Show
        when={!empty()}
        fallback={
          <EmptyBig
            title={t("empty.system")}
            text={t("empty.system_d")}
            actions={[
              {
                label: t("empty.system_act"),
                run: () => {
                  setSkip(true);
                  void openPair();
                },
              },
            ]}
          />
        }
      >
        <Show when={report()}>
          {(r) => (
            <>
              <section class="section" id="hotes">
                <div class="label">
                  {t("sys.hosts")} <span class="n">{r().hosts.length}</span>
                  <span class="sp" />
                  <button
                    class="btn sm"
                    type="button"
                    style="text-transform:none;letter-spacing:0"
                    onClick={() => setAdding(!adding())}
                  >
                    {t("sys.add_host")}
                  </button>
                </div>
                <div class="hosts">
                  <For each={r().hosts}>{(h) => <Host h={h} mutate={() => void refetch()} />}</For>
                </div>
                <Show when={adding()}>
                  <div class="card add-host">
                    <b class="strong">{t("sys.add_machine")}</b>
                    <ol>
                      <li>
                        {t("sys.add_1")} <code>curl -fsSL tmrw.sh | sh</code> {t("sys.add_then")}{" "}
                        <code>tmrw daemon --join</code>.
                      </li>
                      <li>
                        {t("sys.add_2")}{" "}
                        <input
                          class="input"
                          inputmode="numeric"
                          maxlength="6"
                          placeholder="000000"
                          style="width:110px;display:inline-block;height:28px;margin-left:4px;font-family:var(--mono)"
                          ref={(el) => queueMicrotask(() => el.focus())}
                          onInput={(e) => {
                            if (e.currentTarget.value.length === 6) {
                              const code = e.currentTarget.value;
                              e.currentTarget.value = "";
                              setAdding(false);
                              void ask({ cmd: "join_host", code }).then((reply) => {
                                if (reply?.reply === "answer") {
                                  toast(t("sys.joined", { host: reply.text }));
                                  void refetch();
                                } else {
                                  toast(t("sys.join_failed"));
                                }
                              });
                            }
                          }}
                        />
                      </li>
                      <li>{t("sys.add_3")}</li>
                    </ol>
                    <AddOverSsh
                      done={() => {
                        setAdding(false);
                        void refetch();
                      }}
                    />
                  </div>
                </Show>
              </section>

              <section class="section">
                <div class="label" id="appareils">
                  {t("sys.devices")} <span class="n">{r().devices.length}</span>
                  <span class="sp" />
                  <button
                    class="btn sm"
                    type="button"
                    style="text-transform:none;letter-spacing:0"
                    onClick={() => void openPair()}
                  >
                    {t("sys.pair")}
                  </button>
                </div>
                <div class="list">
                  <For each={r().devices}>
                    {(d) => (
                      <div class="item dev">
                        <span class="ico">
                          <Icon
                            name={d.kind === "phone" ? "phone" : d.kind === "script" ? "code" : "laptop"}
                          />
                        </span>
                        <span class="t">
                          <b>{d.name}</b>
                          <small>
                            {d.detail} · {t("sys.seen", { when: d.current ? t("sys.now") : ago(d.seen) })}
                          </small>
                        </span>
                        <span class="meta">
                          <Show when={d.push}>
                            <span class="tag">{t("sys.push")}</span>
                          </Show>
                          <Show
                            when={d.current}
                            fallback={
                              <button
                                class="btn sm danger"
                                type="button"
                                onClick={() => {
                                  void send({ cmd: "revoke_device", name: d.name });
                                  void refetch();
                                  toast(t("sys.revoked", { name: d.name }), {
                                    undo: () => toast(t("sys.restored")),
                                  });
                                }}
                              >
                                {t("sys.revoke")}
                              </button>
                            }
                          >
                            <span class="tag">{t("sys.this_device")}</span>
                          </Show>
                        </span>
                      </div>
                    )}
                  </For>
                </div>
                <Show when={pushSupported()}>
                  <div class="row" style="gap:8px;margin-top:8px;flex-wrap:wrap;align-items:center">
                    <Show
                      when={r().devices.some((d) => d.current && d.push)}
                      fallback={
                        <button
                          class="btn sm"
                          type="button"
                          onClick={() =>
                            void enablePush().then((ok) => {
                              toast(t(ok ? "sys.push_sent" : "sys.push_none"));
                              if (ok) void testPush();
                              void refetch();
                            })
                          }
                        >
                          {t("sys.push_on")}
                        </button>
                      }
                    >
                      <button
                        class="btn sm"
                        type="button"
                        onClick={() =>
                          void testPush().then((ok) => toast(t(ok ? "sys.push_sent" : "sys.push_failed")))
                        }
                      >
                        {t("sys.push_test")}
                      </button>
                      <button
                        class="btn sm ghost"
                        type="button"
                        onClick={() => void disablePush().then(() => void refetch())}
                      >
                        {t("sys.push_off")}
                      </button>
                    </Show>
                    <small class="muted">{t("sys.push_types")}</small>
                  </div>
                </Show>
                <Show when={access()}>
                  {(a) => (
                    <div class="card pair">
                      <Show when={a().qr_svg}>
                        <div class="qr" aria-label={t("sys.qr")} innerHTML={a().qr_svg ?? ""} />
                      </Show>
                      <div>
                        <h3>{t("sys.access")}</h3>
                        <Show when={a().funnel}>
                          <p style="color:var(--bad, #c0392b)">{t("sys.funnel")}</p>
                        </Show>
                        <Show when={a().state === "served"}>
                          <p class="muted">
                            {t("sys.served")} <code>{a().url}</code>
                          </p>
                        </Show>
                        <Show when={a().state === "not_served"}>
                          <p class="muted">{t("sys.not_served")}</p>
                          <p>
                            <code>{a().serve_command}</code>
                          </p>
                        </Show>
                        <Show when={a().state === "absent"}>
                          <p class="muted">{t("sys.absent")}</p>
                          <p>
                            <code>{a().ssh_command}</code>
                          </p>
                          <p class="muted">
                            <a href={a().install_url} target="_blank" rel="noreferrer">
                              {t("sys.install")}
                            </a>
                          </p>
                        </Show>
                      </div>
                    </div>
                  )}
                </Show>
                <Show when={pair()}>
                  {(p) => (
                    <div class="card pair">
                      <div class="qr" aria-label={t("sys.qr")} innerHTML={p().qr_svg} />
                      <div>
                        <h3>{t("sys.scan")}</h3>
                        <p class="muted" style="margin:4px 0 0">
                          {t("sys.pair_text")}{" "}
                          <b class="num strong">
                            {Math.floor(ttl() / 60)}:{String(Math.max(0, ttl() % 60)).padStart(2, "0")}
                          </b>
                          . {t("sys.pair_net")}
                        </p>
                        <ol>
                          <li>{t("sys.pair_1")}</li>
                          <li>{t("sys.pair_2")}</li>
                          <li>{t("sys.pair_3")}</li>
                        </ol>
                        <p class="muted" style="margin:12px 0 0;font-size:var(--fs-xs)">
                          {t("sys.pair_cli")} <code>tmrw web pair</code> {t("sys.pair_cli2")}
                        </p>
                      </div>
                    </div>
                  )}
                </Show>
              </section>

              <Show when={r().sandbox}>{(sb) => <Sandbox s={sb()} mutate={() => void refetch()} />}</Show>

              <section class="section" id="maintenance">
                <div class="label">{t("sys.maintenance")}</div>
                <div class="list maint">
                  <For each={r().maintenance}>
                    {(m) => (
                      <div class="row">
                        <span>
                          <b>{t(`sys.m.${m.id}_title` as Key)}</b>
                          <small>{m.detail}</small>
                        </span>
                        <Show
                          when={m.id === "retention"}
                          fallback={
                            <button
                              class={`btn sm ${m.id === "update" ? "" : "ghost"}`}
                              type="button"
                              onClick={() => {
                                void send({ cmd: "run_maintenance", id: m.id });
                                toast(t(`sys.m.${m.id}` as Key));
                              }}
                            >
                              {t(`sys.m.${m.id}_btn` as Key)}
                            </button>
                          }
                        >
                          <a class="btn sm ghost" href={href("/reglages")}>
                            {t("goal.tune")}
                          </a>
                        </Show>
                      </div>
                    )}
                  </For>
                </div>
              </section>

              <section class="section" id="securite">
                <div class="label">
                  {t("sys.audit")}
                  <span class="sp" />
                  <code style="text-transform:none;letter-spacing:0">tmrw audit</code>
                </div>
                <div class="chips" style="margin-bottom:10px" role="group" aria-label={t("sys.filter")}>
                  <For each={FILTERS}>
                    {([k, key]) => (
                      <button
                        class="chip"
                        type="button"
                        aria-pressed={filter() === k}
                        onClick={() => setFilter(k)}
                      >
                        {t(key)}
                      </button>
                    )}
                  </For>
                </div>
                <div class="list">
                  <For each={events()}>
                    {(a) => (
                      <div class="ev">
                        <span class="t">{clock(a.at)}</span>
                        <span class={`tag ${KIND[a.kind][0]}`}>{a.label}</span>
                        <span class="txt">
                          <Rich text={a.text} />
                          <span class="s">{a.session}</span>
                        </span>
                      </div>
                    )}
                  </For>
                </div>
              </section>
            </>
          )}
        </Show>
      </Show>
    </main>
  );
}
