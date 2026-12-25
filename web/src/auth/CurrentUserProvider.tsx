import { type ReactNode } from "react";
import { graphql } from "react-relay";
import type { CurrentUserProviderQuery } from "./__generated__/CurrentUserProviderQuery.graphql";
import { CurrentUserContext } from "./CurrentUserContext";
import { useRetryableLazyLoadQuery } from "../components/useRetryableLazyLoadQuery";

// `me`'s fields are exposed app-wide through `CurrentUserContext` /
// `useCurrentUser()` rather than read in this file directly — that non-Relay
// channel is invisible to the relay/unused-fields lint rule, so disable it
// here rather than threading a "current user badge" component's fragment
// through just to satisfy it. This is the one query that runs for every
// `/app/*` page — anything more page-specific (e.g. the passkey list on
// Settings) gets its own query at the point it's needed, not appended here.
//
// `memberships` is here in full because it is what an `/app/:slug/…` address
// is resolved against (`toInstances`), before any page can render.
/* eslint-disable relay/unused-fields */
const currentUserProviderQuery = graphql`
  query CurrentUserProviderQuery @throwOnFieldError {
    me {
      id
      email
      name
      enabled
      isSuperuser
      memberships {
        role
        instance {
          id
          name
          slug
          kind
        }
      }
    }
  }
`;
/* eslint-enable relay/unused-fields */

/**
 * Fetches the authenticated user's own record and makes it available via
 * `useCurrentUser()`. Must be rendered inside a `RelayEnvironmentProvider`
 * and a Suspense boundary (see `AuthenticatedSession`).
 */
export function CurrentUserProvider({ children }: { children: ReactNode }) {
  const data = useRetryableLazyLoadQuery<CurrentUserProviderQuery>(
    currentUserProviderQuery,
    {},
  );

  return (
    <CurrentUserContext.Provider value={data.me}>
      {children}
    </CurrentUserContext.Provider>
  );
}
