import { describe, expect, it } from "vitest";
import {
  chunks,
  groupForReview,
  isUnconfirmed,
  lowestConfidence,
  reviewGroupKey,
  type ReviewTxn,
} from "./householdReview";

function txn(over: Partial<ReviewTxn> & { id: string }): ReviewTxn {
  return {
    postedDate: "2026-01-05",
    amountCents: -1000,
    currency: "AUD",
    kind: "SPEND",
    category: "food.groceries",
    merchantId: null,
    tags: [],
    beneficiaryPersonId: null,
    essential: null,
    business: null,
    eventId: null,
    spread: null,
    transferTxnId: null,
    refundOfTxnId: null,
    splits: [],
    financeLink: null,
    provenance: [
      { field: "KIND", confidence: 90, confirmed: false },
      { field: "CATEGORY", confidence: 90, confirmed: false },
    ],
    followUp: null,
    ...over,
  };
}

describe("isUnconfirmed / lowestConfidence", () => {
  it("looks only at fields nobody has confirmed", () => {
    const t = txn({
      id: "a",
      provenance: [
        { field: "KIND", confidence: 40, confirmed: true },
        { field: "CATEGORY", confidence: 70, confirmed: false },
        { field: "TAGS", confidence: 85, confirmed: false },
      ],
    });
    expect(isUnconfirmed(t)).toBe(true);
    expect(lowestConfidence(t)).toBe(70);
  });

  it("is settled once everything is confirmed", () => {
    const t = txn({
      id: "a",
      provenance: [{ field: "KIND", confidence: 40, confirmed: true }],
    });
    expect(isUnconfirmed(t)).toBe(false);
    expect(lowestConfidence(t)).toBe(100);
    expect(isUnconfirmed(txn({ id: "b", provenance: [] }))).toBe(false);
  });
});

describe("reviewGroupKey", () => {
  it("ignores tag order, amount and date", () => {
    const a = txn({ id: "a", tags: ["x", "y"], amountCents: -5 });
    const b = txn({ id: "b", tags: ["y", "x"], postedDate: "2025-01-01" });
    expect(reviewGroupKey(a)).toBe(reviewGroupKey(b));
  });

  it("separates a different value, a link, a currency and a split", () => {
    const base = reviewGroupKey(txn({ id: "a" }));
    for (const other of [
      txn({ id: "b", category: "food.eating_out" }),
      txn({ id: "b", merchantId: "m1" }),
      txn({ id: "b", eventId: "ev1" }),
      txn({ id: "b", essential: false }),
      txn({ id: "b", spread: { from: "2026-01-05", to: "2027-01-04" } }),
      txn({ id: "b", transferTxnId: "t9" }),
      txn({ id: "b", financeLink: { kind: "EXPENSE" } }),
      txn({ id: "b", currency: "USD" }),
      txn({ id: "b", audCents: 1537 }),
      txn({ id: "b", splits: [{}, {}] }),
    ]) {
      expect(reviewGroupKey(other)).not.toBe(base);
    }
    // Spread the same way from their own dates, two payments are one group.
    expect(
      reviewGroupKey(
        txn({ id: "a", spread: { from: "2026-01-05", to: "2027-01-04" } }),
      ),
    ).toBe(
      reviewGroupKey(
        txn({
          id: "b",
          postedDate: "2025-03-01",
          spread: { from: "2025-03-01", to: "2026-02-28" },
        }),
      ),
    );
    // The same values, but a different one still waiting: a yes would
    // accept something else, so they aren't one decision.
    expect(
      reviewGroupKey(
        txn({
          id: "b",
          provenance: [
            { field: "KIND", confidence: 90, confirmed: true },
            { field: "CATEGORY", confidence: 90, confirmed: false },
          ],
        }),
      ),
    ).not.toBe(base);
    // Two splits never share a group, even with the same values.
    expect(reviewGroupKey(txn({ id: "b", splits: [{}] }))).not.toBe(
      reviewGroupKey(txn({ id: "c", splits: [{}] })),
    );
  });
});

describe("groupForReview", () => {
  it("groups, totals, and puts the least certain group first", () => {
    const sure = { field: "KIND", confidence: 97, confirmed: false };
    const unsure = { field: "KIND", confidence: 55, confirmed: false };
    const groups = groupForReview([
      txn({ id: "s1", kind: "INCOME", category: null, provenance: [sure] }),
      txn({
        id: "g2",
        postedDate: "2026-02-01",
        amountCents: -300,
        provenance: [
          unsure,
          { field: "CATEGORY", confidence: 90, confirmed: false },
        ],
      }),
      txn({ id: "s2", kind: "INCOME", category: null, provenance: [sure] }),
      txn({ id: "g1", postedDate: "2026-01-01", amountCents: -200 }),
      txn({ id: "s3", kind: "INCOME", category: null, provenance: [sure] }),
    ]);
    expect(groups.map((g) => g.txns.map((t) => t.id))).toEqual([
      ["g1", "g2"],
      ["s1", "s2", "s3"],
    ]);
    expect(groups[0].totalCents).toBe(-500);
    expect([groups[0].minConfidence, groups[0].maxConfidence]).toEqual([
      55, 90,
    ]);
  });

  it("puts the bigger of two equally certain groups first", () => {
    const groups = groupForReview([
      txn({ id: "a", category: "food.alcohol" }),
      txn({ id: "b" }),
      txn({ id: "c" }),
    ]);
    expect(groups.map((g) => g.txns.length)).toEqual([2, 1]);
  });
});

describe("chunks", () => {
  it("splits into runs of at most the size", () => {
    expect(chunks([1, 2, 3, 4, 5], 2)).toEqual([[1, 2], [3, 4], [5]]);
    expect(chunks([], 50)).toEqual([]);
  });
});
