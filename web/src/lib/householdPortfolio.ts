/**
 * The household investments pages' forms and labels. Every figure — units
 * left, cost base, gains, returns — is the API's; this only reads what was
 * typed and says how things are called.
 */

import { centsToInput, parsePriceToCents } from "./money";

export const EVENT_KINDS = [
  "BUY",
  "SELL",
  "DIVIDEND",
  "SPLIT",
  "BECAME_RESIDENT",
  "CEASED_RESIDENT",
  "RETURN_OF_CAPITAL",
  "COST_BASE_ADJUSTMENT",
] as const;
export type EventKind = (typeof EVENT_KINDS)[number];

export const EVENT_LABELS: Record<EventKind, string> = {
  BUY: "Buy",
  SELL: "Sale",
  DIVIDEND: "Dividend",
  SPLIT: "Split or consolidation",
  BECAME_RESIDENT: "Became an Australian tax resident",
  CEASED_RESIDENT: "Stopped being an Australian tax resident",
  RETURN_OF_CAPITAL: "Return of capital",
  COST_BASE_ADJUSTMENT: "Cost base adjustment",
};

/** Said under the form once a kind is chosen. */
export const EVENT_HELP: Record<EventKind, string> = {
  BUY: "Use the contract date, not settlement. Shares from a dividend reinvestment plan are a buy too.",
  SELL: "Use the contract date, not settlement. The oldest parcels are sold first unless you choose.",
  DIVIDEND: "The amount before any tax withheld, without the franking credit.",
  SPLIT: "Units change; the cost base and purchase dates don’t.",
  BECAME_RESIDENT:
    "Resets the cost base to the market value on this day, and counts the holding as acquired on it.",
  CEASED_RESIDENT:
    "Counts as a sale at market value on this day. If you chose to disregard that gain, don’t record this: ask your accountant.",
  RETURN_OF_CAPITAL: "Cash paid out of capital. Lowers the cost base.",
  COST_BASE_ADJUSTMENT:
    "A change with no cash, such as the AMIT amount on a fund’s annual tax statement. Use a minus sign to lower the cost base.",
};

export const TREATMENT_LABELS: Record<string, string> = {
  DISCOUNT: "Held 12 months",
  NO_DISCOUNT: "Held under 12 months",
  LOSS: "Loss",
  FOREIGN_RESIDENT: "Foreign resident, not counted",
};

/** `/app/household/investments/{id}` */
export function holdingPath(id: string): string {
  return `/app/household/investments/${encodeURIComponent(id)}`;
}

/** Basis points as a percentage: `1234` → `"12.3%"`. */
export function formatBps(bps: number | null | undefined): string {
  return bps == null ? "–" : `${(bps / 100).toFixed(1)}%`;
}

/** "Sam", or "Rae & Sam (joint)". */
export function ownersLabel(
  ids: readonly string[],
  names: ReadonlyMap<string, string>,
): string {
  const people = ids.map((id) => names.get(id) ?? id).sort();
  return people.length > 1 ? `${people.join(" & ")} (joint)` : people.join("");
}

/** One entry being typed. Everything is text until it is saved. */
export interface EventForm {
  kind: EventKind;
  date: string;
  units: string;
  unitPrice: string;
  amount: string;
  fees: string;
  newUnits: string;
  oldUnits: string;
  /** Whose residency changed; empty means every owner's. */
  personId: string;
  franked: string;
  credit: string;
  withheld: string;
  fxRate: string;
  note: string;
  /** Units sold by buy entry id; only used while `chooseParcels`. */
  parcels: Readonly<Record<string, string>>;
  chooseParcels: boolean;
}

export function emptyEventForm(date: string): EventForm {
  return {
    kind: "BUY",
    date,
    units: "",
    unitPrice: "",
    amount: "",
    fees: "",
    newUnits: "",
    oldUnits: "1",
    personId: "",
    franked: "",
    credit: "",
    withheld: "",
    fxRate: "",
    note: "",
    parcels: {},
    chooseParcels: false,
  };
}

/** An entry as the API returns it. */
export interface RecordedEvent {
  readonly kind: string;
  readonly date: string;
  readonly units?: string | null;
  readonly unitPrice?: string | null;
  readonly amountCents?: number | null;
  readonly feesCents?: number | null;
  readonly newUnits?: number | null;
  readonly oldUnits?: number | null;
  readonly personIds: readonly string[];
  readonly parcels: readonly {
    readonly buyEventId: string;
    readonly units: string;
  }[];
  readonly frankedCents?: number | null;
  readonly frankingCreditCents?: number | null;
  readonly taxWithheldCents?: number | null;
  readonly fxRate?: string | null;
  readonly note?: string | null;
}

const cents = (c: number | null | undefined) => {
  if (c == null || c === 0) return "";
  return c < 0 ? `-${centsToInput(-c)}` : centsToInput(c);
};

/** The form that would record `e` again. */
export function eventFormOf(e: RecordedEvent): EventForm {
  return {
    ...emptyEventForm(e.date),
    kind: e.kind as EventKind,
    units: e.units ?? "",
    unitPrice: e.unitPrice ?? "",
    amount: cents(e.amountCents),
    fees: cents(e.feesCents),
    newUnits: e.newUnits == null ? "" : String(e.newUnits),
    oldUnits: e.oldUnits == null ? "1" : String(e.oldUnits),
    personId: e.personIds.length === 1 ? e.personIds[0] : "",
    franked: cents(e.frankedCents),
    credit: cents(e.frankingCreditCents),
    withheld: cents(e.taxWithheldCents),
    fxRate: e.fxRate ?? "",
    note: e.note ?? "",
    parcels: Object.fromEntries(e.parcels.map((p) => [p.buyEventId, p.units])),
    chooseParcels: e.parcels.length > 0,
  };
}

/** `HouseholdHoldingEventInput`, as far as a form fills it. */
export interface EventInput {
  kind: EventKind;
  date: string;
  units?: string;
  unitPrice?: string;
  amountCents?: number;
  feesCents?: number;
  parcels?: { buyEventId: string; units: string }[];
  newUnits?: number;
  oldUnits?: number;
  personIds?: string[];
  frankedCents?: number;
  frankingCreditCents?: number;
  taxWithheldCents?: number;
  fxRate?: string;
  note?: string;
}

/**
 * What to send for a form, or what is wrong with it. Only the fields its
 * kind uses are read, so something typed before changing the kind is left
 * behind. The API does the real checking.
 */
export function buildEvent(f: EventForm): EventInput | string {
  if (!f.date) return "Choose a date";
  const out: EventInput = { kind: f.kind, date: f.date };
  let problem: string | null = null;
  const money = (text: string, label: string, signed = false) => {
    const t = text.trim();
    if (t === "") return undefined;
    const negative = signed && /^[-−]/.test(t);
    const value = parsePriceToCents(negative ? t.slice(1) : t);
    if (value == null) {
      problem ??= `${label} isn’t a valid amount`;
      return undefined;
    }
    return negative ? -value : value;
  };

  switch (f.kind) {
    case "BUY":
    case "SELL": {
      if (!f.units.trim()) return "Enter how many units";
      out.units = f.units.trim();
      const price = f.unitPrice.trim();
      const amount = money(f.amount, "The total");
      if (price && amount != null) {
        return "Enter the price per unit or the total, not both";
      }
      if (price) out.unitPrice = price;
      else if (amount != null) out.amountCents = amount;
      else return problem ?? "Enter the price per unit or the total";
      out.feesCents = money(f.fees, "Brokerage") ?? 0;
      if (f.kind === "SELL" && f.chooseParcels) {
        const parcels = Object.entries(f.parcels)
          .map(([buyEventId, units]) => ({ buyEventId, units: units.trim() }))
          .filter((p) => p.units !== "");
        if (parcels.length === 0)
          return "Enter the units sold from each parcel";
        out.parcels = parcels;
      }
      break;
    }
    case "SPLIT": {
      const whole = /^\d{1,6}$/;
      if (!whole.test(f.newUnits.trim()) || !whole.test(f.oldUnits.trim())) {
        return "A split needs two whole numbers, such as 4 for 1";
      }
      out.newUnits = Number(f.newUnits);
      out.oldUnits = Number(f.oldUnits);
      if (f.units.trim()) out.units = f.units.trim();
      break;
    }
    case "BECAME_RESIDENT":
    case "CEASED_RESIDENT":
      if (!f.unitPrice.trim()) {
        return "Enter the market value of one unit on that day";
      }
      out.unitPrice = f.unitPrice.trim();
      if (f.personId) out.personIds = [f.personId];
      break;
    case "RETURN_OF_CAPITAL":
    case "COST_BASE_ADJUSTMENT":
    case "DIVIDEND": {
      const amount = money(
        f.amount,
        "The amount",
        f.kind === "COST_BASE_ADJUSTMENT",
      );
      if (amount == null) return problem ?? "Enter the amount";
      out.amountCents = amount;
      if (f.kind === "DIVIDEND") {
        out.frankedCents = money(f.franked, "The franked amount") ?? 0;
        out.frankingCreditCents = money(f.credit, "The franking credit") ?? 0;
        out.taxWithheldCents = money(f.withheld, "Tax withheld") ?? 0;
      }
      break;
    }
  }
  if (problem) return problem;
  if (f.kind !== "SPLIT" && f.fxRate.trim()) out.fxRate = f.fxRate.trim();
  if (f.note.trim()) out.note = f.note.trim();
  return out;
}

/** One line saying what an entry did, beside its kind and date. */
export function eventSummary(
  e: RecordedEvent,
  currency: string,
  names: ReadonlyMap<string, string>,
  format: (cents: number) => string,
): string {
  const amount = `${format(e.amountCents ?? 0)} ${currency}`;
  const who =
    e.personIds.length > 0
      ? ` (${e.personIds.map((p) => names.get(p) ?? p).join(", ")})`
      : "";
  switch (e.kind as EventKind) {
    case "BUY":
    case "SELL": {
      const fees = e.feesCents
        ? `, brokerage ${format(e.feesCents)} ${currency}`
        : "";
      const chosen = e.parcels.length > 0 ? ", chosen parcels" : "";
      return `${e.units} units for ${amount}${fees}${chosen}`;
    }
    case "SPLIT":
      return `${e.newUnits} for ${e.oldUnits}`;
    case "BECAME_RESIDENT":
    case "CEASED_RESIDENT":
      return `Worth ${e.unitPrice} ${currency} a unit${who}`;
    case "DIVIDEND": {
      const extras = [
        e.frankingCreditCents
          ? `franking credit ${format(e.frankingCreditCents)}`
          : null,
        e.taxWithheldCents
          ? `tax withheld ${format(e.taxWithheldCents)}`
          : null,
      ].filter(Boolean);
      return extras.length > 0 ? `${amount}, ${extras.join(", ")}` : amount;
    }
    default:
      return amount;
  }
}
