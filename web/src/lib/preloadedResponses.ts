import {
  getRequestIdentifier,
  type Environment,
  type GraphQLResponse,
  type RequestParameters,
  type Variables,
} from "relay-runtime";

type Send = (
  request: RequestParameters,
  variables: Variables,
) => Promise<GraphQLResponse>;

/** How long an answer fetched on a guess (a hovered link) stays usable. Short,
 * because the page would otherwise have asked for it afresh. */
export const GUESS_LASTS_MS = 10_000;

/** The same for a page being opened. It only has to outlast a slow download of
 * the page's code; if the user gives up on that, coming back asks afresh. */
export const OPENING_LASTS_MS = 60_000;

interface Held {
  response: Promise<GraphQLResponse>;
  /** When it is too old to use. */
  staleAt: number;
}

/**
 * Answers to queries sent before the page that needs them has rendered, each
 * handed over once, in place of the request that page would have made.
 *
 * It sits underneath Relay, in the environment's network function, so nothing
 * above it knows a query was preloaded: a page keeps its own fetch policy, a
 * failure reaches the page's own error boundary, and asking again (a retry, a
 * refresh) goes to the server because the answer has been used up.
 */
export class PreloadedResponses {
  readonly #send: Send;
  readonly #held = new Map<string, Held>();

  constructor(send: Send) {
    this.#send = send;
  }

  /** Sends the query unless its answer is already held or on its way. */
  start(request: RequestParameters, variables: Variables, guess: boolean) {
    const key = getRequestIdentifier(request, variables);
    const staleAt = Date.now() + (guess ? GUESS_LASTS_MS : OPENING_LASTS_MS);
    const held = this.#fresh(key);
    if (held) {
      // A guess that came true gets the time of an opening page.
      if (!guess) held.staleAt = staleAt;
      return;
    }
    const entry: Held = {
      response: this.#send(request, variables),
      staleAt,
    };
    // Whoever takes it sees the failure; if nobody does, nobody needs to.
    entry.response.catch(() => {});
    this.#held.set(key, entry);
  }

  /** The answer to this query, if there is one to use: only ever once. */
  take(
    request: RequestParameters,
    variables: Variables,
  ): Promise<GraphQLResponse> | undefined {
    const key = getRequestIdentifier(request, variables);
    const held = this.#fresh(key);
    this.#held.delete(key);
    return held?.response;
  }

  clear() {
    this.#held.clear();
  }

  #fresh(key: string): Held | undefined {
    const held = this.#held.get(key);
    return held && held.staleAt > Date.now() ? held : undefined;
  }
}

const byEnvironment = new WeakMap<Environment, PreloadedResponses>();

export function setPreloadedResponses(
  environment: Environment,
  responses: PreloadedResponses,
) {
  byEnvironment.set(environment, responses);
}

/** `undefined` for an environment that doesn't preload. */
export function preloadedResponsesOf(
  environment: Environment,
): PreloadedResponses | undefined {
  return byEnvironment.get(environment);
}
