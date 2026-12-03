import { For, Show } from "solid-js";
import { state } from "../../data";
import { ago } from "../../format";
import type { CheckoutInfo } from "../../gen/CheckoutInfo";
import { t } from "../../i18n";
import { href } from "../../router";
import "./resume.css";

/** The resume point of a fresh page: branch and git state, sessions that wait, last sessions of the folder (Enter resumes the first). */
export function Resume(props: { project: string | undefined; checkout?: CheckoutInfo; exclude?: string }) {
  const project = () => state.projects.find((p) => p.id === props.project);
  const mine = () =>
    state.sessions
      .filter((s) => s.project === props.project && s.id !== props.exclude)
      .sort((a, b) => b.started_at - a.started_at);
  const waiting = () => mine().filter((s) => s.state === "waiting");
  const last = () => mine().slice(0, 3);
  const branch = () => props.checkout?.branch ?? project()?.branch ?? null;
  const ahead = () => props.checkout?.ahead ?? project()?.ahead ?? 0;
  const link = (id: string) => href(`/session?s=${id}`, props.project);
  const onKey = (e: KeyboardEvent) => {
    const first = last()[0];
    if (e.key === "Enter" && first && e.target === e.currentTarget) location.assign(link(first.id));
  };
  return (
    <Show when={project()}>
      <section class="resume" tabindex="0" onKeyDown={onKey}>
        <div class="resume-git">
          <b class="mono">{branch() ?? t("new.detached")}</b>
          <span>{t("new.git_ahead", { n: ahead() })}</span>
          <Show when={props.checkout}>{(c) => <span>{t("new.git_changed", { n: c().changed })}</span>}</Show>
        </div>
        <Show when={waiting().length > 0}>
          <div class="resume-list">
            <small>{t("new.waiting_sessions", { n: waiting().length })}</small>
            <For each={waiting()}>
              {(s) => (
                <a href={link(s.id)}>
                  {s.title} <span class="muted">{s.status}</span>
                </a>
              )}
            </For>
          </div>
        </Show>
        <Show when={last().length > 0}>
          <div class="resume-list">
            <small>{t("new.last_sessions")}</small>
            <For each={last()}>
              {(s) => (
                <a href={link(s.id)}>
                  {s.title} <span class="muted">{ago(s.ended_at ?? s.started_at)}</span>
                </a>
              )}
            </For>
            <small class="muted">{t("new.resume_enter")}</small>
          </div>
        </Show>
      </section>
    </Show>
  );
}
