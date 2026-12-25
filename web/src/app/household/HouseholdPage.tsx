import { Suspense, useState, type ReactNode } from "react";
import { graphql } from "react-relay";
import type { HouseholdPageQuery } from "./__generated__/HouseholdPageQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { Link } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import { formatCents } from "../../lib/money";
import { isoDaysAgo } from "../../lib/household";

const householdPageQuery = graphql`
  query HouseholdPageQuery(
    $instanceId: ID!
    $fxFrom: String!
    $fxTo: String!
    $txnFrom: String!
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
    householdImportChecklist(instanceId: $instanceId) {
      asOf
      dueAfterDays
      dueCount
      items {
        accountId
        accountName
        status
        lastDate
        daysBehind
        exportFrom
        exportTo
        fileFormat
        runningBalance
        lastBalanceCheckDate
        balanceCheckDue
      }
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
  }
`;

const link =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";

/** How many days of exchange rates the page lists. */
const FX_DAYS = 30;

/** How many days the spending summary covers. */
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

type ChecklistData = HouseholdPageQuery["response"]["householdImportChecklist"];
type ChecklistItem = ChecklistData["items"][number];

function checklistSummary(c: ChecklistData): string {
  if (c.items.length === 0) return "No accounts to import.";
  if (c.dueCount === 0)
    return `Every account is imported to within ${c.dueAfterDays} days of ${c.asOf}.`;
  return `${c.dueCount} of ${c.items.length} accounts ${
    c.dueCount === 1 ? "is" : "are"
  } due for an export.`;
}

function importStatusLabel(
  status: ChecklistItem["status"],
  daysBehind: number | null | undefined,
): string {
  switch (status) {
    case "NEVER_IMPORTED":
      return "Never imported";
    case "DUE":
      return `Due (${daysBehind} days behind)`;
    case "UP_TO_DATE":
      return "Up to date";
    default:
      return String(status);
  }
}

function balanceCheckLabel(i: ChecklistItem): string {
  if (i.runningBalance) return "Not needed (the export has balances)";
  if (i.balanceCheckDue)
    return i.lastBalanceCheckDate
      ? `Record one (last ${i.lastBalanceCheckDate})`
      : "Record one";
  return i.lastBalanceCheckDate ? `Recorded ${i.lastBalanceCheckDate}` : "";
}

function Content({ instanceId }: { instanceId: string }) {
  const paths = useInstancePaths();
  // Fixed for the life of the page so the query's variables stay stable.
  const [fxRange] = useState(() => ({
    fxFrom: isoDaysAgo(FX_DAYS),
    fxTo: isoDaysAgo(0),
    txnFrom: isoDaysAgo(TXN_DAYS),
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
  const eventSpend = new Map(
    data.eventSpending.groups.map((g) => [g.key ?? "", g]),
  );

  return (
    <div className="flex flex-col gap-8">
      <p className="text-sm text-ink-muted">
        What the household MCP tools have written. A transaction&rsquo;s values
        can be edited from its details; anything else is changed through an AI
        client connected to Toolbox. Follow an account, person, event or
        statement to its{" "}
        <Link to={paths.householdTransactions()} className={link}>
          transactions
        </Link>
        , or see{" "}
        <Link
          to={paths.householdTransactions({ from: isoDaysAgo(365) })}
          className={link}
        >
          what needs attention
        </Link>{" "}
        over the last year.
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
                <td className={`${td} font-medium`}>
                  <Link
                    to={paths.householdTransactions({ account: a.id })}
                    className={link}
                    title="This account's transactions"
                  >
                    {a.name}
                  </Link>
                </td>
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
                <td className={`${td} font-medium`}>
                  <Link
                    to={paths.householdTransactions({ person: p.id })}
                    className={link}
                    title="Transactions for this person"
                  >
                    {p.name}
                  </Link>
                </td>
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
        <h2 className="text-lg font-semibold text-ink-strong">Next imports</h2>
        <p className="text-sm text-ink-muted">
          {checklistSummary(data.householdImportChecklist)} Each export starts a
          week before the last day imported: the overlap is safe, and picks up
          anything that was still pending.
        </p>
        {data.householdImportChecklist.items.length > 0 && (
          <Table
            headings={[
              "Account",
              "Status",
              "Imported to",
              "Export",
              "File",
              "Statement balance",
            ]}
          >
            {data.householdImportChecklist.items.map((i) => (
              <tr key={i.accountId}>
                <td className={`${td} font-medium`}>{i.accountName}</td>
                <td
                  className={
                    i.status === "UP_TO_DATE" ? td : `${td} font-semibold`
                  }
                >
                  {importStatusLabel(i.status, i.daysBehind)}
                </td>
                <td className={td}>{i.lastDate}</td>
                <td className={td}>
                  {i.status === "UP_TO_DATE"
                    ? ""
                    : `${i.exportFrom ?? "Everything"} – ${i.exportTo}`}
                </td>
                <td className={td}>{i.fileFormat ?? "No importer yet"}</td>
                <td className={i.balanceCheckDue ? `${td} font-semibold` : td}>
                  {balanceCheckLabel(i)}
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
                <td className={`${td} font-medium`}>
                  <Link
                    to={paths.householdTransactions({ account: c.accountId })}
                    className={link}
                  >
                    {c.accountName}
                  </Link>
                </td>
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
                <td className={td}>
                  {c.postedDate ? (
                    <Link
                      to={paths.householdTransactions({
                        account: c.accountId,
                        from: c.postedDate,
                        to: c.postedDate,
                      })}
                      className={link}
                    >
                      {c.postedDate}
                    </Link>
                  ) : null}
                </td>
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
                        to={paths.householdExplore({
                          period: "24m",
                          event: e.id,
                        })}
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
                    <td className={td}>
                      <Link
                        to={paths.householdTransactions({
                          event: e.id,
                          from: isoDaysAgo(EVENT_DAYS),
                        })}
                        className={link}
                        title="The transactions in this event"
                      >
                        {spent?.count ?? 0}
                      </Link>
                    </td>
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
                <td className={td}>
                  <Link
                    to={paths.householdTransactions({
                      batch: b.id,
                      account: b.accountId,
                      from: b.rangeStart,
                      to: b.rangeEnd,
                    })}
                    className={link}
                    title="The transactions this import added"
                  >
                    {b.filename}
                  </Link>
                </td>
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
                <td className={td}>
                  {g.key ? (
                    <Link
                      to={paths.householdTransactions({
                        category: g.key,
                        kind: "SPEND",
                        from: fxRange.txnFrom,
                      })}
                      className={link}
                    >
                      {g.label}
                    </Link>
                  ) : (
                    g.label
                  )}
                </td>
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
 * `/app/:slug/household` — the selected household instance's accounts (closed
 * ones dimmed), people (archived ones included), import coverage, open
 * conflicts and balance checks, events with what each has cost, statement
 * imports and the last month of AUD/USD rates — each account, person,
 * event and statement a link into the transactions list — read-only: the household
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
