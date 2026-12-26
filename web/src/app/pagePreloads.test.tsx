import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { MemoryRouter, Route, Routes } from "react-router";
import Router from "../Router";
import { getGraphQLEndpoint } from "../lib/api";
import AppRoute from "./AppRoute";
import { product, PRODUCTS, type Product } from "./products";
import type { InstanceKind } from "./selectedInstance";
import { LOAD_PAGES_TIMEOUT_MS, loadPages } from "./testLoadPages";

const server = setupServer();

/** The name of every operation the API received, in order. */
let asked: string[];
/** What the API answers, by operation. Anything else fails, which shows the
 * page's error panel and asks nothing further. */
let answers: Record<string, unknown>;

const times = (operation: string) =>
  asked.filter((name) => name === operation).length;

function membership(
  slug: string,
  kind: "SUPPORT" | "FINANCE" | "HOUSEHOLD",
  role = "OWNER",
) {
  return { role, instance: { id: `inst-${slug}`, name: slug, slug, kind } };
}

beforeAll(loadPages, LOAD_PAGES_TIMEOUT_MS);
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
beforeEach(() => {
  // Every test starts with no product downloaded.
  products();
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.spyOn(console, "warn").mockImplementation(() => {});
  localStorage.setItem("mt_session_token", "mtu_testid.test-token");
  asked = [];
  answers = {
    CurrentUserProviderQuery: {
      me: {
        id: "user-1",
        email: "agent@example.com",
        name: "Adrian Agent",
        enabled: true,
        isSuperuser: false,
        memberships: [
          membership("acme", "SUPPORT"),
          membership("ridgeline", "SUPPORT"),
          membership("helping", "SUPPORT", "AGENT"),
          membership("ledger", "FINANCE"),
          membership("books", "FINANCE", "AGENT"),
          membership("home", "HOUSEHOLD"),
        ],
      },
    },
  };
  server.use(
    mswGraphql.link(getGraphQLEndpoint()).operation(({ operationName }) => {
      asked.push(operationName ?? "");
      const data = answers[operationName ?? ""];
      return data
        ? HttpResponse.json({ data: data as never })
        : HttpResponse.json({ errors: [{ message: "not mocked" }] });
    }),
  );
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  localStorage.clear();
  sessionStorage.clear();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

/** Replaces the products with ones not downloaded yet, whose pages arrive once
 * `code` has. */
function products(code: Promise<unknown> = Promise.resolve()) {
  Object.assign<Record<InstanceKind, Product>, Record<InstanceKind, Product>>(
    PRODUCTS as Record<InstanceKind, Product>,
    {
      SUPPORT: product(
        "support",
        () => code.then(() => import("./support/SupportRoutes")),
        () => import("./support/pageQueries"),
      ),
      FINANCE: product(
        "finance",
        () => code.then(() => import("./finance/FinanceRoutes")),
        () => import("./finance/pageQueries"),
      ),
      HOUSEHOLD: product(
        "household",
        () => code.then(() => import("./household/HouseholdRoutes")),
        () => import("./household/pageQueries"),
      ),
    },
  );
}

/** Makes every product's pages wait for the function returned. */
function holdPages(): () => void {
  let arrive = () => {};
  products(new Promise<void>((resolve) => (arrive = resolve)));
  return () => arrive();
}

function open(path: string) {
  render(
    <MemoryRouter initialEntries={[path]}>
      <Routes>
        <Route path="/app/*" element={<AppRoute />} />
      </Routes>
    </MemoryRouter>,
  );
}

/** Long enough for anything a page was still going to ask to have been. */
async function settle() {
  await waitFor(() =>
    expect(
      screen.queryByRole("status", { name: "Loading" }),
    ).not.toBeInTheDocument(),
  );
  await new Promise((resolve) => setTimeout(resolve, 50));
}

const link = (name: string) => screen.findByRole("link", { name });

describe("opening a page whose code hasn't been downloaded", () => {
  it.each([
    ["/app/acme/tickets/open", ["TicketListPageQuery"]],
    ["/app/acme/tickets/closed", ["TicketListPageQuery"]],
    ["/app/acme/tickets/all", ["TicketListPageQuery"]],
    ["/app/acme/tickets/mine", ["TicketListPageQuery"]],
    ["/app/acme/tickets/deleted", ["TicketListPageQuery"]],
    ["/app/acme/tickets/t1", ["TicketThreadPageQuery"]],
    ["/app/acme/broadcast", ["BroadcastPageQuery"]],
    [
      "/app/ledger/invoices?filter=overdue&brand=b1",
      ["InvoiceListPageQuery", "useInstanceBrandsQuery"],
    ],
    ["/app/ledger/invoices/i1", ["InvoiceDetailPageQuery"]],
    ["/app/ledger/clients", ["ClientListPageQuery"]],
    ["/app/ledger/projects", ["ProjectListPageQuery"]],
    ["/app/ledger/projects/p1", ["ProjectDetailPageQuery"]],
    [
      "/app/ledger/billable-items?filter=unbilled",
      ["BillableItemListPageQuery"],
    ],
    [
      "/app/ledger/expenses?category=vehicle_km&brand=b1",
      ["ExpenseListPageQuery", "useInstanceBrandsQuery"],
    ],
    [
      "/app/ledger/reports",
      [
        "ReportsPageGstQuery",
        "ReportsPageReceivablesQuery",
        "useInstanceBrandsQuery",
      ],
    ],
    ["/app/ledger/finance-settings", ["FinanceSettingsPageQuery"]],
    ["/app/home/household", ["HouseholdPageQuery"]],
    ["/app/home/household/review", ["HouseholdReviewPageQuery"]],
    [
      "/app/home/household/explore?period=last-fy&basis=paid&event=e1",
      ["HouseholdExplorePageQuery"],
    ],
    ["/app/home/household/txn/t1", ["HouseholdTransactionPageQuery"]],
    ["/app/home/household/investments", ["HouseholdInvestmentsPageQuery"]],
    ["/app/home/household/investments/h1", ["HouseholdHoldingPageQuery"]],
  ])("%s asks for its data meanwhile, once", async (path, operations) => {
    const arrive = holdPages();
    open(path);
    await waitFor(() =>
      expect(asked).toEqual(expect.arrayContaining(operations)),
    );
    arrive();
    await settle();
    for (const operation of operations) {
      expect([operation, times(operation)]).toEqual([operation, 1]);
    }
  });

  it("shows the shell, with only the page to come", async () => {
    answers.ClientListPageQuery = { clients: [] };
    const arrive = holdPages();
    open("/app/ledger/clients");
    expect(await link("Clients")).toBeVisible();
    expect(screen.getByRole("status", { name: "Loading" })).toBeVisible();
    arrive();
    expect(
      await screen.findByRole("heading", { name: "Clients" }),
    ).toBeVisible();
  });

  it("asks for the transactions and their names once each", async () => {
    // The list waits for the names, so they have to arrive.
    answers.HouseholdTransactionsPageNamesQuery = {
      householdAccounts: [],
      householdPeople: [],
      householdMerchants: [],
      householdEvents: [],
      householdCategories: [],
      householdImportBatches: [],
    };
    const arrive = holdPages();
    open(
      "/app/home/household/transactions?q=drill&from=2026-01-01&to=2026-02-01",
    );
    await waitFor(() => expect(asked).toHaveLength(3));
    arrive();
    await settle();
    expect([...asked].sort()).toEqual([
      "CurrentUserProviderQuery",
      "HouseholdTransactionsPageNamesQuery",
      "HouseholdTransactionsPageQuery",
    ]);
  });

  it("asks for the expenses page's km total before the page has loaded", async () => {
    answers.useInstanceBrandsQuery = { instance: null };
    answers.ExpenseListPageQuery = {
      instance: {
        __typename: "Instance",
        id: "inst-ledger",
        financeSettings: null,
        brands: [],
      },
      projects: [],
      expenses: {
        edges: [],
        pageInfo: { endCursor: null, hasNextPage: false },
      },
    };
    const arrive = holdPages();
    open("/app/ledger/expenses");
    await waitFor(() => expect(times("VehicleKmSummaryQuery")).toBe(1));
    arrive();
    expect(await screen.findByText("No expenses yet.")).toBeInTheDocument();
    await settle();
    expect(times("VehicleKmSummaryQuery")).toBe(1);
    expect(times("ExpenseListPageQuery")).toBe(1);
  });

  it.each([
    ["one of another kind of instance", "/app/acme/invoices"],
    ["an owner's, for an agent", "/app/books/finance-settings"],
    ["an owner's, for an agent", "/app/helping/broadcast"],
    ["a new ticket, which isn't one yet", "/app/acme/tickets/new"],
    ["one that doesn't exist", "/app/home/household/nonsense"],
    ["an instance that isn't theirs", "/app/someone-elses/tickets/open"],
    [
      "a list that can't be asked for",
      "/app/home/household/transactions?min=x",
    ],
  ])("asks nothing for %s (%s)", async (_, path) => {
    const arrive = holdPages();
    open(path);
    await link("Settings");
    await new Promise((resolve) => setTimeout(resolve, 50));
    arrive();
    await settle();
    expect(
      asked.filter(
        (name) =>
          name !== "CurrentUserProviderQuery" &&
          name !== "HouseholdTransactionsPageNamesQuery",
      ),
    ).toEqual([]);
  });

  it("asks again on Try again, when what was fetched ahead failed", async () => {
    const user = UserEvent.setup();
    const arrive = holdPages();
    open("/app/acme/tickets/t1");
    await waitFor(() => expect(times("TicketThreadPageQuery")).toBe(1));
    arrive();
    const retry = await screen.findByRole("button", { name: "Try again" });
    answers.TicketThreadPageQuery = { ticket: null };
    await user.click(retry);
    expect(await screen.findByText("Ticket not found")).toBeInTheDocument();
    expect(times("TicketThreadPageQuery")).toBe(2);
  });

  it("starts the download before knowing who the user is", async () => {
    holdPages();
    const preload = vi.spyOn(PRODUCTS.FINANCE.Routes, "preload");
    server.use(
      mswGraphql.link(getGraphQLEndpoint()).operation(({ operationName }) => {
        asked.push(operationName ?? "");
        return new Promise<never>(() => {});
      }),
    );
    // Its own token, as this session is left waiting for its answer.
    localStorage.setItem("mt_session_token", "mtu_testid.never-answered");
    window.history.replaceState(null, "", "/app/ledger/invoices");
    render(<Router />);
    await waitFor(() => expect(asked).toEqual(["CurrentUserProviderQuery"]));
    expect(preload).toHaveBeenCalledTimes(1);
    window.history.replaceState(null, "", "/");
  });

  it("keeps the shell, and offers a reload, when it can't be downloaded", async () => {
    // It has already reloaded once.
    sessionStorage.setItem("lazy-reload:finance", "1");
    const missing = Promise.reject(new Error("404"));
    missing.catch(() => {}); // It fails before anything has asked for it.
    products(missing);
    open("/app/ledger/invoices");
    expect(
      await screen.findByRole("button", { name: "Reload page" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Invoices" })).toBeVisible();
    expect(screen.getByRole("combobox", { name: "Instance" })).toBeEnabled();
  });
});

describe("a link to a page of the same product", () => {
  async function openClients() {
    answers.ClientListPageQuery = { clients: [] };
    answers.ProjectListPageQuery = { projects: [] };
    answers.ClientSelectQuery = { clients: [] };
    answers.useInstanceBrandsQuery = { instance: null };
    open("/app/ledger/clients");
    await screen.findByText("No clients yet — add one below.");
    await settle();
  }

  it("fetches when pressed, and the page doesn't ask again", async () => {
    await openClients();
    const projects = await link("Projects");
    fireEvent.pointerDown(projects, { button: 0 });
    await waitFor(() => expect(times("ProjectListPageQuery")).toBe(1));
    fireEvent.click(projects);
    expect(await screen.findByText(/No active projects/)).toBeInTheDocument();
    await settle();
    expect(times("ProjectListPageQuery")).toBe(1);
  });

  it.each([
    ["pointed at", fireEvent.pointerOver],
    ["focused", fireEvent.focus],
  ])("fetches when %s for a moment", async (_, event) => {
    await openClients();
    const projects = await link("Projects");
    event(projects);
    expect(times("ProjectListPageQuery")).toBe(0);
    await waitFor(() => expect(times("ProjectListPageQuery")).toBe(1));
    fireEvent.click(projects);
    expect(await screen.findByText(/No active projects/)).toBeInTheDocument();
    await settle();
    expect(times("ProjectListPageQuery")).toBe(1);
  });

  it("fetches nothing when the pointer only passes over it", async () => {
    await openClients();
    fireEvent.pointerOver(await link("Projects"));
    fireEvent.pointerOver(screen.getByRole("main"));
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(times("ProjectListPageQuery")).toBe(0);
  });

  it("asks once with a real click, which does all of those", async () => {
    const user = UserEvent.setup();
    await openClients();
    await user.click(await link("Projects"));
    expect(await screen.findByText(/No active projects/)).toBeInTheDocument();
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(times("ProjectListPageQuery")).toBe(1);
  });

  it("fetches nothing for the page already open", async () => {
    await openClients();
    fireEvent.pointerDown(await link("Clients"), { button: 0 });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(times("ClientListPageQuery")).toBe(1);
  });

  it("leaves the ticket lists, one page, to fetch for themselves", async () => {
    const tickets = {
      edges: [],
      pageInfo: { endCursor: null, hasNextPage: false },
    };
    answers.TicketListPageQuery = { tickets };
    answers.TicketListPaginationQuery = { tickets };
    const user = UserEvent.setup();
    open("/app/acme/tickets/open");
    await screen.findByText(/the queue is clear/);
    await user.click(await link("Closed"));
    expect(
      await screen.findByText("No closed tickets yet."),
    ).toBeInTheDocument();
    await waitFor(() => expect(times("TicketListPaginationQuery")).toBe(1));
    expect(times("TicketListPageQuery")).toBe(1);
  });
});

describe("switching instance on the same page", () => {
  const switchTo = (name: string) =>
    UserEvent.setup().selectOptions(
      screen.getByRole("combobox", { name: "Instance" }),
      name,
    );

  it("drops what was typed", async () => {
    open("/app/acme/tickets/open");
    const search = await screen.findByRole("searchbox");
    fireEvent.change(search, { target: { value: "printer" } });
    expect(search).toHaveValue("printer");
    await switchTo("ridgeline");
    await waitFor(() =>
      expect(screen.getByRole("link", { name: "Open" })).toHaveAttribute(
        "href",
        "/app/ridgeline/tickets/open",
      ),
    );
    expect(screen.getByRole("searchbox")).toHaveValue("");
  });

  it("drops an error, and shows the other's data", async () => {
    open("/app/ledger/clients");
    await screen.findByRole("button", { name: "Try again" });
    answers.ClientListPageQuery = { clients: [] };
    await switchTo("books");
    expect(
      await screen.findByText("No clients yet — add one below."),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Try again" }),
    ).not.toBeInTheDocument();
  });
});
