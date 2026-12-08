import { Suspense, useState, type ReactNode } from "react";
import {
  fetchQuery,
  graphql,
  useLazyLoadQuery,
  useRelayEnvironment,
} from "react-relay";
import { ErrorBoundary } from "react-error-boundary";
import { Link, useParams } from "react-router";
import type { HouseholdTransactionPageQuery } from "./__generated__/HouseholdTransactionPageQuery.graphql";
import type { HouseholdTransactionPageLinkedQuery } from "./__generated__/HouseholdTransactionPageLinkedQuery.graphql";
import type { HouseholdTransactionPageRateQuery } from "./__generated__/HouseholdTransactionPageRateQuery.graphql";
import type { HouseholdTransactionPageHistoryQuery } from "./__generated__/HouseholdTransactionPageHistoryQuery.graphql";
import type { HouseholdTransactionPageInvoiceQuery } from "./__generated__/HouseholdTransactionPageInvoiceQuery.graphql";
import type { HouseholdTransactionPageReceiptFileQuery } from "./__generated__/HouseholdTransactionPageReceiptFileQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { formatCents } from "../../lib/money";
import {
  audEquivalentCents,
  exactAudCents,
  daysInclusive,
  KIND_LABELS,
  sourceLabel,
  spreadLabel,
  txnPath,
} from "../../lib/household";

const householdTransactionPageQuery = graphql`
  query HouseholdTransactionPageQuery($instanceId: ID!, $ids: [ID!]!)
  @throwOnFieldError {
    householdTransactionsById(instanceId: $instanceId, ids: $ids) {
      id
      accountId
      postedDate
      amountCents
      currency
      description
      balanceAfterCents
      bankTxnType
      bankCategory
      bankMerchant
      batchId
      lineNo
      provisional
      manual
      sourceRef
      matchedTxnId
      voidedAt
      voidReason
      provisionalMatch {
        provisionalTxnId
      }
      kind
      category
      merchantId
      tags
      beneficiaryPersonId
      essential
      business
      eventId
      spread {
        from
        to
      }
      audCents
      transferTxnId
      refundOfTxnId
      refundedByTxnIds
      splits {
        amountCents
        note
        kind
        category
        merchantId
        beneficiaryPersonId
        business
        eventId
        spread {
          from
          to
        }
      }
      financeLink {
        kind
        recordId
      }
      provenance {
        field
        source
        confidence
        confirmed
        ruleId
      }
      followUp {
        note
        flaggedAt
      }
    }
    householdReceipts(instanceId: $instanceId, txnIds: $ids) {
      id
      hasFile
      filename
      text
      merchantName
      purchasedOn
      totalCents
      currency
      items {
        line
        kind
        name
        quantity
        unit
        amountCents
      }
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
      description
    }
    householdCategories {
      id
      label
    }
    householdRules(instanceId: $instanceId) {
      id
      name
    }
  }
`;

const FIELD_LABELS: Record<string, string> = {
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

const ACTION_LABELS: Record<string, string> = {
  PROPOSE: "Proposed",
  CONFIRM: "Confirmed",
  FOLLOW_UP: "Follow-up flag changed",
  MATCH: "Matched to a provisional transaction",
  UNMATCH: "Match undone",
};

const linkClass =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";
const muted = "text-sm text-ink-muted";
const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";

/**
 * A receipt's file: asks for a short-lived link when clicked and opens it.
 * The file is only ever downloaded, never rendered in the app.
 */
function ReceiptDownload({
  instanceId,
  receiptId,
  label,
}: {
  instanceId: string;
  receiptId: string;
  label: string;
}) {
  const environment = useRelayEnvironment();
  const [failed, setFailed] = useState(false);
  const open = () => {
    setFailed(false);
    fetchQuery<HouseholdTransactionPageReceiptFileQuery>(
      environment,
      graphql`
        query HouseholdTransactionPageReceiptFileQuery(
          $instanceId: ID!
          $receiptId: ID!
        ) {
          householdReceiptFile(instanceId: $instanceId, receiptId: $receiptId) {
            url
          }
        }
      `,
      { instanceId, receiptId },
    )
      .toPromise()
      .then((d) => {
        if (d?.householdReceiptFile.url) {
          window.open(d.householdReceiptFile.url, "_blank", "noopener");
        } else {
          setFailed(true);
        }
      })
      .catch(() => setFailed(true));
  };
  return (
    <>
      <button type="button" onClick={open} className={linkClass}>
        {label}
      </button>
      {failed && (
        <span className="ml-2 text-ink-muted">Couldn&rsquo;t be loaded.</span>
      )}
    </>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-base font-semibold text-ink-strong">{title}</h2>
      {children}
    </section>
  );
}

/** A two-column list of facts; rows with no value are left out. */
function Facts({ rows }: { rows: [string, ReactNode][] }) {
  const shown = rows.filter(
    ([, v]) => v !== null && v !== undefined && v !== "" && v !== false,
  );
  return (
    <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-6 gap-y-1.5 text-sm">
      {shown.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-ink-muted">{k}</dt>
          <dd className="text-ink">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

function money(cents: number, currency: string): string {
  return `${formatCents(cents)} ${currency}`;
}

/** The AUD value of a foreign amount at the rate on or before its date. */
function AudEquivalent({
  instanceId,
  amountCents,
  currency,
  date,
}: {
  instanceId: string;
  amountCents: number;
  currency: string;
  date: string;
}) {
  const data = useLazyLoadQuery<HouseholdTransactionPageRateQuery>(
    graphql`
      query HouseholdTransactionPageRateQuery(
        $instanceId: ID!
        $date: String!
      ) {
        householdFxRate(instanceId: $instanceId, date: $date) {
          date
          rate
        }
      }
    `,
    { instanceId, date },
  );
  const rate = data.householdFxRate;
  const aud = rate
    ? audEquivalentCents(amountCents, currency, date, [rate])
    : null;
  if (!rate || aud === null) {
    return <>No exchange rate loaded on or before {date}</>;
  }
  return (
    <>
      About {money(aud, "AUD")}{" "}
      <span className="text-ink-muted">
        (at {rate.rate} USD per AUD, the rate for {rate.date})
      </span>
    </>
  );
}

/** Transactions this one is linked to, each a link to its own page. */
function LinkedTransactions({
  instanceId,
  links,
  accountName,
}: {
  instanceId: string;
  links: readonly { label: string; id: string }[];
  accountName: ReadonlyMap<string, string>;
}) {
  const data = useLazyLoadQuery<HouseholdTransactionPageLinkedQuery>(
    graphql`
      query HouseholdTransactionPageLinkedQuery(
        $instanceId: ID!
        $ids: [ID!]!
      ) {
        householdTransactionsById(instanceId: $instanceId, ids: $ids) {
          id
          accountId
          postedDate
          amountCents
          currency
          description
        }
      }
    `,
    { instanceId, ids: links.map((l) => l.id) },
  );
  const byId = new Map(data.householdTransactionsById.map((t) => [t.id, t]));
  return (
    <ul className="flex flex-col gap-1.5 text-sm">
      {links.map(({ label, id }) => {
        const t = byId.get(id);
        return (
          <li key={`${label}:${id}`}>
            <span className="text-ink-muted">{label}: </span>
            {t ? (
              <Link to={txnPath(id)} className={linkClass}>
                {t.postedDate} · {accountName.get(t.accountId) ?? t.accountId} ·{" "}
                {money(t.amountCents, t.currency)} · {t.description}
              </Link>
            ) : (
              <span className="text-ink-muted">
                a transaction that is no longer there ({id})
              </span>
            )}
          </li>
        );
      })}
    </ul>
  );
}

/**
 * The invoice a payment is linked to, read through the finance API: it
 * shows only for someone who is also a member of that finance instance.
 */
function LinkedInvoice({ id }: { id: string }) {
  const data = useLazyLoadQuery<HouseholdTransactionPageInvoiceQuery>(
    graphql`
      query HouseholdTransactionPageInvoiceQuery($id: ID!) {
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
      <span className={muted}>
        Paid an invoice you can&rsquo;t see from this account.
      </span>
    );
  }
  return (
    <span className="text-sm text-ink">
      Paid invoice {inv.displayNumber ?? "(draft)"} · {inv.billTo.name}
      {inv.issueDate ? ` · issued ${inv.issueDate}` : ""} ·{" "}
      {money(inv.totalCents, inv.currency)}
    </span>
  );
}

/** Every change to the transaction's enrichment, newest first. */
function History({ txnId }: { txnId: string }) {
  const data = useLazyLoadQuery<HouseholdTransactionPageHistoryQuery>(
    graphql`
      query HouseholdTransactionPageHistoryQuery($txnId: ID!) {
        householdEnrichmentHistory(txnId: $txnId) {
          id
          createdAt
          action
          source
          confidence
          fields
        }
      }
    `,
    { txnId },
  );
  const events = data.householdEnrichmentHistory;
  if (events.length === 0) {
    return (
      <p className={muted}>Nothing has changed it since it was imported.</p>
    );
  }
  return (
    <div className="overflow-x-auto rounded-lg border border-line">
      <table className="w-full divide-y divide-line-faint">
        <thead className="bg-surface-sunken">
          <tr>
            {["When", "What", "By", "Confidence", "Fields"].map((h) => (
              <th key={h} className={th}>
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-line-faint">
          {events.map((e) => (
            <tr key={e.id}>
              <td className={`${td} whitespace-nowrap`}>
                {new Date(e.createdAt * 1000).toLocaleString()}
              </td>
              <td className={td}>{ACTION_LABELS[e.action] ?? e.action}</td>
              <td className={td}>{sourceLabel(e.source)}</td>
              <td className={td}>{e.confidence ?? ""}</td>
              <td className={td}>
                {e.fields.map((f) => FIELD_LABELS[f] ?? f).join(", ")}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Content({ instanceId, txnId }: { instanceId: string; txnId: string }) {
  const data = useRetryableLazyLoadQuery<HouseholdTransactionPageQuery>(
    householdTransactionPageQuery,
    { instanceId, ids: [txnId] },
    { fetchPolicy: "store-and-network" },
  );
  const t = data.householdTransactionsById[0];
  if (!t) {
    return (
      <p className={muted}>
        There is no such transaction in this household.{" "}
        <Link to="/app/household" className={linkClass}>
          Back to the household
        </Link>
      </p>
    );
  }
  const account = new Map(data.householdAccounts.map((a) => [a.id, a.name]));
  const person = new Map(data.householdPeople.map((p) => [p.id, p.name]));
  const merchant = new Map(data.householdMerchants.map((m) => [m.id, m.name]));
  const category = new Map(
    data.householdCategories.map((c) => [c.id, c.label]),
  );
  const rule = new Map(data.householdRules.map((r) => [r.id, r.name]));
  const event = t.eventId
    ? data.householdEvents.find((e) => e.id === t.eventId)
    : undefined;
  const eventName = new Map(data.householdEvents.map((e) => [e.id, e.name]));

  const links = [
    ...(t.transferTxnId
      ? [
          {
            label: t.amountCents < 0 ? "Transfer to" : "Transfer from",
            id: t.transferTxnId,
          },
        ]
      : []),
    ...(t.refundOfTxnId ? [{ label: "Refund of", id: t.refundOfTxnId }] : []),
    ...t.refundedByTxnIds.map((id) => ({ label: "Refunded by", id })),
    ...(t.matchedTxnId
      ? [{ label: "Its bank transaction", id: t.matchedTxnId }]
      : []),
    ...(t.provisionalMatch
      ? [
          {
            label: "First entered from a receipt as",
            id: t.provisionalMatch.provisionalTxnId,
          },
        ]
      : []),
  ];
  const state = t.provisional
    ? "Provisional: entered from a receipt, and not yet seen in a bank export. It counts as spending in the meantime."
    : t.voidedAt != null
      ? `Voided on ${new Date(t.voidedAt * 1000).toLocaleDateString()}${
          t.voidReason ? `: ${t.voidReason}` : ""
        }. It is kept, but counted nowhere.`
      : t.matchedTxnId
        ? "Entered from a receipt, then matched to its bank transaction, which is the one counted now."
        : null;
  const unavailable = <p className={muted}>Couldn&rsquo;t be loaded.</p>;

  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-col gap-1">
        <h1 className="text-xl font-semibold text-ink-strong">
          {t.description}
        </h1>
        <p className="text-sm text-ink-muted">
          {t.postedDate} · {account.get(t.accountId) ?? t.accountId} ·{" "}
          <span className="font-mono text-ink">
            {money(t.amountCents, t.currency)}
          </span>
        </p>
        {state && (
          <p className="mt-2 rounded-md border border-line-strong bg-surface-raised px-3 py-2 text-sm text-ink">
            {state}
          </p>
        )}
        {t.followUp && (
          <p className="mt-2 rounded-md border border-line-strong bg-surface-raised px-3 py-2 text-sm text-ink">
            Flagged for follow-up on{" "}
            {new Date(t.followUp.flaggedAt * 1000).toLocaleDateString()}
            {t.followUp.note ? `: ${t.followUp.note}` : ""}
          </p>
        )}
      </div>

      <Section title={t.manual ? "What was entered" : "What the bank said"}>
        <Facts
          rows={[
            ["Date", t.postedDate],
            ["Account", account.get(t.accountId) ?? t.accountId],
            ["Amount", money(t.amountCents, t.currency)],
            [
              "In AUD",
              t.currency === "AUD" ? null : t.audCents != null ? (
                <>
                  {money(exactAudCents(t.amountCents, t.audCents) ?? 0, "AUD")}{" "}
                  <span className="text-ink-muted">
                    (exactly, from a receipt or purchase confirmation)
                  </span>
                </>
              ) : (
                <ErrorBoundary fallback={<>Couldn&rsquo;t be loaded</>}>
                  <Suspense fallback="…">
                    <AudEquivalent
                      instanceId={instanceId}
                      amountCents={t.amountCents}
                      currency={t.currency}
                      date={t.postedDate}
                    />
                  </Suspense>
                </ErrorBoundary>
              ),
            ],
            ["Description", t.description],
            ["Type", t.bankTxnType],
            ["Bank’s merchant", t.bankMerchant],
            ["Bank’s category", t.bankCategory],
            [
              "Balance after",
              t.balanceAfterCents == null
                ? null
                : money(t.balanceAfterCents, t.currency),
            ],
            ["Import", t.batchId && `${t.batchId}, line ${t.lineNo}`],
            ["Entered from", t.sourceRef],
            ["Id", <span className="font-mono text-xs">{t.id}</span>],
          ]}
        />
      </Section>

      <Section title="What it means">
        <Facts
          rows={[
            ["Kind", t.kind ? (KIND_LABELS[t.kind] ?? t.kind) : "Not set yet"],
            [
              "Category",
              t.category && (category.get(t.category) ?? t.category),
            ],
            [
              "Merchant",
              t.merchantId && (merchant.get(t.merchantId) ?? t.merchantId),
            ],
            [
              "Who it was for",
              t.beneficiaryPersonId &&
                (person.get(t.beneficiaryPersonId) ?? t.beneficiaryPersonId),
            ],
            [
              "Event",
              t.eventId && (
                <>
                  <Link
                    to={`/app/household/explore?period=24m&event=${encodeURIComponent(t.eventId)}`}
                    className={linkClass}
                  >
                    {event?.name ?? t.eventId}
                  </Link>
                  {event?.description && (
                    <span className="block whitespace-pre-wrap text-ink-muted">
                      {event.description}
                    </span>
                  )}
                </>
              ),
            ],
            [
              "Essential",
              t.essential == null ? null : t.essential ? "Yes" : "No",
            ],
            [
              "Business",
              t.business ? "Yes — the business’s, not the household’s" : null,
            ],
            [
              "Spread",
              t.spread && (
                <>
                  {t.spread.from} to {t.spread.to}
                  <span className="block text-ink-muted">
                    {spreadLabel(t.spread, t.postedDate)}: counted over these{" "}
                    {daysInclusive(t.spread.from, t.spread.to)} days, not on the
                    day it was paid.
                  </span>
                </>
              ),
            ],
            ["Tags", t.tags.map((tag) => `#${tag}`).join(" ")],
          ]}
        />
        {t.provenance.length > 0 && (
          <div className="overflow-x-auto rounded-lg border border-line">
            <table className="w-full divide-y divide-line-faint">
              <thead className="bg-surface-sunken">
                <tr>
                  {["Field", "Set by", "Confidence", "Confirmed"].map((h) => (
                    <th key={h} className={th}>
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-line-faint">
                {t.provenance.map((p) => (
                  <tr key={p.field}>
                    <td className={td}>{FIELD_LABELS[p.field] ?? p.field}</td>
                    <td className={td}>
                      {sourceLabel(p.source)}
                      {p.ruleId ? ` (${rule.get(p.ruleId) ?? p.ruleId})` : ""}
                    </td>
                    <td className={td}>{p.confidence}</td>
                    <td className={td}>{p.confirmed ? "Yes" : "Not yet"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Section>

      {t.splits.length > 0 && (
        <Section title="Split">
          <div className="overflow-x-auto rounded-lg border border-line">
            <table className="w-full divide-y divide-line-faint">
              <thead className="bg-surface-sunken">
                <tr>
                  {["Amount", "Note", "What differs from the transaction"].map(
                    (h) => (
                      <th key={h} className={th}>
                        {h}
                      </th>
                    ),
                  )}
                </tr>
              </thead>
              <tbody className="divide-y divide-line-faint">
                {t.splits.map((s, i) => (
                  <tr key={i}>
                    <td className={`${td} font-mono whitespace-nowrap`}>
                      {money(s.amountCents, t.currency)}
                    </td>
                    <td className={td}>{s.note}</td>
                    <td className={td}>
                      {[
                        s.kind && (KIND_LABELS[s.kind] ?? s.kind),
                        s.category && (category.get(s.category) ?? s.category),
                        s.merchantId &&
                          (merchant.get(s.merchantId) ?? s.merchantId),
                        s.beneficiaryPersonId &&
                          `for ${person.get(s.beneficiaryPersonId) ?? s.beneficiaryPersonId}`,
                        s.eventId &&
                          `event ${eventName.get(s.eventId) ?? s.eventId}`,
                        s.business && "business",
                        s.spread &&
                          `spread over ${s.spread.from} to ${s.spread.to}`,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Section>
      )}

      {data.householdReceipts.length > 0 && (
        <Section title="Receipts">
          {data.householdReceipts.map((r) => (
            <div
              key={r.id}
              className="flex flex-col gap-3 rounded-lg border border-line p-4"
            >
              <Facts
                rows={[
                  ["Merchant", r.merchantName],
                  ["Purchased", r.purchasedOn],
                  [
                    "Total",
                    r.totalCents != null &&
                      money(r.totalCents, r.currency ?? t.currency),
                  ],
                  [
                    "File",
                    r.hasFile && (
                      <ReceiptDownload
                        instanceId={instanceId}
                        receiptId={r.id}
                        label={r.filename ?? "Download"}
                      />
                    ),
                  ],
                ]}
              />
              {r.items.length > 0 && (
                <div className="overflow-x-auto rounded-lg border border-line">
                  <table className="w-full divide-y divide-line-faint">
                    <thead className="bg-surface-sunken">
                      <tr>
                        <th className={th}>Item</th>
                        <th className={th}>Quantity</th>
                        <th className={`${th} text-right`}>Amount</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-line-faint">
                      {r.items.map((i) => (
                        <tr key={i.line}>
                          <td className={td}>
                            {i.name}
                            {i.kind !== "PRODUCT" && (
                              <span className="ml-2 text-xs text-ink-muted">
                                {i.kind.toLowerCase()}
                              </span>
                            )}
                          </td>
                          <td className={td}>
                            {[i.quantity, i.unit].filter(Boolean).join(" ")}
                          </td>
                          <td
                            className={`${td} text-right font-mono whitespace-nowrap`}
                          >
                            {formatCents(i.amountCents)}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
              {r.text && (
                <details>
                  <summary className="cursor-pointer text-sm text-accent">
                    What it says
                  </summary>
                  <pre className="mt-2 rounded-md bg-surface-sunken p-3 font-mono text-xs whitespace-pre-wrap text-ink">
                    {r.text}
                  </pre>
                </details>
              )}
            </div>
          ))}
        </Section>
      )}

      {(links.length > 0 || t.financeLink) && (
        <Section title="Linked to">
          {links.length > 0 && (
            <ErrorBoundary fallback={unavailable}>
              <Suspense fallback={<p className={muted}>Loading…</p>}>
                <LinkedTransactions
                  instanceId={instanceId}
                  links={links}
                  accountName={account}
                />
              </Suspense>
            </ErrorBoundary>
          )}
          {t.financeLink?.kind === "INVOICE_PAYMENT" && (
            <ErrorBoundary fallback={unavailable}>
              <Suspense fallback={<p className={muted}>Loading…</p>}>
                <LinkedInvoice id={t.financeLink.recordId} />
              </Suspense>
            </ErrorBoundary>
          )}
          {t.financeLink?.kind === "EXPENSE" && (
            <p className={muted}>
              A business expense in a finance instance (
              <span className="font-mono text-xs">
                {t.financeLink.recordId}
              </span>
              ).
            </p>
          )}
        </Section>
      )}

      <Section title="History">
        <ErrorBoundary fallback={unavailable}>
          <Suspense fallback={<p className={muted}>Loading…</p>}>
            <History txnId={t.id} />
          </Suspense>
        </ErrorBoundary>
      </Section>
    </div>
  );
}

/**
 * `/app/household/txn/:txnId` — one transaction, read-only: what the bank
 * said, what it has been taken to mean and who said so, its split, what it
 * is linked to (each a link to that transaction's own page), and every
 * change made to it. Where the other household pages point when they name
 * a transaction.
 */
export function HouseholdTransactionPage() {
  const { txnId } = useParams();
  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="see its transactions">
      {(instance) => (
        <RelayErrorBoundary canRetry>
          <Suspense fallback={<LoadingIndicator />}>
            <Content
              key={`${instance.id}:${txnId}`}
              instanceId={instance.id}
              txnId={txnId ?? ""}
            />
          </Suspense>
        </RelayErrorBoundary>
      )}
    </RequireInstanceKind>
  );
}
