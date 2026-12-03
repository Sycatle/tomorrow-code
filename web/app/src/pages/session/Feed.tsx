import { createSignal, For, Match, onCleanup, onMount, Show, Switch } from "solid-js";
import { clock, exact, nowSecs } from "../../format";
import type { Block } from "../../gen/Block";
import type { Recap } from "../../gen/Recap";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { Turn } from "../../gen/Turn";
import type { Waiting } from "../../gen/Waiting";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";
import { Rich } from "./Rich";
import { StepView } from "./Step";

function BlockView(props: { b: Block }) {
  return (
    <Switch>
      <Match when={props.b.block === "intent" ? (props.b as Extract<Block, { block: "intent" }>) : null}>
        {(x) => (
          <p class="intent">
            <Rich text={x().text} />
          </p>
        )}
      </Match>
      <Match when={props.b.block === "text" ? (props.b as Extract<Block, { block: "text" }>) : null}>
        {(x) => (
          <p>
            <Rich text={x().text} />
          </p>
        )}
      </Match>
      <Match when={props.b.block === "step" ? (props.b as Extract<Block, { block: "step" }>) : null}>
        {(x) => <StepView step={x().step} />}
      </Match>
      <Match when={props.b.block === "findings" ? (props.b as Extract<Block, { block: "findings" }>) : null}>
        {(x) => (
          <ol class="findings">
            <For each={x().findings}>
              {(f) => (
                <li>
                  <details>
                    <summary>
                      <Show when={f.severity}>{(s) => <span class={`sev ${s()}`}>{s()}</span>}</Show>
                      <b>{f.label}</b>
                      <span class="num muted">{f.line ? `${f.file}:${f.line}` : f.file}</span>
                      <Show when={f.outcome}>{(o) => <span class="muted">{o()}</span>}</Show>
                    </summary>
                    <p>{f.summary}</p>
                    <p class="muted">{f.failure_scenario}</p>
                  </details>
                </li>
              )}
            </For>
          </ol>
        )}
      </Match>
    </Switch>
  );
}

function RecapView(props: { r: Recap }) {
  return (
    <div class="recap">
      <b>{t("session.recap")}</b>
      <span>{t("session.recap_files", { n: props.r.files })}</span>
      <Show when={props.r.tests}>
        <span class="ok">{props.r.tests}</span>
      </Show>
      <span class="num">{exact(props.r.secs)}</span>
      <span class="num muted">{props.r.cost}</span>
    </div>
  );
}

function WaitingView(props: { w: Waiting }) {
  const [now, setNow] = createSignal(nowSecs());
  onMount(() => {
    const timer = setInterval(() => setNow(nowSecs()), 1000);
    onCleanup(() => clearInterval(timer));
  });
  return (
    <div class="waiting">
      <span class="st run" />
      <span>
        <b>{props.w.what}</b> · <span class="num">{Math.max(0, now() - props.w.since)} s</span>
      </span>
    </div>
  );
}

export function TurnView(props: { turn: Turn; last: boolean; waiting: Waiting | null }) {
  return (
    <div class="turn">
      <div class="you">
        <Rich text={props.turn.user.text} />
        <Show when={props.turn.user.attachments.length > 0}>
          <div class="files">
            <For each={props.turn.user.attachments}>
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
        </Show>
      </div>
      <div class="you-meta">
        {t("session.you")} · {clock(props.turn.user.at)}
      </div>
      <div class="agent">
        <For each={props.turn.blocks}>{(b) => <BlockView b={b} />}</For>
        <Show when={props.turn.recap}>{(r) => <RecapView r={r()} />}</Show>
      </div>
      <Show when={props.last && props.waiting}>{(w) => <WaitingView w={w()} />}</Show>
    </div>
  );
}

/** The exit card of a finished session: what it did, what stays open, how to resume it. */
export function ExitCard(props: { d: SessionDetail }) {
  const h = () => props.d.head;
  const secs = () => props.d.turns.reduce((sum, turn) => sum + (turn.recap?.secs ?? 0), 0);
  const tests = () => [...props.d.turns].reverse().find((turn) => turn.recap?.tests)?.recap?.tests ?? null;
  const open = () => props.d.todos.filter((todo) => todo.state !== "done");
  const working = () => props.d.team.filter((mate) => mate.state === "working");
  return (
    <div class="exit-card">
      <b>{h().title}</b>
      <span class="num">{t("session.exit_turns", { n: props.d.turns.length })}</span>
      <span class="num">{exact(secs())}</span>
      <span class="num muted">{h().cost}</span>
      <span>{t("session.recap_files", { n: props.d.files.length })}</span>
      <Show when={tests()}>
        <span class="ok">{tests()}</span>
      </Show>
      <Show when={open().length > 0 || working().length > 0}>
        <span class="open">{t("session.exit_open", { todos: open().length, agents: working().length })}</span>
      </Show>
      <code>tmrw --resume {h().id}</code>
    </div>
  );
}
