import { For, Show } from "solid-js";
import { t } from "../i18n";
import { dismiss, toasts, UNDO_MS } from "../ui";

export function Toasts() {
  return (
    <div class="toasts" role="status" aria-live="polite">
      <For each={toasts()}>
        {(item) => (
          <div class="toast">
            <span>{item.message}</span>
            <Show when={item.undo}>
              <button
                type="button"
                onClick={() => {
                  item.undo?.();
                  dismiss(item.id);
                }}
              >
                {t("toast.undo")}
              </button>
            </Show>
            <i class="gauge" style={{ "animation-duration": `${UNDO_MS}ms` }} />
          </div>
        )}
      </For>
    </div>
  );
}
