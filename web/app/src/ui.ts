import { createSignal } from "solid-js";

export interface ToastItem {
  id: number;
  message: string;
  undo?: () => void;
}

const UNDO_MS = 5500;
let next = 0;
const [toasts, setToasts] = createSignal<ToastItem[]>([]);

/** A reversible action leaves at once and shows an undo toast for 5.5 s (spec 6.2). */
export function toast(message: string, undo?: () => void): void {
  const item: ToastItem = { id: ++next, message, undo };
  setToasts((list) => [...list, item]);
  setTimeout(() => dismiss(item.id), UNDO_MS);
}

export function dismiss(id: number): void {
  setToasts((list) => list.filter((x) => x.id !== id));
}
export { toasts, UNDO_MS };

export const [paletteOpen, setPaletteOpen] = createSignal(false);
export const [moreOpen, setMoreOpen] = createSignal(false);
export const [contextOpen, setContextOpen] = createSignal(false);
