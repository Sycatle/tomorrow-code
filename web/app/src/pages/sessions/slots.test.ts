import { describe, expect, it } from "vitest";
import { slotState } from "./slots";

describe("slotState", () => {
  it("never calls a project without a cap full", () => {
    expect(slotState(0, 0)).toBe("uncapped");
    expect(slotState(2, 0)).toBe("uncapped");
    expect(slotState(2, 2)).toBe("full");
    expect(slotState(3, 2)).toBe("over");
    expect(slotState(1, 2)).toBe("free");
  });
});
