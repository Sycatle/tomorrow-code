import { describe, expect, it } from "vitest";
import { age, remaining } from "./format";

describe("format", () => {
  it("speaks of days in English by default", () => {
    expect(age(0, 3 * 86400)).toBe("3 d");
    expect(remaining(3 * 86400 + 5 * 3600, 0)).toBe("3 d 5 h");
  });
});
