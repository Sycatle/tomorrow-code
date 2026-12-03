import { createSignal } from "solid-js";

/** The file whose preview sheet is open on the session page. */
export const [previewPath, setPreviewPath] = createSignal<string | null>(null);

/** `/status` asks the session page to open its panel; the count is the number of asks. */
export const [panelAsk, setPanelAsk] = createSignal(0);

/** The diff sheet of `/diff` is open on the session page. */
export const [diffOpen, setDiffOpen] = createSignal(false);
