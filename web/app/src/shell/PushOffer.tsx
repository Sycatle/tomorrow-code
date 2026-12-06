import { createSignal, Show } from "solid-js";
import { t } from "../i18n";
import { dismissPushOffer, enablePush } from "../push";
import { toast } from "../ui";
import { Icon } from "./Icon";

/** Once paired, the offer of the notifications, with why; the browser asks only on « Activer ». */
export default function PushOffer() {
  const [open, setOpen] = createSignal(true);
  return (
    <Show when={open()}>
      <div class="banner soft" role="status">
        <Icon name="bell" />
        <span>
          <b>{t("push.offer_title")}</b> <span class="muted">{t("push.offer_detail")}</span>
        </span>
        <span style="margin-left:auto" />
        <button
          class="btn sm"
          type="button"
          onClick={() => {
            setOpen(false);
            void enablePush().then((ok) => toast(t(ok ? "push.enabled" : "push.refused")));
          }}
        >
          {t("push.enable")}
        </button>
        <button
          class="btn sm ghost"
          type="button"
          onClick={() => {
            setOpen(false);
            dismissPushOffer();
          }}
        >
          {t("push.later")}
        </button>
      </div>
    </Show>
  );
}
