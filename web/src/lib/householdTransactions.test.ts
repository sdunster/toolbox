import { describe, expect, it } from "vitest";
import {
  earliestFrom,
  hasFilters,
  parseTxnListParams,
} from "./householdTransactions";

const parse = (q: string) =>
  parseTxnListParams(new URLSearchParams(q), "2026-12-12");

describe("parseTxnListParams", () => {
  it("defaults to the last 90 days, newest first, unfiltered", () => {
    const q = parse("");
    expect(q).toEqual({
      from: "2026-09-14",
      to: "2026-12-12",
      accountId: null,
      filter: {},
      newestFirst: true,
      problem: null,
    });
  });

  it("translates every filter", () => {
    const q = parse(
      "from=2026-01-01&to=2026-06-30&account=a1&q=bunnings%20123&kind=SPEND" +
        "&category=food&merchant=m1&event=e1&person=p1&batch=b1&dir=out" +
        "&min=10&max=%24120.50&receipt=no&unconfirmed=yes&flagged=yes" +
        "&provisional=no&issue=NOT_SPREAD&order=oldest",
    );
    expect(q.problem).toBeNull();
    expect(q.from).toBe("2026-01-01");
    expect(q.to).toBe("2026-06-30");
    expect(q.accountId).toBe("a1");
    expect(q.newestFirst).toBe(false);
    expect(q.filter).toEqual({
      search: "bunnings 123",
      minAmountCents: 1000,
      maxAmountCents: 12050,
      merchantId: "m1",
      hasReceipt: false,
      kind: "SPEND",
      category: "food",
      eventId: "e1",
      beneficiaryPersonId: "p1",
      batchId: "b1",
      moneyIn: false,
      unconfirmed: true,
      flagged: true,
      provisional: false,
      issue: "NOT_SPREAD",
    });
  });

  it("says what is wrong instead of asking", () => {
    expect(parse("from=2026-12-13").problem).toMatch(/after/);
    expect(parse("from=2024-01-01").problem).toMatch(/two years/);
    expect(parse("min=abc").problem).toMatch(/isn't an amount/);
    expect(parse("min=20&max=10").problem).toMatch(/more than/);
    expect(parse("q=a b c d e f g h i").problem).toMatch(/8 words/);
  });

  it("reaches back as far as one listing allows", () => {
    const from = earliestFrom("2026-12-12");
    expect(parse(`from=${from}`).problem).toBeNull();
    expect(from).toBe("2024-12-11");
  });

  it("ignores a malformed date rather than refusing", () => {
    expect(parse("to=yesterday").to).toBe("2026-12-12");
  });
});

describe("hasFilters", () => {
  it("ignores dates and order", () => {
    expect(
      hasFilters(new URLSearchParams("from=2026-01-01&order=oldest")),
    ).toBe(false);
    expect(hasFilters(new URLSearchParams("q=x"))).toBe(true);
  });
});
