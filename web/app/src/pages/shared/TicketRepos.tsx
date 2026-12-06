import { For, Show } from "solid-js";
import { send } from "../../data";
import { projectName } from "../../format";
import type { SetPrState } from "../../gen/SetPrState";
import type { Ticket } from "../../gen/Ticket";
import { t } from "../../i18n";

const DOT: Record<SetPrState, string> = {
  branch: "wait",
  pending: "run",
  ready: "ok",
  failed: "bad",
  merged: "ok",
};

/**
 * The repositories of a group ticket and, once delivered, the state of each pull request of its
 * set. Before the work starts, `choose` lets the person add or take out a repository.
 */
export function TicketRepos(props: { tk: Ticket; choose?: boolean; onChange?: () => void }) {
  const pr = (repo: string) => props.tk.prs.find((p) => p.repo === repo);
  const toggle = async (repo: string) => {
    const on = props.tk.repos.includes(repo);
    const repos = on
      ? props.tk.repos.filter((r) => r !== repo)
      : props.tk.group_repos.filter((r) => r === repo || props.tk.repos.includes(r));
    if (await send({ cmd: "set_ticket_repos", ticket: props.tk.id, repos })) props.onChange?.();
  };
  const editable = () => props.choose && props.tk.state === "queued" && props.tk.prs.length === 0;
  return (
    <Show when={props.tk.group_repos.length > 0}>
      <span class="tk-repos" title={t("repos.title")}>
        <For each={editable() ? props.tk.group_repos : props.tk.repos}>
          {(repo) => (
            <Show
              when={editable()}
              fallback={
                <span
                  class="lb"
                  title={pr(repo)?.reason ?? (pr(repo) ? t(`repos.${pr(repo)?.state ?? "branch"}`) : "")}
                >
                  <Show when={pr(repo)}>{(p) => <span class={`st ${DOT[p().state]}`} />}</Show>
                  {projectName(repo)}
                  <Show when={pr(repo)?.number}>
                    {(n) => (
                      <a href={pr(repo)?.url ?? "#"} target="_blank" rel="noreferrer">
                        #{n()}
                      </a>
                    )}
                  </Show>
                </span>
              }
            >
              <button
                type="button"
                class="lb"
                aria-pressed={props.tk.repos.includes(repo)}
                onClick={() => void toggle(repo)}
              >
                {projectName(repo)}
              </button>
            </Show>
          )}
        </For>
      </span>
    </Show>
  );
}
