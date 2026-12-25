import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { render, screen, within, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter, useLocation } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import type { SelectedInstance } from "../selectedInstance";
import { HouseholdExplorePage } from "./HouseholdExplorePage";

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

/** This month, so every line is inside "Last 12 months" whenever this runs. */
const MONTH = new Date().toISOString().slice(0, 7);

function line(id: string, amountCents: number, over: object = {}) {
  return {
    part: null,
    date: `${MONTH}-01`,
    spread: null,
    amountCents,
    kind: "SPEND",
    category: "food.groceries",
    merchantId: null,
    beneficiaryPersonId: null,
    eventId: null,
    business: false,
    spending: true,
    transaction: {
      __typename: "HouseholdTransaction",
      id,
      postedDate: `${MONTH}-01`,
      description: `ROW ${id}`,
      accountId: "acc-1",
      amountCents,
      currency: "AUD",
      provisional: false,
    },
    ...over,
  };
}

function usePage(extra: object[] = [], spreadOutCents = 0) {
  let asked: unknown;
  server.use(
    relayEndpoint.query("HouseholdExplorePageQuery", ({ variables }) => {
      asked = variables;
      return HttpResponse.json({
        data: {
          householdFxRates: [],
          householdReceiptCounts: [{ txnId: "shop", count: 1 }],
          householdSpendingLines: {
            spreadOutCents,
            lines: [
              ...extra,
              line("shop", -10000),
              line("cafe", -2000, {
                category: "food.eating_out",
                beneficiaryPersonId: "p-kid",
              }),
              line("flight", -50000, {
                category: "travel.flights",
                eventId: "ev-1",
                merchantId: "m-air",
              }),
              line("pay", 900000, {
                kind: "INCOME",
                category: "income.salary",
                spending: false,
              }),
            ],
            unconverted: [],
          },
          householdAccounts: [
            { __typename: "HouseholdAccount", id: "acc-1", name: "Everyday" },
          ],
          householdPeople: [
            { __typename: "HouseholdPerson", id: "p-kid", name: "Kid" },
          ],
          householdMerchants: [
            { __typename: "HouseholdMerchant", id: "m-air", name: "Airline" },
          ],
          householdEvents: [
            {
              __typename: "HouseholdEvent",
              id: "ev-1",
              name: "Big trip",
              description: "Flights and hotels in March",
            },
          ],
          householdCategories: [
            { id: "food.groceries", group: "food", label: "Food: Groceries" },
            { id: "food.eating_out", group: "food", label: "Food: Eating out" },
            {
              id: "travel.flights",
              group: "travel",
              label: "Travel: Flights",
            },
            { id: "income.salary", group: "income", label: "Income: Salary" },
          ],
        },
      });
    }),
  );
  return () => asked;
}

function Where() {
  const location = useLocation();
  return <output data-testid="search">{location.search}</output>;
}

function renderPage(search = "") {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter initialEntries={[`/app/home/household/explore${search}`]}>
      <RelayEnvironmentProvider environment={environment}>
        <SelectedInstanceContext value={instance}>
          <HouseholdExplorePage />
          <Where />
        </SelectedInstanceContext>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
}

/** The tile with this label (tiles come first on the page), as its text. */
function tile(label: string): HTMLElement {
  return screen.getAllByText(label, { selector: "span" })[0].parentElement!;
}

describe("HouseholdExplorePage", () => {
  it("totals spending, with baseline and one-off events apart", async () => {
    const asked = usePage();
    renderPage();
    expect(await screen.findByText("Baseline spending")).toBeInTheDocument();
    expect(tile("Spending")).toHaveTextContent("$620");
    expect(tile("Baseline spending")).toHaveTextContent("$120");
    expect(tile("One-off events")).toHaveTextContent("$500");
    expect(tile("Baseline per month")).toHaveTextContent("$10");
    expect(tile("Baseline per month")).toHaveTextContent("12 months");
    // Whole months, ending today.
    expect(asked()).toMatchObject({
      instanceId: "inst-home",
      to: new Date().toISOString().slice(0, 10),
    });
    // Income isn't spending: it is in the kinds table only.
    expect(screen.getByText("3 lines", { exact: false })).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "ROW pay" })).toBeNull();
    // Categories start as groups; an event shows what belongs to it.
    expect(screen.getByRole("button", { name: /^Food/ })).toHaveTextContent(
      "$120",
    );
    expect(screen.getByRole("button", { name: /^Big trip/ })).toHaveTextContent(
      "Flights and hotels in March",
    );
  });

  it("narrows everything to what is clicked, and lets go again", async () => {
    usePage();
    const user = UserEvent.setup();
    renderPage();
    await user.click(await screen.findByRole("button", { name: /^Food/ }));
    expect(screen.getByTestId("search")).toHaveTextContent("?category=food");
    expect(tile("Spending")).toHaveTextContent("$120");
    // Inside a group, its own categories.
    expect(
      screen.getByRole("heading", { name: "Categories in Food" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /^Food: Eating out/ }),
    ).toHaveTextContent("$20");
    // The transactions behind the figure, each a link to its own page.
    expect(screen.getByRole("link", { name: "ROW shop" })).toHaveAttribute(
      "href",
      "/app/home/household/txn/shop",
    );
    expect(screen.queryByRole("link", { name: "ROW flight" })).toBeNull();
    // The event list is narrowed too: nothing in Food belongs to the trip.
    expect(screen.queryByRole("button", { name: /^Big trip/ })).toBeNull();

    await user.click(screen.getByRole("button", { name: /^Category: Food/ }));
    expect(screen.getByTestId("search")).toHaveTextContent(/^$/);
    expect(tile("Spending")).toHaveTextContent("$620");
  });

  it("opens on the filters in the link, and shows another kind", async () => {
    usePage();
    const user = UserEvent.setup();
    renderPage("?event=ev-1");
    expect(
      await screen.findByRole("button", { name: /^Event: Big trip/ }),
    ).toBeInTheDocument();
    expect(tile("Spending")).toHaveTextContent("$500");
    expect(screen.getByRole("link", { name: "ROW flight" })).toBeVisible();
    expect(screen.queryByRole("link", { name: "ROW shop" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Clear all" }));
    const kinds = screen
      .getByRole("heading", { name: "All money, by kind" })
      .closest("section")!;
    await user.click(within(kinds).getByRole("button", { name: "Income" }));
    expect(screen.getByTestId("search")).toHaveTextContent("?kind=INCOME");
    expect(tile("Money in")).toHaveTextContent("$9,000");
    expect(screen.getByRole("link", { name: "ROW pay" })).toBeVisible();
    expect(
      screen.getByRole("heading", { name: "Income by month" }),
    ).toBeInTheDocument();
  });

  it("breaks spending down by person and category", async () => {
    usePage();
    const user = UserEvent.setup();
    renderPage();
    const table = (
      await screen.findByRole("heading", { name: "Each person, by category" })
    )
      .closest("section")!
      .querySelector("table")!;
    const row = (name: string) =>
      within(table).getByRole("cell", { name }).closest("tr")!;
    // Columns: the household, then Kid, then everyone.
    expect(
      within(table)
        .getAllByRole("columnheader")
        .map((h) => h.textContent),
    ).toEqual(["Category", "The household", "Kid", "Everyone"]);
    expect(row("Food")).toHaveTextContent("Food$100$20$120");
    expect(row("Travel")).toHaveTextContent("Travel$500–$500");
    expect(row("Total")).toHaveTextContent("Total$600$20$620");

    // A figure narrows the page to that person and category at once.
    await user.click(within(row("Food")).getByRole("button", { name: "$20" }));
    expect(screen.getByTestId("search")).toHaveTextContent(
      "?person=p-kid&category=food",
    );
    expect(tile("Spending")).toHaveTextContent("$20");
    expect(screen.getByRole("link", { name: "ROW cafe" })).toBeVisible();
    expect(screen.queryByRole("link", { name: "ROW shop" })).toBeNull();
    // The table itself still shows everyone, to pick another from.
    expect(row("Travel")).toHaveTextContent("$500");
  });

  it("filters to a month from the chart", async () => {
    usePage();
    const user = UserEvent.setup();
    renderPage();
    const chart = await screen.findByRole("group", {
      name: "Amount by month",
    });
    const months = within(chart).getAllByRole("button");
    expect(months).toHaveLength(12);
    // The last column is this month, where every line is.
    expect(months[11]).toHaveAccessibleName(/: \$620$/);
    await user.click(months[0]);
    expect(screen.getByTestId("search")).toHaveTextContent(
      /^\?month=\d{4}-\d\d$/,
    );
    expect(tile("Spending")).toHaveTextContent("$0");
    expect(tile("Baseline per month")).toHaveTextContent("One month");
  });

  it("shows a spread payment's month, and counts as paid when asked", async () => {
    // A year's insurance paid long before the period: this month's share.
    const asked = usePage(
      [
        line("insurance", -15000, {
          category: "food.groceries",
          spread: {
            from: "2020-03-14",
            to: "2099-03-13",
            until: `${MONTH}-28`,
            wholeAmountCents: -182500,
          },
          transaction: {
            __typename: "HouseholdTransaction",
            id: "insurance",
            postedDate: "2020-03-14",
            description: "ROW insurance",
            accountId: "acc-1",
            amountCents: -182500,
            currency: "AUD",
            provisional: false,
          },
        }),
      ],
      4200,
    );
    const user = UserEvent.setup();
    renderPage();
    expect(await screen.findByText("Baseline spending")).toBeInTheDocument();
    expect(asked()).toMatchObject({ basis: "SPREAD" });
    expect(tile("Spending")).toHaveTextContent("$770");
    // The line says what it is a part of.
    const row = screen
      .getByRole("link", { name: "ROW insurance" })
      .closest("tr")!;
    expect(row).toHaveTextContent("28 of the");
    expect(row).toHaveTextContent(
      "days that -1,825.00 paid on 2020-03-14 covers",
    );
    // And the page says what the spreads moved across its edges.
    expect(
      screen.getByText(/\$150 of this spending was paid outside these dates/),
    ).toHaveTextContent("$42 paid within them is counted outside");

    await user.selectOptions(screen.getByLabelText("Count"), "PAID");
    // The URL follows in a transition, so wait for it.
    await waitFor(() =>
      expect(screen.getByTestId("search")).toHaveTextContent("?basis=paid"),
    );
    await screen.findByText("Baseline spending");
    await waitFor(() => expect(asked()).toMatchObject({ basis: "PAID" }));
    expect(asked()).toMatchObject({ basis: "PAID" });
  });

  it("marks a line that has a receipt, and opens its details", async () => {
    usePage();
    let asked: unknown;
    server.use(
      relayEndpoint.query("HouseholdTxnDetailsByIdQuery", ({ variables }) => {
        asked = variables;
        return HttpResponse.json({
          data: {
            householdTransactionsById: [
              {
                __typename: "HouseholdTransaction",
                id: "shop",
                accountId: "acc-1",
                postedDate: `${MONTH}-01`,
                amountCents: -10000,
                currency: "AUD",
                description: "ROW shop",
                balanceAfterCents: null,
                bankTxnType: "EFTPOS",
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
                audCents: null,
                transferTxnId: null,
                refundOfTxnId: null,
                refundedByTxnIds: [],
                splits: [],
                financeLink: null,
                provenance: [
                  {
                    field: "CATEGORY",
                    source: "RULE",
                    confidence: 100,
                    confirmed: true,
                  },
                ],
                followUp: null,
              },
            ],
          },
        });
      }),
      relayEndpoint.query("HouseholdTxnDetailsReceiptsQuery", () =>
        HttpResponse.json({ data: { householdReceipts: [] } }),
      ),
    );
    const user = UserEvent.setup();
    renderPage();
    const row = (await screen.findByRole("link", { name: "ROW shop" })).closest(
      "tr",
    )!;
    expect(
      within(row).getByRole("button", { name: "Open receipt" }),
    ).toBeInTheDocument();
    expect(
      within(
        screen.getByRole("link", { name: "ROW cafe" }).closest("tr")!,
      ).queryByRole("button", { name: /receipt/ }),
    ).not.toBeInTheDocument();
    // Nothing is fetched until the line is opened.
    expect(asked).toBeUndefined();
    const button = screen.getByRole("button", { name: "Details of ROW shop" });
    await user.click(button);
    expect(
      await screen.findByRole("row", {
        name: "Category Food: Groceries a rule 100 Already confirmed",
      }),
    ).toBeInTheDocument();
    expect(asked).toEqual({ instanceId: "inst-home", ids: ["shop"] });
    expect(screen.getByText("Type: EFTPOS")).toBeInTheDocument();
    await user.click(button);
    expect(screen.queryByText("Type: EFTPOS")).toBeNull();
  });

  it("shows a line's receipt in a new tab, opened before its link is fetched", async () => {
    usePage();
    const tab = {
      opener: {} as unknown,
      location: { replace: vi.fn() },
      close: vi.fn(),
    };
    const open = vi
      .spyOn(window, "open")
      .mockReturnValue(tab as unknown as Window);
    let fileAsked: unknown;
    server.use(
      relayEndpoint.query("openReceiptForTxnQuery", () =>
        HttpResponse.json({
          data: {
            householdReceipts: [
              {
                __typename: "HouseholdReceipt",
                id: "email",
                hasFile: true,
                contentType: "text/html",
              },
              {
                __typename: "HouseholdReceipt",
                id: "scan",
                hasFile: true,
                contentType: "application/pdf",
              },
            ],
          },
        }),
      ),
      relayEndpoint.query("openReceiptFileQuery", ({ variables }) => {
        fileAsked = variables;
        return HttpResponse.json({
          data: {
            householdReceiptFile: {
              url: "https://files.example/save",
              viewUrl: "https://files.example/view",
            },
          },
        });
      }),
    );
    const user = UserEvent.setup();
    renderPage();
    const row = (await screen.findByRole("link", { name: "ROW shop" })).closest(
      "tr",
    )!;
    await user.click(within(row).getByRole("button", { name: "Open receipt" }));
    expect(open).toHaveBeenCalledWith("", "_blank");
    await waitFor(() =>
      expect(tab.location.replace).toHaveBeenCalledWith(
        "https://files.example/view",
      ),
    );
    // The PDF, not the emailed HTML, and the tab can't reach the app.
    expect(fileAsked).toEqual({ instanceId: "inst-home", receiptId: "scan" });
    expect(tab.opener).toBeNull();
    open.mockRestore();
  });
});
