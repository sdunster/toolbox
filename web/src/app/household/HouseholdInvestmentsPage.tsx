import { Suspense, useState } from "react";
import { graphql } from "react-relay";
import { Link, useNavigate } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import type { HouseholdInvestmentsPageQuery } from "./__generated__/HouseholdInvestmentsPageQuery.graphql";
import { useRefresh } from "../../components/useRefresh";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { Button } from "../../components/ui/Button";
import { investmentsQuery } from "./pageQueries";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { localToday } from "../../lib/dates";
import { formatBps, ownersLabel } from "../../lib/householdPortfolio";
import { HouseholdHoldingForm } from "./HouseholdHoldingForm";
import {
  InvestmentWorkbookCard,
  PricesForm,
  ResidencyForm,
} from "./HouseholdInvestmentForms";
import { FigureTiles, Problems, Table } from "./investmentParts";
import { amount, link, muted, num, td } from "./investmentStyles";

// Some of these are read by the components and helpers they are handed to.
/* eslint-disable relay/unused-fields */
const householdInvestmentsPageQuery = graphql`
  query HouseholdInvestmentsPageQuery($instanceId: ID!) @throwOnFieldError {
    householdPortfolio(instanceId: $instanceId) {
      problems
      totals {
        costBaseCents
        investedCents
        marketValueCents
        unrealisedCents
        unrealisedTaxableCents
        realisedCents
        incomeCents
        totalReturnCents
        totalReturnBps
      }
      groups {
        ownerPersonIds
        figures {
          costBaseCents
          investedCents
          marketValueCents
          unrealisedCents
          totalReturnCents
          totalReturnBps
        }
      }
      holdings {
        id
        symbol
        name
        currency
        ownerPersonIds
        units
        unitPrice
        priceDate
        problems
        figures {
          costBaseCents
          investedCents
          marketValueCents
          unrealisedCents
          totalReturnCents
          totalReturnBps
        }
      }
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
      archived
    }
    householdAccounts(instanceId: $instanceId) {
      id
      name
    }
  }
`;
/* eslint-enable relay/unused-fields */

const HEADINGS = [
  "Holding",
  "#Units",
  "#Price",
  "#Paid",
  "#Cost base for tax",
  "#Market value",
  "#Unrealised gain",
  "#Total return",
  "#Return",
];

function Content({ instanceId }: { instanceId: string }) {
  const paths = useInstancePaths();
  const navigate = useNavigate();
  const [today] = useState(() => localToday());
  const [fetchKey, refresh] = useRefresh();
  const [open, setOpen] = useState<"holding" | "prices" | "residency" | null>(
    null,
  );
  const data = useRetryableLazyLoadQuery<HouseholdInvestmentsPageQuery>(
    householdInvestmentsPageQuery,
    investmentsQuery.variables({ instanceId }),
    { fetchKey, fetchPolicy: investmentsQuery.fetchPolicy },
  );
  const { holdings, groups, totals, problems } = data.householdPortfolio;
  const people = data.householdPeople;
  const names = new Map(people.map((p) => [p.id, p.name]));
  const close = () => setOpen(null);
  const saved = () => {
    close();
    refresh();
  };

  return (
    <div className="flex flex-col gap-8">
      <div>
        <h1 className="text-2xl font-semibold text-ink-strong">Investments</h1>
        <p className={muted}>
          Shares and funds, what they cost and what they have returned, in AUD.
        </p>
        <div className="mt-3 flex flex-wrap gap-3">
          <Button onClick={() => setOpen("holding")}>Add a holding</Button>
          {holdings.length > 0 && (
            <>
              <Button variant="secondary" onClick={() => setOpen("prices")}>
                Update prices
              </Button>
              <Button variant="secondary" onClick={() => setOpen("residency")}>
                Residency change
              </Button>
            </>
          )}
        </div>
      </div>

      {open === "holding" && (
        <HouseholdHoldingForm
          instanceId={instanceId}
          people={people.filter((p) => !p.archived)}
          accounts={data.householdAccounts}
          // Straight to it, to record the first purchase.
          onSaved={(id) => void navigate(paths.householdHolding(id))}
          onCancel={close}
        />
      )}
      {open === "prices" && (
        <PricesForm
          instanceId={instanceId}
          holdings={holdings}
          today={today}
          onSaved={saved}
          onCancel={close}
        />
      )}
      {open === "residency" && (
        <ResidencyForm
          instanceId={instanceId}
          people={people}
          holdings={holdings}
          today={today}
          onSaved={saved}
          onCancel={close}
        />
      )}

      {holdings.length === 0 ? (
        <p className={muted}>
          No holdings yet. Add one for each security and owner, then record what
          was bought.
        </p>
      ) : (
        <>
          <Problems
            problems={[
              ...problems,
              ...holdings.flatMap((h) =>
                h.problems.map((p) => `${h.symbol}: ${p}`),
              ),
            ]}
          />
          <section aria-label="Totals">
            <FigureTiles figures={totals} />
          </section>
          {groups.map((g) => {
            const owner = ownersLabel(g.ownerPersonIds, names);
            const key = g.ownerPersonIds.join();
            return (
              <section
                key={key}
                aria-label={owner}
                className="flex flex-col gap-3"
              >
                <h2 className="text-lg font-semibold text-ink-strong">
                  {owner}
                </h2>
                <Table headings={HEADINGS}>
                  {holdings
                    .filter((h) => h.ownerPersonIds.join() === key)
                    .map((h) => (
                      <tr key={h.id}>
                        <td className={td}>
                          <Link
                            to={paths.householdHolding(h.id)}
                            className={link}
                          >
                            {h.symbol}
                          </Link>{" "}
                          <span className="text-ink-muted">{h.name}</span>
                        </td>
                        <td className={num}>{h.units}</td>
                        <td className={num}>
                          {h.unitPrice ? (
                            <>
                              {h.unitPrice} {h.currency}
                              <span className="block text-xs text-ink-muted">
                                {h.priceDate}
                              </span>
                            </>
                          ) : (
                            "–"
                          )}
                        </td>
                        <td className={num}>
                          {amount(h.figures.investedCents)}
                        </td>
                        <td className={num}>
                          {amount(h.figures.costBaseCents)}
                        </td>
                        <td className={num}>
                          {amount(h.figures.marketValueCents)}
                        </td>
                        <td className={num}>
                          {amount(h.figures.unrealisedCents)}
                        </td>
                        <td className={num}>
                          {amount(h.figures.totalReturnCents)}
                        </td>
                        <td className={num}>
                          {formatBps(h.figures.totalReturnBps)}
                        </td>
                      </tr>
                    ))}
                  <tr className="font-semibold">
                    <td className={td} colSpan={3}>
                      Total
                    </td>
                    <td className={num}>{amount(g.figures.investedCents)}</td>
                    <td className={num}>{amount(g.figures.costBaseCents)}</td>
                    <td className={num}>
                      {amount(g.figures.marketValueCents)}
                    </td>
                    <td className={num}>{amount(g.figures.unrealisedCents)}</td>
                    <td className={num}>
                      {amount(g.figures.totalReturnCents)}
                    </td>
                    <td className={num}>
                      {formatBps(g.figures.totalReturnBps)}
                    </td>
                  </tr>
                </Table>
              </section>
            );
          })}
          <InvestmentWorkbookCard
            instanceId={instanceId}
            people={people.filter((p) =>
              holdings.some((h) => h.ownerPersonIds.includes(p.id)),
            )}
            today={today}
          />
        </>
      )}
    </div>
  );
}

/**
 * `/app/:slug/household/investments` — the household's shares and funds by who
 * owns them, with cost base, value and return; where holdings are added,
 * prices updated, a residency change recorded across a person's holdings,
 * and a tax year exported for the accountant.
 */
export function HouseholdInvestmentsPage() {
  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="see its investments">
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
