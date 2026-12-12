import { useState } from "react";
import { NavLink, Outlet } from "react-router";
import { useCurrentUser } from "../auth/useCurrentUser";
import { useLogout } from "../auth/useLogout";
import { Button } from "../components/ui/Button";
import { InstanceSwitcher } from "./InstanceSwitcher";
import { SelectedInstanceContext } from "./SelectedInstanceContext";
import type { SelectedInstance } from "./selectedInstance";

// Absolute paths: a bare "settings" resolves relative to whichever child
// route is currently active (e.g. `/app/tickets/open` → `/app/tickets/open/settings`),
// not to this shell's own level — verified against the running dev server.
const BASE_NAV_ITEMS = [
  { to: "/app/tickets/open", label: "Open" },
  { to: "/app/tickets/closed", label: "Closed" },
  { to: "/app/tickets/all", label: "All" },
  { to: "/app/tickets/mine", label: "Mine" },
];
const SETTINGS_NAV_ITEM = { to: "/app/settings", label: "Settings" };
// `status: DELETED` is owner-only in the API (`tickets` resolver) — hiding
// this tab from an agent is convenience, not the security boundary; a
// non-owner who navigates to the URL directly still gets FORBIDDEN from the
// server, surfaced by the page's own error boundary.
const DELETED_NAV_ITEM = { to: "/app/tickets/deleted", label: "Deleted" };
// `sendBroadcast` is owner-only in the API — hidden from an agent as a
// convenience, like `DELETED_NAV_ITEM`; the page also explains it.
const BROADCAST_NAV_ITEM = { to: "/app/broadcast", label: "Broadcast" };
// Every `admin*` query/mutation is superuser-only in the API — hiding this
// item for anyone else is convenience, the same as `DELETED_NAV_ITEM` above;
// a non-superuser who navigates to `/app/admin/*` directly still gets
// FORBIDDEN from the server on every field it would try to read.
const ADMIN_NAV_ITEM = { to: "/app/admin", label: "Admin" };
// Finance instances get their own nav.
const FINANCE_NAV_ITEMS = [
  { to: "/app/invoices", label: "Invoices" },
  { to: "/app/clients", label: "Clients" },
  { to: "/app/projects", label: "Projects" },
  { to: "/app/billable-items", label: "Billable items" },
  { to: "/app/expenses", label: "Expenses" },
  { to: "/app/reports", label: "Reports" },
];
// Household instances: a view of the data the MCP tools write — for
// checking what's in the database, with a per-transaction editor — the
// transactions list (every transaction, filtered), the explore page (spending by month, category, event…, also read-only), and
// the review page, where a person confirms or flags what was proposed, and
// investments, where holdings and their history are entered.
const HOUSEHOLD_NAV_ITEMS = [
  { to: "/app/household", label: "Accounts" },
  { to: "/app/household/transactions", label: "Transactions" },
  { to: "/app/household/explore", label: "Explore" },
  { to: "/app/household/review", label: "Review" },
  { to: "/app/household/investments", label: "Investments" },
];
// `updateFinanceSettings` is owner-or-superuser in the API — hidden from an
// agent as a convenience only, like `DELETED_NAV_ITEM`; the page itself also
// explains that only an owner can change these.
const BUSINESS_SETTINGS_NAV_ITEM = {
  to: "/app/finance-settings",
  label: "Business settings",
};

const navLinkClass = ({ isActive }: { isActive: boolean }) =>
  [
    "rounded-md px-3 py-1.5 text-sm font-medium transition-colors",
    isActive
      ? "bg-accent/15 text-accent-dark dark:text-accent-light"
      : "text-ink-muted hover:bg-surface-sunken hover:text-ink",
  ].join(" ");

/**
 * The authenticated shell: header (instance switcher, current user, log
 * out) plus a nav that depends on the selected instance's kind — the
 * Open/Closed/All/Mine ticket queues for a support instance, Invoices,
 * Projects and Business settings for a finance one, Accounts for a
 * household one (Settings and Admin in all).
 * Child routes render into the `<Outlet/>`.
 */
export default function AppShell() {
  const user = useCurrentUser();
  const logout = useLogout();
  const [selected, setSelected] = useState<SelectedInstance | null>(null);
  const isOwner = selected?.role === "OWNER";
  const adminItems = user.isSuperuser ? [ADMIN_NAV_ITEM] : [];
  const navItems =
    selected?.kind === "FINANCE"
      ? [
          ...FINANCE_NAV_ITEMS,
          SETTINGS_NAV_ITEM,
          ...(isOwner ? [BUSINESS_SETTINGS_NAV_ITEM] : []),
          ...adminItems,
        ]
      : selected?.kind === "HOUSEHOLD"
        ? [...HOUSEHOLD_NAV_ITEMS, SETTINGS_NAV_ITEM, ...adminItems]
        : [
            ...BASE_NAV_ITEMS,
            ...(isOwner ? [DELETED_NAV_ITEM, BROADCAST_NAV_ITEM] : []),
            SETTINGS_NAV_ITEM,
            ...adminItems,
          ];

  return (
    <SelectedInstanceContext value={selected}>
      <div className="flex min-h-screen flex-col bg-surface">
        <header className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-3 sm:px-6">
          <div className="flex items-center gap-4">
            <span className="text-lg font-semibold text-ink-strong">
              Toolbox
            </span>
            <InstanceSwitcher
              user={user}
              selected={selected}
              onChange={setSelected}
            />
          </div>
          <div className="flex items-center gap-3 text-sm text-ink-muted">
            <span>{user.email}</span>
            <Button variant="ghost" onClick={logout}>
              Log out
            </Button>
          </div>
        </header>

        <nav className="flex flex-wrap gap-1 border-b border-line px-4 py-2 sm:px-6">
          {navItems.map((item) => (
            <NavLink
              key={item.to}
              to={item.to}
              // "Accounts" is /app/household; without `end` it would also
              // light up on /app/household/review.
              end={item.to === "/app/household"}
              className={navLinkClass}
            >
              {item.label}
            </NavLink>
          ))}
        </nav>

        <main className="flex-1 px-4 py-6 sm:px-6">
          <Outlet />
        </main>
      </div>
    </SelectedInstanceContext>
  );
}
