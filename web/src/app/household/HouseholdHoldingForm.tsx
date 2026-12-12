import { useState } from "react";
import { graphql, useMutation } from "react-relay";
import type { HouseholdHoldingFormCreateMutation } from "./__generated__/HouseholdHoldingFormCreateMutation.graphql";
import type { HouseholdHoldingFormUpdateMutation } from "./__generated__/HouseholdHoldingFormUpdateMutation.graphql";
import { Button } from "../../components/ui/Button";
import { FormField } from "../../components/ui/FormField";
import { inputBase } from "../../components/ui/inputStyles";
import TextInput from "../../components/ui/TextInput";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import { errorText } from "./investmentStyles";

export interface HoldingDetails {
  readonly id: string;
  readonly symbol: string;
  readonly name: string;
  readonly currency: string;
  readonly ownerPersonIds: readonly string[];
  readonly accountId?: string | null;
  readonly notes?: string | null;
}

/**
 * Add a holding, or change one's details. Owners and currency are fixed
 * once it has a history (`locked`): every figure is worked out from them.
 */
export function HouseholdHoldingForm({
  instanceId,
  people,
  accounts,
  holding,
  locked = false,
  onSaved,
  onCancel,
}: {
  instanceId: string;
  people: readonly { readonly id: string; readonly name: string }[];
  accounts: readonly { readonly id: string; readonly name: string }[];
  holding?: HoldingDetails;
  locked?: boolean;
  onSaved: (id: string) => void;
  onCancel: () => void;
}) {
  const [symbol, setSymbol] = useState(holding?.symbol ?? "");
  const [name, setName] = useState(holding?.name ?? "");
  const [currency, setCurrency] = useState(holding?.currency ?? "AUD");
  const [owners, setOwners] = useState<readonly string[]>(
    holding?.ownerPersonIds ?? (people.length === 1 ? [people[0].id] : []),
  );
  const [accountId, setAccountId] = useState(holding?.accountId ?? "");
  const [notes, setNotes] = useState(holding?.notes ?? "");
  const [error, setError] = useState<string | null>(null);
  const [create, creating] = useMutation<HouseholdHoldingFormCreateMutation>(
    graphql`
      mutation HouseholdHoldingFormCreateMutation(
        $instanceId: ID!
        $input: HouseholdHoldingInput!
      ) {
        createHouseholdHolding(instanceId: $instanceId, input: $input) {
          id
        }
      }
    `,
  );
  const [update, updating] = useMutation<HouseholdHoldingFormUpdateMutation>(
    graphql`
      mutation HouseholdHoldingFormUpdateMutation(
        $id: ID!
        $input: HouseholdHoldingInput!
      ) {
        updateHouseholdHolding(id: $id, input: $input) {
          id
          symbol
          name
          currency
          ownerPersonIds
          accountId
          notes
          unitPrice
          priceDate
        }
      }
    `,
  );
  const saving = creating || updating;

  function save() {
    setError(null);
    if (owners.length === 0) {
      setError("Choose who owns it");
      return;
    }
    const input = {
      symbol,
      name,
      currency,
      ownerPersonIds: owners,
      accountId: accountId || null,
      notes: notes || null,
    };
    const onError = (err: unknown) =>
      setError(relayMutationErrorMessage(err, "Failed to save the holding."));
    if (holding) {
      update({
        variables: { id: holding.id, input },
        onCompleted: (d) => onSaved(d.updateHouseholdHolding.id),
        onError,
      });
    } else {
      create({
        variables: { instanceId, input },
        onCompleted: (d) => onSaved(d.createHouseholdHolding.id),
        onError,
      });
    }
  }

  return (
    <form
      aria-label={holding ? "Edit holding" : "Add a holding"}
      className="flex flex-col gap-4 rounded-lg border border-line bg-surface-raised p-4"
      onSubmit={(e) => {
        e.preventDefault();
        save();
      }}
    >
      <div className="grid gap-4 sm:grid-cols-4">
        <FormField label="Symbol" htmlFor="holding-symbol">
          <TextInput
            id="holding-symbol"
            value={symbol}
            placeholder="VAS.AX"
            onChange={(e) => setSymbol(e.target.value)}
          />
        </FormField>
        <div className="sm:col-span-2">
          <FormField label="Name" htmlFor="holding-name">
            <TextInput
              id="holding-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </FormField>
        </div>
        <FormField label="Currency" htmlFor="holding-currency">
          <TextInput
            id="holding-currency"
            value={currency}
            maxLength={3}
            disabled={locked}
            onChange={(e) => setCurrency(e.target.value.toUpperCase())}
          />
        </FormField>
      </div>
      <fieldset disabled={locked}>
        <legend className="text-sm font-medium text-ink">Owned by</legend>
        <div className="mt-1.5 flex flex-wrap gap-4">
          {people.map((p) => (
            <label
              key={p.id}
              className="flex items-center gap-2 text-sm text-ink"
            >
              <input
                type="checkbox"
                checked={owners.includes(p.id)}
                onChange={(e) =>
                  setOwners((o) =>
                    e.target.checked
                      ? [...o, p.id]
                      : o.filter((id) => id !== p.id),
                  )
                }
              />
              {p.name}
            </label>
          ))}
        </div>
        <p className="mt-1.5 text-xs text-ink-muted">
          {locked
            ? "Owners and currency can’t change once a holding has a history."
            : "Choose more than one for a joint holding, owned in equal shares."}
        </p>
      </fieldset>
      <div className="grid gap-4 sm:grid-cols-2">
        <FormField label="Held in (optional)" htmlFor="holding-account">
          <select
            id="holding-account"
            className={inputBase}
            value={accountId}
            onChange={(e) => setAccountId(e.target.value)}
          >
            <option value="">No account</option>
            {accounts.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name}
              </option>
            ))}
          </select>
        </FormField>
        <FormField label="Notes (optional)" htmlFor="holding-notes">
          <TextInput
            id="holding-notes"
            value={notes}
            onChange={(e) => setNotes(e.target.value)}
          />
        </FormField>
      </div>
      {error && (
        <p role="alert" className={errorText}>
          {error}
        </p>
      )}
      <div className="flex gap-3">
        <Button type="submit" disabled={saving}>
          {saving ? "Saving…" : holding ? "Save" : "Add holding"}
        </Button>
        <Button variant="secondary" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
