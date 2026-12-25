/**
 * The household explore page's arithmetic: the API hands over every line
 * its spending summary counts (`householdSpendingLines`, already in AUD
 * with the values each line ends up with), and the page groups the same
 * lines several ways at once. Nothing here decides what counts as
 * spending — that is the line's own `spending` flag — or when: a payment
 * with a spread arrives as one line per month it covers, each dated in that
 * month, and the page groups by that date.
 */

export interface ExploreLine {
  /** The transaction's id. */
  readonly txnId: string;
  /** The split part's position, if the transaction is split. */
  readonly part: number | null;
  /**
   * The day the line is counted on (`YYYY-MM-DD`): when it was paid, or
   * the first day of a spread payment's stretch.
   */
  readonly date: string;
  /** The day the transaction was paid. */
  readonly paidDate: string;
  /** Set when the line is one month's stretch of a spread payment. */
  readonly spread: {
    /** The whole spread, both inclusive. */
    readonly from: string;
    readonly to: string;
    /** The last of this line's days (the first is `date`). */
    readonly until: string;
    /** The whole payment, or part of a split one, in AUD cents. */
    readonly wholeCents: number;
  } | null;
  /** AUD cents, signed like the transaction (money out is negative). */
  readonly cents: number;
  readonly kind: string | null;
  readonly category: string | null;
  readonly merchantId: string | null;
  readonly personId: string | null;
  readonly eventId: string | null;
  readonly accountId: string | null;
  readonly business: boolean;
  /** Counts in household spending. */
  readonly spending: boolean;
}

/** A filter value meaning "lines with no value here" (no event, no merchant…). */
export const NONE = "none";

export type Dimension =
  "month" | "category" | "event" | "merchant" | "person" | "account";

export const DIMENSIONS: readonly Dimension[] = [
  "month",
  "category",
  "event",
  "merchant",
  "person",
  "account",
];

export type ExploreFilters = Partial<Record<Dimension, string>> & {
  /**
   * A kind to look at instead of spending (`INCOME`, `TRANSFER`…), or
   * {@link NONE} for lines nobody has given a kind.
   */
  kind?: string;
};

function value(line: ExploreLine, d: Dimension): string | null {
  switch (d) {
    case "month":
      return line.date.slice(0, 7);
    case "category":
      return line.category;
    case "event":
      return line.eventId;
    case "merchant":
      return line.merchantId;
    case "person":
      return line.personId;
    case "account":
      return line.accountId;
  }
}

function matchesOne(line: ExploreLine, d: Dimension, want: string): boolean {
  const got = value(line, d);
  if (want === NONE) return got === null;
  if (got === null) return false;
  // A category filter is a leaf (`food.groceries`) or a whole group (`food`).
  if (d === "category") return got === want || got.startsWith(`${want}.`);
  return got === want;
}

/**
 * The lines the filters leave: spending lines, or — with a `kind` — every
 * line of that kind. `except` leaves one dimension unfiltered, which is how
 * a chart shows its own dimension's other values beside the selected one.
 */
export function filterLines(
  lines: readonly ExploreLine[],
  filters: ExploreFilters,
  except?: Dimension,
): ExploreLine[] {
  return lines.filter((line) => {
    if (filters.kind === undefined) {
      if (!line.spending) return false;
    } else if (line.kind !== (filters.kind === NONE ? null : filters.kind)) {
      return false;
    }
    return DIMENSIONS.every((d) => {
      const want = filters[d];
      return d === except || want === undefined || matchesOne(line, d, want);
    });
  });
}

/**
 * What a line adds to a total: spending is money out (a refund takes it
 * back), so the sign flips; for another kind it is the money as it moved.
 */
export function lineAmount(line: ExploreLine, filters: ExploreFilters): number {
  return filters.kind ? line.cents : -line.cents;
}

export interface Group {
  /** `null`: lines with no value for the grouping. */
  readonly key: string | null;
  readonly cents: number;
  readonly count: number;
}

/** Totals by `keyOf`, largest first (ties by key). */
export function groupBy(
  lines: readonly ExploreLine[],
  keyOf: (line: ExploreLine) => string | null,
  amountOf: (line: ExploreLine) => number,
): Group[] {
  const groups = new Map<string | null, { cents: number; count: number }>();
  for (const line of lines) {
    const key = keyOf(line);
    const g = groups.get(key) ?? { cents: 0, count: 0 };
    g.cents += amountOf(line);
    g.count += 1;
    groups.set(key, g);
  }
  return [...groups]
    .map(([key, g]) => ({ key, ...g }))
    .sort(
      (a, b) => b.cents - a.cents || (a.key ?? "").localeCompare(b.key ?? ""),
    );
}

export interface CrossTab {
  /** Row keys, largest total first. */
  readonly rows: readonly Group[];
  /** Column keys, largest total first. */
  readonly cols: readonly Group[];
  /** The amount at a row and column (0 where no line falls). */
  cell(row: string | null, col: string | null): number;
}

/** Totals by two keys at once: a row per `rowOf`, a column per `colOf`. */
export function crossTab(
  lines: readonly ExploreLine[],
  rowOf: (line: ExploreLine) => string | null,
  colOf: (line: ExploreLine) => string | null,
  amountOf: (line: ExploreLine) => number,
): CrossTab {
  const cells = new Map<string, number>();
  const id = (row: string | null, col: string | null) =>
    JSON.stringify([row, col]);
  for (const line of lines) {
    const key = id(rowOf(line), colOf(line));
    cells.set(key, (cells.get(key) ?? 0) + amountOf(line));
  }
  return {
    rows: groupBy(lines, rowOf, amountOf),
    cols: groupBy(lines, colOf, amountOf),
    cell: (row, col) => cells.get(id(row, col)) ?? 0,
  };
}

/** What tells a line from every other: a spread payment is several. */
export function lineKey(line: ExploreLine): string {
  return `${line.txnId}#${line.part ?? ""}#${line.date}`;
}

/**
 * What the lines count from payments made outside `from..=to`: spending
 * that a spread carried into the period. (What it carried out is the API's
 * `spreadOutCents` — those days are in no line.)
 */
export function spreadInCents(
  lines: readonly ExploreLine[],
  from: string,
  to: string,
): number {
  return lines
    .filter((l) => l.spending && (l.paidDate < from || l.paidDate > to))
    .reduce((sum, l) => sum - l.cents, 0);
}

/** `food` of `food.groceries`. */
export function categoryGroup(category: string): string {
  return category.split(".")[0];
}

export interface MonthTotal {
  /** `YYYY-MM`. */
  readonly month: string;
  /** Lines with no event. */
  readonly baseline: number;
  /** Lines that belong to an event. */
  readonly events: number;
  readonly count: number;
}

/** Every month of `months`, in order, with what `lines` add to it. */
export function monthTotals(
  lines: readonly ExploreLine[],
  months: readonly string[],
  amountOf: (line: ExploreLine) => number,
): MonthTotal[] {
  const totals = new Map(
    months.map((m) => [m, { month: m, baseline: 0, events: 0, count: 0 }]),
  );
  for (const line of lines) {
    const t = totals.get(line.date.slice(0, 7));
    if (!t) continue;
    if (line.eventId === null) t.baseline += amountOf(line);
    else t.events += amountOf(line);
    t.count += 1;
  }
  return [...totals.values()];
}

/** Every `YYYY-MM` from `from`'s month to `to`'s, inclusive. */
export function monthsBetween(from: string, to: string): string[] {
  const out: string[] = [];
  let year = Number(from.slice(0, 4));
  let month = Number(from.slice(5, 7));
  const last = to.slice(0, 7);
  for (;;) {
    const key = `${year}-${String(month).padStart(2, "0")}`;
    if (key > last) return out;
    out.push(key);
    month += 1;
    if (month > 12) {
      month = 1;
      year += 1;
    }
  }
}

export type PeriodId = "12m" | "24m" | "fy" | "last-fy" | "year" | "last-year";

export const PERIODS: readonly { id: PeriodId; label: string }[] = [
  { id: "12m", label: "Last 12 months" },
  { id: "24m", label: "Last 24 months" },
  { id: "fy", label: "This financial year" },
  { id: "last-fy", label: "Last financial year" },
  { id: "year", label: "This calendar year" },
  { id: "last-year", label: "Last calendar year" },
];

/** What the explore page asks the API for, before any narrowing. */
export interface ExploreView {
  period: PeriodId;
  /** When a payment that covers a period is counted. */
  basis: "SPREAD" | "PAID";
}

/** That, from the page's URL parameters. */
export function exploreView(params: URLSearchParams): ExploreView {
  return {
    period: PERIODS.find((p) => p.id === params.get("period"))?.id ?? "12m",
    basis: params.get("basis") === "paid" ? "PAID" : "SPREAD",
  };
}

function firstOfMonth(year: number, month: number): string {
  // `month` is 1-based and may run outside 1..12.
  const d = new Date(Date.UTC(year, month - 1, 1));
  return d.toISOString().slice(0, 10);
}

/**
 * The dates a period covers, given today's (`YYYY-MM-DD`): whole months,
 * ending today for a period still running. A financial year starts on
 * 1 July. "Last 24 months" is the current month and the 23 before it, the
 * most the API reads at once (two years).
 */
export function periodRange(
  id: PeriodId,
  today: string,
): { from: string; to: string } {
  const year = Number(today.slice(0, 4));
  const month = Number(today.slice(5, 7));
  const fyStart = month >= 7 ? year : year - 1;
  switch (id) {
    case "12m":
      return { from: firstOfMonth(year, month - 11), to: today };
    case "24m":
      return { from: firstOfMonth(year, month - 23), to: today };
    case "fy":
      return { from: `${fyStart}-07-01`, to: today };
    case "last-fy":
      return { from: `${fyStart - 1}-07-01`, to: `${fyStart}-06-30` };
    case "year":
      return { from: `${year}-01-01`, to: today };
    case "last-year":
      return { from: `${year - 1}-01-01`, to: `${year - 1}-12-31` };
  }
}

const MONTH_NAMES = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];

/** "Mar 2026" of `2026-03`. */
export function monthLabel(month: string): string {
  return `${MONTH_NAMES[Number(month.slice(5, 7)) - 1]} ${month.slice(0, 4)}`;
}

/** "Mar" of `2026-03`. */
export function monthShortLabel(month: string): string {
  return MONTH_NAMES[Number(month.slice(5, 7)) - 1];
}

/**
 * Round axis ticks from 0 up to at least `max`: a few steps of 1, 2, 2.5 or
 * 5 times a power of ten.
 */
export function axisTicks(max: number): number[] {
  if (max <= 0) return [0];
  const rough = max / 4;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step =
    [1, 2, 2.5, 5, 10].map((m) => m * power).find((s) => s >= rough) ??
    10 * power;
  const ticks: number[] = [];
  for (let t = 0; t < max + step; t += step) ticks.push(t);
  return ticks;
}

/**
 * A tick's label, in one style for the whole axis: in full while the axis
 * stays under $10,000, in thousands (`$5K`) or millions once it reaches it.
 */
export function axisLabel(cents: number, axisMaxCents: number): string {
  const sign = cents < 0 ? "-" : "";
  const dollars = Math.abs(cents) / 100;
  const reach = Math.abs(axisMaxCents) / 100;
  if (cents === 0) return "$0";
  if (reach >= 1_000_000) return `${sign}$${trim(dollars / 1_000_000)}M`;
  if (reach >= 10_000) return `${sign}$${trim(dollars / 1000)}K`;
  return `${sign}$${Math.round(dollars).toLocaleString("en-AU")}`;
}

/** Whole dollars, compact past ten thousand: `$950`, `$12.5K`, `$1.2M`. */
export function compactDollars(cents: number): string {
  const sign = cents < 0 ? "-" : "";
  const dollars = Math.abs(cents) / 100;
  if (dollars >= 1_000_000) {
    return `${sign}$${trim(dollars / 1_000_000)}M`;
  }
  if (dollars >= 10_000) return `${sign}$${trim(dollars / 1000)}K`;
  return `${sign}$${Math.round(dollars).toLocaleString("en-AU")}`;
}

function trim(n: number): string {
  return n >= 100 ? String(Math.round(n)) : n.toFixed(1).replace(/\.0$/, "");
}

/** Whole dollars in full: `$12,345`, `-$80`. */
export function wholeDollars(cents: number): string {
  const rounded = Math.round(Math.abs(cents) / 100);
  const sign = cents < 0 && rounded !== 0 ? "-" : "";
  return `${sign}$${rounded.toLocaleString("en-AU")}`;
}
