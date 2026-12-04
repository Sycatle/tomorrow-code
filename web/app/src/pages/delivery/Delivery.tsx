import { createResource, createSignal, For, Show } from "solid-js";
import { send } from "../../data";
import { clock, duration } from "../../format";
import type { Delivery } from "../../gen/Delivery";
import { locale, t } from "../../i18n";
import { href, navigate, param } from "../../router";
import { Icon, Logo } from "../../shell/Icon";
import { toast } from "../../ui";
import { Rich } from "../session/Rich";
import { Part } from "../session/Step";
import "./delivery.css";

async function load(pr: string): Promise<Delivery | null> {
  const res = await fetch(`/api/delivery?pr=${pr}`);
  return res.ok ? ((await res.json()) as Delivery) : null;
}

const money = (cents: number) =>
  `≈ ${new Intl.NumberFormat(locale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(cents / 100)} $`;
const number = (n: number) => new Intl.NumberFormat(locale()).format(n);

export default function DeliveryPage() {
  const [data] = createResource(() => param("pr") ?? "", load);
  const [merged, setMerged] = createSignal(false);
  const isMerged = () => merged() || data()?.merged;
  return (
    <main class="page pg-delivery">
      <Show
        when={data()}
        fallback={
          <div class="box">
            <div class="calm">
              <span>{data.loading ? t("state.loading") : t("delivery.missing")}</span>
            </div>
          </div>
        }
      >
        {(d) => (
          <>
            <a class="crumb" href={href("/")}>
              <Icon name="left" />
              {t("nav.view")}
            </a>
            <header class="page-head" style="margin-bottom:16px">
              <div>
                <h1>{d().title}</h1>
                <div class="tags">
                  <a class="tag mono" href="#" style="text-decoration:none">
                    <Icon name="pr" />
                    PR #{d().number}
                  </a>
                  <span class="tag mono">{d().branch} → main</span>
                  <Show when={d().ticket}>
                    <a class="tag mono" href={href("/tickets")} style="text-decoration:none">
                      {d().ticket}
                    </a>
                  </Show>
                  <span class="tag">{d().objective}</span>
                  <span class="tag">
                    {t(`cmp.level.${d().autonomy}` as const).toLowerCase()} · {duration(d().secs)}
                  </span>
                </div>
              </div>
            </header>

            <div class="card decide">
              <Show
                when={isMerged()}
                fallback={
                  <>
                    <div class="what">
                      <span class="st att" />
                      <span>
                        <b>{t("delivery.ready")}</b> ·{" "}
                        {t("delivery.waiting", {
                          age: duration(
                            Math.max(0, Math.floor(Date.now() / 1000) - (d().waiting_since ?? 0)),
                          ),
                        })}
                      </span>
                    </div>
                    <div class="acts">
                      <button
                        class="btn primary"
                        type="button"
                        onClick={() => {
                          void send({ cmd: "merge_pr", number: d().number });
                          setMerged(true);
                          toast(t("prs.merged", { n: d().number }), {
                            undo: () => {
                              setMerged(false);
                            },
                          });
                        }}
                      >
                        {t("prs.merge")}
                      </button>
                      <button class="btn" type="button" onClick={() => navigate("/")}>
                        {t("drawer.send_back")}
                      </button>
                      <a class="btn ghost" href="#">
                        <Logo name="github" />
                        GitHub
                      </a>
                    </div>
                  </>
                }
              >
                <div class="what">
                  <span class="st ok" />
                  <span>
                    <b>{t("delivery.merged")}</b> · {t("delivery.just_now")}
                  </span>
                </div>
                <div class="acts">
                  <a class="btn" href={href("/")}>
                    {t("delivery.back")}
                  </a>
                </div>
              </Show>
            </div>

            <div class="cols">
              <div>
                <section class="section">
                  <div class="label">{t("delivery.changed")}</div>
                  <div class="card card-pad">
                    <ul class="changes">
                      <For each={d().changes}>{(c) => <li>{c}</li>}</For>
                    </ul>
                  </div>
                </section>
                <section class="section">
                  <div class="label">{t("delivery.proven")}</div>
                  <div class="card card-pad" style="padding-top:4px;padding-bottom:4px">
                    <For each={d().proofs}>
                      {(p, i) => (
                        <details class="z" open={p.open} style={i() === 0 ? "border-top:0" : undefined}>
                          <summary>
                            <span class="what">
                              <span class="ok">✓</span> <Rich text={p.label} />
                            </span>
                            <span class="side num">{p.summary}</span>
                          </summary>
                          <div class="body">
                            <For each={p.body}>{(b) => <Part p={b} />}</For>
                          </div>
                        </details>
                      )}
                    </For>
                  </div>
                </section>
                <section class="section">
                  <div class="label">
                    {t("delivery.files")} <span class="n">{d().files_total}</span>
                    <span class="sp" />
                    <span class="num" style="text-transform:none;letter-spacing:0">
                      <span class="plus">+{number(d().added)}</span>{" "}
                      <span class="minus">−{number(d().removed)}</span>
                    </span>
                  </div>
                  <div class="card card-pad" style="padding-top:4px;padding-bottom:4px">
                    <For each={d().files}>
                      {(f, i) => (
                        <details class="z" style={i() === 0 ? "border-top:0" : undefined}>
                          <summary>
                            <span class="what file">
                              <code>{f.path}</code>
                            </span>
                            <span class="side">
                              <span class="plus">+{f.added}</span>
                              <Show when={f.removed}>
                                <span class="minus">−{f.removed}</span>
                              </Show>
                            </span>
                          </summary>
                          <div class="body">
                            <pre class="diff">
                              <span class="hunk">{f.hunk}</span>
                              <For each={f.lines}>
                                {(l) => (
                                  <span class={l.kind === "added" ? "a" : l.kind === "removed" ? "d" : ""}>
                                    {l.text}
                                  </span>
                                )}
                              </For>
                            </pre>
                          </div>
                        </details>
                      )}
                    </For>
                    <button
                      class="more"
                      type="button"
                      style="border-top:1px solid var(--border);padding-left:0"
                    >
                      {t("delivery.more_files", { n: d().files_total - d().files.length })}
                    </button>
                  </div>
                </section>
              </div>
              <aside>
                <section class="section">
                  <div class="label">{t("delivery.cost")}</div>
                  <div class="card card-pad">
                    <div class="kv">
                      <span>{t("delivery.k.duration")}</span>
                      <span>{duration(d().secs)}</span>
                      <span>{t("cmp.pill.account")}</span>
                      <span>{d().account}</span>
                      <span>{t("delivery.k.quota")}</span>
                      <span>{d().quota}</span>
                      <span>{t("delivery.k.equiv")}</span>
                      <span>{money(d().equiv_cents)}</span>
                      <span>{t("delivery.k.cache")}</span>
                      <span>{d().cache_pct} %</span>
                      <span>{t("delivery.k.subagents")}</span>
                      <span>{d().subagents}</span>
                      <span>{t("delivery.k.retries")}</span>
                      <span>{d().retries}</span>
                    </div>
                  </div>
                </section>
                <section class="section">
                  <div class="label">{t("delivery.timeline")}</div>
                  <div class="card card-pad">
                    <ol class="tl">
                      <For each={d().timeline}>
                        {(e) => (
                          <li classList={{ key: e.key }}>
                            <span class="t">{clock(e.at)}</span>
                            <span class="dot" />
                            <span classList={{ bad: e.bad }}>{e.text}</span>
                          </li>
                        )}
                      </For>
                    </ol>
                  </div>
                </section>
              </aside>
            </div>
          </>
        )}
      </Show>
    </main>
  );
}
