import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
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
import { HouseholdHoldingPage } from "./HouseholdHoldingPage";
import { HouseholdInvestmentsPage } from "./HouseholdInvestmentsPage";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  server.resetHandlers();
  vi.unstubAllGlobals();
});
afterAll(() => server.close());

const instance: SelectedInstance = {
  id: "inst-home",
  slug: "home",
  name: "Example Household",
  role: "OWNER",
  kind: "HOUSEHOLD",
};

const people = [
  { __typename: "HouseholdPerson", id: "sam", name: "Sam", archived: false },
  { __typename: "HouseholdPerson", id: "rae", name: "Rae", archived: false },
];

const figures = {
  costBaseCents: 600750,
  investedCents: 500000,
  boughtCents: 800000,
  marketValueCents: 787500,
  unrealisedCents: 287500,
  unrealisedTaxableCents: 186750,
  realisedCents: 48750,
  incomeCents: 7000,
  totalReturnCents: 343250,
  totalReturnBps: 4291,
};

function holding(over: Record<string, unknown> = {}) {
  return {
    __typename: "HouseholdHoldingInfo",
    id: "h-joint",
    symbol: "VAS.AX",
    name: "Shares index",
    currency: "AUD",
    ownerPersonIds: ["sam", "rae"],
    accountId: null,
    notes: null,
    units: "150",
    unitPrice: "52.50",
    priceDate: "2024-07-01",
    annualisedReturnBps: 1234,
    problems: [],
    figures,
    parcels: [
      {
        buyEventId: "b1",
        bought: "2023-01-10",
        units: "150",
        costBaseCents: 600750,
        owners: [
          {
            personId: "sam",
            acquired: "2024-07-01",
            costBaseCents: 300375,
            heldTwelveMonths: false,
          },
          {
            personId: "rae",
            acquired: "2023-01-10",
            costBaseCents: 300375,
            heldTwelveMonths: true,
          },
        ],
      },
    ],
    gains: [],
    events: [
      {
        __typename: "HouseholdHoldingEvent",
        id: "b1",
        kind: "BUY",
        date: "2023-01-10",
        units: "100",
        unitPrice: null,
        amountCents: 800000,
        feesCents: 1000,
        parcels: [],
        newUnits: null,
        oldUnits: null,
        personIds: [],
        frankedCents: null,
        frankingCreditCents: null,
        taxWithheldCents: null,
        fxRate: null,
        note: null,
      },
    ],
    ...over,
  };
}

function renderAt(path: string) {
  render(
    <RelayEnvironmentProvider
      environment={createUnauthenticatedGraphQLEnvironment()}
    >
      <SelectedInstanceContext value={instance}>
        <MemoryRouter initialEntries={[path]}>
          <Routes>
            <Route
              path="/app/:slug/household/investments"
              element={<HouseholdInvestmentsPage />}
            />
            <Route
              path="/app/:slug/household/investments/:holdingId"
              element={<HouseholdHoldingPage />}
            />
          </Routes>
        </MemoryRouter>
      </SelectedInstanceContext>
    </RelayEnvironmentProvider>,
  );
}

function usePortfolio(holdings = [holding()]) {
  const solo = holding({
    id: "h-sam",
    symbol: "AAPL",
    currency: "USD",
    ownerPersonIds: ["sam"],
    unitPrice: null,
    priceDate: null,
    problems: ["no price recorded"],
  });
  const all = [solo, ...holdings];
  server.use(
    relayEndpoint.query("HouseholdInvestmentsPageQuery", () =>
      HttpResponse.json({
        data: {
          householdPortfolio: {
            problems: [],
            totals: figures,
            groups: [
              { ownerPersonIds: ["sam"], figures },
              { ownerPersonIds: ["sam", "rae"], figures },
            ],
            holdings: all,
          },
          householdPeople: people,
          householdAccounts: [],
        },
      }),
    ),
  );
}

/** Answers one mutation and keeps the variables it was sent. */
function capture(operation: string, data: Record<string, unknown>) {
  const sent: Record<string, unknown>[] = [];
  server.use(
    relayEndpoint.mutation(operation, ({ variables }) => {
      sent.push(variables);
      return HttpResponse.json({ data });
    }),
  );
  return sent;
}

describe("HouseholdInvestmentsPage", () => {
  it("groups holdings by who owns them", async () => {
    usePortfolio();
    renderAt("/app/home/household/investments");
    const joint = await screen.findByRole("region", {
      name: "Rae & Sam (joint)",
    });
    expect(within(joint).getByRole("link", { name: "VAS.AX" })).toHaveAttribute(
      "href",
      "/app/home/household/investments/h-joint",
    );
    expect(within(joint).getAllByText("42.9%")).toHaveLength(2);
    expect(screen.getByRole("region", { name: "Sam" })).toBeInTheDocument();
    expect(screen.getByText("AAPL: no price recorded")).toBeInTheDocument();
    expect(screen.getByText("Paid 5,000.00")).toBeInTheDocument();
    expect(screen.getByText("For tax 1,867.50")).toBeInTheDocument();
  });

  it("records one person's residency change on all their holdings", async () => {
    usePortfolio();
    const sent = capture("HouseholdInvestmentFormsResidencyMutation", {
      addHouseholdHoldingEvents: [],
    });
    const user = userEvent.setup();
    renderAt("/app/home/household/investments");
    await user.click(
      await screen.findByRole("button", { name: "Residency change" }),
    );
    const form = screen.getByRole("form", {
      name: "Record a residency change",
    });
    await user.selectOptions(within(form).getByLabelText("Who"), "sam");
    await user.type(within(form).getByLabelText("AAPL (USD)"), "200");
    await user.type(
      within(form).getByLabelText("VAS.AX (AUD), Rae & Sam (joint)"),
      "90.5",
    );
    await user.type(within(form).getByLabelText(/USD per 1 AUD/), "0.66");
    await user.click(within(form).getByRole("button", { name: "Record" }));
    await waitFor(() => expect(sent).toHaveLength(1));
    const events = sent[0].events as {
      holdingId: string;
      event: Record<string, unknown>;
    }[];
    expect(events.map((e) => e.holdingId)).toEqual(["h-sam", "h-joint"]);
    expect(events[0].event).toMatchObject({ fxRate: "0.66" });
    expect(events[1].event).toMatchObject({
      fxRate: null,
      kind: "BECAME_RESIDENT",
      unitPrice: "90.5",
      personIds: ["sam"],
    });
  });

  it("downloads a year for one person", async () => {
    usePortfolio();
    const assign = vi.fn();
    vi.stubGlobal("location", { ...window.location, assign });
    const sent = capture("HouseholdInvestmentFormsWorkbookMutation", {
      downloadHouseholdInvestmentWorkbook: "https://s3.example/inv.xlsx",
    });
    const user = userEvent.setup();
    renderAt("/app/home/household/investments");
    await user.selectOptions(await screen.findByLabelText("For"), "rae");
    await user.click(screen.getByRole("button", { name: /Download workbook/ }));
    await waitFor(() =>
      expect(assign).toHaveBeenCalledWith("https://s3.example/inv.xlsx"),
    );
    expect(sent[0]).toMatchObject({ personId: "rae" });
  });
});

describe("HouseholdHoldingPage", () => {
  function useHolding(found: unknown = holding()) {
    server.use(
      relayEndpoint.query("HouseholdHoldingPageQuery", () =>
        HttpResponse.json({
          data: {
            householdHolding: found,
            householdPeople: people,
            householdAccounts: [],
          },
        }),
      ),
    );
  }

  it("shows each owner's cost base and what was recorded", async () => {
    useHolding();
    renderAt("/app/home/household/investments/h-joint");
    expect(await screen.findByText(/100 units for 8,000.00 AUD/)).toBeVisible();
    expect(screen.getByText("42.9%, 12.3% a year")).toBeInTheDocument();
    expect(screen.getAllByText("3,003.75")).toHaveLength(2);
    expect(screen.getByText("Not yet")).toBeInTheDocument();
  });

  it("records a sale and shows why one is refused", async () => {
    useHolding();
    const user = userEvent.setup();
    server.use(
      relayEndpoint.mutation("HouseholdHoldingPageAddMutation", () =>
        HttpResponse.json({
          data: null,
          errors: [{ message: "VAS.AX: only 150 held" }],
        }),
      ),
    );
    renderAt("/app/home/household/investments/h-joint");
    await user.click(
      await screen.findByRole("button", { name: "Record an entry" }),
    );
    await user.selectOptions(screen.getByLabelText("What happened"), "SELL");
    await user.type(screen.getByLabelText("Units"), "500");
    await user.click(screen.getByRole("button", { name: "Record" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Enter the price");
    await user.type(screen.getByLabelText("Price per unit (AUD)"), "60");
    await user.click(screen.getByRole("button", { name: "Record" }));
    expect(await screen.findByText("VAS.AX: only 150 held")).toBeVisible();

    const sent = capture("HouseholdHoldingPageAddMutation", {
      addHouseholdHoldingEvents: [],
    });
    await user.clear(screen.getByLabelText("Units"));
    await user.type(screen.getByLabelText("Units"), "50");
    await user.click(screen.getByRole("button", { name: "Record" }));
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(sent[0].event).toMatchObject({
      kind: "SELL",
      units: "50",
      unitPrice: "60",
    });
    await waitFor(() =>
      expect(screen.queryByRole("form")).not.toBeInTheDocument(),
    );
  });

  it("corrects an entry, and asks before removing one", async () => {
    useHolding();
    const user = userEvent.setup();
    const updated = capture("HouseholdHoldingPageUpdateMutation", {
      updateHouseholdHoldingEvent: {
        __typename: "HouseholdHoldingInfo",
        id: "h-joint",
      },
    });
    const removed = capture("HouseholdHoldingPageRemoveMutation", {
      removeHouseholdHoldingEvent: {
        __typename: "HouseholdHoldingInfo",
        id: "h-joint",
      },
    });
    renderAt("/app/home/household/investments/h-joint");
    await user.click(await screen.findByRole("button", { name: "Edit" }));
    const units = screen.getByLabelText("Units");
    expect(units).toHaveValue("100");
    await user.clear(units);
    await user.type(units, "110");
    await user.click(screen.getByRole("button", { name: "Save entry" }));
    await waitFor(() => expect(updated).toHaveLength(1));
    expect(updated[0]).toMatchObject({
      eventId: "b1",
      event: { units: "110", amountCents: 800000, feesCents: 1000 },
    });

    await user.click(await screen.findByRole("button", { name: "Remove" }));
    expect(removed).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Remove for good" }));
    await waitFor(() => expect(removed).toHaveLength(1));
  });

  it("says when there is no such holding", async () => {
    useHolding(null);
    renderAt("/app/home/household/investments/nope");
    expect(
      await screen.findByText("There is no such holding."),
    ).toBeInTheDocument();
  });
});
