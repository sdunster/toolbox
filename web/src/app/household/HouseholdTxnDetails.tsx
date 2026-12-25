import { Suspense, use, useState, type ReactNode } from "react";
import { graphql, useLazyLoadQuery, useRelayEnvironment } from "react-relay";
import { ErrorBoundary } from "react-error-boundary";
import { Link, useHref } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import type { HouseholdTxnDetailsByIdQuery } from "./__generated__/HouseholdTxnDetailsByIdQuery.graphql";
import type { HouseholdTxnDetailsInvoiceQuery } from "./__generated__/HouseholdTxnDetailsInvoiceQuery.graphql";
import type { HouseholdTxnDetailsReceiptsQuery } from "./__generated__/HouseholdTxnDetailsReceiptsQuery.graphql";
import { HouseholdReceiptList } from "./HouseholdReceiptList";
import { HouseholdTxnEditor } from "./HouseholdTxnEditor";
import { pinnedKindNote } from "../../lib/householdEdit";
import { openPendingTab, txnReceiptViewLink } from "./openReceipt";
import { formatCents } from "../../lib/money";
import {
  accountLabel,
  audEquivalentCents,
  exactAudCents,
  EXACT_AUD_HINT,
  FIELD_LABELS,
} from "../../lib/household";
import {
  fieldValues,
  LinkedContext,
  txnLink,
  type Names,
  type Txn,
} from "./txnDetails";

const detail = "text-xs text-ink-muted";

/**
 * A foreign amount in AUD: the exact amount when the transaction carries
 * one (`audCents`), else a rough equivalent at the rate on or before the
 * date — nothing for an AUD amount, or when there is neither.
 */
export function Aud({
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

const byIdQuery = graphql`
  query HouseholdTxnDetailsByIdQuery($instanceId: ID!, $ids: [ID!]!) {
    householdTransactionsById(instanceId: $instanceId, ids: $ids) {
      ...HouseholdReviewTxn_txn @relay(mask: false)
    }
  }
`;

function LinkedSummary({ label, t }: { label: string; t: Txn }) {
  const paths = useInstancePaths();
  const { account } = use(LinkedContext);
  return (
    <span className={detail}>
      {label}:{" "}
      <Link to={paths.householdTxn(t.id)} className={txnLink}>
        {accountLabel(account, t.accountId)} · {t.postedDate} ·{" "}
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
  const data = useLazyLoadQuery<HouseholdTxnDetailsByIdQuery>(byIdQuery, {
    instanceId,
    ids: [id],
  });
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
  const data = useLazyLoadQuery<HouseholdTxnDetailsInvoiceQuery>(
    graphql`
      query HouseholdTxnDetailsInvoiceQuery($id: ID!) {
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
  const data = useLazyLoadQuery<HouseholdTxnDetailsReceiptsQuery>(
    graphql`
      query HouseholdTxnDetailsReceiptsQuery($instanceId: ID!, $ids: [ID!]!) {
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

/**
 * A small button beside a description: the transaction has a receipt, and
 * clicking shows it in a new browser tab — its first PDF or image. A
 * receipt with neither (only its text, or an emailed one) opens the
 * transaction's page instead, which has what it says.
 */
export function ReceiptMark({
  instanceId,
  txnId,
  count,
}: {
  instanceId: string;
  txnId: string;
  count: number;
}) {
  const paths = useInstancePaths();
  const environment = useRelayEnvironment();
  const txnPage = useHref(paths.householdTxn(txnId));
  const label = count === 1 ? "Open receipt" : `Open receipt (1 of ${count})`;
  const open = () => {
    const tab = openPendingTab();
    txnReceiptViewLink(environment, instanceId, txnId)
      .then((url) => tab.go(url ?? txnPage))
      .catch(() => tab.go(txnPage));
  };
  return (
    <button
      type="button"
      onClick={open}
      aria-label={label}
      title={label}
      className="ml-1.5 inline-flex cursor-pointer items-center gap-0.5 rounded-sm align-middle text-ink-muted hover:text-accent focus-visible:text-accent"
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
    </button>
  );
}

function PanelSection({
  title,
  action,
  children,
}: {
  title: string;
  /** Beside the title: a button for the section. */
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center gap-3">
        <h4 className="text-xs font-medium text-ink-muted uppercase">
          {title}
        </h4>
        {action}
      </div>
      {children}
    </div>
  );
}

/**
 * Everything known about one transaction, shown when its row is opened:
 * each value with who set it and whether it is still waiting, what the
 * bank said, what it is linked to, and its receipts.
 */
export function TxnPanel({ t, names }: { t: Txn; names: Names }) {
  const paths = useInstancePaths();
  const { receipts, instanceId } = use(LinkedContext);
  const [editing, setEditing] = useState(false);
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
      <PanelSection
        title="What it is said to be"
        action={
          editing ? null : (
            <button
              type="button"
              onClick={() => setEditing(true)}
              className={`${txnLink} text-xs`}
              aria-label={`Edit ${t.description}`}
            >
              Edit
            </button>
          )
        }
      >
        {editing ? (
          <HouseholdTxnEditor
            instanceId={instanceId}
            t={t}
            names={names}
            pinnedKind={pinnedKindNote(t)}
            onDone={() => setEditing(false)}
          />
        ) : values.length === 0 ? (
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
      <Link to={paths.householdTxn(t.id)} className={`${txnLink} text-xs`}>
        Its own page, with its history
      </Link>
    </div>
  );
}

/** One transaction's panel, fetched by id when its row is opened. */
function FetchedTxnPanel({ id, names }: { id: string; names: Names }) {
  const { instanceId } = use(LinkedContext);
  const data = useLazyLoadQuery<HouseholdTxnDetailsByIdQuery>(byIdQuery, {
    instanceId,
    ids: [id],
  });
  const t = data.householdTransactionsById[0];
  return t ? (
    <TxnPanel t={t} names={names} />
  ) : (
    <span className={detail}>This transaction is no longer there</span>
  );
}

/**
 * A transaction's details for a page that holds only its id: the same
 * panel, loaded when it is first shown.
 */
export function LazyTxnPanel({ id, names }: { id: string; names: Names }) {
  return (
    <ErrorBoundary
      fallback={
        <span className={detail}>The details couldn&rsquo;t be loaded</span>
      }
    >
      <Suspense fallback={<span className={detail}>Loading the details…</span>}>
        <FetchedTxnPanel id={id} names={names} />
      </Suspense>
    </ErrorBoundary>
  );
}

/** The disclosure triangle that opens a row's details. */
export function DisclosureButton({
  open,
  label,
  onToggle,
}: {
  open: boolean;
  /** What the details are of, for a screen reader. */
  label: string;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      aria-expanded={open}
      aria-label={label}
      title={open ? "Hide the details" : "Show the details"}
      onClick={onToggle}
      className="flex size-6 items-center justify-center rounded-sm text-ink-muted hover:bg-surface-sunken hover:text-ink focus-visible:outline-2 focus-visible:outline-accent"
    >
      <svg
        viewBox="0 0 12 12"
        className={`size-3 transition-transform ${open ? "rotate-90" : ""}`}
        fill="currentColor"
        aria-hidden="true"
      >
        <path d="M4 2l5 4-5 4z" />
      </svg>
    </button>
  );
}
