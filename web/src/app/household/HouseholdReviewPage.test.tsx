import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import type { SelectedInstance } from "../selectedInstance";
import { HouseholdReviewPage } from "./HouseholdReviewPage";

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
    postedDate: "2026-01-05",
    amountCents: -4500,
    currency: "AUD",
    description: `SHOP ${id}`,
    balanceAfterCents: null,
    bankTxnType: null,
    bankCategory: null,
    bankMerchant: null,
    kind: "SPEND",
    category: "food.groceries",
    merchantId: null,
    tags: [],
    beneficiaryPersonId: null,
    essential: null,
    business: null,
    eventId: null,
    spread: null,
    transferTxnId: null,
    refundOfTxnId: null,
    refundedByTxnIds: [],
    splits: [],
    financeLink: null,
    audCents: null,
    provenance: [
      { field: "KIND", source: "LLM", confidence: 90, confirmed: false },
      { field: "CATEGORY", source: "LLM", confidence: 90, confirmed: false },
    ],
    followUp: null,
    ...over,
  };
}

const confirmedProvenance = [
  { field: "KIND", source: "LLM", confidence: 90, confirmed: true },
  { field: "CATEGORY", source: "LLM", confidence: 90, confirmed: true },
];

function pageData(over: Record<string, unknown> = {}) {
  return {
    householdUnconfirmedTransactions: [
      txn("g1"),
      txn("g2", { postedDate: "2026-02-05" }),
      txn("pay", {
        kind: "INCOME",
        category: "income.salary",
        merchantId: "m-acme",
        amountCents: 500000,
        description: "ACME PTY LTD SALARY",
        provenance: [
          { field: "KIND", source: "LLM", confidence: 60, confirmed: false },
        ],
      }),
    ],
    householdFollowUps: [],
    householdReceiptCounts: [],
    householdFxRates: [{ date: "2026-01-02", rate: "0.5000" }],
    householdAccounts: [
      { __typename: "HouseholdAccount", id: "acc-1", name: "Everyday" },
    ],
    householdPeople: [],
    householdMerchants: [
      { __typename: "HouseholdMerchant", id: "m-acme", name: "Acme" },
    ],
    householdEvents: [],
    householdCategories: [
      { id: "food.groceries", label: "Groceries" },
      { id: "income.salary", label: "Salary" },
    ],
    ...over,
  };
}

function renderPage() {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter initialEntries={["/app/home/household/review"]}>
      <RelayEnvironmentProvider environment={environment}>
        <SelectedInstanceContext value={instance}>
          <HouseholdReviewPage />
        </SelectedInstanceContext>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
}

function usePage(over: Record<string, unknown> = {}) {
  server.use(
    relayEndpoint.query("HouseholdReviewPageQuery", () =>
      HttpResponse.json({ data: pageData(over) }),
    ),
  );
}

describe("HouseholdReviewPage", () => {
  it("shows a rough AUD equivalent beside a foreign amount", async () => {
    usePage({
      householdUnconfirmedTransactions: [
        txn("card", { currency: "USD", description: "APPLE CARD SHOP" }),
        // Before the first rate there is nothing to convert at.
        txn("early", {
          currency: "USD",
          postedDate: "2026-01-01",
          kind: "FEE",
          description: "EARLY FEE",
        }),
        // A receipt said what this one came to: shown instead of a guess.
        txn("receipt", {
          currency: "USD",
          description: "KIAMA CAFE",
          audCents: 7123,
          provenance: [
            { field: "KIND", source: "LLM", confidence: 90, confirmed: true },
            {
              field: "AUD_AMOUNT",
              source: "LLM",
              confidence: 90,
              confirmed: false,
            },
          ],
        }),
        txn("local"),
      ],
    });
    renderPage();
    const usd = (
      await screen.findByRole("link", { name: "APPLE CARD SHOP" })
    ).closest("tr")!;
    // USD 45.00 at 0.5 USD per AUD.
    expect(usd).toHaveTextContent("-45.00 USD≈ -90.00 AUD");
    const exact = screen
      .getByRole("link", { name: "KIAMA CAFE" })
      .closest("tr")!;
    expect(exact).toHaveTextContent("-45.00 USD= -71.23 AUD");
    expect(exact).not.toHaveTextContent("≈");
    // The amount is what is being proposed there; the kind is settled.
    const group = exact.closest("li")!;
    expect(group).toHaveTextContent(
      "Confirming accepts: Exact AUD amount · Already confirmed: Kind",
    );
    expect(
      screen.getByRole("link", { name: "EARLY FEE" }).closest("tr"),
    ).not.toHaveTextContent("≈");
    expect(
      screen.getByRole("link", { name: "SHOP local" }).closest("tr"),
    ).not.toHaveTextContent("≈");
  });

  it("groups identical proposals, least certain first", async () => {
    usePage();
    renderPage();
    const groups = await screen.findAllByRole("listitem");
    expect(groups).toHaveLength(2);
    // The 60-confidence salary comes before the two 90-confidence groceries.
    expect(
      within(groups[0]).getByRole("heading", {
        name: "Income · Salary · Acme",
      }),
    ).toBeInTheDocument();
    expect(within(groups[0]).getByText("Unsure 60")).toBeInTheDocument();
    expect(
      within(groups[1]).getByRole("heading", { name: "Spending · Groceries" }),
    ).toBeInTheDocument();
    expect(
      within(groups[1]).getByText("2 transactions, 2026-01-05 to 2026-02-05"),
    ).toBeInTheDocument();
    expect(
      within(groups[1]).getByRole("button", { name: "Confirm all 2" }),
    ).toBeInTheDocument();
    // A group's transactions are always listed.
    expect(screen.getByText("SHOP g1")).toBeInTheDocument();
  });

  it("confirms a whole group with ids only, and it leaves the list", async () => {
    let received: Record<string, unknown> | undefined;
    usePage();
    server.use(
      relayEndpoint.mutation(
        "HouseholdReviewPageConfirmMutation",
        ({ variables }) => {
          received = variables;
          return HttpResponse.json({
            data: {
              confirmHouseholdEnrichment: ["g1", "g2"].map((id) => ({
                transaction: txn(id, { provenance: confirmedProvenance }),
              })),
            },
          });
        },
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    await user.click(
      await screen.findByRole("button", { name: "Confirm all 2" }),
    );
    await waitFor(() =>
      expect(
        screen.queryByRole("heading", { name: "Spending · Groceries" }),
      ).not.toBeInTheDocument(),
    );
    expect(received).toEqual({
      instanceId: "inst-home",
      confirmations: [{ txnId: "g1" }, { txnId: "g2" }],
    });
    // The other group is untouched.
    expect(
      screen.getByRole("heading", { name: "Income · Salary · Acme" }),
    ).toBeInTheDocument();
  });

  it("flags one transaction with a note, and it moves to the flagged list", async () => {
    let received: Record<string, unknown> | undefined;
    usePage();
    server.use(
      relayEndpoint.mutation(
        "HouseholdReviewPageFlagMutation",
        ({ variables }) => {
          received = variables;
          return HttpResponse.json({
            data: {
              flagHouseholdFollowUp: [
                txn("pay", {
                  kind: "INCOME",
                  category: "income.salary",
                  merchantId: "m-acme",
                  amountCents: 500000,
                  description: "ACME PTY LTD SALARY",
                  provenance: [
                    {
                      field: "KIND",
                      source: "LLM",
                      confidence: 60,
                      confirmed: false,
                    },
                  ],
                  followUp: { note: "bonus?", flaggedAt: 1_780_000_000 },
                }),
              ],
            },
          });
        },
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    await user.click(
      await screen.findByRole("button", { name: "Flag for follow-up" }),
    );
    const note = screen.getByLabelText("What should you be asked? (optional)");
    await user.type(note, " bonus? ");
    // The other group's rows each have a "Flag" of their own.
    await user.click(
      within(note.closest("form")!).getByRole("button", { name: "Flag" }),
    );

    expect(
      await screen.findByRole("heading", { name: "Flagged for follow-up" }),
    ).toBeInTheDocument();
    expect(received).toEqual({
      instanceId: "inst-home",
      txnIds: ["pay"],
      note: "bonus?",
    });
    expect(screen.getByText(/— bonus\?$/)).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Remove flag" }),
    ).toBeInTheDocument();
    // Only the groceries group is still waiting.
    expect(screen.getAllByRole("listitem")).toHaveLength(1);
  });

  it("shows the server's message when a confirmation is refused", async () => {
    usePage();
    server.use(
      relayEndpoint.mutation("HouseholdReviewPageConfirmMutation", () =>
        HttpResponse.json({
          data: null,
          errors: [{ message: "transaction g1 was superseded" }],
        }),
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    await user.click(
      await screen.findByRole("button", { name: "Confirm all 2" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "transaction g1 was superseded",
    );
    expect(
      screen.getByRole("heading", { name: "Spending · Groceries" }),
    ).toBeInTheDocument();
  });

  it("filters to the unsure ones and searches descriptions", async () => {
    usePage();
    const user = UserEvent.setup();
    renderPage();
    await screen.findByRole("heading", { name: "Spending · Groceries" });
    await user.click(screen.getByRole("button", { name: "Unsure (below 80)" }));
    expect(
      screen.queryByRole("heading", { name: "Spending · Groceries" }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Income · Salary · Acme" }),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "All" }));
    await user.type(screen.getByLabelText("Search descriptions"), "shop g2");
    expect(
      screen.queryByRole("heading", { name: "Income · Salary · Acme" }),
    ).not.toBeInTheDocument();
    expect(screen.getByText("SHOP g2")).toBeInTheDocument();
  });

  it("says so when nothing is waiting", async () => {
    usePage({ householdUnconfirmedTransactions: [] });
    renderPage();
    expect(
      await screen.findByText("Nothing is waiting to be confirmed."),
    ).toBeInTheDocument();
  });

  it("shows the bank's details and the other side of a link", async () => {
    const transfer = [
      { field: "KIND", source: "LLM", confidence: 97, confirmed: false },
    ];
    usePage({
      householdAccounts: [
        { __typename: "HouseholdAccount", id: "acc-1", name: "Everyday" },
        { __typename: "HouseholdAccount", id: "acc-2", name: "Savings" },
      ],
      householdUnconfirmedTransactions: [
        txn("out", {
          kind: "TRANSFER",
          category: null,
          amountCents: -20000,
          description: "TO SAVINGS",
          transferTxnId: "in",
          bankTxnType: "TRANSFER DEBIT",
          bankCategory: "Internal transfers",
          balanceAfterCents: 123456,
          provenance: transfer,
        }),
        txn("in", {
          kind: "TRANSFER",
          category: null,
          accountId: "acc-2",
          amountCents: 20000,
          description: "FROM EVERYDAY",
          transferTxnId: "out",
          provenance: transfer,
        }),
        // Its purchase was confirmed earlier, so the page doesn't hold it.
        txn("back", {
          kind: "REFUND",
          amountCents: 1500,
          description: "SHOP REFUND",
          refundOfTxnId: "bought",
          provenance: [
            {
              field: "KIND",
              source: "RULE",
              confidence: 100,
              confirmed: false,
            },
          ],
        }),
        txn("paid", {
          kind: "INCOME",
          category: null,
          amountCents: 200000,
          description: "CLIENT PTY LTD",
          financeLink: { kind: "INVOICE_PAYMENT", recordId: "inv-1" },
          provenance: [
            { field: "KIND", source: "LLM", confidence: 92, confirmed: false },
          ],
        }),
      ],
    });
    let asked: unknown;
    server.use(
      relayEndpoint.query("HouseholdTxnDetailsByIdQuery", ({ variables }) => {
        asked = variables;
        return HttpResponse.json({
          data: {
            householdTransactionsById: [
              txn("bought", {
                postedDate: "2025-12-20",
                amountCents: -1500,
                description: "SHOP PURCHASE",
                provenance: confirmedProvenance,
              }),
            ],
          },
        });
      }),
      relayEndpoint.query("HouseholdTxnDetailsInvoiceQuery", () =>
        HttpResponse.json({
          data: {
            invoice: {
              __typename: "Invoice",
              id: "inv-1",
              displayNumber: "012",
              issueDate: "2026-01-02",
              totalCents: 200000,
              currency: "AUD",
              billTo: { name: "Client Pty Ltd" },
            },
          },
        }),
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    await screen.findByRole("button", { name: "Details of TO SAVINGS" });
    // A row's details are behind its disclosure triangle.
    expect(screen.queryByText(/Internal transfers/)).not.toBeInTheDocument();
    const details = (description: string) =>
      screen.getByRole("button", { name: `Details of ${description}` });
    await user.click(details("TO SAVINGS"));
    expect(details("TO SAVINGS")).toHaveAttribute("aria-expanded", "true");
    const out = screen.getByText("What the bank said").closest("td")!;
    expect(out).toHaveTextContent(
      "Type: TRANSFER DEBIT · Bank’s category: Internal transfers · Balance after: 1,234.56",
    );
    // Each value, who set it, and whether it is what's being asked.
    expect(
      within(out).getByRole("row", {
        name: "Kind Transfer an AI client 97 Waiting for your yes",
      }),
    ).toBeInTheDocument();
    expect(out).toHaveTextContent(
      "Transfer to: Savings · 2026-01-05 · 200.00 · FROM EVERYDAY",
    );
    await user.click(details("TO SAVINGS"));
    expect(screen.queryByText("What the bank said")).not.toBeInTheDocument();
    await user.click(details("FROM EVERYDAY"));
    expect(screen.getByText("Linked to").closest("td")).toHaveTextContent(
      "Transfer from: Everyday · 2026-01-05 · -200.00 · TO SAVINGS",
    );
    // The refund's purchase is fetched by id.
    await user.click(details("SHOP REFUND"));
    const purchase = await screen.findByRole("link", {
      name: "Everyday · 2025-12-20 · -15.00 · SHOP PURCHASE",
    });
    expect(purchase.closest("span")).toHaveTextContent(/^Refund of: Everyday/);
    // Each linked transaction, and each row, leads to that transaction.
    expect(purchase).toHaveAttribute("href", "/app/home/household/txn/bought");
    expect(screen.getByRole("link", { name: "SHOP REFUND" })).toHaveAttribute(
      "href",
      "/app/home/household/txn/back",
    );
    expect(asked).toEqual({ instanceId: "inst-home", ids: ["bought"] });
    expect(
      screen.getByRole("row", {
        name: "Kind Refund a rule 100 Waiting for your yes",
      }),
    ).toBeInTheDocument();
    await user.click(details("CLIENT PTY LTD"));
    expect(
      await screen.findByText(
        /Paid invoice 012 · Client Pty Ltd · issued 2026-01-02/,
      ),
    ).toHaveTextContent("2,000.00");
  });

  it("marks a transaction that has a receipt and shows it in the details", async () => {
    usePage({
      householdUnconfirmedTransactions: [
        txn("cafe", {
          description: "KIAMA CAFE",
          provenance: [
            {
              field: "KIND",
              source: "HUMAN",
              confidence: 100,
              confirmed: true,
            },
            {
              field: "CATEGORY",
              source: "LLM",
              confidence: 70,
              confirmed: false,
            },
          ],
        }),
        txn("plain", { kind: "FEE", description: "ACCOUNT FEE" }),
      ],
      householdReceiptCounts: [{ txnId: "cafe", count: 2 }],
    });
    let asked: unknown;
    server.use(
      relayEndpoint.query(
        "HouseholdTxnDetailsReceiptsQuery",
        ({ variables }) => {
          asked = variables;
          return HttpResponse.json({
            data: {
              householdReceipts: [
                {
                  __typename: "HouseholdReceipt",
                  id: "rc1",
                  hasFile: true,
                  filename: "cafe.pdf",
                  text: "KIAMA CAFE\nTOTAL 45.00",
                  merchantName: "Kiama Cafe",
                  purchasedOn: "2026-01-04",
                  totalCents: 4500,
                  currency: "AUD",
                  items: [
                    {
                      line: 1,
                      kind: "PRODUCT",
                      name: "Flat white",
                      quantity: "2",
                      unit: null,
                      amountCents: 4500,
                    },
                  ],
                },
              ],
            },
          });
        },
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    const row = (
      await screen.findByRole("link", { name: "KIAMA CAFE" })
    ).closest("tr")!;
    expect(
      within(row).getByRole("button", { name: "Open receipt (1 of 2)" }),
    ).toBeInTheDocument();
    expect(
      within(
        screen.getByRole("link", { name: "ACCOUNT FEE" }).closest("tr")!,
      ).queryByRole("button", { name: /receipt/ }),
    ).not.toBeInTheDocument();
    // What a yes accepts, and what is already settled.
    expect(row.closest("li")).toHaveTextContent(
      "Confirming accepts: Category · Already confirmed: Kind",
    );
    // Nothing is fetched until the row is opened.
    expect(asked).toBeUndefined();
    await user.click(
      screen.getByRole("button", { name: "Details of KIAMA CAFE" }),
    );
    expect(await screen.findByText("Flat white")).toBeInTheDocument();
    expect(asked).toEqual({ instanceId: "inst-home", ids: ["cafe"] });
    expect(
      screen.getByRole("button", { name: "cafe.pdf" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("row", {
        name: "Category Groceries an AI client 70 Waiting for your yes",
      }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("row", {
        name: "Kind Spending you 100 Already confirmed",
      }),
    ).toBeInTheDocument();
  });
});
