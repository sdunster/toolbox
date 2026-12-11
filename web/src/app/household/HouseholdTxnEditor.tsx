import { useMemo, useState, type ReactNode } from "react";
import { graphql, useMutation } from "react-relay";
import type {
  HouseholdTxnEditorMutation,
  HouseholdEnrichmentConfirmation,
} from "./__generated__/HouseholdTxnEditorMutation.graphql";
import { Button } from "../../components/ui/Button";
import { KIND_LABELS } from "../../lib/household";
import {
  buildConfirmation,
  formOf,
  type EditableTxn,
  type EditForm,
} from "../../lib/householdEdit";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import type { Names } from "./txnDetails";

const control =
  "w-full rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-ink";

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-xs text-ink-muted">
      {label}
      {children}
    </label>
  );
}

/** Options from an id → name map, sorted by name. */
function options(map: ReadonlyMap<string, string>) {
  return [...map.entries()]
    .sort((a, b) => a[1].localeCompare(b[1]))
    .map(([id, name]) => (
      <option key={id} value={id}>
        {name}
      </option>
    ));
}

/**
 * A form for one transaction's meaning — kind, category, merchant, who it
 * was for, event, tags, essential, business and spread — saved as the
 * person's own values (`confirmHouseholdEnrichment`). Saving also confirms
 * every value left as it was: the person has seen them all. Links, splits,
 * receipts and an exact AUD amount aren't edited here.
 */
export function HouseholdTxnEditor({
  instanceId,
  t,
  names,
  pinnedKind,
  onDone,
}: {
  instanceId: string;
  t: EditableTxn;
  names: Names;
  /** Why the kind can't change (a link fixes it), if it can't. */
  pinnedKind?: string | null;
  onDone: () => void;
}) {
  const [form, setForm] = useState<EditForm>(() => formOf(t));
  const [error, setError] = useState<string | null>(null);
  const [commit, saving] = useMutation<HouseholdTxnEditorMutation>(graphql`
    mutation HouseholdTxnEditorMutation(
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
  `);
  const set = (key: keyof EditForm) => (e: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [key]: e.target.value }));

  const categoryGroups = useMemo(() => {
    const groups = new Map<string, [string, string][]>();
    for (const [id, label] of names.category) {
      const [group, leaf] = label.includes(":")
        ? label.split(":").map((s) => s.trim())
        : [id.split(".")[0], label];
      groups.set(group, [...(groups.get(group) ?? []), [id, leaf]]);
    }
    return [...groups.entries()];
  }, [names.category]);

  const save = () => {
    const c = buildConfirmation(t, form);
    if (typeof c === "string") {
      setError(c);
      return;
    }
    setError(null);
    commit({
      variables: {
        instanceId,
        confirmations: [c as HouseholdEnrichmentConfirmation],
      },
      onCompleted: (_, errors) => {
        if (errors && errors.length > 0) {
          setError(errors.map((e) => e.message).join("; "));
        } else {
          onDone();
        }
      },
      onError: (e) =>
        setError(relayMutationErrorMessage(e, "The changes couldn’t be saved")),
    });
  };

  return (
    <form
      className="flex max-w-3xl flex-col gap-3"
      aria-label="Edit this transaction"
      onSubmit={(e) => {
        e.preventDefault();
        save();
      }}
    >
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        <Field label="Kind">
          <select
            value={form.kind}
            onChange={set("kind")}
            disabled={!!pinnedKind}
            title={pinnedKind ?? undefined}
            className={control}
          >
            <option value="">Not set</option>
            {Object.entries(KIND_LABELS).map(([k, label]) => (
              <option key={k} value={k}>
                {label}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Category">
          <select
            value={form.category}
            onChange={set("category")}
            className={control}
          >
            <option value="">Not set</option>
            {categoryGroups.map(([group, leaves]) => (
              <optgroup key={group} label={group}>
                {leaves.map(([id, leaf]) => (
                  <option key={id} value={id}>
                    {leaf}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
        </Field>
        <Field label="Merchant">
          <select
            value={form.merchantId}
            onChange={set("merchantId")}
            className={control}
          >
            <option value="">Not set</option>
            {options(names.merchant)}
          </select>
        </Field>
        <Field label="For">
          <select
            value={form.beneficiaryPersonId}
            onChange={set("beneficiaryPersonId")}
            className={control}
          >
            <option value="">The household</option>
            {options(names.person)}
          </select>
        </Field>
        <Field label="Event">
          <select
            value={form.eventId}
            onChange={set("eventId")}
            className={control}
          >
            <option value="">None</option>
            {options(names.event)}
          </select>
        </Field>
        <Field label="Tags">
          <input
            value={form.tags}
            onChange={set("tags")}
            placeholder="e.g. garden, no-receipt"
            className={control}
          />
        </Field>
        <Field label="Essential">
          <select
            value={form.essential}
            onChange={set("essential")}
            className={control}
          >
            <option value="">Not set</option>
            <option value="yes">Essential</option>
            <option value="no">Discretionary</option>
          </select>
        </Field>
        <Field label="Business">
          <select
            value={form.business}
            onChange={set("business")}
            className={control}
          >
            <option value="">Not set</option>
            <option value="yes">Business</option>
            <option value="no">Not business</option>
          </select>
        </Field>
        <div className="flex gap-2">
          <Field label="Spread from">
            <input
              type="date"
              value={form.spreadFrom}
              onChange={set("spreadFrom")}
              className={control}
            />
          </Field>
          <Field label="to">
            <input
              type="date"
              value={form.spreadTo}
              onChange={set("spreadTo")}
              className={control}
            />
          </Field>
        </div>
      </div>
      <p className="text-xs text-ink-muted">
        Saving makes every value here yours, confirmed — including the ones you
        leave as they are.
        {pinnedKind ? ` ${pinnedKind}` : ""}
      </p>
      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
      <div className="flex gap-2">
        <Button type="submit" disabled={saving}>
          {saving ? "Saving…" : "Save"}
        </Button>
        <Button type="button" variant="secondary" onClick={onDone}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
