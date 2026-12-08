/**
 * The household review page's grouping: transactions proposed the same
 * meaning are confirmed together, so 60 identical salary rows are one
 * decision rather than 60.
 */

import { spreadShape } from "./household";

export interface ReviewProvenance {
  readonly field: string;
  readonly confidence: number;
  readonly confirmed: boolean;
}

export interface ReviewTxn {
  readonly id: string;
  readonly postedDate: string;
  readonly amountCents: number;
  readonly currency: string;
  readonly kind: string | null | undefined;
  readonly category: string | null | undefined;
  readonly merchantId: string | null | undefined;
  readonly tags: readonly string[];
  readonly beneficiaryPersonId: string | null | undefined;
  readonly essential: boolean | null | undefined;
  readonly business: boolean | null | undefined;
  readonly eventId: string | null | undefined;
  readonly spread:
    { readonly from: string; readonly to: string } | null | undefined;
  readonly transferTxnId: string | null | undefined;
  readonly refundOfTxnId: string | null | undefined;
  readonly splits: readonly unknown[];
  readonly financeLink: { readonly kind: string } | null | undefined;
  readonly audCents?: number | null | undefined;
  readonly provenance: readonly ReviewProvenance[];
  readonly followUp: unknown;
}

/** Whether something on the transaction is still waiting for a person's yes. */
export function isUnconfirmed(t: Pick<ReviewTxn, "provenance">): boolean {
  return t.provenance.some((p) => !p.confirmed);
}

/**
 * The fields still waiting for a person's yes, sorted: what confirming the
 * transaction would accept.
 */
export function waitingFields(t: Pick<ReviewTxn, "provenance">): string[] {
  return t.provenance
    .filter((p) => !p.confirmed)
    .map((p) => p.field)
    .sort();
}

/** The lowest confidence among the fields nobody has confirmed (100 if none). */
export function lowestConfidence(t: Pick<ReviewTxn, "provenance">): number {
  return t.provenance
    .filter((p) => !p.confirmed)
    .reduce((min, p) => Math.min(min, p.confidence), 100);
}

/**
 * What a transaction is proposed to be, as a string: two transactions with
 * the same key would be confirmed as the same thing — the same values, and
 * the same fields among them still waiting, so a group's heading can say
 * exactly what a yes accepts. A split is its own group — its parts are
 * particular to it.
 */
export function reviewGroupKey(t: ReviewTxn): string {
  return JSON.stringify([
    t.kind ?? null,
    t.category ?? null,
    t.merchantId ?? null,
    [...t.tags].sort(),
    t.beneficiaryPersonId ?? null,
    t.essential ?? null,
    t.business ?? null,
    t.eventId ?? null,
    // Spread the same way against its own date, not on the same days.
    t.spread ? spreadShape(t.spread, t.postedDate) : null,
    t.transferTxnId ? "transfer" : null,
    t.refundOfTxnId ? "refund" : null,
    t.financeLink?.kind ?? null,
    // Whether each has an exact AUD amount: the amounts themselves differ.
    t.audCents != null,
    waitingFields(t),
    t.currency,
    t.splits.length > 0 ? t.id : null,
  ]);
}

export interface ReviewGroup<T extends ReviewTxn> {
  readonly key: string;
  /** Oldest first. */
  readonly txns: readonly T[];
  readonly totalCents: number;
  readonly minConfidence: number;
  readonly maxConfidence: number;
}

/**
 * Group transactions by what they're proposed to be, least certain group
 * first, then the biggest: the ones most worth a look come up top.
 */
export function groupForReview<T extends ReviewTxn>(
  txns: readonly T[],
): ReviewGroup<T>[] {
  const byKey = new Map<string, T[]>();
  for (const t of txns) {
    const key = reviewGroupKey(t);
    const list = byKey.get(key);
    if (list) list.push(t);
    else byKey.set(key, [t]);
  }
  const groups = [...byKey].map(([key, list]) => {
    const sorted = [...list].sort((a, b) =>
      a.postedDate.localeCompare(b.postedDate),
    );
    const confidences = sorted.map(lowestConfidence);
    return {
      key,
      txns: sorted,
      totalCents: sorted.reduce((sum, t) => sum + t.amountCents, 0),
      minConfidence: Math.min(...confidences),
      maxConfidence: Math.max(...confidences),
    };
  });
  return groups.sort(
    (a, b) =>
      a.minConfidence - b.minConfidence ||
      b.txns.length - a.txns.length ||
      a.key.localeCompare(b.key),
  );
}

/** `items` in runs of at most `size` (the API takes 50 a call). */
export function chunks<T>(items: readonly T[], size: number): T[][] {
  const out: T[][] = [];
  for (let i = 0; i < items.length; i += size) {
    out.push(items.slice(i, i + size));
  }
  return out;
}
