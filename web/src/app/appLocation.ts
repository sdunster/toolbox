import { instanceHome, TICKET_LISTS } from "./paths";
import type { InstanceKind, SelectedInstance } from "./selectedInstance";

/** The parts of an instance's app, by the first segment after its slug, and
 * the one kind of instance that has each. */
const SECTION_KINDS = {
  tickets: "SUPPORT",
  broadcast: "SUPPORT",
  invoices: "FINANCE",
  clients: "FINANCE",
  projects: "FINANCE",
  "billable-items": "FINANCE",
  expenses: "FINANCE",
  reports: "FINANCE",
  "finance-settings": "FINANCE",
  household: "HOUSEHOLD",
} as const satisfies Record<string, InstanceKind>;

export type Section = keyof typeof SECTION_KINDS;

export function sectionKind(section: Section): InstanceKind {
  return SECTION_KINDS[section];
}

/** Never an instance's slug, even if an instance has it. */
const APP_OWN = new Set(["settings", "admin", "oauth"]);

/** What an `/app/…` address points at. */
export type AppLocation =
  /** `/app` itself, settings, the admin area, the consent page. */
  | { type: "app" }
  /** A page of one of the user's instances; `section` is `null` at its root. */
  | { type: "instance"; instance: SelectedInstance; section: Section | null }
  /** An address from before they named the instance (`/app/tickets/open`),
   * still in sent emails and bookmarks. */
  | { type: "legacy"; section: Section }
  /** Neither: the slug isn't one of the user's instances, or no such section.
   * Deliberately one answer, so it can't tell anyone an instance exists. */
  | { type: "unknown" };

/** The segments after `/app`. */
function segmentsOf(pathname: string): string[] {
  return pathname.split("/").filter(Boolean).slice(1);
}

function toSection(segment: string | undefined): Section | null {
  // The router matches paths ignoring case, so this does too.
  const s = segment?.toLowerCase();
  return s !== undefined && Object.hasOwn(SECTION_KINDS, s)
    ? (s as Section)
    : null;
}

/**
 * The section an `/app/…` pathname is in, as far as the path alone can tell:
 * for code that can't wait for the user's instances. `resolveAppLocation` is
 * what decides.
 */
export function sectionOfPath(pathname: string): Section | null {
  const [first, second] = segmentsOf(pathname);
  if (first === undefined || APP_OWN.has(first.toLowerCase())) return null;
  return toSection(second) ?? toSection(first);
}

/**
 * Reads an `/app/…` pathname. The first segment is an instance's slug only
 * when it is one of the user's *and* what follows is nothing or a section.
 * The second half is what keeps an instance whose slug is `household` or
 * `tickets` from swallowing the old addresses: `/app/household/review` is
 * the old review page (`review` is no section), while
 * `/app/household/household/review` is that instance's.
 */
export function resolveAppLocation(
  pathname: string,
  instances: readonly SelectedInstance[],
): AppLocation {
  const [first, second] = segmentsOf(pathname);
  if (first === undefined || APP_OWN.has(first.toLowerCase())) {
    return { type: "app" };
  }
  const section = toSection(second);
  const instance = instances.find((i) => i.slug === first.toLowerCase());
  if (instance && (second === undefined || section)) {
    return { type: "instance", instance, section };
  }
  const legacy = toSection(first);
  return legacy ? { type: "legacy", section: legacy } : { type: "unknown" };
}

/**
 * The instance to show where the address names none: the last one used, if
 * it is still a membership, else the first. With `kind`, only among those.
 */
export function defaultInstance(
  instances: readonly SelectedInstance[],
  lastUsedId: string | null,
  kind?: InstanceKind,
): SelectedInstance | null {
  const eligible = kind ? instances.filter((i) => i.kind === kind) : instances;
  return eligible.find((i) => i.id === lastUsedId) ?? eligible[0] ?? null;
}

/** A legacy pathname, under the instance it is to be shown in. */
export function legacyPathIn(slug: string, pathname: string): string {
  return `/app/${[slug, ...segmentsOf(pathname)].join("/")}`;
}

/** What follows the slug in an instance's pathname: `/tickets/open`. */
export function pathInInstance(pathname: string): string {
  return `/${segmentsOf(pathname).slice(1).join("/")}`;
}

/** An instance's pathname with another instance's slug in place of its own. */
export function withSlug(slug: string, pathname: string): string {
  return `/app/${[slug, ...segmentsOf(pathname).slice(1)].join("/")}`;
}

/**
 * The list a page about one record belongs to, as segments after the slug;
 * `null` when `rest` isn't such a page.
 */
function listOfRecord(rest: readonly string[]): string[] | null {
  const [section, page, id] = rest;
  switch (toSection(section)) {
    case "tickets":
      return page !== undefined &&
        page.toLowerCase() !== "new" &&
        !TICKET_LISTS.some((list) => list === page.toLowerCase())
        ? ["tickets", "open"]
        : null;
    case "invoices":
    case "projects":
      return page === undefined ? null : [section];
    case "household":
      if (id === undefined) return null;
      return [
        "household",
        page.toLowerCase() === "txn" ? "transactions" : "investments",
      ];
    default:
      return null;
  }
}

/** Whether an instance's pathname is about one record, by its id. */
export function isRecordPath(pathname: string): boolean {
  return listOfRecord(segmentsOf(pathname).slice(1)) !== null;
}

/**
 * Where picking `next` in the switcher goes from `pathname`: the same page of
 * `next`, or `next`'s home when it has no such page. A record belongs to the
 * instance being left, so its list stands in for it. Never carries the query
 * string: its ids (a client, an account, an event) are the old instance's.
 */
export function pathAfterSwitch(
  pathname: string,
  next: SelectedInstance,
): string {
  const rest = segmentsOf(pathname).slice(1);
  const section = toSection(rest[0]);
  if (!section || sectionKind(section) !== next.kind) return instanceHome(next);
  return `/app/${[next.slug, ...(listOfRecord(rest) ?? rest)].join("/")}`;
}
