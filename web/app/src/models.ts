/** The models the pickers offer, with their effort. */
export const MODELS = ["opus-5.5 · high", "opus-5.5 · medium", "sonnet-5.5 · high", "gpt-5.3-codex · high"];

/** The models a session's picker offers: the one it runs on first, then the others. */
export const modelsFor = (current: string): string[] =>
  current && !MODELS.includes(current) ? [current, ...MODELS] : MODELS;
