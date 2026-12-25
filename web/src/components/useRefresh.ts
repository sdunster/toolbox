import { useReducer } from "react";

/**
 * "Something changed, ask again": `[fetchKey, refresh]`. Whatever owns both a
 * query's data and what changes it calls this, gives `fetchKey` to
 * `useRetryableLazyLoadQuery` or `useFilteredPagination`, and calls `refresh`
 * after a change. `refresh` is stable, so it can be an effect's dependency.
 *
 * Deliberately not Relay's store invalidation: that also makes every other
 * `store-or-network` query touching the record ask again, and doesn't by
 * itself refetch what is already on screen.
 */
export function useRefresh(): [fetchKey: number, refresh: () => void] {
  return useReducer((n: number) => n + 1, 0);
}
