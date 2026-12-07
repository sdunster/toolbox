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
