/**
 * For tests that open pages through the app's own routes: loads the code of
 * every one, in a `beforeAll`. Otherwise the first test to open a product's
 * page spends its waits on compiling that whole product, which is longer than
 * they last on a busy CI machine.
 */
export async function loadPages() {
  await Promise.all([
    import("./admin/AdminRoute"),
    import("./support/SupportRoutes"),
    import("./support/pageQueries"),
    import("./finance/FinanceRoutes"),
    import("./finance/pageQueries"),
    import("./household/HouseholdRoutes"),
    import("./household/pageQueries"),
  ]);
}

/** How long that may take. */
export const LOAD_PAGES_TIMEOUT_MS = 120_000;
