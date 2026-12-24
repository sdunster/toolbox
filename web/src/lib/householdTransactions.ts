/**
 * The transactions list's state, which lives in the URL so any page can
 * link to a narrowed list: what each parameter means, and the
 * `householdTransactions` variables it turns into. The API does the
 * filtering; this only translates.
 */
import { parsePriceToCents } from "./money";
import { daysInclusive, isoDaysAgo } from "./household";

/** How far back the list reaches when no `from` is given. */
export const DEFAULT_DAYS = 90;

/** The longest range the API reads at once (two years, inclusive). */
export const MAX_RANGE_DAYS = 732;

/** The URL parameters the list reads, besides `from`, `to` and `order`. */
export const FILTER_PARAMS = [
  "account",
  "q",
  "kind",
  "category",
  "merchant",
  "event",
  "person",
  "batch",
  "dir",
  "min",
  "max",
  "receipt",
  "unconfirmed",
  "flagged",
  "provisional",
  "issue",
] as const;

export type FilterParam = (typeof FILTER_PARAMS)[number];

/** What `householdTransactions(filter:)` takes. */
export interface TxnListFilter {
  search?: string;
  minAmountCents?: number;
  maxAmountCents?: number;
  merchantId?: string;
  hasReceipt?: boolean;
  kind?: string;
  category?: string;
  eventId?: string;
  beneficiaryPersonId?: string;
  batchId?: string;
  moneyIn?: boolean;
  unconfirmed?: boolean;
  flagged?: boolean;
  provisional?: boolean;
  issue?: string;
}

/**
 * Each "needs attention" check (`HouseholdTxnIssue`): a short label, and
 * what it means and how to settle or dismiss it.
 */
export const ISSUES: readonly {
  id: string;
  label: string;
  help: string;
}[] = [
  {
    id: "NO_KIND",
    label: "No kind yet",
    help: "Not counted anywhere until it has a kind.",
  },
  {
    id: "NO_CATEGORY",
    label: "No category",
    help: "Spending or a refund (or one part of a split) with no category.",
  },
  {
    id: "UNLINKED_TRANSFER",
    label: "Unlinked transfers",
    help: "A transfer not linked to its other side. One to an account nobody imports belongs in Transfers: External; otherwise tag it no-link.",
  },
  {
    id: "UNLINKED_REFUND",
    label: "Unlinked refunds",
    help: "Money back not linked to the purchase it refunds. Tag it no-link if there is nothing to link.",
  },
  {
    id: "MISSING_RECEIPT",
    label: "Missing receipts",
    help: "Spending of $100 or more on electronics, furniture, tools, home improvements and maintenance, health, education, car servicing, accounting, donations, flights or accommodation — or anything for the business — with no receipt. Tag it no-receipt if there won't be one.",
  },
  {
    id: "NOT_SPREAD",
    label: "Should be spread",
    help: "Spending of $200 or more on insurance, registration, council rates, water or accounting that isn't spread over the period it covers. Tag it no-spread if it shouldn't be.",
  },
  {
    id: "PROVISIONAL",
    label: "Provisional",
    help: "Entered by hand and not yet matched to its bank transaction.",
  },
  {
    id: "UNCONVERTED",
    label: "Can't convert to AUD",
    help: "Another currency with no exact AUD amount and no exchange rate for its date: left out of the totals.",
  },
  {
    id: "FLAGGED",
    label: "Flagged",
    help: "Flagged for follow-up.",
  },
  {
    id: "BUSINESS_UNLINKED",
    label: "Business, not in finance",
    help: "Business spending not linked to an expense in a finance instance. Tag it no-link if it doesn't need one.",
  },
];

export interface TxnListQuery {
  from: string;
  to: string;
  accountId: string | null;
  filter: TxnListFilter;
  newestFirst: boolean;
  /** Why the parameters can't be asked for, if they can't. */
  problem: string | null;
}

const DATE = /^\d{4}-\d{2}-\d{2}$/;

/** `yes` → true, `no` → false, anything else → not asked. */
function yesNo(v: string | null): boolean | undefined {
  if (v === "yes") return true;
  if (v === "no") return false;
  return undefined;
}

/** The list's query from the URL's parameters, `today` being `YYYY-MM-DD`. */
export function parseTxnListParams(
  params: URLSearchParams,
  today: string = isoDaysAgo(0),
): TxnListQuery {
  const get = (k: string) => params.get(k)?.trim() || null;
  const fromParam = get("from");
  const toParam = get("to");
  const to = toParam && DATE.test(toParam) ? toParam : today;
  const from =
    fromParam && DATE.test(fromParam)
      ? fromParam
      : new Date(
          Date.parse(`${to}T00:00:00Z`) - (DEFAULT_DAYS - 1) * 86_400_000,
        )
          .toISOString()
          .slice(0, 10);

  let problem: string | null = null;
  if (from > to) problem = "The start date is after the end date.";
  else if (daysInclusive(from, to) > MAX_RANGE_DAYS)
    problem = "A range can cover at most two years.";

  const cents = (k: string): number | undefined => {
    const v = get(k);
    if (v === null) return undefined;
    const c = parsePriceToCents(v.replace(/^-/, ""));
    if (c === null) problem ??= `"${v}" isn't an amount.`;
    return c ?? undefined;
  };
  const minAmountCents = cents("min");
  const maxAmountCents = cents("max");
  if (
    minAmountCents !== undefined &&
    maxAmountCents !== undefined &&
    minAmountCents > maxAmountCents
  )
    problem ??= "The smallest amount is more than the largest.";

  const q = get("q");
  if (q && q.split(/\s+/).length > 8) problem ??= "Search for at most 8 words.";

  const dir = get("dir");
  const filter: TxnListFilter = {
    search: q ?? undefined,
    minAmountCents,
    maxAmountCents,
    merchantId: get("merchant") ?? undefined,
    hasReceipt: yesNo(get("receipt")),
    kind: get("kind") ?? undefined,
    category: get("category") ?? undefined,
    eventId: get("event") ?? undefined,
    beneficiaryPersonId: get("person") ?? undefined,
    batchId: get("batch") ?? undefined,
    moneyIn: dir === "in" ? true : dir === "out" ? false : undefined,
    unconfirmed: yesNo(get("unconfirmed")),
    flagged: yesNo(get("flagged")),
    provisional: yesNo(get("provisional")),
    issue: get("issue") ?? undefined,
  };
  // Leave out what isn't asked, so the variables stay small and stable.
  for (const k of Object.keys(filter) as (keyof TxnListFilter)[]) {
    if (filter[k] === undefined) delete filter[k];
  }
  return {
    from,
    to,
    accountId: get("account"),
    filter,
    newestFirst: get("order") !== "oldest",
    problem,
  };
}

/** The earliest `from` one listing can reach back to from `to`. */
export function earliestFrom(to: string): string {
  return new Date(
    Date.parse(`${to}T00:00:00Z`) - (MAX_RANGE_DAYS - 1) * 86_400_000,
  )
    .toISOString()
    .slice(0, 10);
}

/** Whether any filter beyond the date range is set. */
export function hasFilters(params: URLSearchParams): boolean {
  return FILTER_PARAMS.some((k) => !!params.get(k));
}
