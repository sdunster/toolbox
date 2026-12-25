import { describe, expect, it } from "vitest";
import { kindLabel, toInstanceKind } from "./selectedInstance";

describe("instance kinds", () => {
  it("narrows known kinds and treats anything else as support", () => {
    expect(toInstanceKind("FINANCE")).toBe("FINANCE");
    expect(toInstanceKind("HOUSEHOLD")).toBe("HOUSEHOLD");
    expect(toInstanceKind("SUPPORT")).toBe("SUPPORT");
    expect(toInstanceKind("SOME_NEW_KIND")).toBe("SUPPORT");
  });

  it("names each kind", () => {
    expect(kindLabel("HOUSEHOLD")).toBe("Household");
    expect(kindLabel("FINANCE")).toBe("Finance");
    expect(kindLabel("SUPPORT")).toBe("Support");
  });
});
