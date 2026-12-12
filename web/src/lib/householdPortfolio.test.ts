import { describe, expect, it } from "vitest";
import {
  buildEvent,
  emptyEventForm,
  eventFormOf,
  eventSummary,
  formatBps,
  ownersLabel,
  type EventForm,
} from "./householdPortfolio";
import { formatCents } from "./money";

const form = (over: Partial<EventForm>): EventForm => ({
  ...emptyEventForm("2025-03-04"),
  ...over,
});

describe("buildEvent", () => {
  it("reads a purchase by price or by total, not both", () => {
    expect(
      buildEvent(form({ units: "10", unitPrice: "12.345", fees: "9.95" })),
    ).toEqual({
      kind: "BUY",
      date: "2025-03-04",
      units: "10",
      unitPrice: "12.345",
      feesCents: 995,
    });
    expect(buildEvent(form({ units: "10", amount: "$1,200" }))).toMatchObject({
      amountCents: 120000,
    });
    expect(
      buildEvent(form({ units: "10", unitPrice: "1", amount: "10" })),
    ).toMatch(/not both/);
    expect(buildEvent(form({ units: "10" }))).toMatch(/price/);
    expect(
      buildEvent(form({ units: "1", unitPrice: "1", fees: "ten" })),
    ).toMatch(/Brokerage/);
  });

  it("leaves behind what another kind's fields held", () => {
    const f = form({ kind: "SPLIT", newUnits: "4", unitPrice: "9", fees: "1" });
    expect(buildEvent(f)).toEqual({
      kind: "SPLIT",
      date: "2025-03-04",
      newUnits: 4,
      oldUnits: 1,
    });
  });

  it("sends chosen parcels only when choosing", () => {
    const sale = { kind: "SELL", units: "5", unitPrice: "2" } as const;
    const parcels = { a: "5", b: " " };
    expect(buildEvent(form({ ...sale, parcels }))).not.toHaveProperty(
      "parcels",
    );
    expect(
      buildEvent(form({ ...sale, parcels, chooseParcels: true })),
    ).toMatchObject({ parcels: [{ buyEventId: "a", units: "5" }] });
  });

  it("allows a minus sign only on a cost base adjustment", () => {
    expect(
      buildEvent(form({ kind: "COST_BASE_ADJUSTMENT", amount: "-12.50" })),
    ).toMatchObject({ amountCents: -1250 });
    expect(buildEvent(form({ kind: "DIVIDEND", amount: "-5" }))).toBe(
      "The amount isn’t a valid amount",
    );
  });

  it("round-trips a recorded entry", () => {
    const recorded = {
      kind: "DIVIDEND",
      date: "2025-09-01",
      amountCents: 7000,
      frankedCents: 7000,
      frankingCreditCents: 3000,
      taxWithheldCents: 0,
      personIds: [],
      parcels: [],
    };
    expect(buildEvent(eventFormOf(recorded))).toEqual({
      kind: "DIVIDEND",
      date: "2025-09-01",
      amountCents: 7000,
      frankedCents: 7000,
      frankingCreditCents: 3000,
      taxWithheldCents: 0,
    });
  });
});

it("labels owners, percentages and entries", () => {
  const names = new Map([
    ["s", "Sam"],
    ["r", "Rae"],
  ]);
  expect(ownersLabel(["s"], names)).toBe("Sam");
  expect(ownersLabel(["s", "r"], names)).toBe("Rae & Sam (joint)");
  expect(formatBps(1234)).toBe("12.3%");
  expect(formatBps(null)).toBe("–");
  expect(
    eventSummary(
      {
        kind: "BECAME_RESIDENT",
        date: "2025-01-01",
        unitPrice: "200.00",
        personIds: ["s"],
        parcels: [],
      },
      "USD",
      names,
      formatCents,
    ),
  ).toBe("Worth 200.00 USD a unit (Sam)");
});
