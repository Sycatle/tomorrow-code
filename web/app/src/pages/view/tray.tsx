import { For, Show } from "solid-js";
import { t } from "../../i18n";
import { Icon } from "../../shell/Icon";

export interface Attached {
  key: number;
  name: string;
  size: number;
  url: string | null;
  id: string | null;
}

/** What the input shows only when it is used: attachments, the dictation bar, the drop overlay. */
export function Files(props: { files: Attached[]; onRemove: (f: Attached) => void }) {
  return (
    <div class="cmp-att">
      <For each={props.files}>
        {(f) => (
          <span class="atch">
            <Show
              when={f.url}
              fallback={
                <span class="att-ico">
                  <Icon name="file" />
                </span>
              }
            >
              <img src={f.url ?? ""} alt="" />
            </Show>
            <span class="att-name">
              <b>{f.name}</b>
              <small>
                {f.size > 1024 ? `${Math.round(f.size / 1024)} ${t("att.kb")}` : `${f.size} ${t("att.b")}`}
              </small>
            </span>
            <button type="button" title={t("att.rm")} onClick={() => props.onRemove(f)}>
              <Icon name="x" />
            </button>
          </span>
        )}
      </For>
    </div>
  );
}

export function Recording(props: { seconds: number }) {
  return (
    <div class="cmp-rec">
      <span class="dot" />
      <span class="wave">
        <For each={Array.from({ length: 14 })}>{() => <i />}</For>
      </span>
      <span class="num">
        {Math.floor(props.seconds / 60)}:{String(props.seconds % 60).padStart(2, "0")}
      </span>
      <span class="muted">{t("rec.listening")}</span>
    </div>
  );
}

export function Drop() {
  return <div class="cmp-drop">{t("att.drop")}</div>;
}
