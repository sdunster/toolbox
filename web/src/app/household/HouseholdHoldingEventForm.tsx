import { useState } from "react";
import { Button } from "../../components/ui/Button";
import { FormField } from "../../components/ui/FormField";
import { inputBase } from "../../components/ui/inputStyles";
import TextInput from "../../components/ui/TextInput";
import {
  buildEvent,
  EVENT_HELP,
  EVENT_KINDS,
  EVENT_LABELS,
  type EventForm,
  type EventInput,
  type EventKind,
} from "../../lib/householdPortfolio";
import { errorText } from "./investmentStyles";

/** The text fields, by which kinds show them. */
type TextField = Exclude<
  keyof EventForm,
  "kind" | "date" | "personId" | "parcels" | "chooseParcels"
>;

/**
 * One entry in a holding's history, new or being corrected. Shows only the
 * fields the chosen kind uses; `onSave` gets the API's input, and any
 * refusal comes back through `error`.
 */
export function HouseholdHoldingEventForm({
  initial,
  currency,
  owners,
  parcels,
  editing = false,
  saving,
  error,
  onSave,
  onCancel,
}: {
  initial: EventForm;
  currency: string;
  owners: readonly { readonly id: string; readonly name: string }[];
  /** What a sale can be taken from. */
  parcels: readonly {
    readonly buyEventId: string;
    readonly bought: string;
    readonly units: string;
  }[];
  editing?: boolean;
  saving: boolean;
  error: string | null;
  onSave: (event: EventInput) => void;
  onCancel: () => void;
}) {
  const [form, setForm] = useState(initial);
  const [problem, setProblem] = useState<string | null>(null);
  const set = (change: Partial<EventForm>) =>
    setForm((f) => ({ ...f, ...change }));
  const { kind } = form;
  const trade = kind === "BUY" || kind === "SELL";
  const residency = kind === "BECAME_RESIDENT" || kind === "CEASED_RESIDENT";
  // A sale being corrected may name parcels it used up itself, which are no
  // longer among those left.
  const choices = [
    ...parcels.map((p) => ({
      id: p.buyEventId,
      label: `Bought ${p.bought} (${p.units} left)`,
    })),
    ...Object.keys(form.parcels)
      .filter((id) => !parcels.some((p) => p.buyEventId === id))
      .map((id) => ({ id, label: "A parcel since sold" })),
  ];

  const field = (name: TextField, label: string, placeholder?: string) => (
    <FormField label={label} htmlFor={`event-${name}`}>
      <TextInput
        id={`event-${name}`}
        value={form[name]}
        placeholder={placeholder}
        inputMode={name === "note" ? undefined : "decimal"}
        onChange={(e) => set({ [name]: e.target.value })}
      />
    </FormField>
  );

  return (
    <form
      aria-label={editing ? "Edit entry" : "Record an entry"}
      className="flex flex-col gap-4 rounded-lg border border-line bg-surface-raised p-4"
      onSubmit={(e) => {
        e.preventDefault();
        const event = buildEvent(form);
        setProblem(typeof event === "string" ? event : null);
        if (typeof event !== "string") onSave(event);
      }}
    >
      <div className="grid gap-4 sm:grid-cols-3">
        <FormField label="What happened" htmlFor="event-kind">
          <select
            id="event-kind"
            className={inputBase}
            value={kind}
            onChange={(e) => set({ kind: e.target.value as EventKind })}
          >
            {EVENT_KINDS.map((k) => (
              <option key={k} value={k}>
                {EVENT_LABELS[k]}
              </option>
            ))}
          </select>
        </FormField>
        <FormField label="Date" htmlFor="event-date">
          <TextInput
            id="event-date"
            type="date"
            value={form.date}
            onChange={(e) => set({ date: e.target.value })}
          />
        </FormField>
        {trade && field("units", "Units")}
        {trade && field("unitPrice", `Price per unit (${currency})`)}
        {trade && field("amount", `Or total before brokerage (${currency})`)}
        {trade && field("fees", `Brokerage (${currency})`, "0.00")}
        {kind === "SPLIT" && (
          <>
            {field("newUnits", "New units", "4")}
            {field("oldUnits", "For every old", "1")}
            {field("units", "Units afterwards (only if rounded)")}
          </>
        )}
        {residency && field("unitPrice", `Market value per unit (${currency})`)}
        {residency && owners.length > 1 && (
          <FormField label="Whose residency" htmlFor="event-person">
            <select
              id="event-person"
              className={inputBase}
              value={form.personId}
              onChange={(e) => set({ personId: e.target.value })}
            >
              <option value="">Every owner’s</option>
              {owners.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </FormField>
        )}
        {(kind === "DIVIDEND" ||
          kind === "RETURN_OF_CAPITAL" ||
          kind === "COST_BASE_ADJUSTMENT") &&
          field("amount", `Amount (${currency})`)}
        {kind === "DIVIDEND" && (
          <>
            {field("franked", "Franked part", "0.00")}
            {field("credit", "Franking credit", "0.00")}
            {field("withheld", "Tax withheld", "0.00")}
          </>
        )}
        {currency !== "AUD" &&
          kind !== "SPLIT" &&
          field("fxRate", `${currency} per 1 AUD (blank: look it up)`)}
        <div className="sm:col-span-2">{field("note", "Note (optional)")}</div>
      </div>
      {kind === "SELL" && choices.length > 0 && (
        <div className="flex flex-col gap-3">
          <label className="flex items-center gap-2 text-sm text-ink">
            <input
              type="checkbox"
              checked={form.chooseParcels}
              onChange={(e) => set({ chooseParcels: e.target.checked })}
            />
            Choose which parcels were sold
          </label>
          {form.chooseParcels && (
            <div className="grid gap-4 sm:grid-cols-3">
              {choices.map((p) => (
                <FormField
                  key={p.id}
                  label={p.label}
                  htmlFor={`event-parcel-${p.id}`}
                >
                  <TextInput
                    id={`event-parcel-${p.id}`}
                    inputMode="decimal"
                    placeholder="0"
                    value={form.parcels[p.id] ?? ""}
                    onChange={(e) =>
                      set({
                        parcels: { ...form.parcels, [p.id]: e.target.value },
                      })
                    }
                  />
                </FormField>
              ))}
            </div>
          )}
        </div>
      )}
      <p className="text-xs text-ink-muted">{EVENT_HELP[kind]}</p>
      {(problem ?? error) && (
        <p role="alert" className={errorText}>
          {problem ?? error}
        </p>
      )}
      <div className="flex gap-3">
        <Button type="submit" disabled={saving}>
          {saving ? "Saving…" : editing ? "Save entry" : "Record"}
        </Button>
        <Button variant="secondary" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
