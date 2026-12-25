import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter, Route, Routes } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import type { SelectedInstance } from "../selectedInstance";
import { HouseholdTransactionsPage } from "./HouseholdTransactionsPage";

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

function txn(id: string, over: Record<string, unknown> = {}) {
  return {
    __typename: "HouseholdTransaction",
    id,
    accountId: "acc-1",
    postedDate: "2026-11-05",
    amountCents: -4500,
    currency: "AUD",
    description: `SHOP ${id.toUpperCase()}`,
    balanceAfterCents: 10000,
    bankTxnType: "DEBIT",
    bankCategory: null,
    bankMerchant: null,
    provisional: false,
    kind: "SPEND",
    category: "food.groceries",
    merchantId: "m1",
    tags: [],
    beneficiaryPersonId: null,
    essential: null,
    business: null,
    eventId: null,
    spread: null,
    audCents: null,
    transferTxnId: null,
    refundOfTxnId: null,
    refundedByTxnIds: [],
    splits: [],
    financeLink: null,
    provenance: [
      { field: "KIND", source: "LLM", confidence: 90, confirmed: false },
    ],
    followUp: null,
    ...over,
  };
}

/** Serves both queries, recording each transactions query's variables. */
function usePage(calls: Record<string, unknown>[]) {
  server.use(
    relayEndpoint.query("HouseholdTransactionsPageNamesQuery", () =>
      HttpResponse.json({
        data: {
          householdAccounts: [
            {
              __typename: "HouseholdAccount",
              id: "acc-1",
              name: "Everyday",
              closedOn: null,
            },
          ],
          householdPeople: [],
          householdMerchants: [
            { __typename: "HouseholdMerchant", id: "m1", name: "Grocer" },
          ],
          householdEvents: [],
          householdCategories: [
            {
              id: "food.groceries",
              group: "food",
              label: "Food: Groceries",
            },
          ],
          householdImportBatches: [
            {
              __typename: "HouseholdImportBatch",
              id: "b1",
              accountId: "acc-1",
              filename: "nov.csv",
              rangeStart: "2026-11-01",
              rangeEnd: "2026-11-30",
            },
          ],
        },
      }),
    ),
    relayEndpoint.query("HouseholdTransactionsPageQuery", ({ variables }) => {
      calls.push(variables);
      const q = (variables.filter as { search?: string } | null)?.search;
      const all = [
        txn("t1", { postedDate: "2026-11-01" }),
        txn("t2", { postedDate: "2026-11-05", amountCents: 2000 }),
      ];
      return HttpResponse.json({
        data: {
          householdTransactions: q
            ? all.filter(
                (t) =>
                  t.description.includes(q.toUpperCase()) ||
                  (q === "drill" && t.id === "t1"),
              )
            : all,
          householdFxRates: [],
          householdReceiptCounts: [],
          householdTransactionSearchLines:
            variables.search === "drill"
              ? [
                  {
                    txnId: "t1",
                    receiptId: "r1",
                    line: 3,
                    name: "Drill bit set",
                    amountCents: 1995,
                  },
                ]
              : [],
          householdTransactionIssueCounts: [
            { issue: "NO_KIND", count: 0 },
            { issue: "MISSING_RECEIPT", count: 2 },
          ],
        },
      });
    }),
    relayEndpoint.query("HouseholdTxnDetailsReceiptsQuery", () =>
      HttpResponse.json({ data: { householdReceipts: [] } }),
    ),
  );
}

function renderPage(url: string) {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter initialEntries={[url]}>
      <RelayEnvironmentProvider environment={environment}>
        <SelectedInstanceContext value={instance}>
          <Routes>
            <Route
              path="/app/:slug/household/transactions"
              element={<HouseholdTransactionsPage />}
            />
          </Routes>
        </SelectedInstanceContext>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
}

describe("HouseholdTransactionsPage", () => {
  it("asks for what the URL says and lists newest first", async () => {
    const calls: Record<string, unknown>[] = [];
    usePage(calls);
    renderPage(
      "/app/home/household/transactions?batch=b1&account=acc-1&from=2026-11-01&to=2026-11-30",
    );
    const t2 = await screen.findByRole("link", { name: "SHOP T2" });
    const t1 = screen.getByRole("link", { name: "SHOP T1" });
    // Newest first.
    expect(
      t2.compareDocumentPosition(t1) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(calls[0]).toMatchObject({
      instanceId: "inst-home",
      accountId: "acc-1",
      from: "2026-11-01",
      to: "2026-11-30",
      filter: { batchId: "b1" },
    });
    expect(screen.getByLabelText("Statement")).toHaveValue("b1");
    expect(screen.getByText(/2 transactions/)).toHaveTextContent(
      "20.00 in, 45.00 out",
    );
  });

  it("opens a row's details behind its triangle", async () => {
    const calls: Record<string, unknown>[] = [];
    usePage(calls);
    renderPage(
      "/app/home/household/transactions?from=2026-11-01&to=2026-11-30",
    );
    await screen.findByRole("link", { name: "SHOP T1" });
    const row = screen.getByRole("link", { name: "SHOP T1" }).closest("tr")!;
    expect(
      within(row).getByText(/Spending · Food: Groceries · Grocer/),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Details of SHOP T1" }),
    );
    expect(
      screen.getByRole("button", { name: "Details of SHOP T1" }),
    ).toHaveAttribute("aria-expanded", "true");
  });

  it("searches after typing stops", async () => {
    const calls: Record<string, unknown>[] = [];
    usePage(calls);
    renderPage(
      "/app/home/household/transactions?from=2026-11-01&to=2026-11-30",
    );
    await screen.findByRole("link", { name: "SHOP T1" });
    await userEvent.type(screen.getByLabelText("Search"), "t2");
    await waitFor(() =>
      expect(
        screen.queryByRole("link", { name: "SHOP T1" }),
      ).not.toBeInTheDocument(),
    );
    expect(screen.getByRole("link", { name: "SHOP T2" })).toBeInTheDocument();
    expect(calls.at(-1)).toMatchObject({
      filter: { search: "t2" },
      search: "t2",
    });
  });

  it("shows the receipt items a search found, and searches further back", async () => {
    const calls: Record<string, unknown>[] = [];
    usePage(calls);
    renderPage(
      "/app/home/household/transactions?q=drill&from=2026-11-01&to=2026-11-30",
    );
    const row = (await screen.findByRole("link", { name: "SHOP T1" })).closest(
      "tr",
    )!;
    expect(
      within(row).getByRole("list", { name: "Matching receipt items" }),
    ).toHaveTextContent("Drill bit set · 19.95");
    await userEvent.click(
      screen.getByRole("button", { name: "Search back to 2024-11-29" }),
    );
    await waitFor(() =>
      expect(calls.at(-1)).toMatchObject({
        from: "2024-11-29",
        to: "2026-11-30",
        search: "drill",
      }),
    );
  });

  it("lists what needs attention and narrows to it", async () => {
    const calls: Record<string, unknown>[] = [];
    usePage(calls);
    renderPage(
      "/app/home/household/transactions?from=2026-11-01&to=2026-11-30",
    );
    const button = await screen.findByRole("button", {
      name: "Missing receipts (2)",
    });
    // An issue nothing has isn't offered.
    expect(
      screen.queryByRole("button", { name: /No kind yet/ }),
    ).not.toBeInTheDocument();
    await userEvent.click(button);
    await waitFor(() =>
      expect(calls.at(-1)).toMatchObject({
        filter: { issue: "MISSING_RECEIPT" },
      }),
    );
    expect(await screen.findByText(/Tag it no-receipt/)).toBeInTheDocument();
  });

  it("edits a transaction from its details", async () => {
    const calls: Record<string, unknown>[] = [];
    const saved: Record<string, unknown>[] = [];
    usePage(calls);
    server.use(
      relayEndpoint.mutation("HouseholdTxnEditorMutation", ({ variables }) => {
        saved.push(variables);
        return HttpResponse.json({
          data: {
            confirmHouseholdEnrichment: [
              {
                transaction: txn("t1", {
                  postedDate: "2026-11-01",
                  tags: ["garden"],
                  provenance: [
                    {
                      field: "KIND",
                      source: "LLM",
                      confidence: 90,
                      confirmed: true,
                    },
                    {
                      field: "TAGS",
                      source: "HUMAN",
                      confidence: 100,
                      confirmed: true,
                    },
                  ],
                }),
              },
            ],
          },
        });
      }),
    );
    renderPage(
      "/app/home/household/transactions?from=2026-11-01&to=2026-11-30",
    );
    await screen.findByRole("link", { name: "SHOP T1" });
    await userEvent.click(
      screen.getByRole("button", { name: "Details of SHOP T1" }),
    );
    await userEvent.click(screen.getByRole("button", { name: "Edit SHOP T1" }));
    const form = screen.getByRole("form", { name: "Edit this transaction" });
    expect(within(form).getByLabelText("Category")).toHaveValue(
      "food.groceries",
    );
    await userEvent.type(within(form).getByLabelText("Tags"), "garden");
    await userEvent.click(within(form).getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(
        screen.queryByRole("form", { name: "Edit this transaction" }),
      ).not.toBeInTheDocument(),
    );
    expect(saved[0]).toEqual({
      instanceId: "inst-home",
      confirmations: [{ txnId: "t1", tags: ["garden"], clear: [] }],
    });
    // The row shows the saved value.
    expect(screen.getAllByText(/#garden/).length).toBeGreaterThan(0);
  });

  it("says what is wrong with the range instead of asking", async () => {
    usePage([]);
    renderPage(
      "/app/home/household/transactions?from=2026-12-01&to=2026-11-01",
    );
    expect(
      await screen.findByText("The start date is after the end date."),
    ).toBeInTheDocument();
  });
});
