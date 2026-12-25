import type { Environment } from "relay-runtime";
import { matchPath } from "react-router";
import type { CurrentUserContextType } from "../auth/CurrentUserContext";
import { preloadQueries, type QueryToPreload } from "../lib/pageQuery";
import { pathInInstance, resolveAppLocation, sectionKind } from "./appLocation";
import { PRODUCTS } from "./products";
import {
  toInstances,
  type InstanceKind,
  type SelectedInstance,
} from "./selectedInstance";

interface Address {
  pathname: string;
  search: string;
}

interface Page {
  /** The same for two addresses of one mounted page. */
  key: string;
  queries: () => QueryToPreload[];
}

/** Whose page `pathname` is and of which product, or `null` when the user would
 * get a redirect, an explanation or "Page not found" there instead of one. */
function ownerOf(
  pathname: string,
  user: CurrentUserContextType,
): { instance: SelectedInstance; kind: InstanceKind } | null {
  const location = resolveAppLocation(pathname, toInstances(user.memberships));
  if (location.type !== "instance" || !location.section) return null;
  const { instance, section } = location;
  const kind = sectionKind(section);
  return instance.kind === kind ? { instance, kind } : null;
}

function pageAt(
  { pathname, search }: Address,
  user: CurrentUserContextType,
): Page | null {
  const owner = ownerOf(pathname, user);
  if (!owner) return null;
  const { instance, kind } = owner;
  for (const preload of PRODUCTS[kind].preloads() ?? []) {
    const match = matchPath(preload.path, pathInInstance(pathname));
    if (!match) continue;
    if (preload.ownerOnly && instance.role !== "OWNER") return null;
    const { params } = match;
    return {
      key: JSON.stringify([instance.id, preload.page ?? preload.path, params]),
      queries: () =>
        preload.queries({
          instance,
          userId: user.id,
          params,
          search: new URLSearchParams(search),
        }),
    };
  }
  return null;
}

/**
 * For the page being opened: asks for its data while its code is still on its
 * way. Once the code is here the page renders at once and asks for itself, so
 * this does nothing. Safe to call on every render, because a query already
 * sent isn't sent again until the page has used its answer.
 */
export function preloadOpeningPage(
  environment: Environment,
  user: CurrentUserContextType,
  address: Address,
) {
  const owner = ownerOf(address.pathname, user);
  if (!owner) return;
  const { Routes, preloads, loadPreloads } = PRODUCTS[owner.kind];
  const start = () => {
    if (Routes.isLoaded()) return;
    const page = pageAt(address, user);
    if (page) preloadQueries(environment, page.queries(), { guess: false });
  };
  if (preloads()) start();
  // Without them the page only asks later, so a failure needs no handling.
  else loadPreloads().then(start, () => {});
}

/**
 * For a page that looks about to be opened from the one at `from`: asks for its
 * data, or downloads its product first if this is the first page of it. Does
 * nothing for another address of the page already open, which decides for
 * itself what a change of filter needs.
 */
export function preloadLikelyPage(
  environment: Environment,
  user: CurrentUserContextType,
  address: Address,
  from: Address,
) {
  const owner = ownerOf(address.pathname, user);
  if (!owner) return;
  const { Routes } = PRODUCTS[owner.kind];
  if (!Routes.isLoaded()) {
    Routes.preload();
    return;
  }
  const page = pageAt(address, user);
  if (page && page.key !== pageAt(from, user)?.key) {
    preloadQueries(environment, page.queries(), { guess: true });
  }
}
