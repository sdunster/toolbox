import { describe, expect, it } from "vitest";
import {
  CATEGORY_GROUPS,
  EXPENSE_CATEGORIES,
  TAX_LABELS,
  categoryLabel,
  deductibleCents,
  defaultGstCents,
  financialYearOf,
  formatFinancialYear,
  kmCapStatus,
  parseDistanceToTenths,
  rateForDate,
  taxLabelOf,
  tripAmountCents,
} from "./expenses";

describe("categories", () => {
  it("lists all 23 and labels them", () => {
    expect(EXPENSE_CATEGORIES).toHaveLength(23);
    expect(categoryLabel("VEHICLE_KM")).toBe("Vehicle trip (cents per km)");
    expect(categoryLabel("UNKNOWN")).toBe("UNKNOWN");
  });

  it("groups every category under a schedule line, in picker order", () => {
    expect(CATEGORY_GROUPS.flatMap((g) => g.categories)).toEqual([
      ...EXPENSE_CATEGORIES,
    ]);
    expect(CATEGORY_GROUPS.every((g) => g.categories.length > 0)).toBe(true);
    expect(TAX_LABELS).toHaveLength(8);
    expect(taxLabelOf("MATERIALS")).toBe("Cost of sales");
    expect(taxLabelOf("VEHICLE_KM")).toBe("Motor vehicle expenses");
    expect(taxLabelOf("SOFTWARE_SUBSCRIPTIONS")).toBe("All other expenses");
  });
});

describe("deductibleCents", () => {
  it("takes the business share, less GST claimed back when registered", () => {
    // $110 incl. $10 GST, 60% business.
    expect(deductibleCents(11_000, 1_000, 60, false, true)).toBe(6_000);
    expect(deductibleCents(11_000, 1_000, 60, false, false)).toBe(6_600);
    expect(deductibleCents(11_000, 1_000, 100, true, true)).toBe(11_000);
  });
});

describe("defaultGstCents", () => {
  it("is a eleventh of the GST-inclusive amount, to the cent", () => {
    expect(defaultGstCents(11_000)).toBe(1_000);
    expect(defaultGstCents(1_000)).toBe(91); // 90.9c
    expect(defaultGstCents(0)).toBe(0);
  });
});

describe("financial years", () => {
  it("turns over on 1 July", () => {
    expect(financialYearOf("2026-06-30")).toBe(2025);
    expect(financialYearOf("2026-07-01")).toBe(2026);
    expect(financialYearOf("nope")).toBeNull();
  });
  it("formats as the ATO does", () => {
    expect(formatFinancialYear(2026)).toBe("2026–27");
    expect(formatFinancialYear(2099)).toBe("2099–00");
  });
  it("looks up the rate by the date's financial year", () => {
    expect(rateForDate("2026-06-30")).toBe(88);
    expect(rateForDate("2026-07-01")).toBe(91);
    expect(rateForDate("2030-01-01")).toBeNull();
  });
});

describe("parseDistanceToTenths", () => {
  it("accepts up to one decimal place", () => {
    expect(parseDistanceToTenths("12")).toBe(120);
    expect(parseDistanceToTenths(" 12.5 ")).toBe(125);
    expect(parseDistanceToTenths(".5")).toBe(5);
    expect(parseDistanceToTenths("5000")).toBe(50_000);
  });
  it("rejects anything the API would", () => {
    for (const bad of ["", "0", "1.25", "-1", "abc", "5000.1", "1."]) {
      expect(parseDistanceToTenths(bad)).toBeNull();
    }
  });
});

describe("tripAmountCents", () => {
  it("rounds half up", () => {
    expect(tripAmountCents(125, 88)).toBe(1_100);
    expect(tripAmountCents(5, 91)).toBe(46);
    expect(tripAmountCents(1, 84)).toBe(8);
  });
});

describe("kmCapStatus", () => {
  it("is amber past 4,500 km and red past 5,000", () => {
    expect(kmCapStatus(4_500)).toBe("ok");
    expect(kmCapStatus(4_500.1)).toBe("near");
    expect(kmCapStatus(5_000)).toBe("near");
    expect(kmCapStatus(5_000.1)).toBe("over");
  });
});
