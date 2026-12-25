import { graphql } from "react-relay";
import type { InvoiceList_query$key } from "./__generated__/InvoiceList_query.graphql";
import type {
  InvoiceFilterType,
  InvoiceListPaginationQuery,
} from "./__generated__/InvoiceListPaginationQuery.graphql";
import { useFilteredPagination } from "../../components/useFilteredPagination";
import { Button } from "../../components/ui/Button";
import { InvoiceListHeader, InvoiceListRow } from "./InvoiceListRow";

export const INVOICE_PAGE_SIZE = 25;

const invoiceListFragment = graphql`
  fragment InvoiceList_query on QueryRoot
  @refetchable(queryName: "InvoiceListPaginationQuery")
  @argumentDefinitions(
    instanceId: { type: "ID!" }
    projectId: { type: "ID" }
    filter: { type: "InvoiceFilterType!" }
    brandId: { type: "ID" }
    count: { type: "Int", defaultValue: 25 }
    cursor: { type: "String" }
  ) {
    invoices(
      instanceId: $instanceId
      projectId: $projectId
      filter: $filter
      brandId: $brandId
      first: $count
      after: $cursor
    ) @connection(key: "InvoiceList_invoices") {
      edges {
        node {
          id
          ...InvoiceListRow_invoice
        }
      }
    }
  }
`;

/**
 * A paginated list of invoices: the instance-wide page (with a project
 * column) or one project's "Invoices" section (without). Newest
 * `createdAt` first, "Load more" at the bottom. A new `filter` or `brandId`
 * goes back to the first page — see `useFilteredPagination`.
 */
export function InvoiceList({
  query,
  filter,
  brandId = null,
  showProject,
  emptyMessage,
}: {
  query: InvoiceList_query$key;
  filter: InvoiceFilterType;
  brandId?: string | null;
  showProject: boolean;
  emptyMessage: string;
}) {
  const { data, loadNext, hasNext, isLoadingNext, isRefetching } =
    useFilteredPagination<InvoiceListPaginationQuery, InvoiceList_query$key>(
      invoiceListFragment,
      query,
      { filter, brandId },
    );

  const edges = data.invoices.edges;

  if (edges.length === 0) {
    return (
      <div
        className={`rounded-lg border border-dashed border-line p-10 text-center text-ink-muted ${isRefetching ? "opacity-60" : ""}`}
      >
        {emptyMessage}
      </div>
    );
  }

  return (
    <div
      className={`flex flex-col gap-4 ${isRefetching ? "opacity-60" : ""}`}
      aria-busy={isRefetching}
    >
      <div className="rounded-lg border border-line">
        <InvoiceListHeader showProject={showProject} />
        <ul className="flex flex-col divide-y divide-line-faint">
          {edges.map((edge) => (
            <li key={edge.node.id}>
              <InvoiceListRow invoice={edge.node} showProject={showProject} />
            </li>
          ))}
        </ul>
      </div>

      {hasNext && (
        <Button
          variant="secondary"
          className="self-center"
          disabled={isLoadingNext}
          onClick={() => loadNext(INVOICE_PAGE_SIZE)}
        >
          {isLoadingNext ? "Loading…" : "Load more"}
        </Button>
      )}
    </div>
  );
}
