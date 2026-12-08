import {
  createContext,
  Fragment,
  Suspense,
  use,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { graphql, useLazyLoadQuery, useMutation } from "react-relay";
import { ErrorBoundary } from "react-error-boundary";
import { Link } from "react-router";
import type { HouseholdReviewPageQuery } from "./__generated__/HouseholdReviewPageQuery.graphql";
import type { HouseholdReviewPageConfirmMutation } from "./__generated__/HouseholdReviewPageConfirmMutation.graphql";
import type { HouseholdReviewPageFlagMutation } from "./__generated__/HouseholdReviewPageFlagMutation.graphql";
import type { HouseholdReviewPageClearMutation } from "./__generated__/HouseholdReviewPageClearMutation.graphql";
import type { HouseholdReviewPageLinkedQuery } from "./__generated__/HouseholdReviewPageLinkedQuery.graphql";
import type { HouseholdReviewPageInvoiceQuery } from "./__generated__/HouseholdReviewPageInvoiceQuery.graphql";
import type { HouseholdReviewPageReceiptsQuery } from "./__generated__/HouseholdReviewPageReceiptsQuery.graphql";
import { HouseholdReceiptList } from "./HouseholdReceiptList";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { Button } from "../../components/ui/Button";
import TextInput from "../../components/ui/TextInput";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { formatCents } from "../../lib/money";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import {
  audEquivalentCents,
  exactAudCents,
  EXACT_AUD_HINT,
  FIELD_LABELS,
  isoDaysAgo,
  KIND_LABELS,
  spreadLabel,
  txnPath,
  type FxRate,
} from "../../lib/household";
import {
  chunks,
  groupForReview,
  isUnconfirmed,
  lowestConfidence,
  type ReviewGroup,
} from "../../lib/householdReview";

const householdReviewPageQuery = graphql`
  query HouseholdReviewPageQuery(
    $instanceId: ID!
    $fxFrom: String!
    $fxTo: String!
  ) @throwOnFieldError {
    householdFxRates(instanceId: $instanceId, from: $fxFrom, to: $fxTo) {
      date
      rate
    }
    householdUnconfirmedTransactions(instanceId: $instanceId) {
      ...HouseholdReviewTxn_txn @relay(mask: false)
    }
    householdFollowUps(instanceId: $instanceId) {
      ...HouseholdReviewTxn_txn @relay(mask: false)
    }
    householdReceiptCounts(instanceId: $instanceId) {
      txnId
      count
    }
    householdAccounts(instanceId: $instanceId, includeClosed: true) {
      id
      name
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
    }
    householdMerchants(instanceId: $instanceId) {
      id
      name
    }
    householdEvents(instanceId: $instanceId, includeArchived: true) {
      id
      name
    }
    householdCategories {
      id
      label
    }
  }
`;

type Txn =
  HouseholdReviewPageQuery["response"]["householdUnconfirmedTransactions"][number];

/** The API takes at most this many transactions in one call. */
const BATCH = 50;
/** Below this a proposal is a guess (the API's own review threshold). */
const UNSURE_BELOW = 80;

type Filter = "all" | "unsure" | "sure";

interface Names {
  account: ReadonlyMap<string, string>;
  person: ReadonlyMap<string, string>;
  merchant: ReadonlyMap<string, string>;
  event: ReadonlyMap<string, string>;
  category: ReadonlyMap<string, string>;
}

const chip =
  "inline-flex items-center rounded-full border border-line px-2 py-0.5 text-xs text-ink-muted whitespace-nowrap";
const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";
const smallButton = "px-2.5 py-1 text-xs";

const chipBase =
  "inline-flex items-center rounded-full border px-2 py-0.5 text-xs whitespace-nowrap";
/** A value still waiting for a yes: what confirming would accept. */
const chipWaiting = `${chipBase} border-accent text-ink-strong`;
/** A value a person has already confirmed: shown, but not what's asked. */
const chipSettled = `${chipBase} border-line-faint text-ink-muted`;

const SOURCE_LABELS: Record<string, string> = {
  LLM: "an AI client",
  RULE: "a rule",
  HUMAN: "you",
};

/** One enrichment field of a transaction that has a value. */
interface FieldValue {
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
function fieldValues(t: Txn, names: Names): FieldValue[] {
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

const HEADING_FIELDS = ["KIND", "CATEGORY", "MERCHANT"];

/**
 * What a transaction is proposed to be: a heading, a row of chips, and in
 * words which of those values a yes would accept. A value still waiting is
 * drawn strong; one already confirmed is drawn faint, with a tick.
 */
function Meaning({ t, names }: { t: Txn; names: Names }) {
  const values = fieldValues(t, names);
  const heading = values.filter((v) => HEADING_FIELDS.includes(v.field));
  const chips = values.filter((v) => !HEADING_FIELDS.includes(v.field));
  const waiting = values.filter((v) => v.waiting);
  const settled = values.filter((v) => !v.waiting);
  const label = (v: FieldValue) => FIELD_LABELS[v.field] ?? v.field;
  return (
    <div className="flex flex-col gap-1">
      <h3 className="font-medium">
        {!t.kind && <span className="text-ink-strong">No kind</span>}
        {heading.map((v, i) => (
          <Fragment key={v.field}>
            {i > 0 || !t.kind ? " · " : ""}
            <span
              className={v.waiting ? "text-ink-strong" : "text-ink-muted"}
              title={v.waiting ? undefined : "Already confirmed"}
            >
              {v.text}
            </span>
          </Fragment>
        ))}
      </h3>
      {chips.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {chips.map((v) => (
            <span
              key={v.field}
              className={v.waiting ? chipWaiting : chipSettled}
              title={v.waiting ? undefined : "Already confirmed"}
            >
              {v.waiting ? "" : "✓ "}
              {v.text}
            </span>
          ))}
        </div>
      )}
      <span className="text-xs text-ink-muted">
        {waiting.length > 0 ? (
          <>
            Confirming accepts:{" "}
            <strong className="font-medium text-ink">
              {waiting.map(label).join(", ")}
            </strong>
          </>
        ) : (
          "Nothing here is waiting to be confirmed"
        )}
        {settled.length > 0 && waiting.length > 0 && (
          <> · Already confirmed: {settled.map(label).join(", ")}</>
        )}
      </span>
      {t.splits.length > 0 && (
        <ul className="text-xs text-ink-muted">
          {t.splits.map((s, i) => (
            <li key={i}>
              Part: {formatCents(s.amountCents)}
              {s.note ? ` — ${s.note}` : ""}
              {s.category
                ? ` (${names.category.get(s.category) ?? s.category})`
                : ""}
              {s.business ? " (business)" : ""}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Confidence({ min, max }: { min: number; max: number }) {
  const unsure = min < UNSURE_BELOW;
  return (
    <span
      className={`${chip} ${unsure ? "border-amber-500 text-amber-700 dark:text-amber-400" : ""}`}
      title="How sure the proposal was, out of 100"
    >
      {unsure ? "Unsure " : "Confidence "}
      {min === max ? min : `${min}–${max}`}
    </span>
  );
}

/**
 * What a row needs to show the other side of a link: every transaction the
 * page already holds, by id, and the instance to fetch any other from.
 */
const LinkedContext = createContext<{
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

const detail = "text-xs text-ink-muted";

/**
 * A foreign amount in AUD: the exact amount when the transaction carries
 * one (`audCents`), else a rough equivalent at the rate on or before the
 * date — nothing for an AUD amount, or when there is neither.
 */
function Aud({
  cents,
  currency,
  date,
  exact,
  block,
}: {
  cents: number;
  currency: string;
  date: string;
  exact: number | null | undefined;
  block?: boolean;
}) {
  const { rates } = use(LinkedContext);
  if (currency === "AUD") return null;
  const known = exactAudCents(cents, exact);
  const aud = known ?? audEquivalentCents(cents, currency, date, rates);
  if (aud === null) return null;
  return (
    <span
      className={`text-xs font-normal text-ink-muted ${block ? "block" : ""}`}
      title={known === null ? undefined : EXACT_AUD_HINT}
    >
      {block ? "" : " "}
      {known === null ? "≈" : "="} {formatCents(aud)} AUD
    </span>
  );
}

const txnLink =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";

function LinkedSummary({ label, t }: { label: string; t: Txn }) {
  const { account } = use(LinkedContext);
  return (
    <span className={detail}>
      {label}:{" "}
      <Link to={txnPath(t.id)} className={txnLink}>
        {account.get(t.accountId) ?? t.accountId} · {t.postedDate} ·{" "}
        <span className="font-mono">
          {formatCents(t.amountCents)}
          {t.currency !== "AUD" ? ` ${t.currency}` : ""}
        </span>{" "}
        · {t.description}
      </Link>
      <Aud
        cents={t.amountCents}
        currency={t.currency}
        date={t.postedDate}
        exact={t.audCents}
      />
    </span>
  );
}

/** A linked transaction the page doesn't hold (it was confirmed earlier). */
function FetchedLinked({ label, id }: { label: string; id: string }) {
  const { instanceId } = use(LinkedContext);
  const data = useLazyLoadQuery<HouseholdReviewPageLinkedQuery>(
    graphql`
      query HouseholdReviewPageLinkedQuery($instanceId: ID!, $ids: [ID!]!) {
        householdTransactionsById(instanceId: $instanceId, ids: $ids) {
          ...HouseholdReviewTxn_txn @relay(mask: false)
        }
      }
    `,
    { instanceId, ids: [id] },
  );
  const t = data.householdTransactionsById[0];
  return t ? (
    <LinkedSummary label={label} t={t} />
  ) : (
    <span className={detail}>
      {label}: a transaction that is no longer there
    </span>
  );
}

/** The other side of a transfer or refund link, by id. */
function Linked({ label, id }: { label: string; id: string }) {
  const { known } = use(LinkedContext);
  const t = known.get(id);
  if (t) return <LinkedSummary label={label} t={t} />;
  const unavailable = (
    <span className={detail}>{label}: couldn&rsquo;t be loaded</span>
  );
  return (
    <ErrorBoundary fallback={unavailable}>
      <Suspense fallback={<span className={detail}>{label}: loading…</span>}>
        <FetchedLinked label={label} id={id} />
      </Suspense>
    </ErrorBoundary>
  );
}

/**
 * The invoice a payment is linked to, read through the finance API: it
 * shows only for someone who is also a member of that finance instance.
 */
function LinkedInvoice({ id }: { id: string }) {
  const data = useLazyLoadQuery<HouseholdReviewPageInvoiceQuery>(
    graphql`
      query HouseholdReviewPageInvoiceQuery($id: ID!) {
        invoice(id: $id) {
          id
          displayNumber
          issueDate
          totalCents
          currency
          billTo {
            name
          }
        }
      }
    `,
    { id },
  );
  const inv = data.invoice;
  if (!inv) {
    return (
      <span className={detail}>
        Paid an invoice you can&rsquo;t see from this account
      </span>
    );
  }
  return (
    <span className={detail}>
      Paid invoice {inv.displayNumber ?? "(draft)"} · {inv.billTo.name}
      {inv.issueDate ? ` · issued ${inv.issueDate}` : ""} ·{" "}
      <span className="font-mono">
        {formatCents(inv.totalCents)}
        {inv.currency !== "AUD" ? ` ${inv.currency}` : ""}
      </span>
    </span>
  );
}

/** A transaction's receipts, fetched when its details are opened. */
function TxnReceipts({ t }: { t: Txn }) {
  const { instanceId } = use(LinkedContext);
  const data = useLazyLoadQuery<HouseholdReviewPageReceiptsQuery>(
    graphql`
      query HouseholdReviewPageReceiptsQuery($instanceId: ID!, $ids: [ID!]!) {
        householdReceipts(instanceId: $instanceId, txnIds: $ids) {
          ...HouseholdReceiptList_receipts
        }
      }
    `,
    { instanceId, ids: [t.id] },
  );
  return (
    <HouseholdReceiptList
      instanceId={instanceId}
      receipts={data.householdReceipts}
      fallbackCurrency={t.currency}
    />
  );
}

/** A small mark beside a description: the transaction has a receipt. */
function ReceiptMark({ count }: { count: number }) {
  const label = count === 1 ? "Has a receipt" : `Has ${count} receipts`;
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className="ml-1.5 inline-flex items-center gap-0.5 align-middle text-ink-muted"
    >
      <svg
        viewBox="0 0 16 16"
        className="size-3.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinejoin="round"
        strokeLinecap="round"
        aria-hidden="true"
      >
        <path d="M4 2h8v12l-2-1.3-2 1.3-2-1.3L4 14z" />
        <path d="M6.2 5.5h3.6M6.2 8h3.6" />
      </svg>
      {count > 1 && <span className="text-xs">{count}</span>}
    </span>
  );
}

function PanelSection({
  title,
  children,
}: {
  title: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <h4 className="text-xs font-medium text-ink-muted uppercase">{title}</h4>
      {children}
    </div>
  );
}

/**
 * Everything known about one transaction, shown when its row is opened:
 * each value with who set it and whether it is still waiting, what the
 * bank said, what it is linked to, and its receipts.
 */
function TxnPanel({ t, names }: { t: Txn; names: Names }) {
  const { receipts } = use(LinkedContext);
  const values = fieldValues(t, names);
  const bank: [string, string | null | undefined][] = [
    ["Type", t.bankTxnType],
    ["Bank’s merchant", t.bankMerchant],
    ["Bank’s category", t.bankCategory],
    [
      "Balance after",
      t.balanceAfterCents != null ? formatCents(t.balanceAfterCents) : null,
    ],
  ];
  const shownBank = bank.filter(([, v]) => !!v);
  const hasLinks =
    !!t.transferTxnId ||
    !!t.refundOfTxnId ||
    t.refundedByTxnIds.length > 0 ||
    !!t.financeLink;
  const invoiceFallback = (
    <span className={detail}>Linked invoice: couldn&rsquo;t be loaded</span>
  );
  const cell = "px-2 py-1 align-top text-xs";
  return (
    <div className="flex flex-col gap-4 rounded-md bg-surface-raised p-3">
      <PanelSection title="What it is said to be">
        {values.length === 0 ? (
          <span className={detail}>Nothing has been proposed yet.</span>
        ) : (
          <table className="w-full max-w-3xl">
            <thead>
              <tr className="text-left text-ink-muted">
                <th className={`${cell} font-medium`}>Field</th>
                <th className={`${cell} font-medium`}>Value</th>
                <th className={`${cell} font-medium`}>Set by</th>
                <th className={`${cell} font-medium`}>Confidence</th>
                <th className={`${cell} font-medium`}>Status</th>
              </tr>
            </thead>
            <tbody>
              {values.map((v) => (
                <tr
                  key={v.field}
                  className={v.waiting ? "text-ink-strong" : "text-ink-muted"}
                >
                  <td className={cell}>{FIELD_LABELS[v.field] ?? v.field}</td>
                  <td className={`${cell} ${v.waiting ? "font-medium" : ""}`}>
                    {v.full}
                  </td>
                  <td className={cell}>{v.source ?? ""}</td>
                  <td className={cell}>{v.confidence ?? ""}</td>
                  <td className={cell}>
                    {v.waiting ? "Waiting for your yes" : "Already confirmed"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </PanelSection>
      {t.splits.length > 0 && (
        <PanelSection title="Split">
          <ul className={detail}>
            {t.splits.map((s, i) => (
              <li key={i}>
                <span className="font-mono">{formatCents(s.amountCents)}</span>
                {s.note ? ` — ${s.note}` : ""}
                {s.category
                  ? ` (${names.category.get(s.category) ?? s.category})`
                  : ""}
                {s.business ? " (business)" : ""}
              </li>
            ))}
          </ul>
        </PanelSection>
      )}
      {shownBank.length > 0 && (
        <PanelSection title="What the bank said">
          <span className={detail}>
            {shownBank.map(([k, v]) => `${k}: ${v}`).join(" · ")}
          </span>
        </PanelSection>
      )}
      {hasLinks && (
        <PanelSection title="Linked to">
          <div className="flex flex-col gap-0.5">
            {t.transferTxnId && (
              <Linked
                label={t.amountCents < 0 ? "Transfer to" : "Transfer from"}
                id={t.transferTxnId}
              />
            )}
            {t.refundOfTxnId && (
              <Linked label="Refund of" id={t.refundOfTxnId} />
            )}
            {t.refundedByTxnIds.map((id) => (
              <Linked key={id} label="Refunded by" id={id} />
            ))}
            {t.financeLink?.kind === "INVOICE_PAYMENT" && (
              <ErrorBoundary fallback={invoiceFallback}>
                <Suspense
                  fallback={
                    <span className={detail}>Linked invoice: loading…</span>
                  }
                >
                  <LinkedInvoice id={t.financeLink.recordId} />
                </Suspense>
              </ErrorBoundary>
            )}
            {t.financeLink?.kind === "EXPENSE" && (
              <span className={detail}>Linked to a business expense</span>
            )}
          </div>
        </PanelSection>
      )}
      {(receipts.get(t.id) ?? 0) > 0 && (
        <PanelSection title="Receipts">
          <ErrorBoundary
            fallback={
              <span className={detail}>
                The receipts couldn&rsquo;t be loaded
              </span>
            }
          >
            <Suspense
              fallback={<span className={detail}>Loading the receipts…</span>}
            >
              <TxnReceipts t={t} />
            </Suspense>
          </ErrorBoundary>
        </PanelSection>
      )}
      <Link to={txnPath(t.id)} className={`${txnLink} text-xs`}>
        Its own page, with its history
      </Link>
    </div>
  );
}

/** A "flag for follow-up" button that opens a one-line note before sending. */
function FlagControl({
  label,
  disabled,
  onFlag,
}: {
  label: string;
  disabled: boolean;
  onFlag: (note: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [note, setNote] = useState("");
  if (!open) {
    return (
      <Button
        variant="secondary"
        className={smallButton}
        disabled={disabled}
        onClick={() => setOpen(true)}
      >
        {label}
      </Button>
    );
  }
  return (
    <form
      className="flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        onFlag(note);
        setOpen(false);
        setNote("");
      }}
    >
      <TextInput
        autoFocus
        aria-label="What should you be asked? (optional)"
        placeholder="What should you be asked? (optional)"
        maxLength={500}
        value={note}
        onChange={(e) => setNote(e.target.value)}
        className="w-64"
      />
      <Button type="submit" className={smallButton} disabled={disabled}>
        Flag
      </Button>
      <Button
        variant="ghost"
        className={smallButton}
        onClick={() => setOpen(false)}
      >
        Cancel
      </Button>
    </form>
  );
}

function TxnTable({
  txns,
  names,
  actions,
  extra,
}: {
  txns: readonly Txn[];
  names: Names;
  actions: (t: Txn) => ReactNode;
  extra?: { heading: string; cell: (t: Txn) => ReactNode };
}) {
  const { receipts } = use(LinkedContext);
  // The rows whose details are showing.
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  return (
    <div className="overflow-x-auto rounded-lg border border-line">
      <table className="w-full divide-y divide-line-faint">
        <thead className="bg-surface-sunken">
          <tr>
            <th className={`${th} w-8`} />
            <th className={th}>Date</th>
            <th className={th}>Account</th>
            <th className={th}>Bank description</th>
            <th className={`${th} text-right`}>Amount</th>
            {extra && <th className={th}>{extra.heading}</th>}
            <th className={th} />
          </tr>
        </thead>
        <tbody className="divide-y divide-line-faint">
          {txns.map((t) => {
            const isOpen = open.has(t.id);
            const count = receipts.get(t.id) ?? 0;
            return (
              <Fragment key={t.id}>
                <tr>
                  <td className={`${td} pr-0`}>
                    <button
                      type="button"
                      aria-expanded={isOpen}
                      aria-label={`Details of ${t.description}`}
                      title={isOpen ? "Hide the details" : "Show the details"}
                      onClick={() => toggle(t.id)}
                      className="flex size-6 items-center justify-center rounded-sm text-ink-muted hover:bg-surface-sunken hover:text-ink focus-visible:outline-2 focus-visible:outline-accent"
                    >
                      <svg
                        viewBox="0 0 12 12"
                        className={`size-3 transition-transform ${isOpen ? "rotate-90" : ""}`}
                        fill="currentColor"
                        aria-hidden="true"
                      >
                        <path d="M4 2l5 4-5 4z" />
                      </svg>
                    </button>
                  </td>
                  <td className={`${td} whitespace-nowrap`}>{t.postedDate}</td>
                  <td className={`${td} whitespace-nowrap`}>
                    {names.account.get(t.accountId) ?? t.accountId}
                  </td>
                  <td className={td}>
                    <Link to={txnPath(t.id)} className={txnLink}>
                      {t.description}
                    </Link>
                    {count > 0 && <ReceiptMark count={count} />}
                  </td>
                  <td
                    className={`${td} text-right font-mono whitespace-nowrap`}
                  >
                    {formatCents(t.amountCents)}
                    {t.currency !== "AUD" ? ` ${t.currency}` : ""}
                    <Aud
                      block
                      cents={t.amountCents}
                      currency={t.currency}
                      date={t.postedDate}
                      exact={t.audCents}
                    />
                  </td>
                  {extra && <td className={td}>{extra.cell(t)}</td>}
                  <td className={td}>
                    <div className="flex flex-wrap justify-end gap-2">
                      {actions(t)}
                    </div>
                  </td>
                </tr>
                {isOpen && (
                  <tr>
                    <td className={`${td} pt-0`} colSpan={extra ? 7 : 6}>
                      <TxnPanel t={t} names={names} />
                    </td>
                  </tr>
                )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

function Content({ instanceId }: { instanceId: string }) {
  // Fixed for the life of the page so the query's variables stay stable:
  // two years of rates, the most the API reads at once.
  const [fxRange] = useState(() => ({
    fxFrom: isoDaysAgo(730),
    fxTo: isoDaysAgo(0),
  }));
  const data = useRetryableLazyLoadQuery<HouseholdReviewPageQuery>(
    householdReviewPageQuery,
    { instanceId, ...fxRange },
    { fetchPolicy: "store-and-network" },
  );
  const [filter, setFilter] = useState<Filter>("all");
  const [search, setSearch] = useState("");
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const [commitConfirm] = useMutation<HouseholdReviewPageConfirmMutation>(
    graphql`
      mutation HouseholdReviewPageConfirmMutation(
        $instanceId: ID!
        $confirmations: [HouseholdEnrichmentConfirmation!]!
      ) {
        confirmHouseholdEnrichment(
          instanceId: $instanceId
          confirmations: $confirmations
        ) {
          transaction {
            ...HouseholdReviewTxn_txn @relay(mask: false)
          }
        }
      }
    `,
  );
  const [commitFlag] = useMutation<HouseholdReviewPageFlagMutation>(graphql`
    mutation HouseholdReviewPageFlagMutation(
      $instanceId: ID!
      $txnIds: [ID!]!
      $note: String
    ) {
      flagHouseholdFollowUp(
        instanceId: $instanceId
        txnIds: $txnIds
        note: $note
      ) {
        ...HouseholdReviewTxn_txn @relay(mask: false)
      }
    }
  `);
  const [commitClear] = useMutation<HouseholdReviewPageClearMutation>(graphql`
    mutation HouseholdReviewPageClearMutation(
      $instanceId: ID!
      $txnIds: [ID!]!
    ) {
      clearHouseholdFollowUp(instanceId: $instanceId, txnIds: $txnIds) {
        ...HouseholdReviewTxn_txn @relay(mask: false)
      }
    }
  `);

  const names: Names = useMemo(
    () => ({
      account: new Map(data.householdAccounts.map((a) => [a.id, a.name])),
      person: new Map(data.householdPeople.map((p) => [p.id, p.name])),
      merchant: new Map(data.householdMerchants.map((m) => [m.id, m.name])),
      event: new Map(data.householdEvents.map((e) => [e.id, e.name])),
      category: new Map(data.householdCategories.map((c) => [c.id, c.label])),
    }),
    [data],
  );

  // One list of everything either query returned. A mutation's result
  // updates these records in place, so a confirmed row stops being
  // "unconfirmed" and a flagged one gains its flag without a refetch.
  const { waiting, flagged, known } = useMemo(() => {
    const byId = new Map<string, Txn>();
    for (const t of data.householdUnconfirmedTransactions) byId.set(t.id, t);
    for (const t of data.householdFollowUps) byId.set(t.id, t);
    const all = [...byId.values()];
    return {
      known: byId as ReadonlyMap<string, Txn>,
      waiting: all.filter((t) => !t.followUp && isUnconfirmed(t)),
      flagged: all
        .filter((t) => t.followUp)
        .sort((a, b) => a.postedDate.localeCompare(b.postedDate)),
    };
  }, [data]);

  const linked = useMemo(
    () => ({
      instanceId,
      known,
      account: names.account,
      rates: data.householdFxRates.map((r) => ({
        date: r.date,
        rate: r.rate,
      })),
      receipts: new Map(
        data.householdReceiptCounts.map((r) => [r.txnId, r.count]),
      ),
    }),
    [
      instanceId,
      known,
      names,
      data.householdFxRates,
      data.householdReceiptCounts,
    ],
  );

  const groups = useMemo(() => {
    const needle = search.trim().toLowerCase();
    const shown = waiting.filter((t) => {
      const confidence = lowestConfidence(t);
      if (filter === "unsure" && confidence >= UNSURE_BELOW) return false;
      if (filter === "sure" && confidence < UNSURE_BELOW) return false;
      return !needle || t.description.toLowerCase().includes(needle);
    });
    return groupForReview(shown);
  }, [waiting, filter, search]);
  const shownCount = groups.reduce((n, g) => n + g.txns.length, 0);

  /** Run `send` over `ids` 50 at a time, stopping at the first failure. */
  async function inBatches(
    label: string,
    ids: readonly string[],
    send: (batch: string[]) => Promise<void>,
    failure: string,
  ) {
    setError(null);
    const batches = chunks(ids, BATCH);
    try {
      for (const [i, batch] of batches.entries()) {
        setBusy(
          batches.length > 1 ? `${label} ${i + 1}/${batches.length}…` : label,
        );
        await send(batch);
      }
    } catch (err) {
      setError(relayMutationErrorMessage(err, failure));
    } finally {
      setBusy(null);
    }
  }

  const confirm = (ids: readonly string[]) =>
    inBatches(
      "Confirming…",
      ids,
      (batch) =>
        new Promise((resolve, reject) =>
          commitConfirm({
            variables: {
              instanceId,
              confirmations: batch.map((txnId) => ({ txnId })),
            },
            onCompleted: () => resolve(),
            onError: reject,
          }),
        ),
      "Failed to confirm.",
    );
  const flag = (ids: readonly string[], note: string) =>
    inBatches(
      "Flagging…",
      ids,
      (batch) =>
        new Promise((resolve, reject) =>
          commitFlag({
            variables: {
              instanceId,
              txnIds: batch,
              note: note.trim() || null,
            },
            onCompleted: () => resolve(),
            onError: reject,
          }),
        ),
      "Failed to flag.",
    );
  const unflag = (ids: readonly string[]) =>
    inBatches(
      "Removing the flag…",
      ids,
      (batch) =>
        new Promise((resolve, reject) =>
          commitClear({
            variables: { instanceId, txnIds: batch },
            onCompleted: () => resolve(),
            onError: reject,
          }),
        ),
      "Failed to remove the flag.",
    );

  const working = busy !== null;
  const toggle = (key: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (!next.delete(key)) next.add(key);
      return next;
    });

  function renderGroup(g: ReviewGroup<Txn>) {
    const ids = g.txns.map((t) => t.id);
    const isOpen = open.has(g.key) || g.txns.length === 1;
    const first = g.txns[0];
    const last = g.txns[g.txns.length - 1];
    return (
      <li
        key={g.key}
        className="flex flex-col gap-3 rounded-lg border border-line bg-surface p-4"
      >
        <div className="flex flex-wrap items-start justify-between gap-3">
          <Meaning t={first} names={names} />
          <div className="flex flex-wrap items-center gap-2">
            <Confidence min={g.minConfidence} max={g.maxConfidence} />
            <span className={chip}>
              {g.txns.length === 1
                ? first.postedDate
                : `${g.txns.length} transactions, ${first.postedDate} to ${last.postedDate}`}
            </span>
            <span className={`${chip} font-mono`}>
              {formatCents(g.totalCents)}
              {first.currency !== "AUD" ? ` ${first.currency}` : ""}
              {g.txns.length === 1 && (
                <Aud
                  cents={first.amountCents}
                  currency={first.currency}
                  date={first.postedDate}
                  exact={first.audCents}
                />
              )}
            </span>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            className={smallButton}
            disabled={working}
            onClick={() => confirm(ids)}
          >
            {g.txns.length === 1 ? "Confirm" : `Confirm all ${g.txns.length}`}
          </Button>
          <FlagControl
            label={
              g.txns.length === 1
                ? "Flag for follow-up"
                : `Flag all ${g.txns.length} for follow-up`
            }
            disabled={working}
            onFlag={(note) => flag(ids, note)}
          />
          {g.txns.length > 1 && (
            <Button
              variant="ghost"
              className={smallButton}
              aria-expanded={isOpen}
              onClick={() => toggle(g.key)}
            >
              {isOpen ? "Hide transactions" : "Show transactions"}
            </Button>
          )}
        </div>
        {isOpen && (
          <TxnTable
            txns={g.txns}
            names={names}
            actions={(t) =>
              g.txns.length === 1 ? null : (
                <>
                  <Button
                    variant="secondary"
                    className={smallButton}
                    disabled={working}
                    onClick={() => confirm([t.id])}
                  >
                    Confirm
                  </Button>
                  <FlagControl
                    label="Flag"
                    disabled={working}
                    onFlag={(note) => flag([t.id], note)}
                  />
                </>
              )
            }
          />
        )}
      </li>
    );
  }

  return (
    <LinkedContext value={linked}>
      <div className="flex flex-col gap-8">
        <section className="flex flex-col gap-3">
          <h1 className="text-xl font-semibold text-ink-strong">Review</h1>
          <p className="text-sm text-ink-muted">
            What an AI client or a rule has proposed for your transactions,
            grouped where the proposal is the same. Confirming makes the values
            yours: no later proposal will change them. If a proposal is wrong or
            you&rsquo;d rather talk it through, flag it for follow-up and the AI
            client will ask you about it.
          </p>
          <p className="text-sm text-ink">
            <strong>{waiting.length}</strong> waiting to be confirmed
            {flagged.length > 0 && (
              <>
                {" · "}
                <strong>{flagged.length}</strong> flagged for follow-up
              </>
            )}
            {busy && <span className="text-ink-muted"> · {busy}</span>}
          </p>
          {error && (
            <p role="alert" className="text-sm text-red-700 dark:text-red-400">
              {error}
            </p>
          )}
        </section>

        {flagged.length > 0 && (
          <section className="flex flex-col gap-3">
            <h2 className="text-lg font-semibold text-ink-strong">
              Flagged for follow-up
            </h2>
            <TxnTable
              txns={flagged}
              names={names}
              extra={{
                heading: "Proposed, and your note",
                cell: (t) => (
                  <div className="flex flex-col gap-1">
                    <Meaning t={t} names={names} />
                    {t.followUp && (
                      <span className="text-xs text-ink-muted">
                        Flagged{" "}
                        {new Date(
                          t.followUp.flaggedAt * 1000,
                        ).toLocaleDateString()}
                        {t.followUp.note ? ` — ${t.followUp.note}` : ""}
                      </span>
                    )}
                  </div>
                ),
              }}
              actions={(t) => (
                <Button
                  variant="secondary"
                  className={smallButton}
                  disabled={working}
                  onClick={() => unflag([t.id])}
                >
                  Remove flag
                </Button>
              )}
            />
          </section>
        )}

        <section className="flex flex-col gap-3">
          <h2 className="text-lg font-semibold text-ink-strong">
            Waiting to be confirmed
          </h2>
          <div className="flex flex-wrap items-center gap-3">
            <div role="group" aria-label="Show" className="flex gap-1">
              {(
                [
                  ["all", "All"],
                  ["unsure", `Unsure (below ${UNSURE_BELOW})`],
                  ["sure", `Confident (${UNSURE_BELOW}+)`],
                ] as const
              ).map(([value, label]) => (
                <Button
                  key={value}
                  variant={filter === value ? "primary" : "secondary"}
                  className={smallButton}
                  aria-pressed={filter === value}
                  onClick={() => setFilter(value)}
                >
                  {label}
                </Button>
              ))}
            </div>
            <TextInput
              type="search"
              aria-label="Search bank descriptions"
              placeholder="Search bank descriptions"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              className="w-64"
            />
            <span className="text-sm text-ink-muted">
              {shownCount} transactions in {groups.length}{" "}
              {groups.length === 1 ? "group" : "groups"}, least certain first
            </span>
          </div>
          {groups.length === 0 ? (
            <p className="text-sm text-ink-muted">
              {waiting.length === 0
                ? "Nothing is waiting to be confirmed."
                : "Nothing matches."}
            </p>
          ) : (
            <ul className="flex flex-col gap-3">{groups.map(renderGroup)}</ul>
          )}
        </section>
      </div>
    </LinkedContext>
  );
}

/**
 * `/app/household/review` — the one place the web app writes household
 * data: a person confirms what was proposed for their transactions
 * (`confirmHouseholdEnrichment`, with no values — "what's there is right"),
 * or flags them for follow-up so an AI client asks about them
 * (`flagHouseholdFollowUp`). Changing a value still goes through an AI
 * client; there are deliberately no edit forms here.
 */
export function HouseholdReviewPage() {
  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="review its transactions">
      {(instance) => (
        <RelayErrorBoundary canRetry>
          <Suspense fallback={<LoadingIndicator />}>
            <Content key={instance.id} instanceId={instance.id} />
          </Suspense>
        </RelayErrorBoundary>
      )}
    </RequireInstanceKind>
  );
}
