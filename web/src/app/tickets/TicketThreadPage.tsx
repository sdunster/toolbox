import { Suspense } from "react";
import { graphql } from "react-relay";
import { Navigate, useParams } from "react-router";
import { ticketThreadQuery } from "../support/pageQueries";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { useInstancePaths, useOwnerLocation } from "../SelectedInstanceContext";
import type { TicketThreadPageQuery } from "./__generated__/TicketThreadPageQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { ButtonLink } from "../../components/ui/Button";
import { TicketThread } from "./TicketThread";

const ticketThreadPageQuery = graphql`
  query TicketThreadPageQuery($id: ID!) @throwOnFieldError {
    ticket(id: $id) {
      id
      instance {
        slug
      }
      ...TicketThread_ticket
    }
  }
`;

function Content({ id }: { id: string }) {
  const paths = useInstancePaths();
  const data = useRetryableLazyLoadQuery<TicketThreadPageQuery>(
    ticketThreadPageQuery,
    ticketThreadQuery.variables({ id }),
    { fetchPolicy: ticketThreadQuery.fetchPolicy },
  );

  const elsewhere = useOwnerLocation(data.ticket?.instance.slug);

  if (!data.ticket) {
    return (
      <div className="rounded-lg border border-dashed border-line p-10 text-center text-ink-muted">
        <p className="font-medium text-ink">Ticket not found</p>
        <p className="mt-1 text-sm">
          It may not exist, or you may not have access to it.
        </p>
        <ButtonLink
          to={paths.tickets("open")}
          variant="secondary"
          className="mt-4"
        >
          Back to tickets
        </ButtonLink>
      </div>
    );
  }

  if (elsewhere) return <Navigate to={elsewhere} replace />;

  return <TicketThread ticket={data.ticket} />;
}

/** `/app/:slug/tickets/:id` — the thread view. */
export function TicketThreadPage() {
  const { id } = useParams<{ id: string }>();

  if (!id) return null;

  return (
    <RequireInstanceKind kind="SUPPORT" purpose="see its tickets">
      {() => (
        <RelayErrorBoundary canRetry>
          <Suspense fallback={<LoadingIndicator />}>
            <Content id={id} />
          </Suspense>
        </RelayErrorBoundary>
      )}
    </RequireInstanceKind>
  );
}
