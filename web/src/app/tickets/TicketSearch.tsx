import { useState } from "react";
import { graphql } from "react-relay";
import type {
  TicketSearchQuery,
  TicketStatusFilterType,
} from "./__generated__/TicketSearchQuery.graphql";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import { Button } from "../../components/ui/Button";
import TextInput from "../../components/ui/TextInput";
import { TicketRow } from "./TicketRow";

const ticketSearchQuery = graphql`
  query TicketSearchQuery(
    $instanceId: ID!
    $query: String!
    $status: TicketStatusFilterType!
  ) @throwOnFieldError {
    searchTickets(instanceId: $instanceId, query: $query, status: $status) {
      tickets {
        id
        ...TicketRow_ticket
      }
      matchCount
      searchedCount
      complete
    }
  }
`;

/** The box above every ticket list. An empty search goes back to the list. */
export function TicketSearchForm({
  query,
  onSearch,
}: {
  query: string;
  onSearch: (query: string) => void;
}) {
  const [text, setText] = useState(query);
  // Refill the box when the search changes from outside it (another tab, the
  // back button). Not a `key` on the form: that would drop the focus of
  // someone who has just cleared the box to type something else.
  const [shownQuery, setShownQuery] = useState(query);
  if (query !== shownQuery) {
    setShownQuery(query);
    setText(query);
  }
  return (
    <form
      role="search"
      className="mb-6 flex gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        onSearch(text.trim());
      }}
    >
      <TextInput
        type="search"
        aria-label="Search tickets"
        placeholder="Number, subject or email address"
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          // Clearing the box (its own ✕ included) needs no second step.
          if (e.target.value === "") onSearch("");
        }}
      />
      <Button type="submit" variant="secondary">
        Search
      </Button>
    </form>
  );
}

/**
 * What a search found, with how far it looked: message text is never searched,
 * and a very large instance has only its most recent tickets searched. Both
 * are said here, so that finding nothing isn't read as "there is nothing".
 */
export function TicketSearchResults({
  instanceId,
  query,
  status,
}: {
  instanceId: string;
  query: string;
  status: TicketStatusFilterType;
}) {
  const { searchTickets: result } =
    useRetryableLazyLoadQuery<TicketSearchQuery>(
      ticketSearchQuery,
      { instanceId, query, status },
      { fetchPolicy: "store-and-network" },
    );
  const { tickets, matchCount } = result;
  const what = status === "DELETED" ? "deleted tickets" : "tickets";

  return (
    <div className="flex flex-col gap-4">
      <div>
        <h1 className="text-xl font-semibold text-ink-strong">
          {matchCount === 0
            ? `No ${what} match “${query}”`
            : `${matchCount.toLocaleString()} matching “${query}”`}
        </h1>
        <p className="mt-1 text-sm text-ink-muted">
          Searches the number, subject and email addresses of{" "}
          {status === "DELETED"
            ? "deleted tickets"
            : "open and closed tickets, whoever they’re assigned to"}
          . The text of messages isn’t searched.
        </p>
        {!result.complete && (
          <p role="status" className="mt-1 text-sm font-medium text-ink">
            Only the {result.searchedCount.toLocaleString()} most recently
            active {what} were searched. Older ones may match too.
          </p>
        )}
        {matchCount > tickets.length && (
          <p className="mt-1 text-sm font-medium text-ink">
            Showing the {tickets.length} most recently active. Add a word to
            narrow it down.
          </p>
        )}
      </div>
      {tickets.length > 0 && (
        <ul className="flex flex-col divide-y divide-line-faint rounded-lg border border-line">
          {tickets.map((ticket) => (
            <li key={ticket.id}>
              <TicketRow ticket={ticket} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
