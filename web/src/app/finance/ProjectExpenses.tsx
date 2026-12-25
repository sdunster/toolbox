import { Suspense } from "react";
import { graphql } from "react-relay";
import type { ProjectExpensesQuery } from "./__generated__/ProjectExpensesQuery.graphql";
import { useRefresh } from "../../components/useRefresh";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { ExpenseList } from "./ExpenseList";
import { AddExpenseForm } from "./AddExpenseForm";

const projectExpensesQuery = graphql`
  query ProjectExpensesQuery($instanceId: ID!, $projectId: ID!)
  @throwOnFieldError {
    ...ExpenseList_query
      @arguments(instanceId: $instanceId, projectId: $projectId)
  }
`;

function Expenses({
  instanceId,
  projectId,
  currency,
  gstRegistered,
  fetchKey,
  onChanged,
}: {
  instanceId: string;
  projectId: string;
  currency: string;
  gstRegistered: boolean;
  fetchKey: number;
  onChanged: () => void;
}) {
  const data = useRetryableLazyLoadQuery<ProjectExpensesQuery>(
    projectExpensesQuery,
    { instanceId, projectId },
  );
  return (
    <ExpenseList
      query={data}
      category={null}
      showProject={false}
      currency={currency}
      gstRegistered={gstRegistered}
      emptyMessage="No expenses on this project yet."
      fetchKey={fetchKey}
      onChanged={onChanged}
    />
  );
}

/**
 * The project page's "Expenses" section: this project's expenses and,
 * unless the project is archived, an "Add expense" form with the project
 * fixed — and the project's brand, `brandId`. `instanceId` is the
 * *project's* instance, same reasoning as `ProjectBillableItems`.
 */
export function ProjectExpenses({
  instanceId,
  projectId,
  currency,
  gstRegistered,
  archived,
  brandId,
}: {
  instanceId: string;
  projectId: string;
  currency: string;
  gstRegistered: boolean;
  archived: boolean;
  brandId: string;
}) {
  const [fetchKey, refresh] = useRefresh();
  return (
    <section
      aria-labelledby="project-expenses-heading"
      className="flex flex-col gap-4"
    >
      <h2
        id="project-expenses-heading"
        className="text-lg font-semibold text-ink-strong"
      >
        Expenses
      </h2>
      <RelayErrorBoundary canRetry>
        <Suspense fallback={<LoadingIndicator />}>
          <Expenses
            instanceId={instanceId}
            projectId={projectId}
            currency={currency}
            gstRegistered={gstRegistered}
            fetchKey={fetchKey}
            onChanged={refresh}
          />
        </Suspense>
      </RelayErrorBoundary>
      {archived ? (
        <p className="rounded-lg border border-dashed border-line p-4 text-sm text-ink-muted">
          This project is archived, so it can&apos;t take new expenses.
        </p>
      ) : (
        <div className="max-w-4xl">
          <AddExpenseForm
            instanceId={instanceId}
            currency={currency}
            gstRegistered={gstRegistered}
            projectId={projectId}
            brandId={brandId}
            onCreated={refresh}
          />
        </div>
      )}
    </section>
  );
}
