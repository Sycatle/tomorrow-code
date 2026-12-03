import { createSignal } from "solid-js";

/** The file whose preview sheet is open on the session page. */
export const [previewPath, setPreviewPath] = createSignal<string | null>(null);

/** The diff sheet of `/diff` is open on the session page. */
export const [diffOpen, setDiffOpen] = createSignal(false);
