import { Show } from "solid-js";
import { etat, loadState, online, start } from "../data";
import { t } from "../i18n";
import { Icon } from "./Icon";

function withoutEtat(): string {
  const u = new URL(location.href);
  u.searchParams.delete("etat");
  return u.pathname + u.search;
}

export function Banners() {
  return (
    <>
      <Show when={loadState() === "error"}>
        <div class="banner err" role="alert">
          <Icon name="alert" />
          <span>{t("state.error")}</span>
          <span style="margin-left:auto" />
          <button class="btn sm" type="button" onClick={() => void start()}>
            {t("state.retry")}
          </button>
        </div>
      </Show>
      <Show when={loadState() === "ready" && !online()}>
        <div class="banner" role="status">
          <Icon name="wifioff" />
          <span>{t("state.offline")}</span>
          <span style="margin-left:auto" />
          <button class="btn sm" type="button" onClick={() => void start()}>
            {t("state.retry")}
          </button>
        </div>
      </Show>
      <Show when={etat()}>
        <a class="etat-pill" href={withoutEtat()}>
          {t("state.simulated", { state: etat() ?? "" })} <Icon name="x" />
        </a>
      </Show>
    </>
  );
}
