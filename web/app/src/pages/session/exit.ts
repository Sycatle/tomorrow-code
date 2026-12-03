import type { SessionDetail } from "../../gen/SessionDetail";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { toast } from "../../ui";

/** `/exit`, "Terminer la session": leaves the page with the recap of the turns and the cost. */
export function exitSession(d: SessionDetail) {
  toast(
    `${d.head.title} · ${t("session.exit_turns", { n: d.turns.length })} · ${t("session.cost")} ${d.head.cost}`,
    {
      ms: 6000,
    },
  );
  navigate("/");
}
