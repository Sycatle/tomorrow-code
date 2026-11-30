import { createEffect, createMemo, createSignal, For, Match, Show, Switch } from "solid-js";
import { state } from "../../data";
import { queue, resolve, snooze } from "../../decisions";
import { age } from "../../format";
import type { Decision } from "../../gen/Decision";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { Icon, ProviderLogo } from "../../shell/Icon";

export const [openDecision, setOpenDecision] = createSignal<string | null>(null);

const short = (name: string) => name.split(" :")[0]?.split(" (")[0] ?? name;

function Gauge(props: { name: string }) {
  const a = () => state.accounts.find((x) => x.name === props.name || x.id === props.name);
  const pct = () =>
    a()?.usage.kind === "subscription" ? (a()?.usage as { window_5h: number }).window_5h : 0;
  return (
    <div class="gauge">
      <div class="top">
        <span>
          <ProviderLogo provider={a()?.provider ?? ""} /> {props.name} · {t("drawer.window5")}
        </span>
        <span class="num" classList={{ "sig-warn": pct() >= 85, muted: pct() < 85 }}>
          {pct()} %
        </span>
      </div>
      <div class="bar" classList={{ hot: pct() >= 85 }}>
        <i style={{ width: `${pct()}%` }} />
      </div>
    </div>
  );
}

function Body(props: { d: Decision }) {
  const d = () => props.d.detail;
  return (
    <Switch>
      <Match
        when={d().kind === "delivery" ? (d() as Extract<Decision["detail"], { kind: "delivery" }>) : null}
      >
        {(x) => (
          <>
            <ul class="proofs">
              <For each={x().proofs}>
                {(p) => (
                  <li>
                    <span class="ok">✓</span>
                    {p.label}
                    <Show when={p.secs}>
                      <span class="num">
                        {p.secs && p.secs >= 60
                          ? `${Math.floor(p.secs / 60)} min ${String(p.secs % 60).padStart(2, "0")}`
                          : `${p.secs} s`}
                      </span>
                    </Show>
                  </li>
                )}
              </For>
            </ul>
            <div class="note">
              <Icon name="alert" />
              <span>{t("drawer.irreversible")}</span>
            </div>
          </>
        )}
      </Match>
      <Match when={d().kind === "scoping" ? (d() as Extract<Decision["detail"], { kind: "scoping" }>) : null}>
        {(x) => (
          <For each={x().questions}>
            {(q, k) => (
              <div class="qz">
                <b>{q.text}</b>
                <For each={q.options}>
                  {(op, j) => (
                    <label>
                      <input type="radio" name={`q${k()}`} checked={j() === 0} />
                      {op}
                      <Show when={j() === 0}>
                        <span class="rec">{t("drawer.recommended")}</span>
                      </Show>
                    </label>
                  )}
                </For>
              </div>
            )}
          </For>
        )}
      </Match>
      <Match when={d().kind === "budget" ? (d() as Extract<Decision["detail"], { kind: "budget" }>) : null}>
        {(x) => <For each={x().accounts}>{(name) => <Gauge name={name} />}</For>}
      </Match>
      <Match when={d().kind === "drift" ? (d() as Extract<Decision["detail"], { kind: "drift" }>) : null}>
        {(x) => (
          <>
            <p style="margin:0 0 10px">{t("drawer.levers")}</p>
            <For each={x().levers}>
              {(l, i) => (
                <div class="lever">
                  <span>
                    {l.label}
                    <br />
                    <small>{l.note}</small>
                  </span>
                  <button
                    class="btn sm"
                    classList={{ primary: i() === 0 }}
                    type="button"
                    onClick={() => {
                      resolve([props.d], l.label);
                      setOpenDecision(null);
                    }}
                  >
                    {l.result}
                  </button>
                </div>
              )}
            </For>
          </>
        )}
      </Match>
      <Match when={d().kind === "trust" ? (d() as Extract<Decision["detail"], { kind: "trust" }>) : null}>
        {(x) => (
          <>
            <p style="margin:0 0 8px">{t("drawer.trust_intro", { n: x().streak.length })}</p>
            <div class="trust">
              <For each={x().streak}>{() => <i />}</For>
            </div>
            <ul class="proofs">
              <For each={x().points}>
                {(p) => (
                  <li>
                    <span class="ok">✓</span>
                    {p}
                  </li>
                )}
              </For>
            </ul>
            <div class="note">
              <Icon name="alert" />
              <span>{x().note}</span>
            </div>
          </>
        )}
      </Match>
      <Match
        when={d().kind === "question" ? (d() as Extract<Decision["detail"], { kind: "question" }>) : null}
      >
        {(x) => (
          <div class="qz">
            <b>{x().question.text}</b>
            <For each={x().question.options}>
              {(op, j) => (
                <label>
                  <input type="radio" name="b" checked={j() === 0} />
                  {op}
                  <Show when={j() === 0}>
                    <span class="rec">{t("drawer.proposed")}</span>
                  </Show>
                </label>
              )}
            </For>
          </div>
        )}
      </Match>
      <Match
        when={d().kind === "permission" ? (d() as Extract<Decision["detail"], { kind: "permission" }>) : null}
      >
        {(x) => (
          <>
            <pre class="code">$ {x().command}</pre>
            <div class="note">
              <Icon name="alert" />
              <span>{x().note}</span>
            </div>
          </>
        )}
      </Match>
    </Switch>
  );
}

/** Side drawer (full screen on a phone): its content depends on the kind of decision. */
export function Drawer() {
  const decision = createMemo(() => queue().find((d) => d.id === openDecision()));
  const [sendingBack, setSendingBack] = createSignal(false);
  const [note, setNote] = createSignal("");
  let primary: HTMLButtonElement | undefined;

  createEffect(() => {
    if (openDecision() && !decision()) setOpenDecision(null);
  });
  createEffect(() => {
    if (decision()) {
      setSendingBack(false);
      setNote("");
      queueMicrotask(() => primary?.focus());
    }
  });
  const close = () => setOpenDecision(null);
  const objective = () => state.objectives.find((o) => o.id === decision()?.objective);
  const dot = () => state.projects.find((p) => p.id === decision()?.project);

  return (
    <div class="drawer-scrim" hidden={!decision()} onClick={(e) => e.target === e.currentTarget && close()}>
      <aside class="drawer" role="dialog" aria-label={t("drawer.aria")}>
        <Show when={decision()}>
          {(d) => (
            <>
              <div class="dr-h">
                <Show when={dot()}>{(p) => <span class={`pdot p${p().color}`} />}</Show>
                <span>
                  {d().project ?? t("drawer.all_projects")}
                  {objective() ? ` · ${short(objective()?.name ?? "")}` : ""}
                </span>
                <span class="sp" />
                <span class="num">{t("drawer.ago", { age: age(d().created_at) || t("drawer.now") })}</span>
                <button class="btn ghost icon sm" type="button" title={t("drawer.close")} onClick={close}>
                  <Icon name="x" />
                </button>
              </div>
              <div class="dr-b">
                <h3>{d().title}</h3>
                <p class="lead">{d().context}</p>
                <Body d={d()} />
                <Show when={sendingBack()}>
                  <textarea
                    class="note"
                    rows="3"
                    placeholder={t("drawer.send_back_note")}
                    value={note()}
                    onInput={(e) => setNote(e.currentTarget.value)}
                    ref={(el) => queueMicrotask(() => el.focus())}
                  />
                </Show>
              </div>
              <div class="dr-f">
                <Show
                  when={sendingBack()}
                  fallback={
                    <>
                      <button
                        class="btn primary"
                        type="button"
                        ref={primary}
                        onClick={() => {
                          resolve([d()]);
                          close();
                        }}
                      >
                        {d().action}
                      </button>
                      <Show when={d().kind === "delivery"}>
                        <button class="btn" type="button" onClick={() => setSendingBack(true)}>
                          {t("drawer.send_back")}
                        </button>
                        <a
                          class="btn"
                          href="/pull-requests"
                          onClick={(e) => {
                            e.preventDefault();
                            close();
                            navigate("/pull-requests");
                          }}
                        >
                          {t("drawer.see_delivery")}
                        </a>
                      </Show>
                      <Show when={d().kind !== "drift"}>
                        <button
                          class="btn ghost"
                          type="button"
                          onClick={() => {
                            snooze([d()]);
                            close();
                          }}
                        >
                          {t("queue.later")}
                        </button>
                      </Show>
                    </>
                  }
                >
                  <button
                    class="btn primary"
                    type="button"
                    disabled={!note().trim()}
                    onClick={() => {
                      resolve([d()], "send_back", note().trim());
                      close();
                    }}
                  >
                    {t("drawer.send_back_go")}
                  </button>
                </Show>
              </div>
            </>
          )}
        </Show>
      </aside>
    </div>
  );
}
