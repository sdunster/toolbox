import { toPreload, type PageQuery } from "../../lib/pageQuery";
import broadcastPageRequest, {
  type BroadcastPageQuery,
} from "../broadcast/__generated__/BroadcastPageQuery.graphql";
import type { PageContext, PagePreload } from "../pagePreloads";
import ticketListPageRequest, {
  type TicketListPageQuery,
  type TicketStatusFilterType,
} from "../tickets/__generated__/TicketListPageQuery.graphql";
import ticketThreadPageRequest, {
  type TicketThreadPageQuery,
} from "../tickets/__generated__/TicketThreadPageQuery.graphql";

export const ticketListQuery: PageQuery<
  TicketListPageQuery,
  {
    instanceId: string;
    status: TicketStatusFilterType;
    assignedTo: string | null;
  }
> = {
  request: ticketListPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ instanceId, status, assignedTo }) => ({
    instanceId,
    status,
    assignedTo,
  }),
};

export const ticketThreadQuery: PageQuery<
  TicketThreadPageQuery,
  { id: string }
> = {
  request: ticketThreadPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ id }) => ({ id }),
};

export const broadcastQuery: PageQuery<BroadcastPageQuery, { slug: string }> = {
  request: broadcastPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ slug }) => ({ slug }),
};

function ticketList(
  path: string,
  status: TicketStatusFilterType,
  { assignedToMe = false, ownerOnly = false } = {},
): PagePreload {
  return {
    path,
    page: "ticket-list",
    ownerOnly,
    queries: ({ instance, userId, search }: PageContext) =>
      // A search shows its results in place of the list.
      search.get("q")?.trim()
        ? []
        : [
            toPreload(ticketListQuery, {
              instanceId: instance.id,
              status,
              assignedTo: assignedToMe ? userId : null,
            }),
          ],
  };
}

export const pagePreloads: readonly PagePreload[] = [
  ticketList("tickets/open", "OPEN"),
  ticketList("tickets/closed", "CLOSED"),
  ticketList("tickets/all", "ALL"),
  ticketList("tickets/mine", "ALL", { assignedToMe: true }),
  ticketList("tickets/deleted", "DELETED", { ownerOnly: true }),
  // A form, which asks for nothing: here so it isn't taken for a ticket's id.
  { path: "tickets/new", queries: () => [] },
  {
    path: "tickets/:id",
    queries: ({ params }) => [
      toPreload(ticketThreadQuery, { id: params.id ?? "" }),
    ],
  },
  {
    path: "broadcast",
    ownerOnly: true,
    queries: ({ instance }) => [
      toPreload(broadcastQuery, { slug: instance.slug }),
    ],
  },
];
