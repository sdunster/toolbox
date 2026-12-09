import { Suspense, useState, type ReactNode } from "react";
import { graphql } from "react-relay";
import type { HouseholdPageQuery } from "./__generated__/HouseholdPageQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { Link } from "react-router";
import { formatCents } from "../../lib/money";
import {
  accountLabel,
  audEquivalentCents,
  exactAudCents,
  EXACT_AUD_HINT,
  isoDaysAgo,
  KIND_LABELS,
  txnPath,
} from "../../lib/household";

const householdPageQuery = graphql`
  query HouseholdPageQuery(
    $instanceId: ID!
    $fxFrom: String!
    $fxTo: String!
    $txnFrom: String!
    $rateFrom: String!
    $eventsFrom: String!
  ) @throwOnFieldError {
    householdAccounts(instanceId: $instanceId, includeClosed: true) {
      id
      name
      institution
      accountType
      currency
      accountNumber
      holders {
        id
        name
      }
      offsetsAccount {
        id
        name
      }
      openedOn
      closedOn
      notes
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
      kind
      archived
    }
    householdFxRates(instanceId: $instanceId, from: $fxFrom, to: $fxTo) {
      date
      rate
      source
    }
    txnRates: householdFxRates(
      instanceId: $instanceId
      from: $rateFrom
      to: $fxTo
    ) {
      date
      rate
    }
    householdMerchants(instanceId: $instanceId) {
      id
      name
    }
    householdCategories {
      id
      label
    }
    eventSpending: householdSpendingSummary(
      instanceId: $instanceId
      from: $eventsFrom
      to: $fxTo
      groupBy: EVENT
    ) {
      groups {
        key
        spendCents
        count
      }
    }
    householdImportBatches(instanceId: $instanceId) {
      id
      accountId
      filename
      rangeStart
      rangeEnd
      complete
      rowCount
      insertedCount
      existingCount
      excluded {
        lineNo
        reason
      }
      reconciliation
      reconciliationDetail
      conflictCount
      createdAt
    }
    householdCoverage(instanceId: $instanceId) {
      accountId
      accountName
      ranges {
        start
        end
      }
      gaps {
        start
        end
      }
      lastDate
      openConflicts
    }
    householdConflicts(instanceId: $instanceId) {
      id
      accountId
      kind
      postedDate
      detail
      existingTransactions {
        id
        amountCents
        description
      }
      heldRows {
        lineNo
        amountCents
        description
      }
      createdAt
    }
    householdEvents(instanceId: $instanceId, includeArchived: true) {
      id
      name
      description
      archived
    }
    householdRules(instanceId: $instanceId) {
      id
      name
      priority
      disabled
      match {
        descriptionContains
        bankTxnType
        bankCategory
        accountId
        amountMinCents
        amountMaxCents
      }
      set {
        kind
        category
        merchantId
        tags
        beneficiaryPersonId
        essential
        business
        eventId
      }
    }
    householdBalanceChecks(instanceId: $instanceId) {
      id
      accountId
      date
      balanceCents
      note
      status
      expectedCents
      differenceCents
      detail
    }
    householdSpendingSummary(
      instanceId: $instanceId
      from: $txnFrom
      to: $fxTo
      groupBy: CATEGORY
    ) {
      spendCents
      baselineSpendCents
      businessSpendCents
      needsReviewCount
      unclassified {
        count
        moneyInCents
        moneyOutCents
      }
      groups {
        key
        label
        spendCents
        count
      }
    }
    householdTransactions(instanceId: $instanceId, from: $txnFrom, to: $fxTo) {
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
      kind
      category
      merchantId
      tags
      beneficiaryPersonId
      business
      eventId
      audCents
      transferTxnId
      refundOfTxnId
      refundedByTxnIds
      splits {
        amountCents
        category
      }
      financeLink {
        kind
      }
      provenance {
        confirmed
      }
      followUp {
        note
      }
    }
  }
`;

const link =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";

/**
 * What ties a transaction to others: each linked transaction a link to its
 * own page, then the split and finance link in a few words.
 */
function TxnLinks({
  t,
}: {
  t: {
    readonly amountCents: number;
    readonly transferTxnId: string | null | undefined;
    readonly refundOfTxnId: string | null | undefined;
    readonly refundedByTxnIds: readonly string[];
    readonly splits: readonly unknown[];
    readonly financeLink: { readonly kind: string } | null | undefined;
  };
}) {
  const linked = [
    ...(t.transferTxnId
      ? [
          {
            id: t.transferTxnId,
            label: t.amountCents < 0 ? "Transfer to" : "Transfer from",
          },
        ]
      : []),
    ...(t.refundOfTxnId ? [{ id: t.refundOfTxnId, label: "Refund of" }] : []),
    ...t.refundedByTxnIds.map((id) => ({ id, label: "Refunded by" })),
  ];
  const rest = [
    t.splits.length > 0 ? `Split ×${t.splits.length}` : null,
    t.financeLink
      ? t.financeLink.kind === "EXPENSE"
        ? "Business expense"
        : "Invoice payment"
      : null,
  ].filter(Boolean);
  return (
    <span className="flex flex-col gap-0.5">
      {linked.map((l) => (
        <Link
          key={`${l.label}:${l.id}`}
          to={txnPath(l.id)}
          className={`${link} whitespace-nowrap`}
        >
          {l.label} →
        </Link>
      ))}
      {rest.length > 0 && <span>{rest.join(", ")}</span>}
    </span>
  );
}

/** How many days of exchange rates the page lists. */
const FX_DAYS = 30;

/** How many days of transactions the page lists. */
const TXN_DAYS = 60;

/** How far back events' totals reach: the most the API reads at once. */
const EVENT_DAYS = 730;

const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";

function Table({
  headings,
  children,
}: {
  headings: string[];
  children: ReactNode;
}) {
  return (
    <div className="overflow-x-auto rounded-lg border border-line">
      <table className="w-full divide-y divide-line-faint">
        <thead className="bg-surface-sunken">
          <tr>
            {headings.map((h) => (
              <th key={h} className={th}>
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-line-faint">{children}</tbody>
      </table>
    </div>
  );
}

function Content({ instanceId }: { instanceId: string }) {
  // Fixed for the life of the page so the query's variables stay stable.
  const [fxRange] = useState(() => ({
    fxFrom: isoDaysAgo(FX_DAYS),
    fxTo: isoDaysAgo(0),
    txnFrom: isoDaysAgo(TXN_DAYS),
    // A fortnight earlier than the transactions, so the first of them has
    // a rate on or before it.
    rateFrom: isoDaysAgo(TXN_DAYS + 14),
    eventsFrom: isoDaysAgo(EVENT_DAYS),
  }));
  const data = useRetryableLazyLoadQuery<HouseholdPageQuery>(
    householdPageQuery,
    { instanceId, ...fxRange },
    { fetchPolicy: "store-and-network" },
  );

  const eventName = new Map(data.householdEvents.map((e) => [e.id, e.name]));
  const accountName = new Map(
    data.householdAccounts.map((a) => [a.id, a.name] as const),
  );
  const personName = new Map(data.householdPeople.map((p) => [p.id, p.name]));
  const merchantName = new Map(
    data.householdMerchants.map((m) => [m.id, m.name]),
  );
  const categoryLabel = new Map(
    data.householdCategories.map((c) => [c.id, c.label]),
  );
  const eventSpend = new Map(
    data.eventSpending.groups.map((g) => [g.key ?? "", g]),
  );

  return (
    <div className="flex flex-col gap-8">
      <p className="text-sm text-ink-muted">
        A read-only view of what the household MCP tools have written. Make
        changes through an AI client connected to Toolbox.
      </p>

      <section className="flex flex-col gap-3">
        <h1 className="text-xl font-semibold text-ink-strong">Accounts</h1>
        {data.householdAccounts.length === 0 ? (
          <p className="text-sm text-ink-muted">No accounts yet.</p>
        ) : (
          <Table
            headings={[
              "Name",
              "Institution",
              "Type",
              "Currency",
              "Number",
              "Holders",
              "Offsets",
              "Opened",
              "Closed",
              "Notes",
              "Id",
            ]}
          >
            {data.householdAccounts.map((a) => (
              <tr key={a.id} className={a.closedOn ? "opacity-60" : undefined}>
                <td className={`${td} font-medium`}>{a.name}</td>
                <td className={td}>{a.institution}</td>
                <td className={td}>{a.accountType}</td>
                <td className={td}>{a.currency}</td>
                <td className={`${td} font-mono`}>{a.accountNumber}</td>
                <td className={td}>
                  {a.holders.map((h) => h.name).join(", ")}
                </td>
                <td className={td}>{a.offsetsAccount?.name}</td>
                <td className={td}>{a.openedOn}</td>
                <td className={td}>{a.closedOn}</td>
                <td className={`${td} whitespace-pre-wrap`}>{a.notes}</td>
                <td className={`${td} font-mono text-xs text-ink-muted`}>
                  {a.id}
                </td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">People</h2>
        {data.householdPeople.length === 0 ? (
          <p className="text-sm text-ink-muted">No people yet.</p>
        ) : (
          <Table headings={["Name", "Kind", "Archived", "Id"]}>
            {data.householdPeople.map((p) => (
              <tr key={p.id}>
                <td className={`${td} font-medium`}>{p.name}</td>
                <td className={td}>{p.kind}</td>
                <td className={td}>{p.archived ? "Yes" : ""}</td>
                <td className={`${td} font-mono text-xs text-ink-muted`}>
                  {p.id}
                </td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Coverage</h2>
        {data.householdCoverage.every((c) => c.ranges.length === 0) ? (
          <p className="text-sm text-ink-muted">Nothing imported yet.</p>
        ) : (
          <Table
            headings={[
              "Account",
              "Covered",
              "Gaps",
              "Last day",
              "Open conflicts",
            ]}
          >
            {data.householdCoverage.map((c) => (
              <tr key={c.accountId}>
                <td className={`${td} font-medium`}>{c.accountName}</td>
                <td className={td}>
                  {c.ranges.map((r) => `${r.start} – ${r.end}`).join(", ")}
                </td>
                <td className={td}>
                  {c.gaps.map((r) => `${r.start} – ${r.end}`).join(", ")}
                </td>
                <td className={td}>{c.lastDate}</td>
                <td className={td}>{c.openConflicts || ""}</td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">
          Open conflicts
        </h2>
        {data.householdConflicts.length === 0 ? (
          <p className="text-sm text-ink-muted">None.</p>
        ) : (
          <Table
            headings={["Account", "Kind", "Day", "Stored", "In the file", "Id"]}
          >
            {data.householdConflicts.map((c) => (
              <tr key={c.id}>
                <td className={td}>{accountName.get(c.accountId)}</td>
                <td className={td} title={c.detail ?? undefined}>
                  {c.kind}
                </td>
                <td className={td}>{c.postedDate}</td>
                <td className={td}>
                  {c.existingTransactions
                    .map(
                      (t) => `${t.description} ${formatCents(t.amountCents)}`,
                    )
                    .join("; ")}
                </td>
                <td className={td}>
                  {c.heldRows
                    .map(
                      (h) => `${h.description} ${formatCents(h.amountCents)}`,
                    )
                    .join("; ")}
                </td>
                <td className={`${td} font-mono text-xs text-ink-muted`}>
                  {c.id}
                </td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Events</h2>
        {data.householdEvents.length === 0 ? (
          <p className="text-sm text-ink-muted">No events yet.</p>
        ) : (
          <>
            <p className="text-sm text-ink-muted">
              One-offs a transaction can belong to, left out of baseline
              spending. Each total is its spending net of refunds, in AUD;
              follow a name to see what is in it.
            </p>
            <Table
              headings={[
                "Name",
                "What belongs to it",
                "Lines",
                "Spent (last two years)",
              ]}
            >
              {data.householdEvents.map((e) => {
                const spent = eventSpend.get(e.id);
                return (
                  <tr key={e.id} className={e.archived ? "opacity-50" : ""}>
                    <td className={`${td} font-medium`}>
                      <Link
                        to={`/app/household/explore?period=24m&event=${encodeURIComponent(e.id)}`}
                        className={link}
                      >
                        {e.name}
                      </Link>
                      {e.archived ? " (archived)" : ""}
                    </td>
                    <td className={`${td} whitespace-pre-wrap`}>
                      {e.description ?? (
                        <span className="text-ink-muted">No description</span>
                      )}
                    </td>
                    <td className={td}>{spent?.count ?? 0}</td>
                    <td className={`${td} text-right font-mono`}>
                      {formatCents(spent?.spendCents ?? 0)}
                    </td>
                  </tr>
                );
              })}
            </Table>
          </>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Rules</h2>
        {data.householdRules.length === 0 ? (
          <p className="text-sm text-ink-muted">No rules yet.</p>
        ) : (
          <>
            <p className="text-sm text-ink-muted">
              In the order they run: for each field, the first matching rule
              wins.
            </p>
            <Table headings={["Priority", "Name", "Matches", "Sets"]}>
              {data.householdRules.map((r) => (
                <tr key={r.id} className={r.disabled ? "opacity-50" : ""}>
                  <td className={td}>{r.priority}</td>
                  <td className={td}>
                    {r.name}
                    {r.disabled ? " (disabled)" : ""}
                  </td>
                  <td className={td}>
                    {[
                      r.match.descriptionContains &&
                        `description contains "${r.match.descriptionContains}"`,
                      r.match.bankTxnType && `type ${r.match.bankTxnType}`,
                      r.match.bankCategory &&
                        `bank category ${r.match.bankCategory}`,
                      r.match.accountId &&
                        `account ${accountName.get(r.match.accountId) ?? r.match.accountId}`,
                      r.match.amountMinCents != null &&
                        `at least ${formatCents(r.match.amountMinCents)}`,
                      r.match.amountMaxCents != null &&
                        `at most ${formatCents(r.match.amountMaxCents)}`,
                    ]
                      .filter(Boolean)
                      .join(", ")}
                  </td>
                  <td className={td}>
                    {[
                      r.set.kind,
                      r.set.category,
                      r.set.merchantId && `merchant ${r.set.merchantId}`,
                      r.set.tags.length > 0 && `tags ${r.set.tags.join(" ")}`,
                      r.set.beneficiaryPersonId &&
                        `for ${r.set.beneficiaryPersonId}`,
                      r.set.essential != null &&
                        (r.set.essential ? "essential" : "discretionary"),
                      r.set.business && "business",
                      r.set.eventId &&
                        `event ${eventName.get(r.set.eventId) ?? r.set.eventId}`,
                    ]
                      .filter(Boolean)
                      .join(", ")}
                  </td>
                </tr>
              ))}
            </Table>
          </>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">
          Balance checks
        </h2>
        {data.householdBalanceChecks.length === 0 ? (
          <p className="text-sm text-ink-muted">None recorded.</p>
        ) : (
          <Table
            headings={[
              "Account",
              "Day",
              "Recorded",
              "Transactions give",
              "Difference",
              "Status",
              "Note",
            ]}
          >
            {data.householdBalanceChecks.map((c) => (
              <tr key={c.id}>
                <td className={td}>{accountName.get(c.accountId)}</td>
                <td className={td}>{c.date}</td>
                <td className={td}>{formatCents(c.balanceCents)}</td>
                <td className={td}>
                  {c.expectedCents == null ? "—" : formatCents(c.expectedCents)}
                </td>
                <td className={td}>
                  {c.differenceCents ? formatCents(c.differenceCents) : ""}
                </td>
                <td className={td} title={c.detail ?? undefined}>
                  {c.status}
                </td>
                <td className={td}>{c.note}</td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">
          Statement imports
        </h2>
        {data.householdImportBatches.length === 0 ? (
          <p className="text-sm text-ink-muted">No imports yet.</p>
        ) : (
          <Table
            headings={[
              "Imported",
              "Account",
              "File",
              "Covers",
              "Rows",
              "Added",
              "Already there",
              "Conflicts",
              "Left out",
              "Reconciled",
              "Id",
            ]}
          >
            {data.householdImportBatches.map((b) => (
              <tr key={b.id}>
                <td className={td}>
                  {new Date(b.createdAt * 1000).toLocaleString()}
                </td>
                <td className={td}>{accountName.get(b.accountId)}</td>
                <td className={td}>{b.filename}</td>
                <td className={td}>
                  {b.rangeStart} – {b.rangeEnd}
                </td>
                <td className={td}>{b.rowCount}</td>
                <td className={td}>{b.complete ? b.insertedCount : "—"}</td>
                <td className={td}>{b.existingCount}</td>
                <td className={td}>{b.conflictCount || ""}</td>
                <td
                  className={td}
                  title={b.excluded
                    .map((e) => `line ${e.lineNo}: ${e.reason}`)
                    .join("\n")}
                >
                  {b.excluded.length || ""}
                </td>
                <td className={td} title={b.reconciliationDetail ?? undefined}>
                  {b.complete ? b.reconciliation : "Unfinished"}
                </td>
                <td className={`${td} font-mono text-xs text-ink-muted`}>
                  {b.id}
                </td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Spending</h2>
        <p className="text-sm text-ink-muted">
          The last {TXN_DAYS} days, net of refunds:{" "}
          <span className="font-mono">
            {formatCents(data.householdSpendingSummary.spendCents)}
          </span>{" "}
          (
          <span className="font-mono">
            {formatCents(data.householdSpendingSummary.baselineSpendCents)}
          </span>{" "}
          without one-off events
          {data.householdSpendingSummary.businessSpendCents === 0
            ? ""
            : `; ${formatCents(data.householdSpendingSummary.businessSpendCents)} more for the business`}
          ). Transfers, income, fees, interest and tax are not spending.
        </p>
        {data.householdSpendingSummary.unclassified.count > 0 ||
        data.householdSpendingSummary.needsReviewCount > 0 ? (
          <p className="text-sm text-ink-muted">
            Not counted yet: {data.householdSpendingSummary.unclassified.count}{" "}
            transactions with no kind (
            {formatCents(
              data.householdSpendingSummary.unclassified.moneyOutCents,
            )}{" "}
            out,{" "}
            {formatCents(
              data.householdSpendingSummary.unclassified.moneyInCents,
            )}{" "}
            in). {data.householdSpendingSummary.needsReviewCount} transactions
            are still in the review queue.
          </p>
        ) : null}
        {data.householdSpendingSummary.groups.length === 0 ? null : (
          <Table headings={["Category", "Lines", "Spent"]}>
            {data.householdSpendingSummary.groups.map((g) => (
              <tr key={g.key ?? ""}>
                <td className={td}>{g.label}</td>
                <td className={td}>{g.count}</td>
                <td className={`${td} text-right font-mono`}>
                  {formatCents(g.spendCents)}
                </td>
              </tr>
            ))}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Transactions</h2>
        {data.householdTransactions.length === 0 ? (
          <p className="text-sm text-ink-muted">
            No transactions in the last {TXN_DAYS} days.
          </p>
        ) : (
          <>
            <p className="text-sm text-ink-muted">
              Every account, the last {TXN_DAYS} days, newest first. Follow a
              description for everything known about that transaction; the{" "}
              <Link to="/app/household/explore" className={link}>
                explore page
              </Link>{" "}
              goes further back.
            </p>
            <Table
              headings={[
                "Date",
                "Account",
                "Description",
                "Type",
                "What it is",
                "Links",
                "Amount",
                "Balance",
              ]}
            >
              {[...data.householdTransactions].reverse().map((t) => {
                // The exact AUD amount when a receipt gave one, else a
                // rough equivalent at the day's rate.
                const exactAud =
                  t.currency === "AUD"
                    ? null
                    : exactAudCents(t.amountCents, t.audCents);
                const aud =
                  t.currency === "AUD"
                    ? null
                    : (exactAud ??
                      audEquivalentCents(
                        t.amountCents,
                        t.currency,
                        t.postedDate,
                        data.txnRates,
                      ));
                const chips = [
                  t.eventId
                    ? `Event: ${eventName.get(t.eventId) ?? t.eventId}`
                    : null,
                  t.beneficiaryPersonId
                    ? `For ${personName.get(t.beneficiaryPersonId) ?? t.beneficiaryPersonId}`
                    : null,
                  t.business ? "Business" : null,
                  t.followUp ? "Flagged for follow-up" : null,
                  ...t.tags.map((tag) => `#${tag}`),
                ].filter((c): c is string => c !== null);
                return (
                  <tr key={t.id}>
                    <td className={`${td} whitespace-nowrap`}>
                      {t.postedDate}
                    </td>
                    <td className={td}>
                      {accountLabel(accountName, t.accountId)}
                    </td>
                    <td className={td}>
                      <Link to={txnPath(t.id)} className={link}>
                        {t.description}
                      </Link>
                    </td>
                    <td className={td}>
                      {t.bankTxnType}
                      {t.bankCategory || t.bankMerchant ? (
                        <span className="block text-xs text-ink-muted">
                          {[t.bankMerchant, t.bankCategory]
                            .filter(Boolean)
                            .join(" · ")}
                        </span>
                      ) : null}
                    </td>
                    <td
                      className={td}
                      title={
                        t.provenance.length === 0
                          ? undefined
                          : t.provenance.every((p) => p.confirmed)
                            ? "Confirmed"
                            : "Not yet confirmed"
                      }
                    >
                      {[
                        t.kind ? (KIND_LABELS[t.kind] ?? t.kind) : null,
                        t.category
                          ? (categoryLabel.get(t.category) ?? t.category)
                          : null,
                        t.merchantId
                          ? (merchantName.get(t.merchantId) ?? t.merchantId)
                          : null,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                      {chips.length > 0 && (
                        <span className="block text-xs text-ink-muted">
                          {chips.join(" · ")}
                        </span>
                      )}
                    </td>
                    <td
                      className={td}
                      title={
                        t.splits.length === 0
                          ? undefined
                          : t.splits
                              .map(
                                (p) =>
                                  `${formatCents(p.amountCents)} ${p.category ?? ""}`,
                              )
                              .join("; ")
                      }
                    >
                      <TxnLinks t={t} />
                    </td>
                    <td
                      className={`${td} text-right font-mono whitespace-nowrap`}
                    >
                      {formatCents(t.amountCents)}
                      {t.currency === "AUD" ? "" : ` ${t.currency}`}
                      {aud !== null && (
                        <span
                          className="block text-xs text-ink-muted"
                          title={exactAud === null ? undefined : EXACT_AUD_HINT}
                        >
                          {exactAud === null ? "≈" : "="} {formatCents(aud)} AUD
                        </span>
                      )}
                    </td>
                    <td className={`${td} text-right font-mono`}>
                      {t.balanceAfterCents == null
                        ? ""
                        : formatCents(t.balanceAfterCents)}
                    </td>
                  </tr>
                );
              })}
            </Table>
          </>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">
          FX rates (AUD/USD)
        </h2>
        {data.householdFxRates.length === 0 ? (
          <p className="text-sm text-ink-muted">
            No rates loaded for the last {FX_DAYS} days.
          </p>
        ) : (
          <>
            <p className="text-sm text-ink-muted">
              USD per 1 AUD, the last {FX_DAYS} days, newest first.
            </p>
            <Table headings={["Date", "Rate", "Source"]}>
              {[...data.householdFxRates].reverse().map((r) => (
                <tr key={r.date}>
                  <td className={td}>{r.date}</td>
                  <td className={`${td} font-mono`}>{r.rate}</td>
                  <td className={td}>{r.source}</td>
                </tr>
              ))}
            </Table>
          </>
        )}
      </section>
    </div>
  );
}

/**
 * `/app/household` — the selected household instance's accounts (closed
 * ones dimmed), people (archived ones included), import coverage, open
 * conflicts and balance checks, events with what each has cost, statement
 * imports, the last two months of transactions (a foreign amount with a
 * rough AUD equivalent, each linked transaction a link) and the last month
 * of AUD/USD rates, read-only: the household
 * feature is driven through MCP, and this page exists to see what's in the
 * database.
 */
export function HouseholdPage() {
  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="see its accounts">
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
