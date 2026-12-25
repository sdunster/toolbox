import type { SelectedInstance } from "./selectedInstance";

/** Instances for tests that render a page or component under one. */
export const ACME: SelectedInstance = {
  id: "inst-acme",
  slug: "acme",
  name: "Acme Support",
  role: "OWNER",
  kind: "SUPPORT",
};
export const LEDGER: SelectedInstance = {
  id: "inst-ledger",
  slug: "ledger",
  name: "Ledger Finance",
  role: "OWNER",
  kind: "FINANCE",
};
