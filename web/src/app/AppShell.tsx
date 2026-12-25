import { useEffect, useState } from "react";
import { NavLink, Outlet, useLocation, useNavigate } from "react-router";
import { useCurrentUser } from "../auth/useCurrentUser";
import { useLogout } from "../auth/useLogout";
import { Button } from "../components/ui/Button";
import {
  defaultInstance,
  pathAfterSwitch,
  resolveAppLocation,
} from "./appLocation";
import { InstanceSwitcher } from "./InstanceSwitcher";
import { instancePaths } from "./paths";
import { usePreloadLinks } from "./usePreloadLinks";
import { SelectedInstanceContext } from "./SelectedInstanceContext";
import {
  getStoredSelectedInstanceId,
  setStoredSelectedInstanceId,
  toInstances,
  type SelectedInstance,
} from "./selectedInstance";

interface NavItem {
  /** Absolute: a bare "settings" would resolve relative to whichever child
   * route is currently active, not to this shell's own level. */
  to: string;
  label: string;
  /** Active only on exactly this page, not on the ones below it. */
  end?: boolean;
}

/** The part of the nav that depends on the instance: its kind's pages. */
function instanceNavItems({ slug, kind, role }: SelectedInstance): NavItem[] {
  const paths = instancePaths(slug);
  const isOwner = role === "OWNER";
  switch (kind) {
    case "FINANCE":
      return [
        { to: paths.invoices(), label: "Invoices" },
        { to: paths.clients(), label: "Clients" },
        { to: paths.projects(), label: "Projects" },
        { to: paths.billableItems(), label: "Billable items" },
        { to: paths.expenses(), label: "Expenses" },
        { to: paths.reports(), label: "Reports" },
      ];
    // A view of the data the MCP tools write — for checking what's in the
    // database, with a per-transaction editor — the transactions list (every
    // transaction, filtered), the explore page (spending by month, category,
    // event…, also read-only), the review page, where a person confirms or
    // flags what was proposed, and investments, where holdings and their
    // history are entered.
    case "HOUSEHOLD":
      return [
        { to: paths.household(), label: "Accounts", end: true },
        { to: paths.householdTransactions(), label: "Transactions" },
        { to: paths.householdExplore(), label: "Explore" },
        { to: paths.householdReview(), label: "Review" },
        { to: paths.householdInvestments(), label: "Investments" },
      ];
    case "SUPPORT":
      return [
        { to: paths.tickets("open"), label: "Open" },
        { to: paths.tickets("closed"), label: "Closed" },
        { to: paths.tickets("all"), label: "All" },
        { to: paths.tickets("mine"), label: "Mine" },
        // `status: DELETED` and `sendBroadcast` are owner-only in the API —
        // hiding these from an agent is convenience, not the security
        // boundary; one who navigates there directly still gets FORBIDDEN
        // from the server, or an explanation from the page.
        ...(isOwner
          ? [
              { to: paths.tickets("deleted"), label: "Deleted" },
              { to: paths.broadcast(), label: "Broadcast" },
            ]
          : []),
      ];
  }
}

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
 *
 * The selected instance is the one the address names. Settings and the admin
 * area name none, so there it is the last one used: kept here for this tab,
 * and in `localStorage` for the next visit.
 */
export default function AppShell() {
  const user = useCurrentUser();
  const logout = useLogout();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const preloadLinks = usePreloadLinks();
  const [lastUsedId, setLastUsedId] = useState(getStoredSelectedInstanceId);

  const instances = toInstances(user.memberships);
  const location = resolveAppLocation(pathname, instances);
  const named = location.type === "instance" ? location.instance : null;
  // Remembered while rendering, not in an effect, so leaving for a page that
  // names no instance never shows a frame of an older one.
  if (named && named.id !== lastUsedId) setLastUsedId(named.id);
  useEffect(() => {
    if (lastUsedId) setStoredSelectedInstanceId(lastUsedId);
  }, [lastUsedId]);

  const selected = named ?? defaultInstance(instances, lastUsedId);

  function selectInstance(next: SelectedInstance) {
    if (location.type === "app") {
      // Settings and admin are the same page whichever instance is picked.
      setLastUsedId(next.id);
    } else {
      void navigate(pathAfterSwitch(pathname, next));
    }
  }

  const navItems: NavItem[] = [
    ...(selected ? instanceNavItems(selected) : []),
    { to: "/app/settings", label: "Settings" },
    // `updateFinanceSettings` is owner-or-superuser in the API — hidden from
    // an agent as a convenience only; the page itself also explains that only
    // an owner can change these.
    ...(selected?.kind === "FINANCE" && selected.role === "OWNER"
      ? [
          {
            to: instancePaths(selected.slug).financeSettings(),
            label: "Business settings",
          },
        ]
      : []),
    // Every `admin*` query/mutation is superuser-only in the API — hiding
    // this for anyone else is convenience too.
    ...(user.isSuperuser ? [{ to: "/app/admin", label: "Admin" }] : []),
  ];

  return (
    <SelectedInstanceContext value={selected}>
      <div className="flex min-h-screen flex-col bg-surface" {...preloadLinks}>
        <header className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-3 sm:px-6">
          <div className="flex items-center gap-4">
            <span className="text-lg font-semibold text-ink-strong">
              Toolbox
            </span>
            <InstanceSwitcher
              instances={instances}
              selected={selected}
              onSelect={selectInstance}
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
              end={item.end}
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
