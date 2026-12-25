import { graphql } from "react-relay";
import type { ExpenseList_query$key } from "./__generated__/ExpenseList_query.graphql";
import type {
  ExpenseCategoryType,
  ExpenseListPaginationQuery,
} from "./__generated__/ExpenseListPaginationQuery.graphql";
import { useFilteredPagination } from "../../components/useFilteredPagination";
import { Button } from "../../components/ui/Button";
import { ExpenseHeader, ExpenseRow } from "./ExpenseRow";
import type { ExpenseProjectOption } from "./ExpenseForm";
import type { BrandOption } from "../../lib/brands";

export const EXPENSE_PAGE_SIZE = 25;

const expenseListFragment = graphql`
  fragment ExpenseList_query on QueryRoot
  @refetchable(queryName: "ExpenseListPaginationQuery")
  @argumentDefinitions(
    instanceId: { type: "ID!" }
    projectId: { type: "ID" }
    category: { type: "ExpenseCategoryType" }
    brandId: { type: "ID" }
    count: { type: "Int", defaultValue: 25 }
    cursor: { type: "String" }
  ) {
    expenses(
      instanceId: $instanceId
      projectId: $projectId
      category: $category
      brandId: $brandId
      first: $count
      after: $cursor
    ) @connection(key: "ExpenseList_expenses") {
      __id
      edges {
        node {
          id
          ...ExpenseRow_expense
        }
      }
    }
  }
`;

/**
 * A paginated list of expenses, newest date first, with "Load more". A new
 * `category`, `brandId` or `fetchKey` goes back to the first page (where a new
 * or re-dated expense lands) — see `useFilteredPagination`.
 */
export function ExpenseList({
  query,
  category,
  brandId = null,
  showProject,
  currency,
  gstRegistered,
  projects,
  brands,
  emptyMessage,
  fetchKey,
  onChanged,
}: {
  query: ExpenseList_query$key;
  category: ExpenseCategoryType | null;
  brandId?: string | null;
  showProject: boolean;
  currency: string;
  /** The instance's — see `ExpenseForm`. */
  gstRegistered: boolean;
  projects?: ReadonlyArray<ExpenseProjectOption>;
  brands?: ReadonlyArray<BrandOption>;
  emptyMessage: string;
  /** The parent's, from `useRefresh`: it also adds expenses to this list. */
  fetchKey: number;
  /** After a row was edited, deleted or re-billed: the parent refreshes. */
  onChanged: () => void;
}) {
  const { data, loadNext, hasNext, isLoadingNext, isRefetching } =
    useFilteredPagination<ExpenseListPaginationQuery, ExpenseList_query$key>(
      expenseListFragment,
      query,
      { category, brandId },
      fetchKey,
    );

  const connection = data.expenses;
  const edges = connection.edges;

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
        <ExpenseHeader showProject={showProject} currency={currency} />
        <ul className="flex flex-col divide-y divide-line-faint">
          {edges.map((edge) => (
            <li key={edge.node.id}>
              <ExpenseRow
                expense={edge.node}
                showProject={showProject}
                currency={currency}
                gstRegistered={gstRegistered}
                projects={projects}
                brands={brands}
                connectionId={connection.__id}
                onChanged={onChanged}
              />
            </li>
          ))}
        </ul>
      </div>

      {hasNext && (
        <Button
          variant="secondary"
          className="self-center"
          disabled={isLoadingNext}
          onClick={() => loadNext(EXPENSE_PAGE_SIZE)}
        >
          {isLoadingNext ? "Loading…" : "Load more"}
        </Button>
      )}
    </div>
  );
}
