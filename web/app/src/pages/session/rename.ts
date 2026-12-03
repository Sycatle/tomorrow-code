import { send } from "../../data";
import { t } from "../../i18n";
import { toast } from "../../ui";

/** `/rename`, the title of the header: names the session, `/resume` and `-r` find it by it. */
export async function renameSession(session: string, name: string) {
  if (!name.trim()) return;
  if (!(await send({ cmd: "rename_session", id: session, name: name.trim() })))
    toast(t("session.rename_failed"));
}

/** Asks for the name in place of the title, then renames. */
export function askRename(session: string, current: string) {
  const name = window.prompt(t("session.rename_prompt"), current);
  if (name !== null && name.trim() !== current) void renameSession(session, name);
}
