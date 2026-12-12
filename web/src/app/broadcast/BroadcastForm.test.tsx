import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { BroadcastForm } from "./BroadcastForm";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

const SENDERS = [
  { id: "s-1", name: "SES Activity Updates", address: "updates@seslogin.test" },
  { id: "s-2", name: "Product news", address: "news@seslogin.test" },
];

function renderForm(
  onSent = vi.fn(),
  domains = ["seslogin.test"],
  senders: typeof SENDERS = [],
) {
  render(
    <RelayEnvironmentProvider
      environment={createUnauthenticatedGraphQLEnvironment()}
    >
      <BroadcastForm
        instanceId="inst-1"
        defaultFromName="seslogin Support"
        domains={domains}
        senders={senders}
        onSent={onSent}
      />
    </RelayEnvironmentProvider>,
  );
  return onSent;
}

function fill({ from = true } = {}) {
  fireEvent.change(screen.getByLabelText("Recipients"), {
    target: { value: "Alice@example.com\nbob@example.com, alice@example.com" },
  });
  if (from) {
    fireEvent.change(screen.getByLabelText("From address"), {
      target: { value: "news" },
    });
  }
  fireEvent.change(screen.getByLabelText("Subject"), {
    target: { value: "New in seslogin" },
  });
  fireEvent.change(screen.getByLabelText("Message"), {
    target: { value: "We shipped a thing." },
  });
}

describe("BroadcastForm", () => {
  it("counts de-duplicated recipients and reviews before sending", async () => {
    let variables: Record<string, unknown> | undefined;
    server.use(
      relayEndpoint.mutation("BroadcastFormMutation", ({ variables: v }) => {
        variables = v;
        return HttpResponse.json({
          data: {
            sendBroadcast: {
              id: "b-1",
              subject: "New in seslogin",
              fromAddress: "news@seslogin.test",
              recipientCount: 2,
              pendingCount: 1,
              inProgress: true,
              estimatedFinishAt: 1_800_000_000,
              recipients: [
                {
                  email: "alice@example.com",
                  sendStatus: "PENDING",
                  error: null,
                },
                {
                  email: "bob@example.com",
                  sendStatus: "SUPPRESSED",
                  error: "bob@example.com (hard bounce)",
                },
              ],
            },
          },
        });
      }),
    );
    const onSent = renderForm();
    fill();
    expect(screen.getByText(/2 addresses/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(screen.getByText("Send to 2 recipients?")).toBeTruthy();
    expect(screen.getByText(/within a minute/)).toBeTruthy();
    expect(
      screen.getByText("seslogin Support <news@seslogin.test>"),
    ).toBeTruthy();
    expect(variables).toBeUndefined();

    fireEvent.click(screen.getByRole("button", { name: "Send now" }));
    await waitFor(() =>
      expect(screen.getByRole("status").textContent).toContain(
        "Queued “New in seslogin” for 1 of 2 recipients",
      ),
    );
    expect(screen.getByRole("status").textContent).toContain(
      "Sending 5 every 5 minutes",
    );
    expect(screen.getByText(/hard bounce/)).toBeTruthy();
    expect(onSent).toHaveBeenCalledOnce();
    expect(variables).toEqual({
      instanceId: "inst-1",
      input: {
        fromAddress: "news@seslogin.test",
        fromName: null,
        subject: "New in seslogin",
        body: "We shipped a thing.",
        recipients: ["alice@example.com", "bob@example.com"],
      },
    });
  });

  it("accepts more than 100 recipients and says how long they'll take", () => {
    renderForm();
    fill();
    const many = Array.from({ length: 117 }, (_, i) => `r${i}@example.com`);
    fireEvent.change(screen.getByLabelText("Recipients"), {
      target: { value: many.join("\n") },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(screen.getByText("Send to 117 recipients?")).toBeTruthy();
    expect(screen.getByText(/5 at a time, every 5 minutes/)).toBeTruthy();
    expect(screen.getByText(/about 1 h 55 min in all/)).toBeTruthy();
  });

  it("won't review with an invalid recipient", () => {
    renderForm();
    fill();
    fireEvent.change(screen.getByLabelText("Recipients"), {
      target: { value: "alice@example.com\nnot-an-email" },
    });
    expect(screen.getByRole("alert").textContent).toContain("not-an-email");
    expect(
      (screen.getByRole("button", { name: "Review" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);
  });

  it("shows the server's error and goes back to the form", async () => {
    server.use(
      relayEndpoint.mutation("BroadcastFormMutation", () =>
        HttpResponse.json({
          data: null,
          errors: [
            {
              message:
                "the From address must be on this instance's domain (seslogin.test)",
              extensions: { code: "INTERNAL_SERVER_ERROR" },
            },
          ],
        }),
      ),
    );
    renderForm();
    fill();
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    fireEvent.click(screen.getByRole("button", { name: "Send now" }));
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
    expect(screen.getByLabelText("Subject")).toBeTruthy();
  });

  it("sends as the first saved sender by default", async () => {
    let variables: Record<string, unknown> | undefined;
    server.use(
      relayEndpoint.mutation("BroadcastFormMutation", ({ variables: v }) => {
        variables = v;
        return HttpResponse.json({
          data: {
            sendBroadcast: {
              id: "b-1",
              subject: "New in seslogin",
              fromAddress: "updates@seslogin.test",
              recipientCount: 2,
              pendingCount: 2,
              inProgress: true,
              estimatedFinishAt: 1_800_000_000,
              recipients: [],
            },
          },
        });
      }),
    );
    renderForm(vi.fn(), ["seslogin.test"], SENDERS);
    expect(screen.queryByLabelText("From address")).toBeNull();
    fill({ from: false });
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(
      screen.getByText("SES Activity Updates <updates@seslogin.test>"),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Send now" }));
    await waitFor(() => expect(variables).toBeDefined());
    expect(variables?.input).toMatchObject({
      fromAddress: "updates@seslogin.test",
      fromName: "SES Activity Updates",
    });
  });

  it("can switch from a saved sender to typing an address", () => {
    renderForm(vi.fn(), ["seslogin.test"], SENDERS);
    fireEvent.change(screen.getByLabelText("Send as"), {
      target: { value: "" },
    });
    fill();
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(
      screen.getByText("seslogin Support <news@seslogin.test>"),
    ).toBeTruthy();
  });

  it("explains when the instance has no domain to send from", () => {
    renderForm(vi.fn(), []);
    expect(screen.getByText(/no inbound address/)).toBeTruthy();
  });
});
