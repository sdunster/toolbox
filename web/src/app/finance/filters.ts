import type { BillableItemFilterType } from "./__generated__/BillableItemListPageQuery.graphql";
import type { InvoiceFilterType } from "./__generated__/InvoiceListPageQuery.graphql";

/** The invoice list's filters; `param` is each one's `?filter=`. */
export const INVOICE_FILTERS: ReadonlyArray<{
  value: InvoiceFilterType;
  param: string;
  label: string;
  empty: string;
}> = [
  { value: "ALL", param: "all", label: "All", empty: "No invoices yet." },
  {
    value: "DRAFT",
    param: "draft",
    label: "Draft",
    empty: "No drafts — start one from a project's billable items.",
  },
  {
    value: "UNPAID",
    param: "unpaid",
    label: "Unpaid",
    empty: "Nothing unpaid — every finalized invoice is settled.",
  },
  {
    value: "OVERDUE",
    param: "overdue",
    label: "Overdue",
    empty: "Nothing overdue.",
  },
  {
    value: "PAID",
    param: "paid",
    label: "Paid",
    empty: "No invoices marked paid yet.",
  },
];

export type InvoiceFilter = (typeof INVOICE_FILTERS)[number];

/** All, for a missing or unknown `param`. */
export function invoiceFilterFromParam(param: string | null): InvoiceFilter {
  return INVOICE_FILTERS.find((f) => f.param === param) ?? INVOICE_FILTERS[0];
}

/** The billable item list's filters; `param` is each one's `?filter=`. */
export const BILLABLE_ITEM_FILTERS: ReadonlyArray<{
  value: BillableItemFilterType;
  param: string;
  label: string;
  empty: string;
}> = [
  { value: "ALL", param: "all", label: "All", empty: "No billable items yet." },
  {
    value: "UNBILLED",
    param: "unbilled",
    label: "Unbilled",
    empty: "Nothing unbilled — every item is on an invoice.",
  },
  {
    value: "BILLED",
    param: "billed",
    label: "Billed",
    empty: "No items are on an invoice yet.",
  },
];

export type BillableItemFilter = (typeof BILLABLE_ITEM_FILTERS)[number];

/** All, for a missing or unknown `param`. */
export function billableItemFilterFromParam(
  param: string | null,
): BillableItemFilter {
  return (
    BILLABLE_ITEM_FILTERS.find((f) => f.param === param) ??
    BILLABLE_ITEM_FILTERS[0]
  );
}
