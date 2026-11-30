import { describe, expect, it } from "vitest";
import * as goals from "../pages/objectifs/strings";
import * as session from "../pages/session/strings";
import * as sessions from "../pages/sessions/strings";
import { en } from "./en";
import { fr } from "./fr";

const catalogs = { core: { fr, en }, goals, sessions, session } as Record<
  string,
  { fr: Record<string, string>; en: Record<string, string> }
>;

describe.each(Object.entries(catalogs))("catalogue %s", (_, c) => {
  it("English and French define the same keys", () => {
    expect(Object.keys(c.en).sort()).toEqual(Object.keys(c.fr).sort());
  });

  it("keep the same placeholders", () => {
    const vars = (text: string) => (text.match(/\{\w+\}/g) ?? []).sort();
    for (const key of Object.keys(c.fr))
      expect(vars(c.en[key] as string), key).toEqual(vars(c.fr[key] as string));
  });
});

describe("namespaces", () => {
  it("never share a key with the core", () => {
    const core = new Set(Object.keys(fr));
    for (const ns of [goals, sessions, session])
      for (const k of Object.keys(ns.fr)) expect(core.has(k), k).toBe(false);
  });
});
