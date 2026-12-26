import type { InstanceKind } from "./selectedInstance";

/** The ticket queues, which share `/tickets/` with the tickets themselves. */
export const TICKET_LISTS = [
  "open",
  "closed",
  "all",
  "mine",
  "deleted",
] as const;
export type TicketListName = (typeof TICKET_LISTS)[number];

type Filters = Readonly<Record<string, string | null | undefined>>;

/** `?a=1&b=2`, leaving out an empty or missing value; "" when none is left. */
function queryString(filters: Filters): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(filters)) {
    if (value) params.set(key, value);
  }
  const query = params.toString();
  return query && `?${query}`;
}

/**
 * Every in-app address that belongs to one instance, built from its slug.
 * The only place these are spelled out: pages get theirs from
 * `useInstancePaths()`, and a link to a record of *another* instance calls
 * this with that instance's slug. The addresses that belong to no instance
 * (`/app/settings`, `/app/admin/…`) are written where they're used.
 */
export function instancePaths(slug: string) {
  const root = `/app/${encodeURIComponent(slug)}`;
  const record = (section: string, id: string) =>
    `${root}/${section}/${encodeURIComponent(id)}`;
  return {
    tickets: (list: TicketListName = "open") => `${root}/tickets/${list}`,
    newTicket: () => `${root}/tickets/new`,
    ticket: (id: string) => record("tickets", id),
    broadcast: () => `${root}/broadcast`,

    invoices: () => `${root}/invoices`,
    invoice: (id: string) => record("invoices", id),
    clients: () => `${root}/clients`,
    projects: () => `${root}/projects`,
    project: (id: string) => record("projects", id),
    billableItems: () => `${root}/billable-items`,
    expenses: () => `${root}/expenses`,
    reports: () => `${root}/reports`,
    financeSettings: () => `${root}/finance-settings`,

    household: () => `${root}/household`,
    householdReview: () => `${root}/household/review`,
    /** `filters` are the URL parameters the explore page reads. */
    householdExplore: (filters: Filters = {}) =>
      `${root}/household/explore${queryString(filters)}`,
    /** `filters` are the URL parameters the transactions list reads
     * (`account`, `event`, `batch`, `from`, `to`…). */
    householdTransactions: (filters: Filters = {}) =>
      `${root}/household/transactions${queryString(filters)}`,
    /** One transaction, everything known about it. */
    householdTxn: (id: string) => record("household/txn", id),
    householdInvestments: () => `${root}/household/investments`,
    householdHolding: (id: string) => record("household/investments", id),
  };
}

export type InstancePaths = ReturnType<typeof instancePaths>;

/** Where an instance's part of the app starts, by its kind. */
export function instanceHome(instance: {
  slug: string;
  kind: InstanceKind;
}): string {
  const paths = instancePaths(instance.slug);
  switch (instance.kind) {
    case "FINANCE":
      return paths.invoices();
    case "HOUSEHOLD":
      return paths.household();
    case "SUPPORT":
      return paths.tickets("open");
  }
}
