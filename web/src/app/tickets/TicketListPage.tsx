import { Suspense, useState } from "react";
import { graphql } from "react-relay";
import { useSearchParams } from "react-router";
import type {
  TicketListPageQuery,
  TicketStatusFilterType,
} from "./__generated__/TicketListPageQuery.graphql";
import { ticketListQuery } from "../support/pageQueries";
import { useInstancePaths } from "../SelectedInstanceContext";
import { ButtonLink } from "../../components/ui/Button";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { useCurrentUser } from "../../auth/useCurrentUser";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { TicketList } from "./TicketList";
import { TicketSearchForm, TicketSearchResults } from "./TicketSearch";

const ticketListPageQuery = graphql`
  query TicketListPageQuery(
    $instanceId: ID!
    $status: TicketStatusFilterType!
    $assignedTo: ID
  ) @throwOnFieldError {
    ...TicketList_query
      @arguments(
        instanceId: $instanceId
        status: $status
        assignedTo: $assignedTo
      )
  }
`;

interface TicketListPageProps {
  status: TicketStatusFilterType;
  /** `true` for the "Mine" tab — resolved to the current user's id below. */
  assignedToMe?: boolean;
  title: string;
  emptyMessage: string;
}

function Content({
  instanceId,
  status,
  assignedTo,
  title,
  emptyMessage,
}: {
  instanceId: string;
  status: TicketStatusFilterType;
  assignedTo: string | null;
  title: string;
  emptyMessage: string;
}) {
  // Captured once per mount (this component remounts only when `instanceId`
  // changes, via the `key` below) and deliberately NOT kept in sync with
  // later `status`/`assignedTo` prop changes — those are applied by
  // `TicketList`'s own `refetch`, not by re-running this query. See
  // `TicketList`'s doc comment.
  const [initialStatus] = useState(status);
  const [initialAssignedTo] = useState(assignedTo);

  const data = useRetryableLazyLoadQuery<TicketListPageQuery>(
    ticketListPageQuery,
    ticketListQuery.variables({
      instanceId,
      status: initialStatus,
      assignedTo: initialAssignedTo,
    }),
    { fetchPolicy: ticketListQuery.fetchPolicy },
  );

  return (
    <div>
      <h1 className="mb-4 text-xl font-semibold text-ink-strong">{title}</h1>
      <TicketList
        query={data}
        status={status}
        assignedTo={assignedTo}
        emptyMessage={emptyMessage}
      />
    </div>
  );
}

/**
 * One of `/app/:slug/tickets/{open,closed,all,mine,deleted}`. All five routes
 * render this same component with different `status`/`assignedToMe` props —
 * see `TicketList`'s doc comment for why that matters (no remount on tab
 * switch). While there is a search (`?q=`), its results stand in for the list.
 */
export function TicketListPage({
  status,
  assignedToMe,
  title,
  emptyMessage,
}: TicketListPageProps) {
  // In the URL (`?q=`), so opening a result and going back keeps the search.
  const [params, setParams] = useSearchParams();
  const paths = useInstancePaths();
  const query = params.get("q")?.trim() ?? "";

  return (
    <RequireInstanceKind kind="SUPPORT" purpose="see its tickets">
      {(instance) => (
        <>
          <div className="mb-4 flex justify-end">
            <ButtonLink to={paths.newTicket()}>New ticket</ButtonLink>
          </div>
          <TicketSearchForm
            query={query}
            onSearch={(q) => {
              if (q !== query) setParams(q ? { q } : {});
            }}
          />
          {/* Keyed, so an error from one search doesn't outlive it. */}
          <RelayErrorBoundary key={query} canRetry>
            <Suspense fallback={<LoadingIndicator />}>
              {query ? (
                <TicketSearchResults
                  instanceId={instance.id}
                  query={query}
                  status={status === "DELETED" ? "DELETED" : "ALL"}
                />
              ) : (
                <ContentForInstance
                  key={instance.id}
                  instanceId={instance.id}
                  status={status}
                  assignedToMe={assignedToMe ?? false}
                  title={title}
                  emptyMessage={emptyMessage}
                />
              )}
            </Suspense>
          </RelayErrorBoundary>
        </>
      )}
    </RequireInstanceKind>
  );
}

/** Resolves "assigned to me" to the current user's actual id. */
function ContentForInstance(props: {
  instanceId: string;
  status: TicketStatusFilterType;
  assignedToMe: boolean;
  title: string;
  emptyMessage: string;
}) {
  const { assignedToMe, ...rest } = props;
  const currentUser = useCurrentUser();
  return (
    <Content {...rest} assignedTo={assignedToMe ? currentUser.id : null} />
  );
}
