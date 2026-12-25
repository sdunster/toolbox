/**
 * Expense helpers: category labels, GST and cents-per-km previews, and the
 * financial-year arithmetic behind the 5,000 km running total. The API is
 * the source of truth for every stored value — it parses `distanceKm`,
 * looks up the trip's rate, and computes `amountCents`; the rate table and
 * parsing here mirror `api/src/finance/vehicle.rs` for live previews only.
 */

/**
 * `TaxLabelType`: the lines of the ATO's Business and professional items
 * schedule an expense can be reported under, in the schedule's order.
 * Mirrors `db::TaxLabel::label`.
 */
export const TAX_LABELS = [
  { value: "COST_OF_SALES", label: "Cost of sales" },
  {
    value: "CONTRACTORS",
    label: "Contractor, sub-contractor and commission expenses",
  },
  { value: "LEASE_EXPENSES", label: "Lease expenses" },
  { value: "RENT_EXPENSES", label: "Rent expenses" },
  { value: "INTEREST_EXPENSES", label: "Interest expenses" },
  { value: "MOTOR_VEHICLE", label: "Motor vehicle expenses" },
  { value: "REPAIRS_MAINTENANCE", label: "Repairs and maintenance" },
  { value: "ALL_OTHER", label: "All other expenses" },
] as const;

export type TaxLabel = (typeof TAX_LABELS)[number]["value"];

/**
 * `ExpenseCategoryType`, in the order the category picker lists them —
 * grouped by the schedule line each reports under (`taxLabel`). Mirrors
 * `db::ExpenseCategory::label`/`tax_label`.
 */
export const EXPENSE_CATEGORIES = [
  {
    value: "MATERIALS",
    label: "Stock & materials for sale",
    taxLabel: "COST_OF_SALES",
  },
  {
    value: "SUBCONTRACTORS",
    label: "Contractors & subcontractors",
    taxLabel: "CONTRACTORS",
  },
  {
    value: "LEASE",
    label: "Equipment & vehicle leases",
    taxLabel: "LEASE_EXPENSES",
  },
  { value: "RENT", label: "Rent", taxLabel: "RENT_EXPENSES" },
  { value: "INTEREST", label: "Interest", taxLabel: "INTEREST_EXPENSES" },
  {
    value: "VEHICLE_FUEL",
    label: "Vehicle running costs",
    taxLabel: "MOTOR_VEHICLE",
  },
  {
    value: "VEHICLE_KM",
    label: "Vehicle trip (cents per km)",
    taxLabel: "MOTOR_VEHICLE",
  },
  {
    value: "REPAIRS_MAINTENANCE",
    label: "Repairs & maintenance",
    taxLabel: "REPAIRS_MAINTENANCE",
  },
  {
    value: "TOOLS_EQUIPMENT",
    label: "Small tools & equipment",
    taxLabel: "ALL_OTHER",
  },
  { value: "TRAVEL", label: "Travel", taxLabel: "ALL_OTHER" },
  {
    value: "MEALS_ENTERTAINMENT",
    label: "Meals & entertainment",
    taxLabel: "ALL_OTHER",
  },
  {
    value: "SOFTWARE_SUBSCRIPTIONS",
    label: "Software & subscriptions",
    taxLabel: "ALL_OTHER",
  },
  { value: "PHONE_INTERNET", label: "Phone & internet", taxLabel: "ALL_OTHER" },
  { value: "UTILITIES", label: "Utilities", taxLabel: "ALL_OTHER" },
  { value: "OFFICE_SUPPLIES", label: "Office supplies", taxLabel: "ALL_OTHER" },
  {
    value: "PROFESSIONAL_FEES",
    label: "Professional fees",
    taxLabel: "ALL_OTHER",
  },
  { value: "INSURANCE", label: "Insurance", taxLabel: "ALL_OTHER" },
  {
    value: "ADVERTISING_MARKETING",
    label: "Advertising & marketing",
    taxLabel: "ALL_OTHER",
  },
  { value: "BANK_FEES", label: "Bank & merchant fees", taxLabel: "ALL_OTHER" },
  { value: "TRAINING", label: "Training & education", taxLabel: "ALL_OTHER" },
  {
    value: "LICENCES_MEMBERSHIPS",
    label: "Licences & memberships",
    taxLabel: "ALL_OTHER",
  },
  {
    value: "POSTAGE_FREIGHT",
    label: "Postage & freight",
    taxLabel: "ALL_OTHER",
  },
  { value: "OTHER", label: "Other", taxLabel: "ALL_OTHER" },
] as const satisfies ReadonlyArray<{
  value: string;
  label: string;
  taxLabel: TaxLabel;
}>;

export type ExpenseCategory = (typeof EXPENSE_CATEGORIES)[number]["value"];

export const VEHICLE_KM = "VEHICLE_KM" satisfies ExpenseCategory;

/** The category a `?category=` names, in any case; `null` if none. */
export function expenseCategoryFromParam(
  param: string | null,
): ExpenseCategory | null {
  return (
    EXPENSE_CATEGORIES.find((c) => c.value === param?.toUpperCase())?.value ??
    null
  );
}

export function categoryLabel(value: string): string {
  return EXPENSE_CATEGORIES.find((c) => c.value === value)?.label ?? value;
}

/** The schedule line a category reports under, as the schedule words it. */
export function taxLabelOf(category: string): string {
  const value = EXPENSE_CATEGORIES.find((c) => c.value === category)?.taxLabel;
  return TAX_LABELS.find((l) => l.value === value)?.label ?? "";
}

/** The categories grouped under their schedule lines, for `<optgroup>`s. */
export const CATEGORY_GROUPS = TAX_LABELS.map((l) => ({
  ...l,
  categories: EXPENSE_CATEGORIES.filter((c) => c.taxLabel === l.value),
}));

/** The GST in a GST-inclusive Australian price: a eleventh, rounded to the
 * cent. What the form pre-fills until the user overrides it. */
export function defaultGstCents(amountCents: number): number {
  return Math.round(amountCents / 11);
}

/** Categories whose GST usually can't be claimed back (entertainment) —
 * the form ticks "GST can't be claimed" for these by default. */
export function gstUsuallyNotClaimable(category: string): boolean {
  return category === "MEALS_ENTERTAINMENT";
}

/** The GST the GST report claims for a purchase: none when the business
 * isn't registered for GST or it can't be claimed, else the business share
 * (rounded half-up, as the API does). */
export function claimableGstCents(
  gstCents: number,
  businessUsePercent: number,
  notClaimable: boolean,
  gstRegistered: boolean,
): number {
  if (!gstRegistered || notClaimable) return 0;
  return Math.round((gstCents * businessUsePercent) / 100);
}

/** Mirrors `Expense::deductible_cents`: the business share of what was
 * paid, less the GST claimed back. */
export function deductibleCents(
  amountCents: number,
  gstCents: number,
  businessUsePercent: number,
  notClaimable: boolean,
  gstRegistered: boolean,
): number {
  return (
    Math.round((amountCents * businessUsePercent) / 100) -
    claimableGstCents(gstCents, businessUsePercent, notClaimable, gstRegistered)
  );
}

/** Above this a durable purchase is usually an asset the accountant
 * depreciates rather than an expense — the form suggests ticking "Asset".
 * A prompt only: the instant asset write-off threshold changes, and the
 * accountant decides. */
export const ASSET_HINT_CENTS = 30_000;

/** The ATO cap the running total is measured against. */
export const ANNUAL_CAP_KM = 5_000;

/** Above this the running total turns amber; above the cap, red. */
export const NEAR_CAP_KM = 4_500;

/**
 * Mirrors `ATO_RATES` in `api/src/finance/vehicle.rs`: financial year
 * (by the calendar year it starts in) → cents per km. Preview only.
 */
const ATO_RATES: Record<number, number> = {
  2020: 72,
  2021: 72,
  2022: 78,
  2023: 85,
  2024: 88,
  2025: 88,
  2026: 91,
};

/** The financial year a `YYYY-MM-DD` date falls in, by its starting year:
 * 1 July onward belongs to the year that starts that July. `null` for
 * anything that isn't a date. */
export function financialYearOf(isoDate: string): number | null {
  const match = /^(\d{4})-(\d{2})-\d{2}$/.exec(isoDate);
  if (!match) return null;
  const year = Number(match[1]);
  return Number(match[2]) >= 7 ? year : year - 1;
}

/** `2026` → `"2026–27"`. */
export function formatFinancialYear(startYear: number): string {
  return `${startYear}–${String((startYear + 1) % 100).padStart(2, "0")}`;
}

export function rateForDate(isoDate: string): number | null {
  const fy = financialYearOf(isoDate);
  return fy === null ? null : (ATO_RATES[fy] ?? null);
}

/**
 * Mirrors the API's `parse_distance_km`: `"12"` → 120, `"12.5"` → 125,
 * `".5"` → 5. `null` for blank, garbage, more than 1 dp, zero, or over
 * 5,000 km.
 */
export function parseDistanceToTenths(input: string): number | null {
  const match = /^(\d*)(?:\.(\d))?$/.exec(input.trim());
  if (!match || (match[1] === "" && match[2] === undefined)) return null;
  const wholeDigits = match[1].replace(/^0+(?=\d)/, "");
  if (wholeDigits.length > 4) return null;
  const tenths =
    (wholeDigits === "" ? 0 : Number(wholeDigits)) * 10 +
    (match[2] === undefined ? 0 : Number(match[2]));
  if (tenths <= 0 || tenths > ANNUAL_CAP_KM * 10) return null;
  return tenths;
}

/** round-half-up(tenths × rate / 10) — `trip_amount_cents`. */
export function tripAmountCents(tenths: number, rateCentsPerKm: number) {
  return Math.floor((tenths * rateCentsPerKm + 5) / 10);
}

/** Where a running total stands against the cap — drives its color. */
export function kmCapStatus(totalKm: number): "ok" | "near" | "over" {
  if (totalKm > ANNUAL_CAP_KM) return "over";
  if (totalKm > NEAR_CAP_KM) return "near";
  return "ok";
}
