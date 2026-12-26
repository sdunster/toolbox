import { describe, expect, it } from "vitest";
import {
  defaultInstance,
  isRecordPath,
  legacyPathIn,
  pathAfterSwitch,
  resolveAppLocation,
  withSlug,
} from "./appLocation";
import type { InstanceKind, SelectedInstance } from "./selectedInstance";

function instance(slug: string, kind: InstanceKind): SelectedInstance {
  return { id: `id-${slug}`, slug, name: slug, role: "OWNER", kind };
}

const acme = instance("acme", "SUPPORT");
const ridge = instance("ridgeline", "SUPPORT");
const ledger = instance("ledger", "FINANCE");
const books = instance("books", "FINANCE");
const home = instance("home", "HOUSEHOLD");
const flat = instance("flat", "HOUSEHOLD");
const ALL = [acme, ridge, ledger, books, home, flat];

/** `slug:section`, or the other answers by name. */
function read(pathname: string, instances: SelectedInstance[] = ALL): string {
  const l = resolveAppLocation(pathname, instances);
  switch (l.type) {
    case "instance":
      return `${l.instance.slug}:${l.section ?? ""}`;
    case "legacy":
      return `legacy ${l.section}`;
    default:
      return l.type;
  }
}

describe("resolveAppLocation", () => {
  it.each([
    ["/app", "app"],
    ["/app/", "app"],
    ["/app/settings", "app"],
    ["/app/admin", "app"],
    ["/app/admin/instances/x", "app"],
    ["/app/oauth/authorize", "app"],

    ["/app/acme", "acme:"],
    ["/app/acme/", "acme:"],
    ["/app/acme/tickets/open", "acme:tickets"],
    ["/app/ledger/billable-items", "ledger:billable-items"],
    ["/app/home/household/txn/t1", "home:household"],
    // The kind isn't its business: the page says which kind it needs.
    ["/app/home/invoices", "home:invoices"],

    ["/app/tickets/open", "legacy tickets"],
    ["/app/tickets/abc123", "legacy tickets"],
    ["/app/Tickets/open", "legacy tickets"],
    ["/app/broadcast", "legacy broadcast"],
    ["/app/invoices", "legacy invoices"],
    ["/app/clients", "legacy clients"],
    ["/app/projects/p1", "legacy projects"],
    ["/app/billable-items", "legacy billable-items"],
    ["/app/expenses", "legacy expenses"],
    ["/app/reports", "legacy reports"],
    ["/app/finance-settings", "legacy finance-settings"],
    ["/app/household", "legacy household"],
    ["/app/household/review", "legacy household"],

    ["/app/nobody", "unknown"],
    ["/app/nobody/tickets/open", "unknown"],
    ["/app/acme/nonsense", "unknown"],
    // Not mistaken for a section by way of Object.prototype.
    ["/app/constructor", "unknown"],
    ["/app/acme/toString", "unknown"],
  ])("%s → %s", (pathname, expected) => {
    expect(read(pathname)).toBe(expected);
  });

  it.each([
    ["/app/household", "household:"],
    ["/app/household/household", "household:household"],
    ["/app/household/household/review", "household:household"],
    ["/app/household/review", "legacy household"],
    ["/app/household/transactions", "legacy household"],
    ["/app/household/txn/t1", "legacy household"],
    ["/app/household/investments/h1", "legacy household"],
    ["/app/tickets", "tickets:"],
    ["/app/tickets/tickets/open", "tickets:tickets"],
    ["/app/tickets/open", "legacy tickets"],
    ["/app/tickets/abc123", "legacy tickets"],
  ])("with slugs named after sections, %s → %s", (pathname, expected) => {
    const odd = [
      instance("tickets", "SUPPORT"),
      instance("household", "HOUSEHOLD"),
    ];
    expect(read(pathname, odd)).toBe(expected);
  });

  it.each(["settings", "admin", "oauth"])(
    "keeps /app/%s even from an instance with that slug",
    (slug) => {
      const odd = [instance(slug, "SUPPORT")];
      expect(read(`/app/${slug}`, odd)).toBe("app");
      expect(read(`/app/${slug}/tickets/open`, odd)).toBe("app");
    },
  );
});

describe("defaultInstance", () => {
  it("is the last used one, while it is still a membership", () => {
    expect(defaultInstance(ALL, "id-ledger")).toBe(ledger);
    expect(defaultInstance(ALL, "id-gone")).toBe(acme);
    expect(defaultInstance(ALL, null)).toBe(acme);
    expect(defaultInstance([], "id-ledger")).toBeNull();
  });

  it("only considers the kind asked for", () => {
    expect(defaultInstance(ALL, "id-books", "FINANCE")).toBe(books);
    expect(defaultInstance(ALL, "id-acme", "FINANCE")).toBe(ledger);
    expect(defaultInstance([acme], "id-acme", "FINANCE")).toBeNull();
  });
});

describe("rewriting a pathname", () => {
  it("adds a slug to a legacy one and swaps it in a current one", () => {
    expect(legacyPathIn("acme", "/app/tickets/t1")).toBe(
      "/app/acme/tickets/t1",
    );
    expect(legacyPathIn("household", "/app/household/review")).toBe(
      "/app/household/household/review",
    );
    expect(withSlug("books", "/app/ledger/invoices/i1")).toBe(
      "/app/books/invoices/i1",
    );
  });

  it("knows a record's page from a list", () => {
    expect(isRecordPath("/app/acme/tickets/t1")).toBe(true);
    expect(isRecordPath("/app/acme/tickets/mine")).toBe(false);
    expect(isRecordPath("/app/acme/tickets/new")).toBe(false);
    expect(isRecordPath("/app/ledger/invoices")).toBe(false);
    expect(isRecordPath("/app/ledger/projects/p1")).toBe(true);
    expect(isRecordPath("/app/home/household/explore")).toBe(false);
  });
});

describe("pathAfterSwitch", () => {
  it.each([
    // The same list, for an instance of the same kind.
    ["/app/acme/tickets/mine", ridge, "/app/ridgeline/tickets/mine"],
    ["/app/ledger/reports", books, "/app/books/reports"],
    ["/app/home/household", flat, "/app/flat/household"],
    ["/app/home/household/explore", flat, "/app/flat/household/explore"],
    // A record's list, not the record.
    ["/app/acme/tickets/t1", ridge, "/app/ridgeline/tickets/open"],
    ["/app/ledger/invoices/i1", books, "/app/books/invoices"],
    ["/app/ledger/projects/p1", books, "/app/books/projects"],
    ["/app/home/household/txn/t1", flat, "/app/flat/household/transactions"],
    [
      "/app/home/household/investments/h1",
      flat,
      "/app/flat/household/investments",
    ],
    // Another kind's home.
    ["/app/acme/tickets/mine", ledger, "/app/ledger/invoices"],
    ["/app/ledger/projects/p1", acme, "/app/acme/tickets/open"],
    ["/app/ledger/reports", home, "/app/home/household"],
    // From an address that led nowhere.
    ["/app/nobody/whatever", ledger, "/app/ledger/invoices"],
  ])("%s, picking %o → %s", (pathname, next, expected) => {
    expect(pathAfterSwitch(pathname, next)).toBe(expected);
  });
});
