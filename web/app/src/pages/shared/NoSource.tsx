import { Show } from "solid-js";
import { send } from "../../data";
import { projectName } from "../../format";
import type { Project } from "../../gen/Project";
import type { TicketSource } from "../../gen/TicketSource";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";
import { toast } from "../../ui";

/** A project without a source of tickets: it works with manual sessions, and offers to connect one (spec 3.3). */
export function NoSource(props: { project: Project }) {
  const connect = (source: TicketSource, message: string) => {
    void send({ cmd: "connect_source", project: props.project.id, source });
    toast(message);
  };
  return (
    <div class="card empty-big">
      <Icon name="inbox" />
      <b>{t("nosource.title", { project: projectName(props.project.id) })}</b>
      <p class="muted">{t("nosource.text")}</p>
      <div class="acts" style="display:flex;gap:8px;justify-content:center;flex-wrap:wrap;margin-top:12px">
        <Show when={props.project.backlog_file}>
          {(file) => (
            <button
              class="btn primary"
              type="button"
              onClick={() => connect("backlog_file", t("nosource.read_done", { file: file() }))}
            >
              {t("nosource.read", { file: file() })}
            </button>
          )}
        </Show>
        <Show when={!props.project.backlog_file}>
          <button
            class="btn primary"
            type="button"
            onClick={() => connect("backlog_file", t("nosource.create_done"))}
          >
            {t("nosource.create")}
          </button>
        </Show>
        <Show when={props.project.github}>
          <button
            class="btn"
            type="button"
            onClick={() => connect("github_issues", t("nosource.github_done"))}
          >
            {t("nosource.github")}
          </button>
        </Show>
        <button class="btn" type="button" onClick={() => toast(t("nosource.linear_soon"), { ms: 2000 })}>
          {t("nosource.linear")}
        </button>
      </div>
    </div>
  );
}
