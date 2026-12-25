import { Suspense } from "react";
import { Navigate, Route, Routes } from "react-router";
import AuthenticatedSession from "../auth/AuthenticatedSession";
import { useCurrentUser } from "../auth/useCurrentUser";
import { lazyWithReload } from "../lib/lazyWithReload";
import LoadingIndicator from "../components/LoadingIndicator";
import RelayErrorBoundary from "../components/RelayErrorBoundary";
import AppShell from "./AppShell";
import OAuthAuthorize from "./OAuthAuthorize";
import Settings from "./Settings";
import { useSelectedInstance } from "./SelectedInstanceContext";
import { InstanceRoute } from "./InstanceRoute";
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
 * Nested routing lives here (not in the top-level `Router`) since the shell
 * is a lazy chunk of its own; the admin area and each product
 * (`products.ts`) are further ones, loaded inside it.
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
              // Local boundaries, not the top-level Router ones, so only the
              // content area waits for the admin chunk, or says it couldn't
              // be loaded — the shell (nav, instance switcher) stays put.
              <RelayErrorBoundary canRetry>
                <Suspense fallback={<LoadingIndicator />}>
                  <AdminRoute />
                </Suspense>
              </RelayErrorBoundary>
            }
          />
          {/* Everything that belongs to one instance, each product's pages
              in a chunk of their own. `InstanceRoute` also redirects the
              addresses from before the slug was in them. */}
          <Route path=":slug/*" element={<InstanceRoute />} />
        </Route>
      </Routes>
    </AuthenticatedSession>
  );
}
