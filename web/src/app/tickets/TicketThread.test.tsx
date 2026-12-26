import { Suspense } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import {
  graphql,
  useLazyLoadQuery,
  RelayEnvironmentProvider,
} from "react-relay";
import { MemoryRouter } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import { ACME } from "../testInstances";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { CurrentUserContext } from "../../auth/CurrentUserContext";
import { TicketThread } from "./TicketThread";
import type { TicketThreadHarnessQuery } from "./__generated__/TicketThreadHarnessQuery.graphql";

const fakeCurrentUser = {
  id: "user-agent",
  email: "agent@example.com",
  name: "Adrian Agent",
  enabled: true,
} as never;

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

const harnessQuery = graphql`
  query TicketThreadHarnessQuery($id: ID!) @throwOnFieldError {
    ticket(id: $id) {
      ...TicketThread_ticket
    }
  }
`;

function baseTicket() {
  return {
    __typename: "Ticket",
    id: "ticket-1",
    number: 42,
    subject: "Printer is on fire",
    createdAt: Math.floor(Date.now() / 1000) - 7200,
    status: "OPEN",
    assigneeUserId: null,
    assignee: null,
    requesterEmails: ["customer@example.com"],
    ccEmails: [],
    undeliverableEmails: [] as {
      email: string;
      reason: string;
      suppressedAt: number;
    }[],
    instance: {
      __typename: "Instance",
      id: "inst-1",
      members: [
        {
          user: {
            __typename: "User",
            id: "user-agent",
            name: "Adrian Agent",
            email: "agent@example.com",
          },
        },
        {
          user: {
            __typename: "User",
            id: "user-colleague",
            name: "Casey Colleague",
            email: "casey@example.com",
          },
        },
      ],
    },
    messages: [
      {
        __typename: "TicketMessage",
        id: "msg-1",
        kind: "INBOUND",
        fromEmail: "customer@example.com",
        author: null,
        toEmails: ["support@example.com"],
        ccEmails: [],
        bodyText: "It's actually on fire, please help.",
        createdAt: Math.floor(Date.now() / 1000) - 7200,
        attachments: [],
        deliveries: [],
        rfcMessageId: null as string | null,
        openedAt: null as number | null,
        clickedAt: null as number | null,
      },
      {
        __typename: "TicketMessage",
        id: "msg-2",
        kind: "NOTE",
        fromEmail: null,
        author: {
          __typename: "User",
          id: "user-agent",
          name: "Adrian Agent",
          email: "agent@example.com",
        },
        toEmails: [],
        ccEmails: [],
        bodyText: "Definitely do not reply-all with the fire department joke.",
        createdAt: Math.floor(Date.now() / 1000) - 3600,
        attachments: [],
        deliveries: [],
        rfcMessageId: null as string | null,
        openedAt: null as number | null,
        clickedAt: null as number | null,
      },
    ],
  };
}

function Harness({ id }: { id: string }) {
  const data = useLazyLoadQuery<TicketThreadHarnessQuery>(harnessQuery, {
    id,
  });
  if (!data.ticket) return <p>not found</p>;
  return <TicketThread ticket={data.ticket} />;
}

function renderHarness() {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter>
      <SelectedInstanceContext value={ACME}>
        <CurrentUserContext value={fakeCurrentUser}>
          <RelayEnvironmentProvider environment={environment}>
            <Suspense fallback="loading">
              <Harness id="ticket-1" />
            </Suspense>
          </RelayEnvironmentProvider>
        </CurrentUserContext>
      </SelectedInstanceContext>
    </MemoryRouter>,
  );
}

describe("TicketThread — message kinds", () => {
  it("renders an internal note distinctly from a customer-facing message", async () => {
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({ data: { ticket: baseTicket() } }),
      ),
    );

    renderHarness();

    // The note is unmistakably labelled — not just styled — as internal.
    expect(
      await screen.findByText("Internal note — not sent to the customer"),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        "Definitely do not reply-all with the fire department joke.",
      ),
    ).toBeInTheDocument();

    // The customer's own inbound message carries no such label.
    expect(
      screen.getByText("It's actually on fire, please help."),
    ).toBeInTheDocument();
    expect(
      screen.queryAllByText("Internal note — not sent to the customer"),
    ).toHaveLength(1);
  });
});

describe("TicketThread — delivery status", () => {
  it("shows what the mail provider reported for each recipient of a reply", async () => {
    const ticket = baseTicket();
    ticket.messages.push({
      __typename: "TicketMessage",
      id: "msg-sent",
      kind: "REPLY",
      rfcMessageId: "<sent@example.com>",
      fromEmail: null,
      author: {
        __typename: "User",
        id: "user-agent",
        name: "Adrian Agent",
        email: "agent@example.com",
      },
      toEmails: ["customer@example.com"],
      ccEmails: ["gone@example.com"],
      bodyText: "We're on it.",
      createdAt: Math.floor(Date.now() / 1000),
      attachments: [],
      deliveries: [
        {
          email: "customer@example.com",
          status: "DELIVERED",
          detail: "250 OK",
        },
        {
          email: "gone@example.com",
          status: "BOUNCED",
          detail: "Permanent/General: 550 5.1.1 user unknown",
        },
      ],
      openedAt: Math.floor(Date.now() / 1000),
      clickedAt: null,
    } as (typeof ticket.messages)[number]);
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({ data: { ticket } }),
      ),
    );

    renderHarness();

    expect(
      await screen.findByText("customer@example.com: Delivered"),
    ).toBeInTheDocument();
    const bounced = screen.getByText("gone@example.com: Bounced");
    expect(bounced).toHaveAttribute(
      "title",
      "Permanent/General: 550 5.1.1 user unknown",
    );
    // Opened is for the message as a whole, not one recipient; no click yet.
    expect(screen.getByText("Opened")).toHaveAttribute(
      "title",
      expect.stringContaining("Approximate"),
    );
    expect(screen.queryByText("Link clicked")).not.toBeInTheDocument();
    // Messages with no events (the inbound one, the note) show nothing.
    expect(
      screen.getAllByRole("list", { name: "Delivery status" }),
    ).toHaveLength(1);
  });
});

describe("TicketThread — an email that couldn't be sent", () => {
  it("says so on the message, and on no other kind", async () => {
    const ticket = baseTicket();
    ticket.messages.push({
      ...ticket.messages[1],
      id: "msg-unsent",
      kind: "REPLY",
      bodyText: "We're on it.",
    });
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({ data: { ticket } }),
      ),
    );
    renderHarness();
    const unsent = await screen.findByText(/This email couldn’t be sent/);
    expect(unsent.closest("li")).toHaveTextContent("We're on it.");
  });
});

describe("TicketThread — undeliverable addresses", () => {
  it("flags a requester or CC that Toolbox won't mail", async () => {
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({
          data: {
            ticket: {
              ...baseTicket(),
              ccEmails: ["gone@example.com"],
              undeliverableEmails: [
                {
                  email: "gone@example.com",
                  reason: "HARD_BOUNCE",
                  suppressedAt: 1_760_000_000,
                },
              ],
            },
          },
        }),
      ),
    );

    renderHarness();

    const chip = (await screen.findByText("(undeliverable)")).closest("li");
    expect(chip).toHaveTextContent("gone@example.com");
    expect(chip?.getAttribute("title")).toMatch(/bounced permanently/);
    // The working requester carries no such flag.
    expect(
      screen.getAllByText("(undeliverable)", { exact: false }),
    ).toHaveLength(1);
  });
});

describe("TicketThread — reply mutation", () => {
  it("appends a reply to the thread without a full query refetch", async () => {
    let harnessCalls = 0;
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () => {
        harnessCalls += 1;
        return HttpResponse.json({ data: { ticket: baseTicket() } });
      }),
      relayEndpoint.mutation("ReplyFormMutation", ({ variables }) =>
        HttpResponse.json({
          data: {
            replyToTicket: {
              __typename: "TicketMessage",
              id: "msg-3",
              kind: "REPLY",
              rfcMessageId: "<sent@example.com>",
              fromEmail: null,
              author: {
                __typename: "User",
                id: "user-agent",
                name: "Adrian Agent",
                email: "agent@example.com",
              },
              toEmails: ["customer@example.com"],
              ccEmails: [],
              bodyText: variables.body,
              createdAt: Math.floor(Date.now() / 1000),
              attachments: [],
              deliveries: [],
              openedAt: null,
              clickedAt: null,
            },
          },
        }),
      ),
    );

    const user = UserEvent.setup();
    renderHarness();

    await screen.findByText("It's actually on fire, please help.");
    await waitFor(() => expect(harnessCalls).toBe(1));

    await user.type(
      screen.getByLabelText("Reply to customer"),
      "We've dispatched someone.",
    );
    await user.click(screen.getByRole("button", { name: "Send reply" }));

    expect(
      await screen.findByText("We've dispatched someone."),
    ).toBeInTheDocument();
    // Still just the one initial fetch — the reply landed via the
    // mutation's own updater (appending onto `ticket.messages`), not a
    // second round trip through the ticket query.
    expect(harnessCalls).toBe(1);
  });

  it("shows why a reply was refused when nobody can receive it", async () => {
    const refusal =
      "Every recipient of this ticket is undeliverable: customer@example.com (hard bounce). Add a working address before sending.";
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({ data: { ticket: baseTicket() } }),
      ),
      relayEndpoint.mutation("ReplyFormMutation", () =>
        HttpResponse.json({
          data: null,
          errors: [
            {
              message: refusal,
              path: ["replyToTicket"],
              extensions: { code: "CONFLICT" },
            },
          ],
        }),
      ),
    );

    const user = UserEvent.setup();
    renderHarness();

    await screen.findByText("It's actually on fire, please help.");
    await user.type(screen.getByLabelText("Reply to customer"), "Hello?");
    await user.click(screen.getByRole("button", { name: "Send reply" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(refusal);
  });
});

describe("TicketThread — assignment", () => {
  it("lets an agent hand the ticket to a colleague", async () => {
    let assignedTo: unknown = undefined;
    server.use(
      relayEndpoint.query("TicketThreadHarnessQuery", () =>
        HttpResponse.json({ data: { ticket: baseTicket() } }),
      ),
      relayEndpoint.mutation("AssigneeControlMutation", ({ variables }) => {
        assignedTo = variables.userId;
        return HttpResponse.json({
          data: {
            assignTicket: {
              __typename: "Ticket",
              id: "ticket-1",
              assigneeUserId: "user-colleague",
              assignee: {
                __typename: "User",
                id: "user-colleague",
                name: "Casey Colleague",
                email: "casey@example.com",
              },
            },
          },
        });
      }),
    );

    const user = UserEvent.setup();
    renderHarness();

    const picker = await screen.findByLabelText("Assignee");
    await user.selectOptions(picker, "user-colleague");

    await waitFor(() => expect(assignedTo).toBe("user-colleague"));
    expect(picker).toHaveValue("user-colleague");
  });
});
