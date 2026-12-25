import { isoDaysAgo } from "../../lib/household";
import {
  exploreView,
  periodRange,
  type ExploreView,
} from "../../lib/householdExplore";
import {
  parseTxnListParams,
  type TxnListQuery,
} from "../../lib/householdTransactions";
import { toPreload, type PageQuery } from "../../lib/pageQuery";
import type { PagePreload } from "../pagePreloads";
import explorePageRequest, {
  type HouseholdExplorePageQuery,
} from "./__generated__/HouseholdExplorePageQuery.graphql";
import holdingPageRequest, {
  type HouseholdHoldingPageQuery,
} from "./__generated__/HouseholdHoldingPageQuery.graphql";
import investmentsPageRequest, {
  type HouseholdInvestmentsPageQuery,
} from "./__generated__/HouseholdInvestmentsPageQuery.graphql";
import householdPageRequest, {
  type HouseholdPageQuery,
} from "./__generated__/HouseholdPageQuery.graphql";
import reviewPageRequest, {
  type HouseholdReviewPageQuery,
} from "./__generated__/HouseholdReviewPageQuery.graphql";
import transactionPageRequest, {
  type HouseholdTransactionPageQuery,
} from "./__generated__/HouseholdTransactionPageQuery.graphql";
import transactionNamesRequest, {
  type HouseholdTransactionsPageNamesQuery,
} from "./__generated__/HouseholdTransactionsPageNamesQuery.graphql";
import transactionsPageRequest, {
  type HouseholdTransactionFilter,
  type HouseholdTransactionsPageQuery,
} from "./__generated__/HouseholdTransactionsPageQuery.graphql";

// All `store-and-network`: the data is mostly written by AI clients, not by
// these pages, so what is cached may well be behind.

/** How many days of exchange rates the household page lists. */
export const FX_DAYS = 30;

/** How many days its spending summary covers. */
export const TXN_DAYS = 60;

/** How far back its events' totals reach, and how many days of rates the pages
 * that convert amounts read: the most the API reads at once. */
export const MAX_DAYS = 730;

export const householdQuery: PageQuery<
  HouseholdPageQuery,
  { instanceId: string }
> = {
  request: householdPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId }) => ({
    instanceId,
    fxFrom: isoDaysAgo(FX_DAYS),
    fxTo: isoDaysAgo(0),
    txnFrom: isoDaysAgo(TXN_DAYS),
    eventsFrom: isoDaysAgo(MAX_DAYS),
  }),
};

export const reviewQuery: PageQuery<
  HouseholdReviewPageQuery,
  { instanceId: string }
> = {
  request: reviewPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId }) => ({
    instanceId,
    fxFrom: isoDaysAgo(MAX_DAYS),
    fxTo: isoDaysAgo(0),
  }),
};

export const exploreQuery: PageQuery<
  HouseholdExplorePageQuery,
  ExploreView & { instanceId: string; today: string }
> = {
  request: explorePageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, period, basis, today }) => ({
    instanceId,
    ...periodRange(period, today),
    basis,
    // For the AUD equivalent of a linked transaction in an opened row.
    fxFrom: isoDaysAgo(MAX_DAYS),
    fxTo: today,
  }),
};

export const transactionNamesQuery: PageQuery<
  HouseholdTransactionsPageNamesQuery,
  { instanceId: string }
> = {
  request: transactionNamesRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId }) => ({ instanceId }),
};

export const transactionsQuery: PageQuery<
  HouseholdTransactionsPageQuery,
  { instanceId: string; query: TxnListQuery }
> = {
  request: transactionsPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, query }) => ({
    instanceId,
    accountId: query.accountId,
    from: query.from,
    to: query.to,
    // The first day's rate may be from before a holiday.
    rateFrom: new Date(Date.parse(`${query.from}T00:00:00Z`) - 14 * 86_400_000)
      .toISOString()
      .slice(0, 10),
    filter: query.filter as HouseholdTransactionFilter,
    search: query.filter.search ?? null,
  }),
};

export const transactionQuery: PageQuery<
  HouseholdTransactionPageQuery,
  { instanceId: string; txnId: string }
> = {
  request: transactionPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, txnId }) => ({ instanceId, ids: [txnId] }),
};

export const investmentsQuery: PageQuery<
  HouseholdInvestmentsPageQuery,
  { instanceId: string }
> = {
  request: investmentsPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId }) => ({ instanceId }),
};

export const holdingQuery: PageQuery<
  HouseholdHoldingPageQuery,
  { instanceId: string; holdingId: string }
> = {
  request: holdingPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, holdingId }) => ({ instanceId, id: holdingId }),
};

export const pagePreloads: readonly PagePreload[] = [
  {
    path: "household",
    queries: ({ instance }) => [
      toPreload(householdQuery, { instanceId: instance.id }),
    ],
  },
  {
    path: "household/review",
    queries: ({ instance }) => [
      toPreload(reviewQuery, { instanceId: instance.id }),
    ],
  },
  {
    path: "household/explore",
    queries: ({ instance, search }) => [
      toPreload(exploreQuery, {
        instanceId: instance.id,
        ...exploreView(search),
        today: isoDaysAgo(0),
      }),
    ],
  },
  {
    path: "household/transactions",
    queries: ({ instance, search }) => {
      const query = parseTxnListParams(search);
      return [
        toPreload(transactionNamesQuery, { instanceId: instance.id }),
        // The page says what is wrong with it instead of asking.
        ...(query.problem
          ? []
          : [toPreload(transactionsQuery, { instanceId: instance.id, query })]),
      ];
    },
  },
  {
    path: "household/txn/:txnId",
    queries: ({ instance, params }) => [
      toPreload(transactionQuery, {
        instanceId: instance.id,
        txnId: params.txnId ?? "",
      }),
    ],
  },
  {
    path: "household/investments",
    queries: ({ instance }) => [
      toPreload(investmentsQuery, { instanceId: instance.id }),
    ],
  },
  {
    path: "household/investments/:holdingId",
    queries: ({ instance, params }) => [
      toPreload(holdingQuery, {
        instanceId: instance.id,
        holdingId: params.holdingId ?? "",
      }),
    ],
  },
];
