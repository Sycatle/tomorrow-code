import { createSignal, For, Match, onCleanup, onMount, Show, Switch } from "solid-js";
import { send } from "../../data";
import { clock, exact, nowSecs } from "../../format";
import type { Block } from "../../gen/Block";
import type { Recap } from "../../gen/Recap";
import type { SessionDetail } from "../../gen/SessionDetail";
import type { Todo } from "../../gen/Todo";
import type { Turn } from "../../gen/Turn";
import type { Waiting } from "../../gen/Waiting";
import type { WorkProof } from "../../gen/WorkProof";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";
import { branchSession } from "./branch";
import { answerText } from "./exportText";
import { Markdown } from "./Markdown";
import { Rich } from "./Rich";
import { StepView } from "./Step";

/** What an interrupted turn kept and cut; the buttons are the letters `r`, `u` and `s` of the input. */
function InterruptCard(props: { session: string; b: Extract<Block, { block: "interrupted" }> }) {
  const run = (type: "resume" | "undo" | "stop_background") =>
    void send({ cmd: "session", session: props.session, command: { type } });
  return (
    <div class="interrupt-card">
      <b>{t("session.int.title")}</b>
      <span>{t("session.int.kept", { n: props.b.kept_results, files: props.b.edited.length })}</span>
      <span class="muted">{t("session.int.cut", { n: props.b.cut_calls, bg: props.b.background })}</span>
      <span class="acts">
        <button class="btn" type="button" onClick={() => run("resume")}>
          {t("session.int.resume")} <kbd>r</kbd>
        </button>
        <button class="btn" type="button" onClick={() => run("undo")}>
          {t("session.int.undo")} <kbd>u</kbd>
        </button>
        <Show when={props.b.background > 0}>
          <button class="btn" type="button" onClick={() => run("stop_background")}>
            {t("session.int.stop")} <kbd>s</kbd>
          </button>
        </Show>
      </span>
    </div>
  );
}

function BlockView(props: { b: Block; session: string; folded: boolean }) {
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
        {(x) => <Markdown class="prose" text={x().text} />}
      </Match>
      <Match when={props.b.block === "step" ? (props.b as Extract<Block, { block: "step" }>) : null}>
        {(x) => <StepView step={x().step} folded={props.folded} />}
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
      <Match
        when={props.b.block === "interrupted" ? (props.b as Extract<Block, { block: "interrupted" }>) : null}
      >
        {(x) => <InterruptCard session={props.session} b={x()} />}
      </Match>
      <Match when={props.b.block === "progress" ? (props.b as Extract<Block, { block: "progress" }>) : null}>
        {(x) => (
          <details class="progress" open={!props.folded}>
            <summary>
              {t("progress.done")} :{" "}
              <For each={x().done} fallback={t("progress.none")}>
                {(item, at) => (
                  <>
                    {at() > 0 ? " · " : ""}
                    {item}
                    <Show when={x().unverified.includes(item)}>
                      {" "}
                      <Unverified />
                    </Show>
                  </>
                )}
              </For>
            </summary>
            <div class="muted">
              {t("progress.doing")} : {x().doing.join(" · ") || t("progress.none")}
            </div>
            <div class="muted">
              {t("progress.next")} : {x().next ?? t("progress.none")}
            </div>
          </details>
        )}
      </Match>
      <Match when={props.b.block === "notice" ? (props.b as Extract<Block, { block: "notice" }>) : null}>
        {(x) => (
          <div class={`notice ${x().level === "compact" ? "info" : x().level}`}>
            {x().text}
            <Show when={x().level === "compact"}>
              {" "}
              <button
                class="btn sm ghost"
                type="button"
                title={t("session.full_title")}
                onClick={() =>
                  void send({ cmd: "session", session: props.session, command: { type: "full" } })
                }
              >
                {t("session.full")}
              </button>
            </Show>
          </div>
        )}
      </Match>
    </Switch>
  );
}

/** A todo claimed done with nothing to prove it. */
export function unverifiedTodo(todo: Todo): boolean {
  return todo.state === "done" && todo.proofs.length === 0;
}

/** What proves a done thing, each opened by a click: the diff of a commit, the output of a
 * verification, the pull request, the capture. */
export function Proofs(props: { proofs: WorkProof[]; project: string }) {
  const [open, setOpen] = createSignal<number | null>(null);
  const [text, setText] = createSignal("");
  const query = (path: string, q: string) => `/api/${path}?p=${encodeURIComponent(props.project)}&${q}`;
  const toggle = async (at: number, proof: WorkProof) => {
    if (open() === at) return setOpen(null);
    setOpen(at);
    if (proof.kind === "check") return setText(`$ ${proof.command}  → ${proof.exit_code}\n${proof.excerpt}`);
    if (proof.kind !== "commit") return;
    setText("…");
    const res = await fetch(query("commit", `q=${encodeURIComponent(proof.sha)}`));
    setText(res.ok ? await res.json() : t("session.proof.missing"));
  };
  const label = (proof: WorkProof) =>
    proof.kind === "commit"
      ? `commit ${proof.sha.slice(0, 7)}`
      : proof.kind === "check"
        ? proof.command
        : proof.kind === "pull_request"
          ? `PR ${proof.state}`
          : proof.path.split("/").pop();
  return (
    <span class="proofs">
      <For each={props.proofs}>
        {(proof, at) => (
          <Switch>
            <Match when={proof.kind === "pull_request" && proof}>
              {(pr) => (
                <a class="proof" href={pr().url} target="_blank" rel="noreferrer">
                  {label(pr())}
                </a>
              )}
            </Match>
            <Match when={proof.kind === "capture" && proof}>
              {(shot) => (
                <a
                  class="proof"
                  href={query("capture", `path=${encodeURIComponent(shot().path)}`)}
                  target="_blank"
                  rel="noreferrer"
                >
                  {label(shot())}
                </a>
              )}
            </Match>
            <Match when={true}>
              <button class="proof" type="button" onClick={() => void toggle(at(), proof)}>
                {label(proof)}
              </button>
              <Show when={open() === at()}>
                <pre class="proof-out">{text()}</pre>
              </Show>
            </Match>
          </Switch>
        )}
      </For>
    </span>
  );
}

/** What a done thing shows when nothing proves it, in amber. */
export function Unverified() {
  return <span class="unverified">{t("session.unverified")}</span>;
}

function RecapView(props: { r: Recap; project: string }) {
  return (
    <div class="recap">
      <span>{t("session.recap_files", { n: props.r.files })}</span>
      <Show when={props.r.tests}>
        <span>{props.r.tests}</span>
      </Show>
      <Show when={props.r.files > 0 && props.r.proofs.length === 0}>
        <Unverified />
      </Show>
      <Proofs proofs={props.r.proofs} project={props.project} />
      <span class="num">{exact(props.r.secs)}</span>
      <span class="num">{props.r.cost}</span>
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

export function TurnView(props: {
  turn: Turn;
  session: string;
  project: string;
  last: boolean;
  waiting: Waiting | null;
  back: number;
}) {
  const rewind = () => {
    void send({
      cmd: "session",
      session: props.session,
      command: { type: "rewind", back: props.back, conversation: true, code_since: props.back },
    });
    toast(t("session.rewind.done"));
  };
  const branch = () => (
    <Show when={props.last}>
      <button class="linkish" type="button" onClick={() => void branchSession(props.session)}>
        {t("session.branch")}
      </button>
    </Show>
  );
  return (
    <div class="turn">
      <div class="you-row">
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
          <span>{clock(props.turn.user.at)}</span>
          <button class="linkish" type="button" title={t("session.rewind.here")} onClick={rewind}>
            {t("session.rewind.short")}
          </button>
          {branch()}
        </div>
      </div>
      <div class="agent">
        {/* A finished turn behind the last one keeps its prompt and answer; its steps shrink to their line. */}
        <For each={props.turn.blocks}>
          {(b) => (
            <BlockView b={b} session={props.session} folded={!props.last && props.turn.recap !== null} />
          )}
        </For>
        <Show when={answerText(props.turn) || props.turn.recap}>
          <div class="msg-foot">
            <span class="acts">
              <Show when={answerText(props.turn)}>
                {(text) => (
                  <button
                    class="linkish"
                    type="button"
                    title={t("session.copy_title")}
                    onClick={() =>
                      void navigator.clipboard?.writeText(text()).then(() => toast(t("session.insp.copied")))
                    }
                  >
                    {t("session.copy")}
                  </button>
                )}
              </Show>
              <button class="linkish" type="button" title={t("session.rewind.here")} onClick={rewind}>
                {t("session.rewind.short")}
              </button>
              {branch()}
            </span>
            <Show when={props.turn.recap}>{(r) => <RecapView r={r()} project={props.project} />}</Show>
          </div>
        </Show>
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

/** The head of the feed, as in the TUI: the Horizon mark (its sun rises while the session works), the version, the model,
 * the project and the branch. It leads the turns and scrolls with them. */
export function Masthead(props: { d: SessionDetail }) {
  return (
    <div class="masthead">
      <span class="logo" classList={{ busy: props.d.head.state === "working" }}>
        <span class="word">
          <span class="txt">tmrw</span>
          <svg class="hz" viewBox="0 0 40 14" aria-hidden="true">
            <path d="M1 11h38" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
            <path class="sun" d="M13 11a7 7 0 0 1 14 0z" />
          </svg>
        </span>
      </span>
      <Show when={props.d.head.version}>
        <span class="mono faint">v{props.d.head.version}</span>
      </Show>
      <span class="mono muted">
        {props.d.head.model} · {props.d.head.project} · {props.d.head.branch}
      </span>
      <Show when={props.d.head.standing}>
        {(s) => (
          <span class="mono faint">
            {t("session.standing", {
              account: s().account,
              five: s().five_hour_left,
              seven: s().seven_day_left,
            })}
            <Show when={s().resumes_at}>
              {(at) => <span class="warn"> · {t("session.resumes", { at: clock(at()) })}</span>}
            </Show>
          </span>
        )}
      </Show>
    </div>
  );
}
