import type { ReactNode } from "react";
import { lazyWithReload, type LazyChunk } from "../lib/lazyWithReload";
import { sectionKind, sectionOfPath } from "./appLocation";
import type { PagePreload } from "./pagePreloads";
import type { InstanceKind } from "./selectedInstance";

type Pages = () => ReactNode;

export interface Product {
  /** Its pages, which are routes relative to `/app/:slug`. */
  Routes: LazyChunk<Pages>;
  /** What its pages ask for: small, so it arrives well before they do, and
   * downloaded whenever they are. */
  loadPreloads: () => Promise<readonly PagePreload[]>;
  /** The same if it has arrived, else `null`. */
  preloads: () => readonly PagePreload[] | null;
}

/** Exported for tests, which need one that hasn't been downloaded yet. */
export function product(
  name: string,
  importRoutes: () => Promise<{ default: Pages }>,
  importQueries: () => Promise<{ pagePreloads: readonly PagePreload[] }>,
): Product {
  let preloads: readonly PagePreload[] | null = null;
  const loadPreloads = async () => {
    preloads ??= (await importQueries()).pagePreloads;
    return preloads;
  };
  return {
    Routes: lazyWithReload(name, () => {
      // Without them pages only fetch later, so a failure needs no handling.
      loadPreloads().catch(() => {});
      return importRoutes();
    }),
    loadPreloads,
    preloads: () => preloads,
  };
}

/**
 * The three products, one per kind of instance. Each is a chunk of its own and
 * imports nothing from the others, so nobody downloads one they don't use.
 */
export const PRODUCTS: Readonly<Record<InstanceKind, Product>> = {
  SUPPORT: product(
    "support",
    () => import("./support/SupportRoutes"),
    () => import("./support/pageQueries"),
  ),
  FINANCE: product(
    "finance",
    () => import("./finance/FinanceRoutes"),
    () => import("./finance/pageQueries"),
  ),
  HOUSEHOLD: product(
    "household",
    () => import("./household/HouseholdRoutes"),
    () => import("./household/pageQueries"),
  ),
};

/**
 * Starts downloading the product an `/app/…` address belongs to. The path is
 * enough to tell, so this needn't wait to know who the user is.
 */
export function loadProductAt(pathname: string) {
  const section = sectionOfPath(pathname);
  if (section) PRODUCTS[sectionKind(section)].Routes.preload();
}
