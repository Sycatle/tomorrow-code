import { createMemo, createSignal, For, Show } from "solid-js";
import { send } from "../../data";
import type { Ask } from "../../gen/Ask";
import type { AskQuestion } from "../../gen/AskQuestion";
import type { InquiryReply } from "../../gen/InquiryReply";
import type { SessionDetail } from "../../gen/SessionDetail";
import { t } from "../../i18n";

const RECOMMENDED = "(Recommended)";

interface Slot {
  ask: Ask;
  q: AskQuestion;
  key: string;
}

/** The questions of every agent that waits, in one form: a tab per question, then the review before sending. */
export function AskForm(props: { d: SessionDetail }) {
  const [done, setDone] = createSignal<string[]>([]);
  const [tab, setTab] = createSignal(0);
  const [picks, setPicks] = createSignal<Record<string, string[]>>({});
  const [wrote, setWrote] = createSignal<Record<string, string>>({});
  const [notes, setNotes] = createSignal<Record<string, string>>({});
  const [noting, setNoting] = createSignal(false);
  const slots = createMemo<Slot[]>(() =>
    props.d.asks
      .filter((a) => !done().includes(a.id))
      .flatMap((ask) => ask.questions.map((q) => ({ ask, q, key: `${ask.id}|${q.question}` }))),
  );
  const review = () => tab() >= slots().length;
  const current = () => slots()[Math.min(tab(), slots().length - 1)];
  const recommended = (s: Slot) =>
    s.q.options.filter((o) => o.label.includes(RECOMMENDED)).map((o) => o.label);
  const reply = (s: Slot): InquiryReply | null => {
    const text = wrote()[s.key]?.trim();
    if (text) return { type: "wrote", value: text };
    const picked = picks()[s.key] ?? [];
    return picked.length ? { type: "picked", value: picked } : null;
  };
  const pick = (s: Slot, label: string) => {
    const now = picks()[s.key] ?? [];
    const next = s.q.multi_select
      ? now.includes(label)
        ? now.filter((x) => x !== label)
        : [...now, label]
      : [label];
    setPicks({ ...picks(), [s.key]: next });
    setWrote({ ...wrote(), [s.key]: "" });
    if (!s.q.multi_select) setTab(tab() + 1);
  };
  const accept = () => {
    const s = current();
    if (s && !review()) pick(s, recommended(s)[0] ?? s.q.options[0]?.label ?? "");
  };
  const submit = () => {
    for (const ask of props.d.asks.filter((a) => !done().includes(a.id))) {
      const replies: Record<string, InquiryReply> = {};
      const asked: Record<string, string> = {};
      for (const q of ask.questions) {
        const key = `${ask.id}|${q.question}`;
        const r = reply({ ask, q, key });
        if (r) replies[q.question] = r;
        const note = notes()[key]?.trim();
        if (note) asked[q.question] = note;
      }
      void send({
        cmd: "session",
        session: props.d.head.id,
        command: { type: "permission", id: ask.id, answer: { type: "replied", replies, notes: asked } },
      });
    }
    setDone([...done(), ...props.d.asks.map((a) => a.id)]);
    setTab(0);
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Enter" && e.ctrlKey) {
      e.preventDefault();
      submit();
    } else if (e.key === "Tab" && !review()) {
      e.preventDefault();
      setNoting(!noting());
    } else if (e.key === "a" && e.target === e.currentTarget) accept();
  };
  return (
    <Show when={slots().length}>
      <div class="ask-form" role="group" aria-label={t("session.ask.title")} onKeyDown={keys}>
        <div class="seg" role="tablist">
          <For each={slots()}>
            {(s, i) => (
              <button type="button" role="tab" aria-pressed={tab() === i()} onClick={() => setTab(i())}>
                {s.q.header}
                <Show when={reply(s)}> ✓</Show>
              </button>
            )}
          </For>
          <button type="button" role="tab" aria-pressed={review()} onClick={() => setTab(slots().length)}>
            {t("session.ask.review")}
          </button>
        </div>
        <Show
          when={!review()}
          fallback={
            <div class="ask-review">
              <For each={slots()}>
                {(s) => (
                  <p>
                    <b>{s.q.question}</b>
                    <br />
                    <Show when={reply(s)} fallback={<i>{t("session.ask.unanswered")}</i>}>
                      {(r) => (
                        <span>
                          {r().value instanceof Array ? (r().value as string[]).join(", ") : r().value}
                        </span>
                      )}
                    </Show>
                  </p>
                )}
              </For>
              <button class="btn primary" type="button" onClick={submit}>
                {t("session.ask.send")}
              </button>
            </div>
          }
        >
          <Show when={current()}>
            {(s) => (
              <div class="ask-body">
                <p>
                  {s().q.question}
                  <Show when={s().ask.agent}>
                    {(a) => <small class="mono"> · {t("session.ask.from", { agent: a() })}</small>}
                  </Show>
                </p>
                <div class="ask-cols">
                  <div class="ask-options">
                    <For each={s().q.options}>
                      {(o) => (
                        <button
                          type="button"
                          class="btn"
                          aria-pressed={(picks()[s().key] ?? []).includes(o.label)}
                          onClick={() => pick(s(), o.label)}
                        >
                          {o.label}
                          <small>{o.description}</small>
                        </button>
                      )}
                    </For>
                    <input
                      type="text"
                      placeholder={t("session.ask.free")}
                      value={wrote()[s().key] ?? ""}
                      onInput={(e) => setWrote({ ...wrote(), [s().key]: e.currentTarget.value })}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.ctrlKey && !e.currentTarget.value) setTab(tab() + 1);
                      }}
                    />
                    <Show when={noting()}>
                      <input
                        type="text"
                        placeholder={t("session.ask.note")}
                        value={notes()[s().key] ?? ""}
                        onInput={(e) => setNotes({ ...notes(), [s().key]: e.currentTarget.value })}
                      />
                    </Show>
                  </div>
                  <For
                    each={s().q.options.filter(
                      (o) => o.preview && (picks()[s().key] ?? []).includes(o.label),
                    )}
                  >
                    {(o) => <pre class="ask-preview">{o.preview}</pre>}
                  </For>
                </div>
              </div>
            )}
          </Show>
        </Show>
      </div>
    </Show>
  );
}
