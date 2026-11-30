import { createSignal } from "solid-js";

/** Id of the decision shown in the drawer: the drawer code itself loads only when one opens. */
export const [openDecision, setOpenDecision] = createSignal<string | null>(null);
