import { RelayEnvironmentProvider } from "react-relay";
import { Suspense, useEffect, useState, type ReactNode } from "react";
import LoadingIndicator from "../components/LoadingIndicator";
import { startSessionEnvironment } from "./sessionEnvironment";

/**
 * Relay environment provider for `/app/*`. Uses the stored session token;
 * if there's none, the caller's `onTokenError` sends the user back to the
 * login screen.
 */
export default function AuthenticatedRelayEnvironment({
  onUnauthorized,
  onTokenError,
  children,
}: {
  onUnauthorized: () => void;
  onTokenError: () => void;
  children: ReactNode;
}) {
  // Not created here: see `startSessionEnvironment`.
  const [session] = useState(startSessionEnvironment);

  useEffect(
    () =>
      session.attach((ending) =>
        ending === "unauthorized" ? onUnauthorized() : onTokenError(),
      ),
    [session, onUnauthorized, onTokenError],
  );

  // The Suspense boundary must be INSIDE RelayEnvironmentProvider so that
  // when a descendant suspends, this component (and its Environment) stays
  // mounted. If Suspense were above this component, every suspension would
  // unmount the Environment and wipe the Relay store, restarting the loop.
  return (
    <RelayEnvironmentProvider environment={session.environment}>
      <Suspense fallback={<LoadingIndicator />}>{children}</Suspense>
    </RelayEnvironmentProvider>
  );
}
