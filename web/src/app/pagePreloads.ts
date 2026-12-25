import type { QueryToPreload } from "../lib/pageQuery";
import type { SelectedInstance } from "./selectedInstance";

/** What the variables of a page's queries can be worked out from. */
export interface PageContext {
  instance: SelectedInstance;
  /** The signed-in user. */
  userId: string;
  /** The `:id`s in the page's path. */
  params: Readonly<Record<string, string | undefined>>;
  /** Its query string. */
  search: URLSearchParams;
}

/** What one page asks for as it opens. */
export interface PagePreload {
  /** Its path after the instance's slug, as in its product's routes. */
  path: string;
  /**
   * Set to the same name for paths that are one page, which stays mounted
   * from one to the other and fetches what changed itself.
   */
  page?: string;
  /** The page shows an agent an explanation, or the API refuses them. */
  ownerOnly?: boolean;
  queries: (context: PageContext) => QueryToPreload[];
}
