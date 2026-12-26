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
import {
  MemoryRouter,
  Route,
  Routes,
  useLocation,
  useNavigate,
} from "react-router";
import { getGraphQLEndpoint } from "../lib/api";
import { setSessionToken } from "../lib/sessionToken";
import AppRoute from "./AppRoute";
import { LOAD_PAGES_TIMEOUT_MS, loadPages } from "./testLoadPages";

// The login ceremony has its own tests; here only what follows it matters.
vi.mock("../auth/LoginPage", () => ({
  default: ({
    onNewTokenReceived,
  }: {
    onNewTokenReceived: (token: string) => void;
  }) => (
    <button onClick={() => onNewTokenReceived("mtu_testid.fresh")}>
      Log in
    </button>
  ),
}));

const relayEndpoint = mswGraphql.link(getGraphQLEndpoint());
const server = setupServer();

beforeAll(loadPages, LOAD_PAGES_TIMEOUT_MS);
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  server.resetHandlers();
  localStorage.clear();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

function membership(slug: string, kind: "SUPPORT" | "FINANCE" | "HOUSEHOLD") {
  return {
    role: "OWNER",
    instance: { id: `inst-${slug}`, name: `The ${slug} one`, slug, kind },
  };
}

const EVERY_KIND = [
  membership("acme", "SUPPORT"),
  membership("ridgeline", "SUPPORT"),
  membership("ledger", "FINANCE"),
  membership("books", "FINANCE"),
  membership("home", "HOUSEHOLD"),
];

function Address() {
  const { pathname, search, hash } = useLocation();
  const navigate = useNavigate();
  return (
    <>
      <p data-testid="address">{pathname + search + hash}</p>
      <button onClick={() => void navigate(-1)}>Back</button>
    </>
  );
}

/**
 * The real routes at `path`. Only who is signed in and `answers` (by query
 * name) are answered; every other query fails, which leaves a page showing
 * its own error panel — what it would show isn't what these tests are about.
 */
function open(
  path: string,
  {
    memberships = EVERY_KIND,
    isSuperuser = false,
    lastUsed,
    answers = {},
    loggedIn = true,
  }: {
    memberships?: ReturnType<typeof membership>[];
    isSuperuser?: boolean;
    lastUsed?: string;
    answers?: Record<string, unknown>;
    loggedIn?: boolean;
  } = {},
) {
  // React and Relay report every page query left unanswered.
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.spyOn(console, "warn").mockImplementation(() => {});
  if (loggedIn) setSessionToken("mtu_testid.test-token");
  if (lastUsed) localStorage.setItem("mt_selected_instance_id", lastUsed);
  const all: Record<string, unknown> = {
    CurrentUserProviderQuery: {
      me: {
        id: "user-1",
        email: "agent@example.com",
        name: "Adrian Agent",
        enabled: true,
        isSuperuser,
        memberships,
      },
    },
    ...answers,
  };
  server.use(
    relayEndpoint.operation(({ operationName }) =>
      operationName && operationName in all
        ? HttpResponse.json({ data: all[operationName] as never })
        : HttpResponse.json({ errors: [{ message: "not mocked" }] }),
    ),
  );
  render(
    <MemoryRouter initialEntries={["/before", path]} initialIndex={1}>
      <Address />
      <Routes>
        <Route path="/app/*" element={<AppRoute />} />
        <Route path="*" element={null} />
      </Routes>
    </MemoryRouter>,
  );
}

async function expectAddress(address: string) {
  await waitFor(() =>
    expect(screen.getByTestId("address").textContent).toBe(address),
  );
}

describe("/app", () => {
  it("opens the last used instance's home, else the first's", async () => {
    open("/app", { lastUsed: "inst-home" });
    await expectAddress("/app/home/household");
  });

  it("falls back to the first membership", async () => {
    open("/app", { lastUsed: "inst-gone" });
    await expectAddress("/app/acme/tickets/open");
  });

  it("sends a superuser with no memberships to the admin area", async () => {
    open("/app", { memberships: [], isSuperuser: true });
    await expectAddress("/app/admin/instances");
  });

  it("explains having no instances", async () => {
    open("/app", { memberships: [] });
    expect(
      await screen.findByText(/aren’t a member of any instance/),
    ).toBeInTheDocument();
  });

  it("opens an instance's home at its bare slug", async () => {
    open("/app/ledger");
    await expectAddress("/app/ledger/invoices");
  });
});

describe("addresses from before they named the instance", () => {
  it.each([
    ["/app/tickets/mine?q=printer#top", "/app/acme/tickets/mine?q=printer#top"],
    ["/app/tickets", "/app/acme/tickets/open"],
    ["/app/broadcast", "/app/acme/broadcast"],
    ["/app/invoices?status=UNPAID", "/app/ledger/invoices?status=UNPAID"],
    ["/app/clients", "/app/ledger/clients"],
    ["/app/projects", "/app/ledger/projects"],
    ["/app/billable-items", "/app/ledger/billable-items"],
    ["/app/expenses", "/app/ledger/expenses"],
    ["/app/reports", "/app/ledger/reports"],
    ["/app/finance-settings", "/app/ledger/finance-settings"],
    ["/app/household", "/app/home/household"],
    ["/app/household/review", "/app/home/household/review"],
    [
      "/app/household/transactions?account=a1&from=2026-01-01",
      "/app/home/household/transactions?account=a1&from=2026-01-01",
    ],
    ["/app/household/explore?event=e1", "/app/home/household/explore?event=e1"],
    ["/app/household/txn/t1", "/app/home/household/txn/t1"],
    ["/app/household/investments/h1", "/app/home/household/investments/h1"],
  ])("%s → %s", async (from, to) => {
    open(from);
    await expectAddress(to);
  });

  it("prefer the last used instance, when it is of the right kind", async () => {
    open("/app/invoices", { lastUsed: "inst-books" });
    await expectAddress("/app/books/invoices");
  });

  it("say so when the user has no instance of the kind", async () => {
    open("/app/invoices", { memberships: [membership("acme", "SUPPORT")] });
    expect(
      await screen.findByText(/needs a finance instance/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("link", { name: "Go to your home page" }),
    ).toHaveAttribute("href", "/app");
  });

  it("still work when an instance's slug is a section's name", async () => {
    open("/app/household/review", {
      memberships: [membership("household", "HOUSEHOLD")],
    });
    await expectAddress("/app/household/household/review");
  });

  it("leave settings, which belong to no instance, alone", async () => {
    open("/app/settings", { lastUsed: "inst-ledger" });
    // The nav is the last used instance's.
    expect(await screen.findByRole("link", { name: "Invoices" })).toBeVisible();
    await expectAddress("/app/settings");
  });
});

const inInstance = (slug: string) => ({
  __typename: "Instance",
  id: `inst-${slug}`,
  slug,
});
const RIDGELINE_TICKET = {
  TicketThreadPageQuery: {
    ticket: {
      __typename: "Ticket",
      id: "t1",
      number: 7,
      subject: "Printer is on fire",
      status: "OPEN",
      createdAt: 1,
      assigneeUserId: null,
      assignee: null,
      requesterEmails: ["customer@example.com"],
      ccEmails: [],
      undeliverableEmails: [],
      messages: [],
      instance: { ...inInstance("ridgeline"), members: [] },
    },
  },
};
// What the pages' own queries read; the parts of the page below are left to
// fail.
const BOOKS_PROJECT = {
  ProjectDetailPageQuery: {
    project: {
      __typename: "Project",
      id: "p1",
      name: "Website",
      client: { __typename: "Client", id: "c1", name: "Client Pty Ltd" },
      archived: false,
      defaultUnitPriceCents: null,
      brand: { brandId: "default", name: "Books", isDefault: true },
      instance: { ...inInstance("books"), financeSettings: null },
    },
  },
};
const BOOKS_INVOICE = {
  InvoiceDetailPageQuery: {
    invoice: {
      __typename: "Invoice",
      id: "i1",
      status: "DRAFT",
      displayNumber: null,
      project: {
        __typename: "Project",
        id: "p1",
        name: "Website",
        instance: inInstance("books"),
      },
    },
  },
};

describe("a record's address", () => {
  it.each([
    ["a staff email's link", "/app/tickets/t1?x=1#m2"],
    ["another support instance's", "/app/acme/tickets/t1?x=1#m2"],
    ["an instance of another kind's", "/app/home/tickets/t1?x=1#m2"],
  ])("moves a ticket to its own instance from %s", async (_, from) => {
    open(from, { answers: RIDGELINE_TICKET });
    expect(
      await screen.findByText("#7 Printer is on fire"),
    ).toBeInTheDocument();
    await expectAddress("/app/ridgeline/tickets/t1?x=1#m2");
    expect(screen.getByRole("combobox", { name: "Instance" })).toHaveValue(
      "inst-ridgeline",
    );
    expect(
      screen.getByRole("link", { name: "← Back to tickets" }),
    ).toHaveAttribute("href", "/app/ridgeline/tickets/open");
  });

  it.each([
    ["/app/projects/p1", "/app/books/projects/p1", BOOKS_PROJECT],
    ["/app/ledger/projects/p1", "/app/books/projects/p1", BOOKS_PROJECT],
    ["/app/invoices/i1", "/app/books/invoices/i1", BOOKS_INVOICE],
    ["/app/ledger/invoices/i1", "/app/books/invoices/i1", BOOKS_INVOICE],
  ])("moves %s to %s", async (from, to, answers) => {
    open(from, { answers });
    await expectAddress(to);
  });

  it("replaces the old address, so Back doesn't bounce", async () => {
    const user = UserEvent.setup();
    open("/app/tickets/t1", { answers: RIDGELINE_TICKET });
    await expectAddress("/app/ridgeline/tickets/t1");
    await user.click(screen.getByRole("button", { name: "Back" }));
    await expectAddress("/before");
  });

  it("shows the not-found panel when there is no such record", async () => {
    open("/app/tickets/nope", {
      answers: { TicketThreadPageQuery: { ticket: null } },
    });
    expect(await screen.findByText("Ticket not found")).toBeInTheDocument();
  });
});

describe("an address with nothing to show", () => {
  it.each([
    ["/app/someone-elses/tickets/open"],
    ["/app/someone-elses"],
    ["/app/acme/nonsense"],
    ["/app/home/household/nonsense"],
    ["/app/settings/nonsense"],
  ])("%s says only that, with a way home", async (path) => {
    open(path);
    expect(await screen.findByText("Page not found")).toBeInTheDocument();
    expect(
      screen.getByRole("link", { name: "Go to your home page" }),
    ).toHaveAttribute("href", "/app");
    await expectAddress(path);
  });

  it.each([
    ["/app/home/tickets/open", "Pick a support instance to see its tickets."],
    [
      "/app/ledger/broadcast",
      "Pick a support instance to send a broadcast from.",
    ],
    ["/app/acme/invoices", "Pick a finance instance to see its invoices."],
    ["/app/acme/household", "Pick a household instance to see its accounts."],
  ])("%s says which kind it needs", async (path, message) => {
    open(path);
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(
      screen.getByRole("link", { name: "Go to your home page" }),
    ).toHaveAttribute("href", "/app");
  });
});

describe("logging in", () => {
  it("comes back to the address that was opened", async () => {
    const user = UserEvent.setup();
    open("/app/ridgeline/tickets/t1?x=1#m2", {
      loggedIn: false,
      answers: RIDGELINE_TICKET,
    });
    await user.click(await screen.findByRole("button", { name: "Log in" }));
    expect(
      await screen.findByText("#7 Printer is on fire"),
    ).toBeInTheDocument();
    await expectAddress("/app/ridgeline/tickets/t1?x=1#m2");
  });
});
