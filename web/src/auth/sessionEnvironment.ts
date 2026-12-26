import type { Environment } from "relay-runtime";
import { createAuthenticatedGraphQLEnvironment } from "../lib/environments";
import { getSessionToken } from "../lib/sessionToken";

/** What ends a session: a token the server refused, or none to send. */
type Ending = "unauthorized" | "tokenError";

interface SessionEnvironment {
  environment: Environment;
  /**
   * Called once the component using it is on the page, with what to do when the
   * session ends, including one that ended before that. Returns the undo.
   */
  attach: (onEnd: (ending: Ending) => void) => () => void;
}

/** The one being rendered but not yet on the page, and its token. */
let starting: { token: string | null; session: SessionEnvironment } | null =
  null;

/**
 * The Relay environment for a session that is starting: the same one each time
 * it is asked for, until its component is on the page (`attach`).
 *
 * It can't be state or a memo of that component, because React throws those away
 * when it starts a first render again. It does so whenever a query answers while
 * the first commit is held back, which it is for up to 300 ms after the loading
 * indicator of `/app`'s own chunk appeared. A new environment then has an empty
 * store, asks who the user is again, and is thrown away by the answer: tens of
 * identical requests on a fast connection.
 */
export function startSessionEnvironment(): SessionEnvironment {
  const token = getSessionToken();
  if (starting?.token !== token) starting = { token, session: create() };
  return starting.session;
}

function create(): SessionEnvironment {
  let onEnd: ((ending: Ending) => void) | null = null;
  let missed: Ending | null = null;
  const end = (ending: Ending) => {
    if (onEnd) onEnd(ending);
    else missed = ending;
  };

  // Read for each request, so it's never stale.
  const getToken = async () => {
    const stored = getSessionToken();
    if (!stored) throw new Error("No session token");
    return stored;
  };

  const session: SessionEnvironment = {
    environment: createAuthenticatedGraphQLEnvironment(
      getToken,
      () => end("tokenError"),
      () => end("unauthorized"),
    ),
    attach(listener) {
      if (starting?.session === session) starting = null;
      onEnd = listener;
      if (missed) {
        const ending = missed;
        missed = null;
        listener(ending);
      }
      return () => {
        onEnd = null;
      };
    },
  };
  return session;
}
