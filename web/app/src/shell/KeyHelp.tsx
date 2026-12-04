import { For } from "solid-js";
import { t } from "../i18n";
import { ALL_PAGES } from "../nav";
import { keysOpen, setKeysOpen } from "../ui";

/** `?` outside a field: the keys of the client, those of every page and those of a session. */
export function KeyHelp() {
  const close = () => setKeysOpen(false);
  const rows = (): [string, string][] => [
    ["Ctrl K", t("keys.palette")],
    ["n", t("keys.new")],
    ...ALL_PAGES.filter((p) => p.key).map((p): [string, string] => [`g ${p.key}`, t(p.label)]),
    ["p", t("keys.panel")],
    ["o", t("keys.inspect")],
    ["t", t("keys.plan")],
    [t("keys.esc"), t("keys.esc_what")],
    [`${t("keys.esc")} ${t("keys.esc")}`, t("keys.rewind")],
    ["?", t("keys.help")],
  ];
  return (
    <div class="scrim" hidden={!keysOpen()} onClick={(e) => e.target === e.currentTarget && close()}>
      <div class="palette keyhelp" role="dialog" aria-label={t("keys.title")}>
        <p class="keyhelp-title">{t("keys.title")}</p>
        <ul>
          <For each={rows()}>
            {([key, what]) => (
              <li>
                <kbd>{key}</kbd>
                <span>{what}</span>
              </li>
            )}
          </For>
        </ul>
      </div>
    </div>
  );
}
