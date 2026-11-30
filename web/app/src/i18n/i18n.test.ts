import { describe, expect, it } from "vitest";
import * as capacity from "../pages/capacite/strings";
import * as extensions from "../pages/extensions/strings";
import * as journal from "../pages/journal/strings";
import * as newSession from "../pages/nouvelle/strings";
import * as goals from "../pages/objectifs/strings";
import * as prs from "../pages/prs/strings";
import * as settings from "../pages/reglages/strings";
import * as session from "../pages/session/strings";
import * as sessions from "../pages/sessions/strings";
import * as systeme from "../pages/systeme/strings";
import * as tickets from "../pages/tickets/strings";
import { en } from "./en";
import { fr } from "./fr";

const catalogs = {
  core: { fr, en },
  goals,
  sessions,
  session,
  tickets,
  capacity,
  journal,
  prs,
  extensions,
} as Record<string, { fr: Record<string, string>; en: Record<string, string> }>;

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
    for (const ns of [
      goals,
      sessions,
      session,
      tickets,
      capacity,
      journal,
      prs,
      extensions,
      settings,
      systeme,
    ])
      for (const k of Object.keys(ns.fr)) expect(core.has(k), k).toBe(false);
  });
});
