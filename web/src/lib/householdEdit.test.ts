import { describe, expect, it } from "vitest";
import {
  buildConfirmation,
  formOf,
  parseTags,
  pinnedKindNote,
  type EditableTxn,
} from "./householdEdit";

const t: EditableTxn = {
  id: "t1",
  kind: "SPEND",
  category: "food.groceries",
  merchantId: "m1",
  beneficiaryPersonId: null,
  eventId: "e1",
  tags: ["garden"],
  essential: true,
  business: null,
  spread: null,
};

describe("buildConfirmation", () => {
  it("sends nothing but the id for an unchanged form", () => {
    expect(buildConfirmation(t, formOf(t))).toEqual({ txnId: "t1", clear: [] });
  });

  it("sets what changed and clears what was emptied", () => {
    const form = {
      ...formOf(t),
      category: "shopping.gifts",
      eventId: "",
      essential: "",
      business: "no",
      beneficiaryPersonId: "p1",
      tags: "#Garden, gift gift",
      spreadFrom: "2026-01-01",
      spreadTo: "2026-12-31",
    };
    expect(buildConfirmation(t, form)).toEqual({
      txnId: "t1",
      category: "shopping.gifts",
      beneficiaryPersonId: "p1",
      business: false,
      tags: ["garden", "gift"],
      spread: { from: "2026-01-01", to: "2026-12-31" },
      clear: ["EVENT", "ESSENTIAL"],
    });
  });

  it("clears tags and a spread", () => {
    const spread = { ...t, spread: { from: "2026-01-01", to: "2026-03-31" } };
    expect(
      buildConfirmation(spread, {
        ...formOf(spread),
        tags: " ",
        spreadFrom: "",
        spreadTo: "",
      }),
    ).toEqual({ txnId: "t1", clear: ["TAGS", "SPREAD"] });
  });

  it("refuses half a spread or one backwards", () => {
    expect(
      buildConfirmation(t, { ...formOf(t), spreadFrom: "2026-01-01" }),
    ).toMatch(/both/);
    expect(
      buildConfirmation(t, {
        ...formOf(t),
        spreadFrom: "2026-02-01",
        spreadTo: "2026-01-01",
      }),
    ).toMatch(/after/);
  });
});

describe("parseTags", () => {
  it("lowercases, strips # and de-duplicates", () => {
    expect(parseTags("#No-Receipt, trip  trip")).toEqual([
      "no-receipt",
      "trip",
    ]);
  });
});

describe("pinnedKindNote", () => {
  it("says which link fixes the kind", () => {
    expect(pinnedKindNote({ transferTxnId: "x" })).toMatch(/transfer/);
    expect(pinnedKindNote({ refundOfTxnId: "x" })).toMatch(/refund/);
    expect(pinnedKindNote({})).toBeNull();
  });
});
