import { Suspense, useState } from "react";
import { graphql, useMutation } from "react-relay";
import { Link, useNavigate, useParams } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import type { HouseholdHoldingPageQuery } from "./__generated__/HouseholdHoldingPageQuery.graphql";
import type { HouseholdHoldingPageAddMutation } from "./__generated__/HouseholdHoldingPageAddMutation.graphql";
import type { HouseholdHoldingPageUpdateMutation } from "./__generated__/HouseholdHoldingPageUpdateMutation.graphql";
import type { HouseholdHoldingPageRemoveMutation } from "./__generated__/HouseholdHoldingPageRemoveMutation.graphql";
import type { HouseholdHoldingPageDeleteMutation } from "./__generated__/HouseholdHoldingPageDeleteMutation.graphql";
import { useRefresh } from "../../components/useRefresh";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { Button } from "../../components/ui/Button";
import { holdingQuery } from "./pageQueries";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { localToday } from "../../lib/dates";
import { formatCents } from "../../lib/money";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import {
  emptyEventForm,
  EVENT_LABELS,
  eventFormOf,
  eventSummary,
  ownersLabel,
  TREATMENT_LABELS,
  type EventInput,
  type EventKind,
} from "../../lib/householdPortfolio";
import { HouseholdHoldingEventForm } from "./HouseholdHoldingEventForm";
import { HouseholdHoldingForm } from "./HouseholdHoldingForm";
import { FigureTiles, Problems, Table } from "./investmentParts";
import { amount, errorText, link, muted, num, td } from "./investmentStyles";

// Some of these are read by the components and helpers they are handed to.
/* eslint-disable relay/unused-fields */
const householdHoldingPageQuery = graphql`
  query HouseholdHoldingPageQuery($instanceId: ID!, $id: ID!)
  @throwOnFieldError {
    householdHolding(id: $id) {
      id
      symbol
      name
      currency
      ownerPersonIds
      accountId
      notes
      units
      unitPrice
      priceDate
      annualisedReturnBps
      problems
      figures {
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
      parcels {
        buyEventId
        bought
        units
        costBaseCents
        owners {
          personId
          acquired
          costBaseCents
          heldTwelveMonths
        }
      }
      gains {
        eventId
        personId
        date
        acquired
        units
        ownerCount
        proceedsCents
        costBaseCents
        gainCents
        treatment
      }
      events {
        id
        kind
        date
        units
        unitPrice
        amountCents
        feesCents
        parcels {
          buyEventId
          units
        }
        newUnits
        oldUnits
        personIds
        frankedCents
        frankingCreditCents
        taxWithheldCents
        fxRate
        note
      }
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
    }
    householdAccounts(instanceId: $instanceId, includeClosed: true) {
      id
      name
    }
  }
`;
/* eslint-enable relay/unused-fields */

const action = `${link} cursor-pointer text-sm`;

function Content({
  instanceId,
  holdingId,
}: {
  instanceId: string;
  holdingId: string;
}) {
  const paths = useInstancePaths();
  const navigate = useNavigate();
  const [fetchKey, refresh] = useRefresh();
  // Always from the API: a change to another holding (a residency change)
  // can move this one's figures.
  const data = useRetryableLazyLoadQuery<HouseholdHoldingPageQuery>(
    householdHoldingPageQuery,
    holdingQuery.variables({ instanceId, holdingId }),
    { fetchKey, fetchPolicy: holdingQuery.fetchPolicy },
  );
  /** Which form is open: a new entry, one being corrected, or the details. */
  const [open, setOpen] = useState<"new" | "details" | { edit: string } | null>(
    null,
  );
  const [removing, setRemoving] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [add, adding] = useMutation<HouseholdHoldingPageAddMutation>(graphql`
    mutation HouseholdHoldingPageAddMutation(
      $instanceId: ID!
      $holdingId: ID!
      $event: HouseholdHoldingEventInput!
    ) {
      addHouseholdHoldingEvents(
        instanceId: $instanceId
        events: [{ holdingId: $holdingId, event: $event }]
      ) {
        id
      }
    }
  `);
  const [update, updating] = useMutation<HouseholdHoldingPageUpdateMutation>(
    graphql`
      mutation HouseholdHoldingPageUpdateMutation(
        $holdingId: ID!
        $eventId: ID!
        $event: HouseholdHoldingEventInput!
      ) {
        updateHouseholdHoldingEvent(
          holdingId: $holdingId
          eventId: $eventId
          event: $event
        ) {
          id
        }
      }
    `,
  );
  const [remove, removePending] =
    useMutation<HouseholdHoldingPageRemoveMutation>(graphql`
      mutation HouseholdHoldingPageRemoveMutation(
        $holdingId: ID!
        $eventId: ID!
      ) {
        removeHouseholdHoldingEvent(holdingId: $holdingId, eventId: $eventId) {
          id
        }
      }
    `);
  const [deleteHolding, deleting] =
    useMutation<HouseholdHoldingPageDeleteMutation>(graphql`
      mutation HouseholdHoldingPageDeleteMutation($id: ID!) {
        deleteHouseholdHolding(id: $id)
      }
    `);

  const h = data.householdHolding;
  if (!h) return <p className={muted}>There is no such holding.</p>;

  const names = new Map(data.householdPeople.map((p) => [p.id, p.name]));
  const owners = h.ownerPersonIds.map((id) => ({
    id,
    name: names.get(id) ?? id,
  }));
  const account = data.householdAccounts.find((a) => a.id === h.accountId);

  const show = (what: typeof open) => {
    setError(null);
    setRemoving(null);
    setOpen(what);
  };
  const done = () => {
    show(null);
    refresh();
  };
  const failed = (err: unknown) =>
    setError(relayMutationErrorMessage(err, "Failed to save."));

  function saveEvent(event: EventInput) {
    setError(null);
    if (open !== null && typeof open === "object") {
      update({
        variables: { holdingId, eventId: open.edit, event },
        onCompleted: done,
        onError: failed,
      });
    } else {
      add({
        variables: { instanceId, holdingId, event },
        onCompleted: done,
        onError: failed,
      });
    }
  }

  const eventForm = (
    key: string,
    initial: ReturnType<typeof emptyEventForm>,
  ) => (
    <HouseholdHoldingEventForm
      key={key}
      initial={initial}
      currency={h.currency}
      owners={owners}
      parcels={h.parcels}
      editing={key !== "new"}
      saving={adding || updating}
      error={error}
      onSave={saveEvent}
      onCancel={() => show(null)}
    />
  );

  return (
    <div className="flex flex-col gap-8">
      <div>
        <p className={muted}>
          <Link to={paths.householdInvestments()} className={link}>
            Investments
          </Link>
        </p>
        <h1 className="text-2xl font-semibold text-ink-strong">
          {h.symbol} <span className="font-normal">{h.name}</span>
        </h1>
        <p className={muted}>
          {ownersLabel(h.ownerPersonIds, names)} · {h.units} units
          {h.unitPrice
            ? ` at ${h.unitPrice} ${h.currency} on ${h.priceDate}`
            : " · no price recorded"}
          {account ? ` · ${account.name}` : ""}
        </p>
        {h.notes && <p className={muted}>{h.notes}</p>}
        <div className="mt-3 flex flex-wrap gap-3">
          <Button onClick={() => show("new")}>Record an entry</Button>
          <Button variant="secondary" onClick={() => show("details")}>
            Edit details
          </Button>
          {h.events.length === 0 && (
            <Button
              variant="secondary"
              disabled={deleting}
              onClick={() =>
                deleteHolding({
                  variables: { id: h.id },
                  onCompleted: () =>
                    void navigate(paths.householdInvestments()),
                  onError: failed,
                })
              }
            >
              Delete
            </Button>
          )}
        </div>
      </div>

      {open === "new" && eventForm("new", emptyEventForm(localToday()))}
      {open === "details" && (
        <HouseholdHoldingForm
          instanceId={instanceId}
          people={data.householdPeople}
          accounts={data.householdAccounts}
          holding={h}
          locked={h.events.length > 0}
          onSaved={done}
          onCancel={() => show(null)}
        />
      )}
      {open === null && error && (
        <p role="alert" className={errorText}>
          {error}
        </p>
      )}

      <Problems problems={h.problems} />
      <section aria-label="Figures" className="flex flex-col gap-2">
        <FigureTiles
          figures={h.figures}
          annualisedBps={h.annualisedReturnBps}
        />
        <p className="text-xs text-ink-muted">In AUD.</p>
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">Parcels held</h2>
        {h.parcels.length === 0 ? (
          <p className={muted}>Nothing held.</p>
        ) : (
          <Table
            headings={[
              "Bought",
              "#Units",
              "#Cost base (AUD)",
              "Owner",
              "Acquired for tax",
              "#Owner’s cost base",
              "CGT discount",
            ]}
          >
            {h.parcels.flatMap((p) =>
              p.owners.map((o, i) => (
                <tr key={`${p.buyEventId}-${o.personId}`}>
                  <td className={td}>{i === 0 ? p.bought : ""}</td>
                  <td className={num}>{i === 0 ? p.units : ""}</td>
                  <td className={num}>
                    {i === 0 ? amount(p.costBaseCents) : ""}
                  </td>
                  <td className={td}>{names.get(o.personId) ?? o.personId}</td>
                  <td className={td}>{o.acquired}</td>
                  <td className={num}>{amount(o.costBaseCents)}</td>
                  <td className={td}>
                    {o.heldTwelveMonths ? "Held 12 months" : "Not yet"}
                  </td>
                </tr>
              )),
            )}
          </Table>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-lg font-semibold text-ink-strong">History</h2>
        {h.events.length === 0 ? (
          <p className={muted}>
            Nothing recorded yet. Start with the first purchase.
          </p>
        ) : (
          <Table headings={["Date", "What", "Details", "Note", "Change"]}>
            {[...h.events].reverse().map((e) =>
              open !== null &&
              typeof open === "object" &&
              open.edit === e.id ? (
                <tr key={e.id}>
                  <td colSpan={5} className="p-3">
                    {eventForm(e.id, eventFormOf(e))}
                  </td>
                </tr>
              ) : (
                <tr key={e.id}>
                  <td className={`${td} whitespace-nowrap`}>{e.date}</td>
                  <td className={td}>
                    {EVENT_LABELS[e.kind as EventKind] ?? e.kind}
                  </td>
                  <td className={td}>
                    {eventSummary(e, h.currency, names, formatCents)}
                    {e.fxRate ? `, at ${e.fxRate} ${h.currency} per AUD` : ""}
                  </td>
                  <td className={td}>{e.note}</td>
                  <td className={`${td} whitespace-nowrap`}>
                    {removing === e.id ? (
                      <span className="flex gap-3">
                        <button
                          type="button"
                          className={`${action} text-red-700 dark:text-red-400`}
                          disabled={removePending}
                          onClick={() =>
                            remove({
                              variables: { holdingId, eventId: e.id },
                              onCompleted: done,
                              onError: (err) => {
                                setRemoving(null);
                                failed(err);
                              },
                            })
                          }
                        >
                          Remove for good
                        </button>
                        <button
                          type="button"
                          className={action}
                          onClick={() => setRemoving(null)}
                        >
                          Keep
                        </button>
                      </span>
                    ) : (
                      <span className="flex gap-3">
                        <button
                          type="button"
                          className={action}
                          onClick={() => show({ edit: e.id })}
                        >
                          Edit
                        </button>
                        <button
                          type="button"
                          className={action}
                          onClick={() => {
                            show(null);
                            setRemoving(e.id);
                          }}
                        >
                          Remove
                        </button>
                      </span>
                    )}
                  </td>
                </tr>
              ),
            )}
          </Table>
        )}
      </section>

      {h.gains.length > 0 && (
        <section className="flex flex-col gap-3">
          <h2 className="text-lg font-semibold text-ink-strong">
            Capital gains and losses (AUD)
          </h2>
          <Table
            headings={[
              "Sold",
              "Acquired",
              "Owner",
              "#Units",
              "#Proceeds",
              "#Cost base",
              "#Gain",
              "Treatment",
            ]}
          >
            {h.gains.map((g, i) => (
              // One sale can have several rows per owner, one per parcel.
              <tr key={`${g.eventId}-${i}`}>
                <td className={td}>{g.date}</td>
                <td className={td}>{g.acquired}</td>
                <td className={td}>{names.get(g.personId) ?? g.personId}</td>
                <td className={num}>
                  {g.ownerCount > 1 ? `1/${g.ownerCount} of ` : ""}
                  {g.units}
                </td>
                <td className={num}>{amount(g.proceedsCents)}</td>
                <td className={num}>{amount(g.costBaseCents)}</td>
                <td className={num}>{amount(g.gainCents)}</td>
                <td className={td}>
                  {TREATMENT_LABELS[g.treatment] ?? g.treatment}
                </td>
              </tr>
            ))}
          </Table>
        </section>
      )}
    </div>
  );
}

/**
 * `/app/:slug/household/investments/:holdingId` — one holding: what it cost and
 * returned, the parcels left with each owner's cost base, and its history,
 * where entries (buys, sales, splits, residency changes…) are recorded,
 * corrected and removed. Every figure is worked out by the API from that
 * history.
 */
export function HouseholdHoldingPage() {
  const { holdingId } = useParams();
  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="see its investments">
      {(instance) => (
        <RelayErrorBoundary canRetry>
          <Suspense fallback={<LoadingIndicator />}>
            <Content
              key={`${instance.id}:${holdingId}`}
              instanceId={instance.id}
              holdingId={holdingId ?? ""}
            />
          </Suspense>
        </RelayErrorBoundary>
      )}
    </RequireInstanceKind>
  );
}
