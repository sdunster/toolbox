import { describe, expect, it } from "vitest";
import {
  axisLabel,
  axisTicks,
  compactDollars,
  crossTab,
  filterLines,
  groupBy,
  lineAmount,
  lineKey,
  monthsBetween,
  monthTotals,
  NONE,
  periodRange,
  spreadInCents,
  type ExploreLine,
} from "./householdExplore";
import {
  audEquivalentCents,
  daysInclusive,
  exactAudCents,
  spreadLabel,
  spreadShape,
} from "./household";

function line(over: Partial<ExploreLine>): ExploreLine {
  return {
    txnId: "t",
    part: null,
    date: "2026-01-10",
    paidDate: "2026-01-10",
    spread: null,
    cents: -1000,
    kind: "SPEND",
    category: "food.groceries",
    merchantId: null,
    personId: null,
    eventId: null,
    accountId: "a1",
    business: false,
    spending: true,
    ...over,
  };
}

const LINES = [
  line({ txnId: "shop", cents: -10_000 }),
  line({ txnId: "cafe", cents: -2_000, category: "food.eating_out" }),
  line({
    txnId: "flight",
    cents: -50_000,
    category: "travel.flights",
    eventId: "e1",
    date: "2026-02-03",
  }),
  line({ txnId: "refund", cents: 3_000, kind: "REFUND" }),
  line({ txnId: "pay", cents: 900_000, kind: "INCOME", spending: false }),
  line({ txnId: "biz", cents: -7_000, business: true, spending: false }),
  line({ txnId: "mystery", cents: -500, category: null }),
];

const spend = (l: ExploreLine) => -l.cents;

describe("filterLines", () => {
  it("keeps only spending unless a kind is asked for", () => {
    expect(filterLines(LINES, {}).map((l) => l.txnId)).toEqual([
      "shop",
      "cafe",
      "flight",
      "refund",
      "mystery",
    ]);
    expect(filterLines(LINES, { kind: "INCOME" }).map((l) => l.txnId)).toEqual([
      "pay",
    ]);
    const unknown = line({ txnId: "what", kind: null, spending: false });
    expect(filterLines([...LINES, unknown], { kind: NONE })).toEqual([unknown]);
  });

  it("takes a category group or a leaf, and 'none' for no value", () => {
    const ids = (f: Parameters<typeof filterLines>[1]) =>
      filterLines(LINES, f).map((l) => l.txnId);
    expect(ids({ category: "food" })).toEqual(["shop", "cafe", "refund"]);
    expect(ids({ category: "food.eating_out" })).toEqual(["cafe"]);
    expect(ids({ category: NONE })).toEqual(["mystery"]);
    expect(ids({ event: NONE, month: "2026-01" })).toHaveLength(4);
    expect(ids({ event: "e1" })).toEqual(["flight"]);
    expect(ids({ month: "2026-02", category: "food" })).toEqual([]);
  });

  it("leaves one dimension unfiltered for that dimension's chart", () => {
    expect(
      filterLines(LINES, { month: "2026-02", category: "food" }, "month"),
    ).toHaveLength(3);
  });
});

describe("totals", () => {
  it("nets a refund against spending and sorts largest first", () => {
    const groups = groupBy(filterLines(LINES, {}), (l) => l.category, spend);
    expect(groups).toEqual([
      { key: "travel.flights", cents: 50_000, count: 1 },
      { key: "food.groceries", cents: 7_000, count: 2 },
      { key: "food.eating_out", cents: 2_000, count: 1 },
      { key: null, cents: 500, count: 1 },
    ]);
  });

  it("cross-tabulates two keys, each side largest first", () => {
    const lines = [
      line({ cents: -1_000, personId: "kid" }),
      line({ cents: -4_000, personId: "kid", category: "kids.school" }),
      line({ cents: -9_000 }),
    ];
    const tab = crossTab(
      lines,
      (l) => l.category,
      (l) => l.personId,
      spend,
    );
    expect(tab.rows.map((r) => r.key)).toEqual([
      "food.groceries",
      "kids.school",
    ]);
    expect(tab.cols.map((c) => [c.key, c.cents])).toEqual([
      [null, 9_000],
      ["kid", 5_000],
    ]);
    expect(tab.cell("food.groceries", "kid")).toBe(1_000);
    expect(tab.cell("food.groceries", null)).toBe(9_000);
    expect(tab.cell("kids.school", null)).toBe(0);
  });

  it("keeps money in positive for another kind", () => {
    const filters = { kind: "INCOME" };
    const [pay] = filterLines(LINES, filters);
    expect(lineAmount(pay, filters)).toBe(900_000);
    expect(lineAmount(LINES[0], {})).toBe(10_000);
  });

  it("splits each month into baseline and events, empty months included", () => {
    expect(
      monthTotals(
        filterLines(LINES, {}),
        monthsBetween("2025-12-01", "2026-02-28"),
        spend,
      ),
    ).toEqual([
      { month: "2025-12", baseline: 0, events: 0, count: 0 },
      { month: "2026-01", baseline: 9_500, events: 0, count: 4 },
      { month: "2026-02", baseline: 0, events: 50_000, count: 1 },
    ]);
  });
});

describe("periods", () => {
  it("covers whole months ending today", () => {
    expect(periodRange("12m", "2026-12-07")).toEqual({
      from: "2026-01-01",
      to: "2026-12-07",
    });
    expect(periodRange("24m", "2026-12-07")).toEqual({
      from: "2025-01-01",
      to: "2026-12-07",
    });
    expect(periodRange("12m", "2026-03-15").from).toBe("2025-04-01");
  });

  it("starts a financial year on 1 July", () => {
    expect(periodRange("fy", "2026-12-07").from).toBe("2026-07-01");
    expect(periodRange("fy", "2026-03-01").from).toBe("2025-07-01");
    expect(periodRange("last-fy", "2026-12-07")).toEqual({
      from: "2025-07-01",
      to: "2026-06-30",
    });
    expect(periodRange("last-year", "2026-12-07")).toEqual({
      from: "2025-01-01",
      to: "2025-12-31",
    });
  });

  it("lists months across a year end", () => {
    expect(monthsBetween("2025-11-15", "2026-02-01")).toEqual([
      "2025-11",
      "2025-12",
      "2026-01",
      "2026-02",
    ]);
  });
});

describe("axis", () => {
  it("picks round ticks that reach the maximum", () => {
    expect(axisTicks(0)).toEqual([0]);
    expect(axisTicks(870_000)).toEqual([
      0, 250_000, 500_000, 750_000, 1_000_000,
    ]);
    expect(axisTicks(1_950_000).at(-1)).toBe(2_000_000);
    expect(axisTicks(1_950_000)[1]).toBe(500_000);
  });

  it("labels a whole axis in one style", () => {
    expect([0, 500_000, 1_500_000].map((t) => axisLabel(t, 1_500_000))).toEqual(
      ["$0", "$5K", "$15K"],
    );
    expect(axisLabel(250_000, 750_000)).toBe("$2,500");
    expect(axisLabel(-250_000_000, 500_000_000)).toBe("-$2.5M");
  });

  it("writes compact dollars", () => {
    expect(compactDollars(95_000)).toBe("$950");
    expect(compactDollars(1_250_000)).toBe("$12.5K");
    expect(compactDollars(12_000_000)).toBe("$120K");
    expect(compactDollars(-150_000_000)).toBe("-$1.5M");
  });
});

describe("audEquivalentCents", () => {
  const rates = [
    { date: "2026-01-02", rate: "0.6500" },
    { date: "2026-01-05", rate: "0.5000" },
  ];
  it("uses the rate on or before the date", () => {
    expect(audEquivalentCents(1000, "AUD", "2026-01-03", rates)).toBe(1000);
    expect(audEquivalentCents(1300, "USD", "2026-01-04", rates)).toBe(2000);
    expect(audEquivalentCents(-1000, "USD", "2026-01-05", rates)).toBe(-2000);
    expect(audEquivalentCents(1000, "USD", "2026-01-01", rates)).toBeNull();
    expect(audEquivalentCents(1000, "EUR", "2026-01-05", rates)).toBeNull();
  });
});

describe("exactAudCents", () => {
  it("signs a receipt's AUD amount like the transaction", () => {
    expect(exactAudCents(-1000, 1537)).toBe(-1537);
    expect(exactAudCents(500, 770)).toBe(770);
    expect(exactAudCents(-1000, null)).toBeNull();
    expect(exactAudCents(-1000, undefined)).toBeNull();
  });
});

describe("spread payments", () => {
  // A year's insurance paid on 14 March, as the API hands it over: one
  // line per month, each dated in the month it counts in.
  const spread = {
    from: "2026-03-14",
    to: "2027-03-13",
    until: "2026-04-30",
    wholeCents: -182_500,
  };
  const lines = [
    line({
      txnId: "ins",
      date: "2026-04-01",
      paidDate: "2026-03-14",
      spread,
      cents: -15_000,
    }),
    line({
      txnId: "ins",
      date: "2026-05-01",
      paidDate: "2026-03-14",
      spread: { ...spread, until: "2026-05-31" },
      cents: -15_500,
    }),
    line({ txnId: "shop", date: "2026-04-02", paidDate: "2026-04-02" }),
  ];

  it("groups a stretch under the month it is counted in", () => {
    const totals = monthTotals(lines, ["2026-03", "2026-04", "2026-05"], (l) =>
      lineAmount(l, {}),
    );
    expect(totals.map((t) => t.baseline)).toEqual([0, 16_000, 15_500]);
    expect(filterLines(lines, { month: "2026-05" })).toHaveLength(1);
  });

  it("tells one transaction's stretches apart", () => {
    expect(new Set(lines.map(lineKey)).size).toBe(3);
  });

  it("adds up what came from payments outside the period", () => {
    expect(spreadInCents(lines, "2026-04-01", "2026-05-31")).toBe(30_500);
    expect(spreadInCents(lines, "2026-03-01", "2026-05-31")).toBe(0);
  });

  it("describes a spread against the day it was paid", () => {
    const year = { from: "2026-03-14", to: "2027-03-13" };
    expect(daysInclusive(year.from, year.to)).toBe(365);
    expect(daysInclusive("2026-03-14", "2026-03-13")).toBe(0);
    expect(spreadLabel(year, "2026-03-14")).toBe(
      "Spread over the 12 months from payment",
    );
    const quarter = { from: "2026-04-06", to: "2026-07-05" };
    expect(spreadLabel(quarter, "2026-07-05")).toBe(
      "Spread over the 3 months to payment",
    );
    expect(spreadLabel(quarter, "2026-07-20")).toBe(
      "Spread over 2026-04-06 to 2026-07-05",
    );
    // Two payments spread the same way share a shape, whatever their dates.
    expect(spreadShape(year, "2026-03-14")).toBe(
      spreadShape({ from: "2025-01-01", to: "2025-12-31" }, "2025-01-01"),
    );
    expect(spreadShape(year, "2026-03-14")).not.toBe(
      spreadShape(quarter, "2026-07-05"),
    );
  });
});
