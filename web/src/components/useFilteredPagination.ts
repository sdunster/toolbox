import { useEffect, useRef, useTransition } from "react";
import { usePaginationFragment } from "react-relay";
import type { KeyType } from "react-relay/ReactRelayTypes";
import type {
  GraphQLTaggedNode,
  OperationType,
  VariablesOf,
} from "relay-runtime";

/**
 * `usePaginationFragment` for a list whose filters are props. The page's own
 * query runs once per mount, with the filters it had then; after that the
 * list goes back to its first page, from the network, when a filter's value
 * or `fetchKey` (see `useRefresh`) changes, or when `refresh` is called.
 *
 * It does so in a transition, so the current rows stay (dim them while
 * `isRefetching`) rather than giving way to a Suspense fallback.
 *
 * `filters` are the fragment's own arguments; those left out (the instance,
 * the project) stay as the page's query gave them.
 */
export function useFilteredPagination<
  TQuery extends OperationType,
  TKey extends KeyType,
>(
  fragment: GraphQLTaggedNode,
  query: TKey,
  filters: Partial<VariablesOf<TQuery>>,
  fetchKey = 0,
) {
  const { data, loadNext, hasNext, isLoadingNext, refetch } =
    usePaginationFragment<TQuery, TKey>(fragment, query);
  const [isRefetching, startTransition] = useTransition();

  const refresh = () =>
    startTransition(() => {
      refetch(filters, { fetchPolicy: "network-only" });
    });

  // Compared by value: `filters` and `refresh` may be new on any render.
  const wanted = JSON.stringify([filters, fetchKey]);
  const shown = useRef(wanted);
  useEffect(() => {
    if (shown.current === wanted) return;
    shown.current = wanted;
    refresh();
  });

  return { data, loadNext, hasNext, isLoadingNext, isRefetching, refresh };
}
