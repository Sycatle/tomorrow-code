import { createResource, For, type JSX, Show } from "solid-js";
import { send, state } from "../../data";
import type { Welcome as WelcomeData } from "../../gen/Welcome";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { Icon } from "../../shell/Icon";
import { setNewProjectOpen, toast } from "../../ui";

async function load(): Promise<WelcomeData | null> {
  const res = await fetch("/api/welcome");
  return res.ok ? ((await res.json()) as WelcomeData) : null;
}

function Step(props: { n: number; done: boolean; title: string; text: string; children?: JSX.Element }) {
  return (
    <div class={`ob-step ${props.done ? "done" : ""}`}>
      <span class="ob-n">{props.done ? <Icon name="check" /> : props.n}</span>
      <span>
        <b>{props.title}</b>
        <small>{props.text}</small>
      </span>
      {props.children}
    </div>
  );
}

/** First launch: what Claude Code already knows is reused, then a project, then a first session. */
export default function Welcome() {
  const [data] = createResource(load);
  const add = (name: string) => {
    const host = state.hosts.find((h) => h.online)?.id ?? state.hosts[0]?.id ?? "";
    void send({
      cmd: "add_project",
      host,
      project: { source: "open", path: `~/Workspace/${name}`, group: null },
    });
    toast(t("onb.added", { name }));
  };
  return (
    <Show when={data()}>
      {(w) => (
        <div class="onb card">
          <h2>{t("onb.title")}</h2>
          <p class="muted">{t("onb.lead")}</p>
          <Show
            when={w().account}
            fallback={<Step n={1} done={false} title={t("onb.s1_none")} text={t("onb.s1_none_d")} />}
          >
            {(a) => <Step n={1} done title={t("onb.s1")} text={t("onb.s1d", a())} />}
          </Show>
          <Show when={w().habits}>
            {(h) => (
              <Step
                n={2}
                done
                title={t("onb.s2")}
                text={t("onb.s2d", { skills: h().skills, agents: h().agents, mcp: h().mcp })}
              >
                <button class="btn sm ghost" type="button" onClick={() => navigate("/reglages")}>
                  {t("onb.adjust")}
                </button>
              </Step>
            )}
          </Show>
          <Step
            n={3}
            done={false}
            title={t("onb.s3")}
            text={
              w().found.length ? t("onb.s3d", { n: w().found.length, dir: "~/Workspace" }) : t("onb.s3d_none")
            }
          >
            <span class="ob-acts">
              <For each={w().found}>
                {(name) => (
                  <button class="btn sm" type="button" onClick={() => add(name)}>
                    <Icon name="plus" />
                    {name}
                  </button>
                )}
              </For>
              <button class="btn sm ghost" type="button" onClick={() => setNewProjectOpen(true)}>
                {t("onb.other")}
              </button>
            </span>
          </Step>
          <Step n={4} done={false} title={t("onb.s4")} text={t("onb.s4d")} />
        </div>
      )}
    </Show>
  );
}
