import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { getGraphQLEndpoint } from "../../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../../lib/environments";
import { TaxWorkbookCard } from "./TaxWorkbookCard";
import { workbookYears } from "../../lib/periods";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

function renderCard() {
  render(
    <RelayEnvironmentProvider
      environment={createUnauthenticatedGraphQLEnvironment()}
    >
      <TaxWorkbookCard instanceId="inst-1" today="2026-12-04" />
    </RelayEnvironmentProvider>,
  );
}

describe("workbookYears", () => {
  it("offers six years and defaults to the last finished one", () => {
    expect(workbookYears("2026-12-04")).toEqual({
      years: [2026, 2025, 2024, 2023, 2022, 2021],
      defaultYear: 2025,
    });
    // On 30 June the year is still running; on 1 July it has finished.
    expect(workbookYears("2026-06-30").defaultYear).toBe(2024);
    expect(workbookYears("2026-07-01").defaultYear).toBe(2025);
  });
});

describe("TaxWorkbookCard", () => {
  it("downloads the chosen year on the chosen basis", async () => {
    let received: Record<string, unknown> | undefined;
    server.use(
      relayEndpoint.mutation("TaxWorkbookCardMutation", ({ variables }) => {
        received = variables;
        return HttpResponse.json({
          data: {
            downloadTaxWorkbook: "https://s3.example/exports/workbook.xlsx",
          },
        });
      }),
    );
    const assign = vi.fn();
    vi.spyOn(window, "location", "get").mockReturnValue({
      ...window.location,
      assign,
    } as unknown as Location);
    const user = UserEvent.setup();
    renderCard();

    expect(screen.getByLabelText("Financial year")).toHaveValue("2025");
    expect(screen.getByLabelText("Count income")).toHaveValue("CASH");
    await user.selectOptions(screen.getByLabelText("Count income"), "ACCRUAL");
    await user.click(
      screen.getByRole("button", { name: "Download workbook (.xlsx)" }),
    );
    await waitFor(() =>
      expect(received).toEqual({
        instanceId: "inst-1",
        financialYear: 2025,
        basis: "ACCRUAL",
      }),
    );
    await waitFor(() =>
      expect(assign).toHaveBeenCalledWith(
        "https://s3.example/exports/workbook.xlsx",
      ),
    );
  });

  it("shows the server's error", async () => {
    server.use(
      relayEndpoint.mutation("TaxWorkbookCardMutation", () =>
        HttpResponse.json({
          data: null,
          errors: [
            { message: "Choose a financial year between 2000 and 2100" },
          ],
        }),
      ),
    );
    const user = UserEvent.setup();
    renderCard();
    await user.click(
      screen.getByRole("button", { name: "Download workbook (.xlsx)" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "financial year",
    );
  });
});
