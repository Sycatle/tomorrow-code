import { send, state } from "../../data";
import { t } from "../../i18n";
import { toast } from "../../ui";

export function PilotSwitch() {
  const on = () => state.settings.autopilot;
  return (
    <button
      class="sw-btn"
      type="button"
      aria-pressed={on()}
      title={t("view.pilot_title")}
      onClick={() => {
        const next = !on();
        void send({ cmd: "set_autopilot_global", enabled: next });
        toast(next ? t("view.pilot_on") : t("view.pilot_off"), {
          undo: () => void send({ cmd: "set_autopilot_global", enabled: !next }),
          ms: 5000,
        });
      }}
    >
      <span class="sw" />
      <span class="txt-sm">{t("view.pilot")}</span>
    </button>
  );
}

/** The pilot of one project: its switch, and « Suivant », the next item of its backlog now. */
export function ProjectPilot(props: { project: string }) {
  const on = () => state.projects.find((p) => p.id === props.project)?.mode !== "manual";
  return (
    <>
      <button
        class="sw-btn"
        type="button"
        aria-pressed={on()}
        title={t("view.pilot_project_title")}
        onClick={() => {
          const next = !on();
          void send({ cmd: "set_project_pilot", project: props.project, enabled: next });
          toast(next ? t("view.pilot_project_on") : t("view.pilot_project_off"), {
            undo: () => void send({ cmd: "set_project_pilot", project: props.project, enabled: !next }),
            ms: 5000,
          });
        }}
      >
        <span class="sw" />
        <span class="txt-sm">{t("view.pilot")}</span>
      </button>
      <button
        class="pill-b"
        type="button"
        title={t("view.next_title")}
        onClick={() => {
          void send({ cmd: "pilot_next", project: props.project });
          toast(t("view.next_sent"));
        }}
      >
        <span class="lbl">{t("view.next")}</span>
      </button>
    </>
  );
}
