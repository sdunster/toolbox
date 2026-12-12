import { useState } from "react";
import { graphql, useMutation } from "react-relay";
import type { HouseholdInvestmentFormsPricesMutation } from "./__generated__/HouseholdInvestmentFormsPricesMutation.graphql";
import type { HouseholdInvestmentFormsResidencyMutation } from "./__generated__/HouseholdInvestmentFormsResidencyMutation.graphql";
import type { HouseholdInvestmentFormsWorkbookMutation } from "./__generated__/HouseholdInvestmentFormsWorkbookMutation.graphql";
import { Button } from "../../components/ui/Button";
import { Card } from "../../components/ui/Card";
import { FormField } from "../../components/ui/FormField";
import { inputBase } from "../../components/ui/inputStyles";
import TextInput from "../../components/ui/TextInput";
import { formatFinancialYear } from "../../lib/expenses";
import { workbookYears } from "../../lib/periods";
import { ownersLabel } from "../../lib/householdPortfolio";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import { errorText, muted } from "./investmentStyles";

/** The portfolio page's forms that concern several holdings at once. */

interface Person {
  readonly id: string;
  readonly name: string;
}

export interface FormHolding {
  readonly id: string;
  readonly symbol: string;
  readonly currency: string;
  readonly units: string;
  readonly unitPrice?: string | null;
  readonly ownerPersonIds: readonly string[];
}

const formClass =
  "flex flex-col gap-4 rounded-lg border border-line bg-surface-raised p-4";

/** Today's prices, one field per symbol still held. */
export function PricesForm({
  instanceId,
  holdings,
  today,
  onSaved,
  onCancel,
}: {
  instanceId: string;
  holdings: readonly FormHolding[];
  today: string;
  onSaved: () => void;
  onCancel: () => void;
}) {
  const symbols = [
    ...new Map(
      holdings.filter((h) => h.units !== "0").map((h) => [h.symbol, h]),
    ).values(),
  ];
  const [date, setDate] = useState(today);
  const [prices, setPrices] = useState<Readonly<Record<string, string>>>({});
  const [error, setError] = useState<string | null>(null);
  const [commit, saving] = useMutation<HouseholdInvestmentFormsPricesMutation>(
    graphql`
      mutation HouseholdInvestmentFormsPricesMutation(
        $instanceId: ID!
        $prices: [HouseholdPriceInput!]!
      ) {
        setHouseholdPrices(instanceId: $instanceId, prices: $prices) {
          id
        }
      }
    `,
  );

  return (
    <form
      aria-label="Update prices"
      className={formClass}
      onSubmit={(e) => {
        e.preventDefault();
        const entered = Object.entries(prices)
          .filter(([, unitPrice]) => unitPrice.trim() !== "")
          .map(([symbol, unitPrice]) => ({
            symbol,
            date,
            unitPrice: unitPrice.trim(),
          }));
        if (entered.length === 0) {
          setError("Enter at least one price");
          return;
        }
        setError(null);
        commit({
          variables: { instanceId, prices: entered },
          onCompleted: onSaved,
          onError: (err) =>
            setError(
              relayMutationErrorMessage(err, "Failed to save the prices."),
            ),
        });
      }}
    >
      <div className="grid gap-4 sm:grid-cols-4">
        <FormField label="Prices as of" htmlFor="prices-date">
          <TextInput
            id="prices-date"
            type="date"
            value={date}
            onChange={(e) => setDate(e.target.value)}
          />
        </FormField>
        {symbols.map((h) => (
          <FormField
            key={h.symbol}
            label={`${h.symbol} (${h.currency})`}
            htmlFor={`price-${h.symbol}`}
          >
            <TextInput
              id={`price-${h.symbol}`}
              inputMode="decimal"
              placeholder={h.unitPrice ?? ""}
              value={prices[h.symbol] ?? ""}
              onChange={(e) =>
                setPrices((p) => ({ ...p, [h.symbol]: e.target.value }))
              }
            />
          </FormField>
        ))}
      </div>
      <p className={muted}>
        Toolbox doesn’t fetch prices. A symbol left blank keeps the price it
        has.
      </p>
      {error && (
        <p role="alert" className={errorText}>
          {error}
        </p>
      )}
      <div className="flex gap-3">
        <Button type="submit" disabled={saving}>
          {saving ? "Saving…" : "Save prices"}
        </Button>
        <Button variant="secondary" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

/**
 * One person's change of tax residency, recorded on every holding of theirs
 * in one go: it resets them all on the same day, each to its own market
 * value.
 */
export function ResidencyForm({
  instanceId,
  people,
  holdings,
  today,
  onSaved,
  onCancel,
}: {
  instanceId: string;
  people: readonly Person[];
  holdings: readonly FormHolding[];
  today: string;
  onSaved: () => void;
  onCancel: () => void;
}) {
  const owners = people.filter((p) =>
    holdings.some((h) => h.ownerPersonIds.includes(p.id)),
  );
  const names = new Map(people.map((p) => [p.id, p.name]));
  const [personId, setPersonId] = useState(
    owners.length === 1 ? owners[0].id : "",
  );
  const [kind, setKind] = useState<"BECAME_RESIDENT" | "CEASED_RESIDENT">(
    "BECAME_RESIDENT",
  );
  const [date, setDate] = useState(today);
  const [values, setValues] = useState<Readonly<Record<string, string>>>({});
  /** By currency; only needed for a day no rate is loaded for. */
  const [rates, setRates] = useState<Readonly<Record<string, string>>>({});
  const [error, setError] = useState<string | null>(null);
  const [commit, saving] =
    useMutation<HouseholdInvestmentFormsResidencyMutation>(graphql`
      mutation HouseholdInvestmentFormsResidencyMutation(
        $instanceId: ID!
        $events: [HouseholdNewHoldingEventInput!]!
      ) {
        addHouseholdHoldingEvents(instanceId: $instanceId, events: $events) {
          id
        }
      }
    `);
  const theirs = holdings.filter((h) => h.ownerPersonIds.includes(personId));
  const currencies = [...new Set(theirs.map((h) => h.currency))].filter(
    (c) => c !== "AUD",
  );

  return (
    <form
      aria-label="Record a residency change"
      className={formClass}
      onSubmit={(e) => {
        e.preventDefault();
        const events = theirs.flatMap((h) => {
          const unitPrice = (values[h.id] ?? "").trim();
          return unitPrice === ""
            ? []
            : [
                {
                  holdingId: h.id,
                  event: {
                    kind,
                    date,
                    unitPrice,
                    personIds: [personId],
                    fxRate:
                      h.currency === "AUD"
                        ? null
                        : (rates[h.currency] ?? "").trim() || null,
                  },
                },
              ];
        });
        if (events.length === 0) {
          setError("Enter the market value of at least one holding");
          return;
        }
        setError(null);
        commit({
          variables: { instanceId, events },
          onCompleted: onSaved,
          onError: (err) =>
            setError(
              relayMutationErrorMessage(err, "Failed to record the change."),
            ),
        });
      }}
    >
      <div className="grid gap-4 sm:grid-cols-3">
        <FormField label="Who" htmlFor="residency-person">
          <select
            id="residency-person"
            className={inputBase}
            value={personId}
            onChange={(e) => setPersonId(e.target.value)}
          >
            <option value="">Choose a person</option>
            {owners.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </FormField>
        <FormField label="What changed" htmlFor="residency-kind">
          <select
            id="residency-kind"
            className={inputBase}
            value={kind}
            onChange={(e) => setKind(e.target.value as typeof kind)}
          >
            <option value="BECAME_RESIDENT">
              Became an Australian tax resident
            </option>
            <option value="CEASED_RESIDENT">
              Stopped being an Australian tax resident
            </option>
          </select>
        </FormField>
        <FormField label="On" htmlFor="residency-date">
          <TextInput
            id="residency-date"
            type="date"
            value={date}
            onChange={(e) => setDate(e.target.value)}
          />
        </FormField>
      </div>
      {theirs.length > 0 && (
        <fieldset>
          <legend className="mb-2 text-sm font-medium text-ink">
            Market value of one unit on that day
          </legend>
          <div className="grid gap-4 sm:grid-cols-4">
            {theirs.map((h) => (
              <FormField
                key={h.id}
                label={`${h.symbol} (${h.currency})${
                  h.ownerPersonIds.length > 1
                    ? `, ${ownersLabel(h.ownerPersonIds, names)}`
                    : ""
                }`}
                htmlFor={`residency-${h.id}`}
              >
                <TextInput
                  id={`residency-${h.id}`}
                  inputMode="decimal"
                  value={values[h.id] ?? ""}
                  onChange={(e) =>
                    setValues((v) => ({ ...v, [h.id]: e.target.value }))
                  }
                />
              </FormField>
            ))}
            {currencies.map((c) => (
              <FormField
                key={c}
                label={`${c} per 1 AUD (blank: look it up)`}
                htmlFor={`residency-rate-${c}`}
              >
                <TextInput
                  id={`residency-rate-${c}`}
                  inputMode="decimal"
                  value={rates[c] ?? ""}
                  onChange={(e) =>
                    setRates((r) => ({ ...r, [c]: e.target.value }))
                  }
                />
              </FormField>
            ))}
          </div>
        </fieldset>
      )}
      <p className={muted}>
        {kind === "BECAME_RESIDENT"
          ? "Each holding’s cost base is reset to its market value on this day, and it counts as acquired then."
          : "Counts as a sale of each holding at its market value on this day. If you chose to disregard those gains, don’t record this: ask your accountant."}{" "}
        Leave a holding blank if it wasn’t owned that day.
      </p>
      {error && (
        <p role="alert" className={errorText}>
          {error}
        </p>
      )}
      <div className="flex gap-3">
        <Button type="submit" disabled={saving}>
          {saving ? "Saving…" : "Record"}
        </Button>
        <Button variant="secondary" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

/** One financial year as an `.xlsx` for the accountant. */
export function InvestmentWorkbookCard({
  instanceId,
  people,
  today,
}: {
  instanceId: string;
  people: readonly Person[];
  today: string;
}) {
  const { years, defaultYear } = workbookYears(today);
  const [year, setYear] = useState(defaultYear);
  const [personId, setPersonId] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [commit, pending] =
    useMutation<HouseholdInvestmentFormsWorkbookMutation>(graphql`
      mutation HouseholdInvestmentFormsWorkbookMutation(
        $instanceId: ID!
        $financialYear: Int!
        $personId: ID
      ) {
        downloadHouseholdInvestmentWorkbook(
          instanceId: $instanceId
          financialYear: $financialYear
          personId: $personId
        )
      }
    `);

  return (
    <Card>
      <h2 className="mb-4 text-sm font-semibold tracking-wide text-ink-muted uppercase">
        Tax year export
      </h2>
      <p className="mb-3 text-sm text-ink-muted">
        A spreadsheet for your accountant: each person’s capital gains, losses,
        discount, dividends and franking credits for an Australian financial
        year, with every sale and the cost bases at 30 June behind them. A
        guide, not tax advice.
      </p>
      <div className="flex flex-wrap items-end gap-4">
        <div className="w-40">
          <FormField label="Financial year" htmlFor="investment-year">
            <select
              id="investment-year"
              className={inputBase}
              value={year}
              onChange={(e) => setYear(Number(e.target.value))}
            >
              {years.map((y) => (
                <option key={y} value={y}>
                  FY {formatFinancialYear(y)}
                </option>
              ))}
            </select>
          </FormField>
        </div>
        <div className="w-48">
          <FormField label="For" htmlFor="investment-person">
            <select
              id="investment-person"
              className={inputBase}
              value={personId}
              onChange={(e) => setPersonId(e.target.value)}
            >
              <option value="">Everyone</option>
              {people.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </FormField>
        </div>
        <Button
          disabled={pending}
          onClick={() => {
            setError(null);
            commit({
              variables: {
                instanceId,
                financialYear: year,
                personId: personId || null,
              },
              onCompleted: (d) =>
                window.location.assign(d.downloadHouseholdInvestmentWorkbook),
              onError: (err) =>
                setError(
                  relayMutationErrorMessage(
                    err,
                    "Failed to prepare the workbook.",
                  ),
                ),
            });
          }}
        >
          {pending ? "Preparing workbook…" : "Download workbook (.xlsx)"}
        </Button>
      </div>
      {error && (
        <p role="alert" className={`mt-2 ${errorText}`}>
          {error}
        </p>
      )}
    </Card>
  );
}
