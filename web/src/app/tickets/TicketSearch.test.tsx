import { Suspense } from "react";
import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { render, screen } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import { ACME } from "../testInstances";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { TicketSearchForm, TicketSearchResults } from "./TicketSearch";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

const ticket = {
  __typename: "Ticket",
  id: "t1",
  number: 42,
  subject: "Printer on fire",
  status: "CLOSED",
  requesterEmails: ["customer@example.com"],
  lastActivityAt: 1_700_000_000,
  assignee: null,
  hasAttachments: false,
};

function renderResults(result: object) {
  server.use(
    relayEndpoint.query("TicketSearchQuery", ({ variables }) => {
      expect(variables).toEqual({
        instanceId: "inst-1",
        query: "printer",
        status: "ALL",
      });
      return HttpResponse.json({ data: { searchTickets: result } });
    }),
  );
  render(
    <MemoryRouter>
      <SelectedInstanceContext value={ACME}>
        <RelayEnvironmentProvider
          environment={createUnauthenticatedGraphQLEnvironment()}
        >
          <Suspense fallback="loading">
            <TicketSearchResults
              instanceId="inst-1"
              query="printer"
              status="ALL"
            />
          </Suspense>
        </RelayEnvironmentProvider>
      </SelectedInstanceContext>
    </MemoryRouter>,
  );
}

describe("TicketSearchResults", () => {
  it("lists the matches and says message text isn't searched", async () => {
    renderResults({
      tickets: [ticket],
      matchCount: 1,
      searchedCount: 80,
      complete: true,
    });
    expect(await screen.findByText("Printer on fire")).toBeInTheDocument();
    expect(
      screen.getByText(/text of messages isn’t searched/),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Older ones may match/)).not.toBeInTheDocument();
  });

  it("says when older tickets weren't searched, even with no match", async () => {
    renderResults({
      tickets: [],
      matchCount: 0,
      searchedCount: 5000,
      complete: false,
    });
    expect(
      await screen.findByText("No tickets match “printer”"),
    ).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent(
      "Only the 5,000 most recently active tickets were searched.",
    );
  });

  it("says when there are more matches than it shows", async () => {
    renderResults({
      tickets: [ticket],
      matchCount: 250,
      searchedCount: 900,
      complete: true,
    });
    expect(await screen.findByText(/250 matching/)).toBeInTheDocument();
    expect(screen.getByText(/Showing the 1 most recently/)).toBeInTheDocument();
  });
});

describe("TicketSearchForm", () => {
  it("searches on submit, and clearing the box goes back to the list", async () => {
    const onSearch = vi.fn();
    render(<TicketSearchForm query="" onSearch={onSearch} />);
    const user = UserEvent.setup();
    const box = screen.getByRole("searchbox", { name: "Search tickets" });
    await user.type(box, " printer {Enter}");
    expect(onSearch).toHaveBeenLastCalledWith("printer");
    await user.clear(box);
    expect(onSearch).toHaveBeenLastCalledWith("");
  });
});
