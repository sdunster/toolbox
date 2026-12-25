import { Suspense } from "react";
import { useRelayEnvironment } from "react-relay";
import { Navigate, useLocation } from "react-router";
import { useCurrentUser } from "../auth/useCurrentUser";
import LoadingIndicator from "../components/LoadingIndicator";
import RelayErrorBoundary from "../components/RelayErrorBoundary";
import { ButtonLink } from "../components/ui/Button";
import {
  defaultInstance,
  isRecordPath,
  legacyPathIn,
  resolveAppLocation,
  sectionKind,
  withSlug,
} from "./appLocation";
import { NothingHere } from "./NothingHere";
import { instanceHome } from "./paths";
import { preloadOpeningPage } from "./preloadPage";
import { PRODUCTS } from "./products";
import { useSelectedInstance } from "./SelectedInstanceContext";
import { kindLabel, toInstances } from "./selectedInstance";

/**
 * `/app/:slug/…` — decides whether the address is a page of one of the user's
 * instances and only then renders it, from its product's own chunk.
 *
 * It also catches every address from before they named the instance, because
 * `/app/tickets/open` matches `:slug` too: those are sent, query string and
 * all, to the last-used instance of the right kind, else the first. That is a
 * guess for a page about one record, which the page itself puts right once it
 * has loaded the record and knows whose it is (`useOwnerLocation`). A record
 * under an instance of the wrong kind gets the same treatment.
 */
export function InstanceRoute() {
  const { pathname, search, hash } = useLocation();
  const environment = useRelayEnvironment();
  const user = useCurrentUser();
  const selected = useSelectedInstance();
  const instances = toInstances(user.memberships);
  const location = resolveAppLocation(pathname, instances);

  if (location.type === "app" || location.type === "unknown") {
    return <NothingHere />;
  }

  if (location.type === "legacy") {
    const kind = sectionKind(location.section);
    // On an address that names no instance, `selected` is the last used.
    const target = defaultInstance(instances, selected?.id ?? null, kind);
    if (target) {
      return (
        <Navigate
          to={{ pathname: legacyPathIn(target.slug, pathname), search, hash }}
          replace
        />
      );
    }
    return (
      <div className="rounded-lg border border-dashed border-line p-10 text-center text-ink-muted">
        <p>
          This page needs a {kindLabel(kind).toLowerCase()} instance, and you
          aren&rsquo;t a member of one.
        </p>
        <ButtonLink to="/app" variant="secondary" className="mt-4">
          Go to your home page
        </ButtonLink>
      </div>
    );
  }

  const { instance, section } = location;
  if (!section) return <Navigate to={instanceHome(instance)} replace />;

  const kind = sectionKind(section);
  if (instance.kind !== kind && isRecordPath(pathname)) {
    const other = defaultInstance(instances, null, kind);
    if (other) {
      return (
        <Navigate
          to={{ pathname: withSlug(other.slug, pathname), search, hash }}
          replace
        />
      );
    }
  }
  // While rendering, like the page's own request would be if its code were
  // here: an effect would wait for React to show the shell first.
  preloadOpeningPage(environment, user, { pathname, search });
  // A list under the wrong kind of instance is explained by the page itself
  // (`RequireInstanceKind`), which can say what the instance is needed for.
  const { Routes } = PRODUCTS[kind];
  return (
    // Keyed by instance, so nothing of one (a half-filled form, a filter, an
    // error) is still there after switching to another on the same page; and by
    // product, so waiting for its code shows as loading and not as the old page.
    <RelayErrorBoundary resetKey={`${instance.id} ${kind}`} canRetry>
      <Suspense fallback={<LoadingIndicator />}>
        <Routes />
      </Suspense>
    </RelayErrorBoundary>
  );
}
