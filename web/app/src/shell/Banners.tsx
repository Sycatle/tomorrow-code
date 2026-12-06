import { createResource, createSignal, Show } from "solid-js";
import { etat, loadState, online, send, start } from "../data";
import type { SystemReport } from "../gen/SystemReport";
import { t } from "../i18n";
import { toast } from "../ui";
import { Icon } from "./Icon";

function withoutEtat(): string {
  const u = new URL(location.href);
  u.searchParams.delete("etat");
  return u.pathname + u.search;
}

/** The offer to install the service of a daemon started by hand, until it is answered (U7). */
function ServiceOffer() {
  const [report] = createResource(async () => {
    const res = await fetch("/api/system").catch(() => null);
    return res?.ok ? ((await res.json()) as SystemReport) : null;
  });
  const [answered, setAnswered] = createSignal(false);
  const answer = (install: boolean) => {
    setAnswered(true);
    void send({ cmd: "answer_service_offer", install });
    if (install) toast(t("service.installing"));
  };
  return (
    <Show when={report()?.service_offer && !answered()}>
      <div class="banner soft" role="status">
        <Icon name="server" />
        <span>
          <b>{t("service.title")}</b> <span class="muted">{t("service.detail")}</span>
        </span>
        <span style="margin-left:auto" />
        <button class="btn sm" type="button" onClick={() => answer(true)}>
          {t("service.install")}
        </button>
        <button class="btn sm ghost" type="button" onClick={() => answer(false)}>
          {t("service.decline")}
        </button>
      </div>
    </Show>
  );
}

export function Banners() {
  return (
    <>
      <ServiceOffer />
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
