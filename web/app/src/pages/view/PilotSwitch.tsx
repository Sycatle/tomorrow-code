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
