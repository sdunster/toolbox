import { Suspense, useState } from "react";
import { graphql } from "react-relay";
import { useSearchParams } from "react-router";
import type {
  InvoiceFilterType,
  InvoiceListPageQuery,
} from "./__generated__/InvoiceListPageQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireFinanceInstance } from "./RequireFinanceInstance";
import { InvoiceList } from "./InvoiceList";
import { InstanceBrandFilter } from "./BrandSelect";
import {
  INVOICE_FILTERS,
  invoiceFilterFromParam,
  type InvoiceFilter,
} from "./filters";
import { invoiceListQuery } from "./pageQueries";

const invoiceListPageQuery = graphql`
  query InvoiceListPageQuery(
    $instanceId: ID!
    $filter: InvoiceFilterType!
    $brandId: ID
  ) @throwOnFieldError {
    ...InvoiceList_query
      @arguments(instanceId: $instanceId, filter: $filter, brandId: $brandId)
  }
`;

/**
 * All / Draft / Unpaid / Overdue / Paid. Buttons with `aria-pressed` rather than a
 * tablist — they filter one list in place, they don't switch panels, same
 * convention as `BillableItemListPage`'s tabs.
 */
function FilterTabs({
  current,
  onChange,
}: {
  current: InvoiceFilterType;
  onChange: (param: string) => void;
}) {
  return (
    <div
      role="group"
      aria-label="Filter invoices"
      className="inline-flex rounded-md border border-line bg-surface p-0.5"
    >
      {INVOICE_FILTERS.map((f) => {
        const active = f.value === current;
        return (
          <button
            key={f.value}
            type="button"
            aria-pressed={active}
            onClick={() => onChange(f.param)}
            className={[
              "cursor-pointer rounded px-3 py-1.5 text-sm font-medium transition-colors",
              active
                ? "bg-accent text-white"
                : "text-ink-muted hover:bg-surface-raised hover:text-ink",
            ].join(" ")}
          >
            {f.label}
          </button>
        );
      })}
    </div>
  );
}

function Content({
  instanceId,
  filter,
  brandId,
}: {
  instanceId: string;
  filter: InvoiceFilter;
  brandId: string | null;
}) {
  // Captured once per mount (per instance, via the `key` below); later
  // filter changes go through `InvoiceList`'s own refetch.
  const [initialFilter] = useState(filter.value);
  const [initialBrandId] = useState(brandId);
  const data = useRetryableLazyLoadQuery<InvoiceListPageQuery>(
    invoiceListPageQuery,
    invoiceListQuery.variables({
      instanceId,
      filter: initialFilter,
      brandId: initialBrandId,
    }),
    { fetchPolicy: invoiceListQuery.fetchPolicy },
  );

  return (
    <InvoiceList
      query={data}
      filter={filter.value}
      brandId={brandId}
      showProject
      emptyMessage={brandId ? "No invoices for this brand." : filter.empty}
    />
  );
}

/**
 * `/app/:slug/invoices` — every invoice in the selected finance instance,
 * newest first, filterable by status (`?filter=` `draft`/`unpaid`/`overdue`/`paid`,
 * so a filtered view can be bookmarked) and, once the instance has more
 * than one brand, by brand (`?brand=…`). Invoices are created from a
 * project's unbilled items; this list links to each one's detail page.
 */
export function InvoiceListPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const filter = invoiceFilterFromParam(searchParams.get("filter"));
  const brandId = searchParams.get("brand");
  const setParam = (key: string, value: string | null) =>
    setSearchParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (value) next.set(key, value);
        else next.delete(key);
        return next;
      },
      { replace: true },
    );

  return (
    <RequireFinanceInstance purpose="see its invoices">
      {(instance) => (
        <div className="flex flex-col gap-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <h1 className="text-xl font-semibold text-ink-strong">Invoices</h1>
            <div className="flex flex-wrap items-center gap-3">
              <InstanceBrandFilter
                slug={instance.slug}
                id="invoice-brand-filter"
                value={brandId}
                onChange={(b) => setParam("brand", b)}
                className="w-56"
              />
              <FilterTabs
                current={filter.value}
                onChange={(param) =>
                  setParam("filter", param === "all" ? null : param)
                }
              />
            </div>
          </div>
          <RelayErrorBoundary canRetry>
            <Suspense fallback={<LoadingIndicator />}>
              <Content
                key={instance.id}
                instanceId={instance.id}
                filter={filter}
                brandId={brandId}
              />
            </Suspense>
          </RelayErrorBoundary>
        </div>
      )}
    </RequireFinanceInstance>
  );
}
