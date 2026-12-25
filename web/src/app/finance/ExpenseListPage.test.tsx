import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
} from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter } from "react-router";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { SelectedInstanceContext } from "../SelectedInstanceContext";
import { LEDGER } from "../testInstances";
import { ExpenseListPage } from "./ExpenseListPage";

const server = setupServer();

/** Every operation the API received, in order. */
let asked: Array<{ name: string; variables: Record<string, unknown> }>;
const sent = (name: string) => asked.filter((a) => a.name === name);

const expense = (id: string, supplier: string) => ({
  __typename: "Expense",
  id,
  date: "2026-08-19",
  category: "OFFICE_SUPPLIES",
  supplier,
  description: null,
  amountCents: 1100,
  totalCents: 1100,
  gstCents: 100,
  claimableGstCents: 100,
  deductibleCents: 1000,
  businessUsePercent: 100,
  gstNotClaimable: false,
  asset: false,
  distanceKm: null,
  rateCentsPerKm: null,
  project: null,
  brand: { __typename: "Brand", brandId: "default", name: "Ledger & Co" },
  rebilledItem: null,
  receipts: [],
});

const page = (hasNextPage = false) => ({
  edges: [
    {
      cursor: "c1",
      node: expense("exp-1", "Paper Place"),
    },
    { cursor: "c2", node: expense("exp-2", "Ink Barn") },
  ],
  pageInfo: { hasNextPage, endCursor: "c2" },
});

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
beforeEach(() => {
  asked = [];
  const answers: Record<string, unknown> = {
    ExpenseListPageQuery: {
      instance: {
        __typename: "Instance",
        id: "inst-ledger",
        financeSettings: { currency: "AUD", gstRegistered: true },
        brands: [],
      },
      projects: [],
      expenses: page(),
    },
    ExpenseListPaginationQuery: { expenses: page() },
    VehicleKmSummaryQuery: {
      vehicleKmSummary: {
        financialYearLabel: "2026–27",
        totalKm: "10",
        capKm: 5000,
        rateCentsPerKm: 91,
      },
    },
    useInstanceBrandsQuery: { instance: null },
    ExpenseRowDeleteMutation: { deleteExpense: "exp-1" },
    AddExpenseFormMutation: {
      createExpense: { __typename: "Expense", id: "exp-3" },
    },
  };
  server.use(
    mswGraphql
      .link(getGraphQLEndpoint())
      .operation(({ operationName, variables }) => {
        const name = operationName ?? "";
        asked.push({ name, variables });
        return answers[name]
          ? HttpResponse.json({ data: answers[name] as never })
          : HttpResponse.json({ errors: [{ message: `no ${name}` }] });
      }),
  );
});
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

/** Long enough for a request still to come to have been made. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

async function open(address = "/app/ledger/expenses") {
  render(
    <MemoryRouter initialEntries={[address]}>
      <RelayEnvironmentProvider
        environment={createUnauthenticatedGraphQLEnvironment()}
      >
        <SelectedInstanceContext value={LEDGER}>
          <ExpenseListPage />
        </SelectedInstanceContext>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
  await screen.findByText("Paper Place");
  await screen.findByTestId("vehicle-km-total");
  await settle();
}

describe("ExpenseListPage", () => {
  it("asks for the list and the km total once when opened", async () => {
    await open();
    expect(sent("ExpenseListPageQuery")).toHaveLength(1);
    expect(sent("VehicleKmSummaryQuery")).toHaveLength(1);
    expect(sent("ExpenseListPaginationQuery")).toHaveLength(0);
  });

  it("asks once more for each after a change to an expense, keeping the filter", async () => {
    await open("/app/ledger/expenses?category=office_supplies");
    const user = UserEvent.setup();
    await user.click(screen.getAllByRole("button", { name: "Delete" })[0]);
    await user.click(screen.getByRole("button", { name: /confirm/i }));

    await waitFor(() => expect(sent("VehicleKmSummaryQuery")).toHaveLength(2));
    await settle();
    expect(sent("VehicleKmSummaryQuery")).toHaveLength(2);
    expect(sent("ExpenseListPageQuery")).toHaveLength(1);
    expect(sent("ExpenseListPaginationQuery")).toEqual([
      {
        name: "ExpenseListPaginationQuery",
        variables: expect.objectContaining({
          category: "OFFICE_SUPPLIES",
          cursor: null,
        }),
      },
    ]);
  });
});
