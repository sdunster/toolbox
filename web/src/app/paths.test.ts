import { describe, expect, it } from "vitest";
import { instanceHome, instancePaths } from "./paths";

describe("instancePaths", () => {
  it("puts the slug in every address", () => {
    const paths = instancePaths("acme");
    expect(paths.tickets()).toBe("/app/acme/tickets/open");
    expect(paths.tickets("mine")).toBe("/app/acme/tickets/mine");
    expect(paths.ticket("t1")).toBe("/app/acme/tickets/t1");
    expect(paths.householdTxn("a/b")).toBe("/app/acme/household/txn/a%2Fb");
  });

  it("leaves empty filters out of the query string", () => {
    const paths = instancePaths("home");
    expect(paths.householdTransactions()).toBe(
      "/app/home/household/transactions",
    );
    expect(
      paths.householdTransactions({ account: "a 1", event: null, from: "" }),
    ).toBe("/app/home/household/transactions?account=a+1");
  });

  it("knows where each kind starts", () => {
    expect(instanceHome({ slug: "home", kind: "HOUSEHOLD" })).toBe(
      "/app/home/household",
    );
    expect(instanceHome({ slug: "ledger", kind: "FINANCE" })).toBe(
      "/app/ledger/invoices",
    );
    expect(instanceHome({ slug: "acme", kind: "SUPPORT" })).toBe(
      "/app/acme/tickets/open",
    );
  });
});
