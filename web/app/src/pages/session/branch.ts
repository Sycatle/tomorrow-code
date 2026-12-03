import { ask } from "../../data";
import { t } from "../../i18n";
import { navigate } from "../../router";
import { toast } from "../../ui";

/** `/branch`, "Brancher ici": a new session that goes on from the conversation of `session`. */
export async function branchSession(session: string) {
  const reply = await ask({ cmd: "branch_session", id: session });
  if (reply?.reply === "started") navigate(`/session?s=${reply.session}`);
  else toast(t("session.branch_failed"));
}
