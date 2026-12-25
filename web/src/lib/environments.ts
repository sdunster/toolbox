import {
  Environment,
  Network,
  RecordSource,
  Store,
  type FetchFunction,
  type GraphQLResponse,
  type RequestParameters,
  type Variables,
} from "relay-runtime";
import { fetchGraphQL } from "./graphql";
import {
  PreloadedResponses,
  setPreloadedResponses,
} from "./preloadedResponses";

type GetTokenFn = () => Promise<string>;

/**
 * The environment for `/app/*`: a bearer token (read lazily per-request via
 * `getToken`, so it's never stale) plus a real `Store`, since this is where
 * Relay's cache, connections and mutation updaters actually matter.
 *
 * `onTokenError` fires when `getToken` itself throws (no token to send —
 * shouldn't normally happen, since the authenticated tree only mounts once a
 * token exists). `onUnauthorized` fires on a definitive 401 from the server
 * (expired/revoked token).
 *
 * A query whose answer was fetched ahead of its page (`preloadQueries`) is
 * given that answer instead of a second request — see `PreloadedResponses`.
 *
 * Step 8b adds a third, requester-token environment for the public submit
 * form (`/submit/:slug`) alongside this one and the unauthenticated
 * singleton below — same shape, a fixed capability token instead of a
 * refreshable bearer one.
 */
export function createAuthenticatedGraphQLEnvironment(
  getToken: GetTokenFn,
  onTokenError: () => void,
  onUnauthorized: () => void,
): Environment {
  const send = async (
    request: RequestParameters,
    variables: Variables,
  ): Promise<GraphQLResponse> => {
    let token: string;
    try {
      token = await getToken();
    } catch (err) {
      console.error("Failed to get auth token:", err);
      onTokenError();
      throw new Error("Failed to get auth token", { cause: err });
    }

    return await fetchGraphQL(`Bearer ${token}`, request, variables, () => {
      onUnauthorized();
      throw new Error("Unauthorized from server");
    });
  };

  const preloaded = new PreloadedResponses(send);
  const _fetchGraphQL: FetchFunction = async (request, variables) => {
    if (request.operationKind !== "mutation") {
      return await (preloaded.take(request, variables) ??
        send(request, variables));
    }
    try {
      return await send(request, variables);
    } finally {
      // Anything fetched ahead may be from before this change.
      preloaded.clear();
    }
  };

  const environment = new Environment({
    network: Network.create(_fetchGraphQL),
    store: new Store(new RecordSource()),
  });
  setPreloadedResponses(environment, preloaded);
  return environment;
}

/**
 * A store-less singleton for one-off unauthenticated requests (e.g.
 * `publicInstances`). No caching is appropriate here — every consumer wants
 * a fresh network hit, and there is no bearer identity to key a cache by.
 */
export function createUnauthenticatedGraphQLEnvironment(): Environment {
  const _fetchGraphQL: FetchFunction = async (request, variables) => {
    return await fetchGraphQL(null, request, variables, () => {
      console.log("Unauthorized in unauthenticated environment");
    });
  };

  return new Environment({
    network: Network.create(_fetchGraphQL),
  });
}

export const unauthenticatedEnvironment =
  createUnauthenticatedGraphQLEnvironment();

/**
 * The environment for `/submit/:slug` once a submit token exists
 * (`verifySubmitCode`'s result): a fixed capability token, scoped by the API
 * to one `(email, instance)` pair and authorised for `submitTicket` alone.
 * Unlike the authenticated environment's `getToken`, the token here never
 * refreshes and never triggers `onUnauthorized`-driven re-login — a
 * requester token that stops working (expired, already used) just fails the
 * one mutation it exists for, which the caller surfaces inline rather than
 * bouncing to a login screen that doesn't apply to an anonymous requester.
 * A real (if lightly used) `Store` so `useMutation`'s optimistic/updater
 * machinery works the same as everywhere else.
 */
export function createRequesterGraphQLEnvironment(token: string): Environment {
  const _fetchGraphQL: FetchFunction = async (request, variables) => {
    return await fetchGraphQL(`Bearer ${token}`, request, variables, () => {
      console.warn("Unauthorized in requester environment");
    });
  };

  return new Environment({
    network: Network.create(_fetchGraphQL),
    store: new Store(new RecordSource()),
  });
}
