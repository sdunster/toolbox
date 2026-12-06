import { Suspense, useState, type ReactNode } from "react";
import { graphql } from "react-relay";
import type { HouseholdPageQuery } from "./__generated__/HouseholdPageQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";

const householdPageQuery = graphql`
  query HouseholdPageQuery($instanceId: ID!, $fxFrom: String!, $fxTo: String!)
  @throwOnFieldError {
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
  }
`;

/** How many days of exchange rates the page lists. */
const FX_DAYS = 30;

/** `YYYY-MM-DD` of `daysAgo` days before now (UTC, like the rates' own dates). */
function isoDate(daysAgo: number): string {
  return new Date(Date.now() - daysAgo * 86_400_000).toISOString().slice(0, 10);
}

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
    fxFrom: isoDate(FX_DAYS),
    fxTo: isoDate(0),
  }));
  const data = useRetryableLazyLoadQuery<HouseholdPageQuery>(
    householdPageQuery,
    { instanceId, ...fxRange },
    { fetchPolicy: "store-and-network" },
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
 * ones dimmed), people (archived ones included) and the last month of
 * AUD/USD rates, read-only: the household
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
