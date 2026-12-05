import { describe, expect, it } from "vitest";
import { MODELS, modelsFor } from "./models";

describe("modelsFor", () => {
  it("offers the session's own model first when the list lacks it", () => {
    expect(modelsFor("demo/model")[0]).toBe("demo/model");
    expect(modelsFor("opus-5.5 · medium")).toEqual(MODELS);
  });
});
