import { createContext, useContext } from "react";
import { useLocation, type To } from "react-router";
import { withSlug } from "./appLocation";
import { instancePaths, type InstancePaths } from "./paths";
import type { SelectedInstance } from "./selectedInstance";

/**
 * The instance the current address is about, worked out by `AppShell` from
 * the URL's slug — or, where the address names none (settings, the admin
 * area), the last one used. Pages scope their queries to it.
 */
export const SelectedInstanceContext = createContext<SelectedInstance | null>(
  null,
);

/** `null` when the user has no instances. */
export function useSelectedInstance(): SelectedInstance | null {
  return useContext(SelectedInstanceContext);
}

/** The addresses of the selected instance's pages. For anything rendered
 * under `/app/:slug`, where there always is one. */
export function useInstancePaths(): InstancePaths {
  const instance = useSelectedInstance();
  if (!instance) {
    throw new Error("useInstancePaths needs a selected instance");
  }
  return instancePaths(instance.slug);
}

/**
 * For a page about one record, which is found by id alone: where it should be
 * shown instead, when it belongs to a different instance than the address
 * says — a hand-edited URL, or an old link that named no instance and was sent
 * to the likeliest one. `null` when it is in the right place (or not found).
 */
export function useOwnerLocation(ownerSlug: string | undefined): To | null {
  const instance = useSelectedInstance();
  const { pathname, search, hash } = useLocation();
  if (!instance || !ownerSlug || instance.slug === ownerSlug) return null;
  return { pathname: withSlug(ownerSlug, pathname), search, hash };
}
