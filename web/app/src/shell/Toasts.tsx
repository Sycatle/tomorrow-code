import { Show } from "solid-js";
import { t } from "../i18n";
import { toastNow } from "../ui";

export function Toasts() {
  return (
    <div class="toast" id="toast" role="status" hidden={!toastNow()}>
      <Show when={toastNow()}>
        {(item) => (
          <>
            <span>{item().message}</span>
            <Show when={item().undo}>
              <span class="bar">
                <i
                  style={{ width: "100%", "transition-duration": `${item().ms}ms` }}
                  ref={(el) => requestAnimationFrame(() => (el.style.width = "0%"))}
                />
              </span>
              <button type="button" onClick={() => item().undo?.()}>
                {t("toast.undo")}
              </button>
            </Show>
          </>
        )}
      </Show>
    </div>
  );
}
