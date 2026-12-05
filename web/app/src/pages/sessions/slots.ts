/** Where a project stands against its cap: none known (0), beyond it, at it, or below it. */
export type SlotState = "uncapped" | "over" | "full" | "free";

export const slotState = (used: number, slots: number): SlotState =>
  slots <= 0 ? "uncapped" : used > slots ? "over" : used >= slots ? "full" : "free";
