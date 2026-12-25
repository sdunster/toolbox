import { Suspense } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import { RelayEnvironmentProvider } from "react-relay";
import { MemoryRouter, Route, Routes, useLocation } from "react-router";
import { getGraphQLEndpoint } from "../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../lib/environments";
import { CurrentUserProvider } from "../auth/CurrentUserProvider";
import { LogoutContext } from "../auth/useLogout";
import AppShell from "./AppShell";
import { useSelectedInstance } from "./SelectedInstanceContext";

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  server.resetHandlers();
  localStorage.clear();
});
afterAll(() => server.close());

const SUPPORT_MEMBERSHIPS = [
  {
    role: "OWNER",
    instance: {
      id: "inst-acme",
      name: "Acme Support",
      slug: "acme",
      kind: "SUPPORT",
    },
  },
  {
    role: "AGENT",
    instance: {
      id: "inst-ridge",
      name: "Ridgeline Help Desk",
      slug: "ridgeline",
      kind: "SUPPORT",
    },
  },
];

const FINANCE_MEMBERSHIP = {
  role: "OWNER",
  instance: {
    id: "inst-ledger",
    name: "Ledger Finance",
    slug: "ledger",
    kind: "FINANCE",
  },
};

const HOUSEHOLD_MEMBERSHIP = {
  role: "AGENT",
  instance: {
    id: "inst-home",
    name: "Home Finances",
    slug: "home",
    kind: "HOUSEHOLD",
  },
};

function meResponse(memberships: unknown[] = SUPPORT_MEMBERSHIPS) {
  return {
    data: {
      me: {
        id: "user-1",
        email: "agent@example.com",
        name: "Adrian Agent",
        enabled: true,
        isSuperuser: false,
        memberships,
      },
    },
  };
}

function mockMe(memberships?: unknown[]) {
  server.use(
    relayEndpoint.query("CurrentUserProviderQuery", () =>
      HttpResponse.json(meResponse(memberships)),
    ),
  );
}

/** Stands in for the page: which address, and which instance it is given. */
function PageProbe() {
  const { pathname, search } = useLocation();
  return (
    <>
      <p data-testid="location">{pathname + search}</p>
      <p data-testid="selected-kind">{useSelectedInstance()?.kind ?? ""}</p>
    </>
  );
}

/** The switcher as the app has it: inside the shell, which decides both what
 * is selected and where picking another goes. */
function renderHarness(initialPath = "/app/acme/tickets/open") {
  const environment = createUnauthenticatedGraphQLEnvironment();
  return render(
    <MemoryRouter initialEntries={[initialPath]}>
      <RelayEnvironmentProvider environment={environment}>
        <Suspense fallback="loading">
          <CurrentUserProvider>
            <LogoutContext value={() => {}}>
              <Routes>
                <Route element={<AppShell />}>
                  <Route path="*" element={<PageProbe />} />
                </Route>
              </Routes>
            </LogoutContext>
          </CurrentUserProvider>
        </Suspense>
      </RelayEnvironmentProvider>
    </MemoryRouter>,
  );
}

describe("InstanceSwitcher", () => {
  it("defaults to the first membership when nothing is stored", async () => {
    mockMe();
    renderHarness("/app/settings");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));
  });

  it("persists a selection across a remount (reload)", async () => {
    mockMe();
    const user = UserEvent.setup();
    const { unmount } = renderHarness();

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));

    await user.selectOptions(select, "inst-ridge");
    expect(select).toHaveValue("inst-ridge");

    unmount();

    // An address that names no instance falls back to the last one used.
    renderHarness("/app/settings");
    const secondSelect = await screen.findByRole("combobox", {
      name: "Instance",
    });
    await waitFor(() => expect(secondSelect).toHaveValue("inst-ridge"));
  });

  it("goes by the address, whatever was used last", async () => {
    localStorage.setItem("mt_selected_instance_id", "inst-acme");
    mockMe();
    renderHarness("/app/ridgeline/tickets/open");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    expect(select).toHaveValue("inst-ridge");
    await waitFor(() =>
      expect(localStorage.getItem("mt_selected_instance_id")).toBe(
        "inst-ridge",
      ),
    );
  });

  it("renders a flat list when every instance is the same kind", async () => {
    mockMe();
    renderHarness();

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));
    expect(select.querySelectorAll("optgroup")).toHaveLength(0);
    expect(select.querySelectorAll("option")).toHaveLength(2);
  });

  it("groups instances by kind when the user has both kinds", async () => {
    mockMe([...SUPPORT_MEMBERSHIPS, FINANCE_MEMBERSHIP]);
    renderHarness();

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));
    const groups = select.querySelectorAll("optgroup");
    expect(Array.from(groups, (g) => g.label)).toEqual(["Support", "Finance"]);
    expect(
      Array.from(groups[0].querySelectorAll("option"), (o) => o.value),
    ).toEqual(["inst-acme", "inst-ridge"]);
    expect(
      Array.from(groups[1].querySelectorAll("option"), (o) => o.value),
    ).toEqual(["inst-ledger"]);
  });

  it("groups all three kinds, and a household goes to its own home", async () => {
    mockMe([HOUSEHOLD_MEMBERSHIP, FINANCE_MEMBERSHIP, ...SUPPORT_MEMBERSHIPS]);
    const user = UserEvent.setup();
    renderHarness("/app/home/household/review");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-home"));
    const groups = select.querySelectorAll("optgroup");
    expect(Array.from(groups, (g) => g.label)).toEqual([
      "Support",
      "Finance",
      "Household",
    ]);

    await user.selectOptions(select, "inst-acme");
    await user.selectOptions(select, "inst-home");
    expect(screen.getByTestId("selected-kind")).toHaveTextContent("HOUSEHOLD");
    expect(screen.getByTestId("location")).toHaveTextContent(
      "/app/home/household",
    );
  });

  it("takes the kind from membership data, not storage", async () => {
    // Only the id was ever stored — including by builds that predate kinds.
    localStorage.setItem("mt_selected_instance_id", "inst-ledger");
    mockMe([...SUPPORT_MEMBERSHIPS, FINANCE_MEMBERSHIP]);
    renderHarness("/app/settings");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-ledger"));
    expect(screen.getByTestId("selected-kind")).toHaveTextContent("FINANCE");
  });

  it("navigates to the other kind's home when switching kind", async () => {
    mockMe([...SUPPORT_MEMBERSHIPS, FINANCE_MEMBERSHIP]);
    const user = UserEvent.setup();
    renderHarness("/app/acme/tickets/all");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));

    // Same kind: stays on the current page, of the other instance.
    await user.selectOptions(select, "inst-ridge");
    expect(screen.getByTestId("location")).toHaveTextContent(
      "/app/ridgeline/tickets/all",
    );

    await user.selectOptions(select, "inst-ledger");
    expect(screen.getByTestId("location")).toHaveTextContent(
      "/app/ledger/invoices",
    );

    await user.selectOptions(select, "inst-acme");
    expect(screen.getByTestId("location")).toHaveTextContent(
      "/app/acme/tickets/open",
    );
  });

  it("stays on a kind-neutral page when switching kind", async () => {
    mockMe([...SUPPORT_MEMBERSHIPS, FINANCE_MEMBERSHIP]);
    const user = UserEvent.setup();
    renderHarness("/app/settings");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await waitFor(() => expect(select).toHaveValue("inst-acme"));

    await user.selectOptions(select, "inst-ledger");
    expect(screen.getByTestId("selected-kind")).toHaveTextContent("FINANCE");
    expect(screen.getByTestId("location")).toHaveTextContent("/app/settings");
  });

  it("leaves a record for its list, without the old instance's filters", async () => {
    mockMe();
    const user = UserEvent.setup();
    renderHarness("/app/acme/tickets/t1?q=printer");

    const select = await screen.findByRole("combobox", { name: "Instance" });
    await user.selectOptions(select, "inst-ridge");
    expect(screen.getByTestId("location").textContent).toBe(
      "/app/ridgeline/tickets/open",
    );
  });
});
