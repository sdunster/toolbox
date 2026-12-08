import { createContext } from "react";
import type { HouseholdReviewTxn_txn$data } from "./__generated__/HouseholdReviewTxn_txn.graphql";
import { formatCents } from "../../lib/money";
import {
  exactAudCents,
  KIND_LABELS,
  spreadLabel,
  type FxRate,
} from "../../lib/household";

/** A transaction as `HouseholdReviewTxn_txn` reads it, spread unmasked. */
export type Txn = Omit<HouseholdReviewTxn_txn$data, " $fragmentType">;

export interface Names {
  account: ReadonlyMap<string, string>;
  person: ReadonlyMap<string, string>;
  merchant: ReadonlyMap<string, string>;
  event: ReadonlyMap<string, string>;
  category: ReadonlyMap<string, string>;
}

const SOURCE_LABELS: Record<string, string> = {
  LLM: "an AI client",
  RULE: "a rule",
  HUMAN: "you",
};

/** One enrichment field of a transaction that has a value. */
export interface FieldValue {
  field: string;
  /** A few words, for a chip. */
  text: string;
  /** The same in full, for the details. */
  full: string;
  /** Still waiting for a person's yes. */
  waiting: boolean;
  source: string | null;
  confidence: number | null;
}

/**
 * Every field of a transaction that has a value, in a fixed order, with
 * whether it is what is being proposed (unconfirmed) or already settled.
 */
export function fieldValues(t: Txn, names: Names): FieldValue[] {
  const exact = exactAudCents(t.amountCents, t.audCents);
  const rows: [string, string | null, string?][] = [
    ["KIND", t.kind ? (KIND_LABELS[t.kind] ?? t.kind) : null],
    [
      "CATEGORY",
      t.category ? (names.category.get(t.category) ?? t.category) : null,
    ],
    [
      "MERCHANT",
      t.merchantId ? (names.merchant.get(t.merchantId) ?? t.merchantId) : null,
    ],
    [
      "BENEFICIARY",
      t.beneficiaryPersonId
        ? `For ${names.person.get(t.beneficiaryPersonId) ?? t.beneficiaryPersonId}`
        : null,
    ],
    [
      "EVENT",
      t.eventId ? `Event: ${names.event.get(t.eventId) ?? t.eventId}` : null,
    ],
    [
      "SPREAD",
      t.spread ? spreadLabel(t.spread, t.postedDate) : null,
      t.spread
        ? `${spreadLabel(t.spread, t.postedDate)}: counted over ${t.spread.from} to ${t.spread.to}`
        : undefined,
    ],
    [
      "BUSINESS",
      t.business == null ? null : t.business ? "Business" : "Not business",
    ],
    [
      "ESSENTIAL",
      t.essential == null ? null : t.essential ? "Essential" : "Discretionary",
    ],
    [
      "TAGS",
      t.tags.length > 0 ? t.tags.map((tag) => `#${tag}`).join(" ") : null,
    ],
    ["TRANSFER", t.transferTxnId ? "Linked transfer" : null],
    ["REFUND", t.refundOfTxnId ? "Linked refund" : null],
    [
      "SPLITS",
      t.splits.length > 0 ? `Split into ${t.splits.length} parts` : null,
    ],
    [
      "FINANCE",
      t.financeLink
        ? t.financeLink.kind === "EXPENSE"
          ? "Business expense"
          : "Invoice payment"
        : null,
    ],
    [
      "AUD_AMOUNT",
      exact === null ? null : "Exact AUD amount",
      exact === null ? undefined : `${formatCents(exact)} AUD exactly`,
    ],
  ];
  return rows.flatMap(([field, text, full]) => {
    if (text === null) return [];
    const p = t.provenance.find((x) => x.field === field);
    return [
      {
        field,
        text,
        full: full ?? text,
        waiting: !!p && !p.confirmed,
        source: p ? (SOURCE_LABELS[p.source] ?? p.source) : null,
        confidence: p ? p.confidence : null,
      },
    ];
  });
}

/**
 * What a row needs to show the other side of a link: every transaction the
 * page already holds, by id, and the instance to fetch any other from.
 */
export const LinkedContext = createContext<{
  instanceId: string;
  known: ReadonlyMap<string, Txn>;
  account: ReadonlyMap<string, string>;
  /** AUD/USD rates, oldest first, for a rough AUD equivalent. */
  rates: readonly FxRate[];
  /** How many receipts each transaction that has any has, by id. */
  receipts: ReadonlyMap<string, number>;
}>({
  instanceId: "",
  known: new Map(),
  account: new Map(),
  rates: [],
  receipts: new Map(),
});

export const txnLink =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";
