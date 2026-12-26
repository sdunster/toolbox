import { afterAll, afterEach, beforeAll, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter, Route, Routes, useParams } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import { ACME } from "../testInstances";
import { NewTicketPage } from "./NewTicketPage";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  vi.unstubAllGlobals();
  server.resetHandlers();
});
afterAll(() => server.close());

const UPLOAD = "https://storage.example.com/put";

function OpenedTicket() {
  return <p>ticket {useParams().id}</p>;
}

function renderPage() {
  render(
    <MemoryRouter initialEntries={["/app/acme/tickets/new"]}>
      <SelectedInstanceContext value={ACME}>
        <RelayEnvironmentProvider
          environment={createUnauthenticatedGraphQLEnvironment()}
        >
          <Routes>
            <Route path="/app/acme/tickets/new" element={<NewTicketPage />} />
            <Route path="/app/acme/tickets/:id" element={<OpenedTicket />} />
          </Routes>
        </RelayEnvironmentProvider>
      </SelectedInstanceContext>
    </MemoryRouter>,
  );
  return UserEvent.setup();
}

const send = () => screen.getByRole("button", { name: "Send and open ticket" });

async function fillIn(user: ReturnType<typeof UserEvent.setup>) {
  await user.type(screen.getByLabelText("To"), "Bob@Example.com, amy@x.test");
  await user.type(screen.getByLabelText("Cc (optional)"), "cc@x.test");
  await user.type(screen.getByLabelText("Subject"), "Your kiosk");
  await user.type(screen.getByLabelText("Message"), "Is it working?");
}

/** Uploads are given the keys `key-1`, `key-2`…; `status` is storage's answer. */
function takeUploads(status: () => number) {
  let uploads = 0;
  server.use(
    relayEndpoint.mutation("NewTicketPageCreateUploadMutation", () =>
      HttpResponse.json({
        data: {
          createNewTicketAttachmentUpload: {
            key: `key-${++uploads}`,
            uploadUrl: UPLOAD,
          },
        },
      }),
    ),
  );
  // Not through msw: Vitest can't read a jsdom file to send it.
  const send = globalThis.fetch;
  vi.stubGlobal("fetch", (url: string, init?: RequestInit) =>
    url === UPLOAD
      ? Promise.resolve(new Response(null, { status: status() }))
      : send(url, init),
  );
}

it("sends the email with its files, then shows the ticket", async () => {
  const sent: unknown[] = [];
  takeUploads(() => 200);
  server.use(
    relayEndpoint.mutation("NewTicketPageMutation", ({ variables }) => {
      sent.push(variables);
      return HttpResponse.json({
        data: { openTicket: { ticket: { __typename: "Ticket", id: "t9" } } },
      });
    }),
  );
  const user = renderPage();
  expect(send()).toBeDisabled();
  await fillIn(user);
  await user.upload(
    screen.getByLabelText(/Attach files/),
    new File(["x"], "notes.txt", { type: "text/plain" }),
  );
  await screen.findByText("uploaded");
  await user.click(send());

  expect(await screen.findByText("ticket t9")).toBeInTheDocument();
  expect(sent).toEqual([
    {
      instanceId: ACME.id,
      input: {
        to: ["bob@example.com", "amy@x.test"],
        cc: ["cc@x.test"],
        subject: "Your kiosk",
        body: "Is it working?",
        attachmentKeys: ["key-1"],
      },
    },
  ]);
});

it("won't send to something that isn't an address", async () => {
  const user = renderPage();
  await fillIn(user);
  expect(send()).toBeEnabled();
  await user.type(screen.getByLabelText("To"), ", nobody");
  expect(screen.getByRole("alert")).toHaveTextContent(
    "Not an email address: nobody",
  );
  expect(send()).toBeDisabled();
});

it("won't send without a file whose upload failed until it is removed", async () => {
  takeUploads(() => 500);
  const user = renderPage();
  await fillIn(user);
  await user.upload(
    screen.getByLabelText(/Attach files/),
    new File(["x"], "notes.txt", { type: "text/plain" }),
  );
  await screen.findByText(/upload failed/);
  expect(send()).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "Remove" }));
  expect(send()).toBeEnabled();
});

it("keeps what was written, and says why, when it is refused", async () => {
  server.use(
    relayEndpoint.mutation("NewTicketPageMutation", () =>
      HttpResponse.json({
        data: null,
        errors: [{ message: "Every recipient is undeliverable." }],
      }),
    ),
  );
  const user = renderPage();
  await fillIn(user);
  await user.click(send());
  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Every recipient is undeliverable. Your draft is unchanged.",
    ),
  );
  expect(screen.getByLabelText("Message")).toHaveValue("Is it working?");
});
