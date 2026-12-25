import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter, Route, Routes } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import type { SelectedInstance } from "../selectedInstance";
import { HouseholdTransactionPage } from "./HouseholdTransactionPage";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

const instance: SelectedInstance = {
  id: "inst-home",
  slug: "home",
  name: "Example Household",
  role: "OWNER",
  kind: "HOUSEHOLD",
};

function txn(over: Record<string, unknown> = {}) {
  return {
    __typename: "HouseholdTransaction",
    id: "t1",
    accountId: "acc-card",
    postedDate: "2026-01-05",
    amountCents: -4500,
    currency: "USD",
    description: "HOTEL EXAMPLE",
    balanceAfterCents: null,
    bankTxnType: "DEBIT",
    bankCategory: null,
    bankMerchant: "Hotel Example",
    batchId: "batch-1",
    lineNo: 7,
    provisional: false,
    manual: false,
    sourceRef: null,
    matchedTxnId: null,
    voidedAt: null,
    voidReason: null,
    provisionalMatch: null,
    kind: "SPEND",
    category: "travel.accommodation",
    merchantId: "m-hotel",
    tags: ["trip"],
    beneficiaryPersonId: null,
    essential: null,
    business: null,
    eventId: "ev-1",
    spread: { from: "2026-01-05", to: "2027-01-04" },
    transferTxnId: null,
    refundOfTxnId: null,
    refundedByTxnIds: ["r1"],
    splits: [],
    financeLink: null,
    audCents: null,
    provenance: [
      {
        field: "KIND",
        source: "RULE",
        confidence: 100,
        confirmed: false,
        ruleId: "rule-1",
      },
      {
        field: "EVENT",
        source: "HUMAN",
        confidence: 100,
        confirmed: true,
        ruleId: null,
      },
    ],
    followUp: null,
    ...over,
  };
}

function usePage(
  found = true,
  over: Record<string, unknown> = {},
  receipts: unknown[] = [],
) {
  server.use(
    relayEndpoint.query("HouseholdTransactionPageQuery", () =>
      HttpResponse.json({
        data: {
          householdTransactionsById: found ? [txn(over)] : [],
          householdReceipts: receipts,
          householdAccounts: [
            { __typename: "HouseholdAccount", id: "acc-card", name: "Card" },
          ],
          householdPeople: [],
          householdMerchants: [
            { __typename: "HouseholdMerchant", id: "m-hotel", name: "Hotel" },
          ],
          householdEvents: [
            {
              __typename: "HouseholdEvent",
              id: "ev-1",
              name: "Big trip",
              description: "Everything in March",
              archived: false,
            },
          ],
          householdCategories: [
            { id: "travel.accommodation", label: "Travel: Accommodation" },
          ],
          householdRules: [
            { __typename: "HouseholdRule", id: "rule-1", name: "Hotels" },
          ],
        },
      }),
    ),
    relayEndpoint.query("HouseholdTransactionPageRateQuery", () =>
      HttpResponse.json({
        data: {
          householdFxRate: {
            __typename: "HouseholdFxRate",
            date: "2026-01-02",
            rate: "0.5000",
          },
        },
      }),
    ),
    relayEndpoint.query("HouseholdTransactionPageLinkedQuery", () =>
      HttpResponse.json({
        data: {
          householdTransactionsById: [
            {
              __typename: "HouseholdTransaction",
              id: "r1",
              accountId: "acc-card",
              postedDate: "2026-01-09",
              amountCents: 1000,
              currency: "USD",
              description: "HOTEL REFUND",
            },
          ],
        },
      }),
    ),
    relayEndpoint.query("HouseholdTransactionPageHistoryQuery", () =>
      HttpResponse.json({
        data: {
          householdEnrichmentHistory: [
            {
              __typename: "HouseholdEnrichmentEvent",
              id: "h1",
              createdAt: 1767600000,
              action: "CONFIRM",
              source: "HUMAN",
              confidence: null,
              fields: ["EVENT"],
            },
          ],
        },
      }),
    ),
  );
}

function renderPage() {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter initialEntries={["/app/home/household/txn/t1"]}>
      <RelayEnvironmentProvider environment={environment}>
        <SelectedInstanceContext value={instance}>
          <Routes>
            <Route
              path="/app/:slug/household/txn/:txnId"
              element={<HouseholdTransactionPage />}
            />
          </Routes>
        </SelectedInstanceContext>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
}

describe("HouseholdTransactionPage", () => {
  it("shows the bank's facts, the meaning, its event and its links", async () => {
    usePage();
    renderPage();
    expect(
      await screen.findByRole("heading", { name: "HOTEL EXAMPLE" }),
    ).toBeInTheDocument();
    // A foreign amount, with what it roughly is in AUD and at what rate.
    expect(await screen.findByText(/About -90\.00 AUD/)).toHaveTextContent(
      "at 0.5000 USD per AUD, the rate for 2026-01-02",
    );
    expect(screen.getByText("batch-1, line 7")).toBeInTheDocument();
    expect(screen.getByText("Travel: Accommodation")).toBeInTheDocument();
    // The event is named, described, and leads to what else is in it.
    const event = screen.getByRole("link", { name: "Big trip" });
    expect(event).toHaveAttribute(
      "href",
      "/app/home/household/explore?period=24m&event=ev-1",
    );
    expect(event.closest("dd")).toHaveTextContent("Everything in March");
    // What it covers, when that is more than the day it was paid.
    const spread = screen.getByText(/counted over these 365 days/);
    expect(spread).toHaveTextContent("Spread over the 12 months from payment");
    expect(spread.closest("dd")).toHaveTextContent("2026-01-05 to 2027-01-04");
    // Who set each field.
    expect(screen.getByText("a rule (Hotels)")).toBeInTheDocument();
    expect(screen.getByText("Not yet")).toBeInTheDocument();
    // A linked transaction is a link to its own page.
    expect(
      await screen.findByRole("link", {
        name: "2026-01-09 · Card · 10.00 USD · HOTEL REFUND",
      }),
    ).toHaveAttribute("href", "/app/home/household/txn/r1");
    // Its history.
    expect(
      await screen.findByRole("cell", { name: "Confirmed" }),
    ).toBeInTheDocument();
  });

  it("shows the exact AUD amount instead of an estimate when it has one", async () => {
    usePage(true, { audCents: 7123 });
    renderPage();
    expect(
      await screen.findByRole("heading", { name: "HOTEL EXAMPLE" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/-71\.23 AUD/).closest("dd")).toHaveTextContent(
      "-71.23 AUD (exactly, from a receipt or purchase confirmation)",
    );
    expect(screen.queryByText(/About/)).not.toBeInTheDocument();
  });

  it("says so when there is no such transaction", async () => {
    usePage(false);
    renderPage();
    expect(
      await screen.findByText(/There is no such transaction/),
    ).toBeInTheDocument();
  });
  it("shows a provisional transaction as one, with its receipt", async () => {
    usePage(
      true,
      {
        provisional: true,
        manual: true,
        batchId: null,
        lineNo: null,
        sourceRef: "order 1234",
        currency: "AUD",
        refundedByTxnIds: [],
      },
      [
        {
          __typename: "HouseholdReceipt",
          id: "rc1",
          hasFile: true,
          filename: "receipt.pdf",
          text: "HOTEL EXAMPLE\nTOTAL 45.00",
          merchantName: "Hotel Example",
          purchasedOn: "2026-01-04",
          totalCents: 4500,
          currency: "AUD",
          items: [
            {
              line: 1,
              kind: "PRODUCT",
              name: "One night",
              quantity: "1",
              unit: null,
              amountCents: 4500,
            },
          ],
        },
      ],
    );
    renderPage();
    expect(
      await screen.findByText(/Provisional: entered from a receipt/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "What was entered" }),
    ).toBeInTheDocument();
    expect(screen.getByText("order 1234")).toBeInTheDocument();
    expect(screen.queryByText(/line 7/)).not.toBeInTheDocument();
    // The receipt: what it says, its lines, and its file as a download.
    expect(
      screen.getByRole("heading", { name: "Receipts" }),
    ).toBeInTheDocument();
    expect(screen.getByText("One night")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "receipt.pdf" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/TOTAL 45\.00/)).toBeInTheDocument();
  });
});
