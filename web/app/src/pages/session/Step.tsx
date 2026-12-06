import { createSignal, For, type JSX, Match, Show, Switch, untrack } from "solid-js";
import type { BodyPart } from "../../gen/BodyPart";
import type { DiffLine } from "../../gen/DiffLine";
import type { Step } from "../../gen/Step";
import { locale, t } from "../../i18n";
import { setPreviewPath } from "./previewState";
import { Rich } from "./Rich";

/** Side by side: a run of removed then added lines is paired row by row. */
export function splitSides(lines: DiffLine[]): [string, string][][] {
  const L: [string, string][] = [];
  const R: [string, string][] = [];
  for (let k = 0; k < lines.length; ) {
    const line = lines[k] as DiffLine;
    if (line.kind === "context") {
      L.push(["", line.text]);
      R.push(["", line.text]);
      k++;
      continue;
    }
    const d: string[] = [];
    const a: string[] = [];
    while (k < lines.length && lines[k]?.kind === "removed") d.push((lines[k++] as DiffLine).text);
    while (k < lines.length && lines[k]?.kind === "added") a.push((lines[k++] as DiffLine).text);
    for (let m = 0; m < Math.max(d.length, a.length); m++) {
      L.push(d[m] !== undefined ? ["d", ` ${d[m]?.slice(1)}`] : ["e", ""]);
      R.push(a[m] !== undefined ? ["a", ` ${a[m]?.slice(1)}`] : ["e", ""]);
    }
  }
  return [L, R];
}

function Diff(props: { hunk: string; lines: DiffLine[] }) {
  const [split, setSplit] = createSignal(false);
  const cls = (k: DiffLine["kind"]) => (k === "added" ? "a" : k === "removed" ? "d" : "");
  const sides = () => splitSides(props.lines);
  return (
    <>
      <div class="diff-tools">
        <div class="seg" role="group" aria-label={t("session.diff_view")}>
          <button type="button" aria-pressed={!split()} onClick={() => setSplit(false)}>
            {t("session.diff_unified")}
          </button>
          <button type="button" aria-pressed={split()} onClick={() => setSplit(true)}>
            {t("session.diff_split")}
          </button>
        </div>
      </div>
      <pre class="diff" hidden={split()}>
        <span class="hunk">{props.hunk}</span>
        <For each={props.lines}>{(l) => <span class={cls(l.kind)}>{l.text}</span>}</For>
      </pre>
      <div class="split" hidden={!split()}>
        <For each={sides()}>
          {(side) => (
            <div>
              <For each={side}>{([c, h]) => <span class={c}>{h}</span>}</For>
            </div>
          )}
        </For>
      </div>
    </>
  );
}

/** An output past twelve lines shows its head, then all of it on demand; it never scrolls inside the feed. */
function Clamp(props: { lines: number; children: JSX.Element }) {
  const [all, setAll] = createSignal(false);
  const long = () => props.lines > 12;
  return (
    <div class="clamp" classList={{ cut: long() && !all() }}>
      {props.children}
      <Show when={long()}>
        <button class="raw-toggle" type="button" onClick={() => setAll(!all())}>
          {all() ? t("session.show_less") : t("session.show_all")}
        </button>
      </Show>
    </div>
  );
}

function Raw(props: { text: string }) {
  const [shown, setShown] = createSignal(false);
  return (
    <>
      <button class="raw-toggle" type="button" onClick={() => setShown(!shown())}>
        {shown() ? t("session.raw_hide") : t("session.raw_show")}
      </button>
      <Show when={shown()}>
        <Clamp lines={props.text.split("\n").length}>
          <pre class="code raw">{props.text}</pre>
        </Clamp>
      </Show>
    </>
  );
}

export function Part(props: { p: BodyPart }) {
  return (
    <Switch>
      <Match when={props.p.part === "text" ? (props.p as Extract<BodyPart, { part: "text" }>) : null}>
        {(x) => (
          <p>
            <Rich text={x().text} />
          </p>
        )}
      </Match>
      <Match when={props.p.part === "raw" ? (props.p as Extract<BodyPart, { part: "raw" }>) : null}>
        {(x) => <Raw text={x().text} />}
      </Match>
      <Match when={props.p.part === "diff" ? (props.p as Extract<BodyPart, { part: "diff" }>) : null}>
        {(x) => <Diff hunk={x().hunk} lines={x().lines} />}
      </Match>
      <Match when={props.p.part === "terminal" ? (props.p as Extract<BodyPart, { part: "terminal" }>) : null}>
        {(x) => (
          <Clamp lines={x().lines.length}>
            <pre class="code term">
              <For each={x().lines}>
                {(l) => (
                  <>
                    {l.kind === "plain" ? l.text : <span class={`ln-${l.kind}`}>{l.text}</span>}
                    {"\n"}
                  </>
                )}
              </For>
            </pre>
          </Clamp>
        )}
      </Match>
      <Match when={props.p.part === "refused" ? (props.p as Extract<BodyPart, { part: "refused" }>) : null}>
        {(x) => (
          <p class="refused">
            {t(`session.refused_${x().by}` as never)}
            <Show when={x().detail}>
              {" "}
              · <code>{x().detail}</code>
            </Show>
          </p>
        )}
      </Match>
      <Match when={props.p.part === "allowed" ? (props.p as Extract<BodyPart, { part: "allowed" }>) : null}>
        {(x) => (
          <p class="allowed">
            {t("session.allowed_judge")} · {x().reason}
          </p>
        )}
      </Match>
      <Match
        when={props.p.part === "open_file" ? (props.p as Extract<BodyPart, { part: "open_file" }>) : null}
      >
        {(x) => (
          <button class="raw-toggle" type="button" onClick={() => setPreviewPath(x().path)}>
            {t("session.open_file")}
          </button>
        )}
      </Match>
    </Switch>
  );
}

/** Diffs start open and a failure stays open (spec 5.6); in a folded turn only the failure does. Reasoning and
 * command output start folded, even while running. The state is then the user's. */
const opensByDefault = (s: Step, folded: boolean) =>
  s.status === "failed" ||
  (s.kind !== "reasoning" && s.kind !== "bash" && s.status !== "done") ||
  (!folded && s.body.some((b) => b.part === "diff"));

export function StepView(props: { step: Step; folded?: boolean }) {
  const open = untrack(() => opensByDefault(props.step, props.folded ?? false));
  const side = () => {
    const s = props.step;
    if (s.added || s.removed) {
      return (
        <span class="side">
          <Show when={s.added}>
            <span class="plus">+{s.added}</span>
          </Show>
          <Show when={s.removed}>
            <span class="minus">−{s.removed}</span>
          </Show>
        </span>
      );
    }
    if (!s.summary)
      return s.status === "running" ? (
        <span class="side">
          <span class="st run" />
        </span>
      ) : null;
    const parts = s.summary.split(" · ");
    if (s.kind === "bash" && parts.length > 1) {
      return (
        <span class="side">
          <span class={s.status === "failed" ? "bad" : "ok"}>{parts[0]}</span>
          <span class="num">{parts.slice(1).join(" · ")}</span>
        </span>
      );
    }
    return <span class="side num">{s.summary}</span>;
  };
  return (
    <details class={`z k-${props.step.kind}`} open={open}>
      <summary>
        <span class="what">
          <Show when={props.step.heading} fallback={<Rich text={props.step.title} />}>
            {(h) => (
              <>
                {h()[locale()]}
                <Show when={props.step.title}>
                  <span class="detail">
                    <Rich text={props.step.title} />
                  </span>
                </Show>
              </>
            )}
          </Show>
        </span>
        {side()}
      </summary>
      <div class="body">
        <For each={props.step.body}>{(p) => <Part p={p} />}</For>
      </div>
    </details>
  );
}
