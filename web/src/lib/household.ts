/**
 * Small things the household pages share: how a kind reads, where a
 * transaction's own page is, and a rough AUD equivalent for display.
 */

export const KIND_LABELS: Record<string, string> = {
  SPEND: "Spending",
  INCOME: "Income",
  TRANSFER: "Transfer",
  REFUND: "Refund",
  FEE: "Bank fee",
  INTEREST: "Interest",
  INVESTMENT: "Investment",
  TAX: "Tax",
  NOTICE: "Bank notice",
};

const SOURCE_LABELS: Record<string, string> = {
  RULE: "a rule",
  LLM: "an AI client",
  HUMAN: "a person",
};

/** "a rule", "an AI client", "a person". */
export function sourceLabel(source: string): string {
  return SOURCE_LABELS[source] ?? source.toLowerCase();
}

/**
 * A transaction's account by name. Only a provisional transaction can have
 * none — entered before anyone knew which account paid — until it is
 * matched to its bank transaction.
 */
export function accountLabel(
  names: ReadonlyMap<string, string>,
  accountId: string | null | undefined,
): string {
  if (accountId == null) return "Account not known";
  return names.get(accountId) ?? accountId;
}

/** `/app/household/txn/{id}` — one transaction, everything known about it. */
export function txnPath(id: string): string {
  return `/app/household/txn/${encodeURIComponent(id)}`;
}

/** `YYYY-MM-DD` of `daysAgo` days before now (UTC, like the rates' own dates). */
export function isoDaysAgo(daysAgo: number): string {
  return new Date(Date.now() - daysAgo * 86_400_000).toISOString().slice(0, 10);
}

/** An AUD/USD rate as `householdFxRates` returns it: USD per 1 AUD. */
export interface FxRate {
  readonly date: string;
  readonly rate: string;
}

/**
 * Roughly what `amountCents` of `currency` on `date` is in AUD cents, at
 * the rate on or before that date — `rates` oldest first, as the API
 * returns them. `null` when there is no such rate, or the currency isn't
 * USD. For display only: the API's own figures (`householdSpendingLines`,
 * the summary) are the ones that count.
 */
export function audEquivalentCents(
  amountCents: number,
  currency: string,
  date: string,
  rates: readonly FxRate[],
): number | null {
  if (currency === "AUD") return amountCents;
  if (currency !== "USD") return null;
  let lo = 0;
  let hi = rates.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (rates[mid].date <= date) lo = mid + 1;
    else hi = mid;
  }
  if (lo === 0) return null;
  const rate = Number(rates[lo - 1].rate);
  if (!Number.isFinite(rate) || rate <= 0) return null;
  return Math.round(amountCents / rate);
}

/** What each enrichment field (`HouseholdEnrichmentField`) is called. */
export const FIELD_LABELS: Record<string, string> = {
  KIND: "Kind",
  CATEGORY: "Category",
  MERCHANT: "Merchant",
  TAGS: "Tags",
  BENEFICIARY: "Who it was for",
  ESSENTIAL: "Essential",
  BUSINESS: "Business",
  EVENT: "Event",
  TRANSFER: "Transfer link",
  REFUND: "Refund link",
  SPLITS: "Split",
  FINANCE: "Finance link",
  SPREAD: "Spread",
  AUD_AMOUNT: "Exact AUD amount",
};

/**
 * A foreign transaction's exact AUD amount, signed like the transaction —
 * `audCents` is the magnitude a receipt or purchase confirmation gave
 * (`setHouseholdAudAmount`). `null` when it has none, and then
 * [`audEquivalentCents`] is the best there is.
 */
export function exactAudCents(
  amountCents: number,
  audCents: number | null | undefined,
): number | null {
  if (audCents == null) return null;
  return amountCents < 0 ? -audCents : audCents;
}

/** Said beside an exact AUD amount, where there is room for a hint. */
export const EXACT_AUD_HINT =
  "The exact amount in AUD, from a receipt or purchase confirmation";

/** The days a payment covers, both inclusive (`YYYY-MM-DD`). */
export interface Spread {
  readonly from: string;
  readonly to: string;
}

/** How many days `from..=to` is; 0 for anything that isn't two dates in order. */
export function daysInclusive(from: string, to: string): number {
  const a = Date.parse(`${from}T00:00:00Z`);
  const b = Date.parse(`${to}T00:00:00Z`);
  if (Number.isNaN(a) || Number.isNaN(b) || b < a) return 0;
  return Math.round((b - a) / 86_400_000) + 1;
}

function monthsLabel(days: number): string {
  const months = Math.max(1, Math.round(days / 30.44));
  return months === 1 ? "month" : `${months} months`;
}

/**
 * How a spread sits against the day it was paid, as a short key: forward
 * from it or back to it by about so many months, or its own dates. Two
 * payments with the same shape were spread the same way.
 */
export function spreadShape(spread: Spread, postedDate: string): string {
  const months = monthsLabel(daysInclusive(spread.from, spread.to));
  if (spread.from === postedDate) return `forward:${months}`;
  if (spread.to === postedDate) return `back:${months}`;
  return `${spread.from}:${spread.to}`;
}

/** "Spread over the 12 months from payment", or its dates when it isn't that. */
export function spreadLabel(spread: Spread, postedDate: string): string {
  const months = monthsLabel(daysInclusive(spread.from, spread.to));
  if (spread.from === postedDate) {
    return `Spread over the ${months} from payment`;
  }
  if (spread.to === postedDate) return `Spread over the ${months} to payment`;
  return `Spread over ${spread.from} to ${spread.to}`;
}

/**
 * `/app/household/transactions` narrowed by `filters` — the URL parameters
 * the transactions list reads (`account`, `event`, `batch`, `from`, `to`…);
 * an empty or missing value is left out.
 */
export function transactionsPath(
  filters: Readonly<Record<string, string | null | undefined>> = {},
): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(filters)) {
    if (value) params.set(key, value);
  }
  const query = params.toString();
  return `/app/household/transactions${query ? `?${query}` : ""}`;
}
