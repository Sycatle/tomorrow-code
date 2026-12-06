import { createSignal } from "solid-js";

export interface ToastItem {
  message: string;
  /** Present only when the action can be undone: the toast then shows a gauge and "Undo". */
  undo?: () => void;
  ms: number;
}

export interface ToastOptions {
  /** Called when the user clicks "Undo"; the commit is then skipped. */
  undo?: () => void;
  /** Called when the delay is over without undo (or when a newer toast replaces this one). */
  commit?: () => void;
  ms?: number;
}

const DEFAULT_MS = 5000;
const [current, setCurrent] = createSignal<ToastItem | null>(null);
let timer: ReturnType<typeof setTimeout> | undefined;
let flush: (() => void) | undefined;

/** One toast at a time, like the mockup. Reversible actions leave at once and are really sent after the delay (spec 6.2). */
export function toast(message: string, opts: ToastOptions = {}): void {
  clearTimeout(timer);
  flush?.();
  const ms = opts.ms ?? DEFAULT_MS;
  flush = opts.commit;
  setCurrent({
    message,
    ms,
    undo: opts.undo
      ? () => {
          clearTimeout(timer);
          flush = undefined;
          setCurrent(null);
          opts.undo?.();
        }
      : undefined,
  });
  timer = setTimeout(() => {
    flush?.();
    flush = undefined;
    setCurrent(null);
  }, ms);
}

export { current as toastNow };

export const [paletteOpen, setPaletteOpen] = createSignal(false);
export const [moreOpen, setMoreOpen] = createSignal(false);
export const [keysOpen, setKeysOpen] = createSignal(false);
/** The commands and skills of the session on screen, for the palette; empty elsewhere. */
export const [sessionCommands, setSessionCommands] = createSignal<{ name: string; summary: string }[]>([]);
/** Text the palette puts in the input of the session on screen (`/command `). */
export const [composerInsert, setComposerInsert] = createSignal<string | null>(null);
export const [contextOpen, setContextOpen] = createSignal(false);
export const [newProjectOpen, setNewProjectOpen] = createSignal(false);

/** A question of the app in its own modal: a text to type, or one of `choices` to pick. */
export interface AskRequest {
  title: string;
  value: string;
  choices: string[];
  answer: (value: string | null) => void;
}
export const [asking, setAsking] = createSignal<AskRequest | null>(null);

/** Asks `title` in the modal of the app; `null` when the person cancels. */
export function ask(
  title: string,
  opts: { value?: string; choices?: string[] } = {},
): Promise<string | null> {
  asking()?.answer(null);
  return new Promise((resolve) =>
    setAsking({
      title,
      value: opts.value ?? "",
      choices: opts.choices ?? [],
      answer: (value) => {
        setAsking(null);
        resolve(value);
      },
    }),
  );
}
