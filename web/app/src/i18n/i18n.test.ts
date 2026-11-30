import { describe, expect, it } from "vitest";
import { en } from "./en";
import { fr } from "./fr";

describe("catalogues", () => {
  it("English and French define the same keys", () => {
    expect(Object.keys(en).sort()).toEqual(Object.keys(fr).sort());
  });

  it("keep the same placeholders", () => {
    const vars = (text: string) => (text.match(/\{\w+\}/g) ?? []).sort();
    for (const key of Object.keys(fr) as (keyof typeof fr)[]) {
      expect(vars(en[key]), key).toEqual(vars(fr[key]));
    }
  });
});
