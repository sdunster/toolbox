import { Suspense } from "react";
import { Navigate, Route, Routes } from "react-router";
import AuthenticatedSession from "../auth/AuthenticatedSession";
import { useCurrentUser } from "../auth/useCurrentUser";
import { lazyWithReload } from "../lib/lazyWithReload";
import LoadingIndicator from "../components/LoadingIndicator";
import AppShell from "./AppShell";
import OAuthAuthorize from "./OAuthAuthorize";
import Settings from "./Settings";
import { TicketListPage } from "./tickets/TicketListPage";
import { TicketThreadPage } from "./tickets/TicketThreadPage";
import { BroadcastPage } from "./broadcast/BroadcastPage";
import { ProjectListPage } from "./finance/ProjectListPage";
import { ClientListPage } from "./finance/ClientListPage";
import { ProjectDetailPage } from "./finance/ProjectDetailPage";
import { BillableItemListPage } from "./finance/BillableItemListPage";
import { ExpenseListPage } from "./finance/ExpenseListPage";
import { InvoiceListPage } from "./finance/InvoiceListPage";
import { InvoiceDetailPage } from "./finance/InvoiceDetailPage";
import { FinanceSettingsPage } from "./finance/FinanceSettingsPage";
import { ReportsPage } from "./finance/ReportsPage";
import { HouseholdHoldingPage } from "./household/HouseholdHoldingPage";
import { HouseholdInvestmentsPage } from "./household/HouseholdInvestmentsPage";
import { HouseholdPage } from "./household/HouseholdPage";
import { HouseholdReviewPage } from "./household/HouseholdReviewPage";
import { HouseholdExplorePage } from "./household/HouseholdExplorePage";
import { HouseholdTransactionPage } from "./household/HouseholdTransactionPage";
import { HouseholdTransactionsPage } from "./household/HouseholdTransactionsPage";
import { useSelectedInstance } from "./SelectedInstanceContext";
import { InstanceRoute, NothingHere } from "./InstanceRoute";
import { instanceHome } from "./paths";

// Its own lazy chunk, loaded only once someone actually navigates under
// `/app/admin/*` — most users are never superusers and never need this
// code, per the same reasoning `Router.tsx` already applies to `/app/*`
// itself, `/login`, and `/submit`.
const AdminRoute = lazyWithReload("admin", () => import("./admin/AdminRoute"));

/**
 * `/app`'s index route: the selected instance's home page — the ticket queue
 * for a support instance, invoices for a finance one, accounts for a
 * household one. A superuser with no memberships has no such page, since a
 * superuser gets no ticket access without a real membership (see
 * `CLAUDE.md`'s superuser boundary); they go to the admin area, where they
 * actually have something to do.
 */
function AppIndexRedirect() {
  const user = useCurrentUser();
  const selected = useSelectedInstance();
  if (selected) return <Navigate to={instanceHome(selected)} replace />;
  if (user.isSuperuser) return <Navigate to="admin" replace />;
  return (
    <div className="rounded-lg border border-dashed border-line p-10 text-center text-ink-muted">
      You aren&rsquo;t a member of any instance yet. Ask an owner to add you.
    </div>
  );
}

/**
 * `/app/*` — the authenticated area. `AuthenticatedSession` decides between
 * the login page and this tree; everything below assumes a valid session.
 * Nested routing lives here (not in the top-level `Router`) since this
 * whole subtree is one lazy chunk already.
 */
export default function AppRoute() {
  return (
    <AuthenticatedSession>
      <Routes>
        {/* Deliberately outside AppShell: a one-off consent screen, not part of
            the app chrome — but still inside AuthenticatedSession, so a
            logged-out visit shows the login page first and comes right back to
            this same URL (query string and all) once it succeeds. */}
        <Route path="oauth/authorize" element={<OAuthAuthorize />} />
        <Route element={<AppShell />}>
          <Route index element={<AppIndexRedirect />} />
          <Route path="settings" element={<Settings />} />
          <Route
            path="admin/*"
            element={
              // A local boundary, not the top-level Router one, so only the
              // content area suspends while the admin chunk loads — the
              // shell (nav, instance switcher) stays put instead of
              // momentarily disappearing.
              <Suspense fallback={<LoadingIndicator />}>
                <AdminRoute />
              </Suspense>
            }
          />
          {/* Everything that belongs to one instance. `InstanceRoute` also
              redirects the addresses from before the slug was in them. */}
          <Route path=":slug" element={<InstanceRoute />}>
            <Route path="tickets" element={<Navigate to="open" replace />} />
            <Route
              path="tickets/open"
              element={
                <TicketListPage
                  status="OPEN"
                  title="Open tickets"
                  emptyMessage="No open tickets — the queue is clear."
                />
              }
            />
            <Route
              path="tickets/closed"
              element={
                <TicketListPage
                  status="CLOSED"
                  title="Closed tickets"
                  emptyMessage="No closed tickets yet."
                />
              }
            />
            <Route
              path="tickets/all"
              element={
                <TicketListPage
                  status="ALL"
                  title="All tickets"
                  emptyMessage="No tickets yet."
                />
              }
            />
            <Route
              path="tickets/mine"
              element={
                <TicketListPage
                  status="ALL"
                  assignedToMe
                  title="Assigned to me"
                  emptyMessage="Nothing assigned to you right now."
                />
              }
            />
            <Route
              path="tickets/deleted"
              element={
                <TicketListPage
                  status="DELETED"
                  title="Deleted tickets"
                  emptyMessage="No deleted tickets."
                />
              }
            />
            <Route path="tickets/:id" element={<TicketThreadPage />} />
            <Route path="broadcast" element={<BroadcastPage />} />
            <Route path="invoices" element={<InvoiceListPage />} />
            <Route path="invoices/:id" element={<InvoiceDetailPage />} />
            <Route path="clients" element={<ClientListPage />} />
            <Route path="projects" element={<ProjectListPage />} />
            <Route path="projects/:id" element={<ProjectDetailPage />} />
            <Route path="billable-items" element={<BillableItemListPage />} />
            <Route path="expenses" element={<ExpenseListPage />} />
            <Route path="reports" element={<ReportsPage />} />
            <Route path="finance-settings" element={<FinanceSettingsPage />} />
            <Route path="household" element={<HouseholdPage />} />
            <Route path="household/review" element={<HouseholdReviewPage />} />
            <Route
              path="household/explore"
              element={<HouseholdExplorePage />}
            />
            <Route
              path="household/transactions"
              element={<HouseholdTransactionsPage />}
            />
            <Route
              path="household/txn/:txnId"
              element={<HouseholdTransactionPage />}
            />
            <Route
              path="household/investments"
              element={<HouseholdInvestmentsPage />}
            />
            <Route
              path="household/investments/:holdingId"
              element={<HouseholdHoldingPage />}
            />
            <Route path="*" element={<NothingHere />} />
          </Route>
        </Route>
      </Routes>
    </AuthenticatedSession>
  );
}
