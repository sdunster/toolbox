import { useState } from "react";
import { graphql, useFragment, useMutation } from "react-relay";
import type { RecordSourceSelectorProxy } from "relay-runtime";
import type { ConnectedAppsSection_user$key } from "./__generated__/ConnectedAppsSection_user.graphql";
import type { ConnectedAppsSection_UpdateMutation } from "./__generated__/ConnectedAppsSection_UpdateMutation.graphql";
import type { ConnectedAppsSection_RevokeMutation } from "./__generated__/ConnectedAppsSection_RevokeMutation.graphql";
import { formatRelativeTime } from "../lib/relativeTime";
import { relayMutationErrorMessage } from "../lib/relayMutationError";
import { Button } from "../components/ui/Button";
import { GrantLimitsFields } from "./GrantLimitsFields";

const connectedAppsFragment = graphql`
  fragment ConnectedAppsSection_user on User {
    id
    oauthGrants {
      id
      clientName
      redirectHost
      createdAt
      lastUsedAt
      refreshExpiresAt
      instanceIds
      readOnly
    }
    memberships {
      instance {
        id
        name
        kind
      }
    }
  }
`;

/**
 * "Connected AI apps": the MCP clients this user has authorized to act as
 * them, with an Edit access button (which instances, read only or not) and a
 * Disconnect button per app. Editing returns the grant, which Relay merges by
 * id, so the list needs no updater. Revoking removes the row from the
 * store with an updater rather than refetching, same as `PasskeyList`.
 */
export function ConnectedAppsSection({
  user,
}: {
  user: ConnectedAppsSection_user$key;
}) {
  const data = useFragment(connectedAppsFragment, user);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState<{
    id: string;
    chosen: ReadonlySet<string> | null;
    readOnly: boolean;
  } | null>(null);
  const instanceName = new Map(
    data.memberships.map((m) => [m.instance.id, m.instance.name]),
  );
  /** The limits a connection was approved with, in words. */
  const limits = (grant: (typeof data.oauthGrants)[number]) =>
    [
      grant.readOnly ? "Read only" : "Read and write",
      grant.instanceIds
        ? `only ${
            grant.instanceIds
              // An instance since left is no longer reachable, or nameable.
              .flatMap((id) => instanceName.get(id) ?? [])
              .join(", ") || "instances you are no longer in"
          }`
        : "all your instances",
    ].join(" · ");

  const [commitRevoke, isRevoking] =
    useMutation<ConnectedAppsSection_RevokeMutation>(graphql`
      mutation ConnectedAppsSection_RevokeMutation($id: ID!) {
        revokeOauthGrant(id: $id)
      }
    `);

  const [commitUpdate, isUpdating] =
    useMutation<ConnectedAppsSection_UpdateMutation>(graphql`
      mutation ConnectedAppsSection_UpdateMutation(
        $id: ID!
        $instanceIds: [ID!]
        $readOnly: Boolean!
      ) {
        updateOauthGrant(
          id: $id
          instanceIds: $instanceIds
          readOnly: $readOnly
        ) {
          id
          instanceIds
          readOnly
        }
      }
    `);

  function saveLimits(clientName: string) {
    if (!editing) return;
    setError(null);
    commitUpdate({
      variables: {
        id: editing.id,
        instanceIds: editing.chosen === null ? null : [...editing.chosen],
        readOnly: editing.readOnly,
      },
      onCompleted: () => setEditing(null),
      onError: (err) =>
        setError(
          relayMutationErrorMessage(err, `Couldn't update "${clientName}"`),
        ),
    });
  }

  function disconnect(id: string, clientName: string) {
    if (
      !window.confirm(
        `Disconnect "${clientName}"? It will need to be reconnected to act as you again.`,
      )
    ) {
      return;
    }
    setError(null);
    commitRevoke({
      variables: { id },
      updater: (store: RecordSourceSelectorProxy) => {
        const me = store.getRoot().getLinkedRecord("me");
        if (!me) return;
        me.setLinkedRecords(
          (me.getLinkedRecords("oauthGrants") ?? []).filter(
            (g) => g?.getValue("id") !== id,
          ),
          "oauthGrants",
        );
      },
      onError: (err) =>
        setError(
          relayMutationErrorMessage(err, `Couldn't disconnect "${clientName}"`),
        ),
    });
  }

  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-ink-muted">
        AI tools you connect through Toolbox&apos;s MCP interface — for example
        Claude Code or a claude.ai custom connector — appear here once you
        approve them. Each one can act as you, within the limits you chose when
        you approved it. Disconnect anything you no longer use or don&apos;t
        recognize.
      </p>
      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
      {data.oauthGrants.length === 0 ? (
        <p className="text-sm text-ink-muted">No AI apps connected yet.</p>
      ) : (
        <ul className="flex flex-col divide-y divide-line-faint">
          {data.oauthGrants.map((grant) => (
            <li
              key={grant.id}
              className="flex flex-wrap items-center justify-between gap-2 py-3"
            >
              <div className="flex flex-col text-sm">
                <span className="text-ink">
                  {grant.clientName}{" "}
                  <span className="text-ink-muted">
                    (redirects to {grant.redirectHost})
                  </span>
                </span>
                <span className="text-ink-muted">{limits(grant)}</span>
                <span className="text-ink-muted">
                  Connected {formatRelativeTime(grant.createdAt)} · last used{" "}
                  {grant.lastUsedAt
                    ? formatRelativeTime(grant.lastUsedAt)
                    : "never"}{" "}
                  · expires if unused{" "}
                  {new Date(grant.refreshExpiresAt * 1000).toLocaleDateString()}
                </span>
              </div>
              <div className="flex gap-2">
                <Button
                  variant="secondary"
                  disabled={isUpdating}
                  onClick={() =>
                    setEditing({
                      id: grant.id,
                      // Only instances the user is still in can be kept.
                      chosen: grant.instanceIds
                        ? new Set(
                            grant.instanceIds.filter((id) =>
                              instanceName.has(id),
                            ),
                          )
                        : null,
                      readOnly: grant.readOnly,
                    })
                  }
                >
                  Edit access
                </Button>
                <Button
                  variant="danger"
                  disabled={isRevoking}
                  onClick={() => disconnect(grant.id, grant.clientName)}
                >
                  Disconnect
                </Button>
              </div>
              {editing?.id === grant.id && (
                <div className="basis-full">
                  <GrantLimitsFields
                    name={`grant-${grant.id}`}
                    instances={data.memberships.map(({ instance: i }) => ({
                      id: i.id,
                      name: i.name,
                      kind: i.kind,
                    }))}
                    chosen={editing.chosen}
                    onChosenChange={(chosen) =>
                      setEditing({ ...editing, chosen })
                    }
                    readOnly={editing.readOnly}
                    onReadOnlyChange={(readOnly) =>
                      setEditing({ ...editing, readOnly })
                    }
                  />
                  <p className="mt-2 text-sm text-ink-muted">
                    Applies on its next request; no need to reconnect.
                  </p>
                  <div className="mt-3 flex gap-2">
                    <Button
                      variant="primary"
                      disabled={
                        isUpdating ||
                        (editing.chosen !== null && editing.chosen.size === 0)
                      }
                      onClick={() => saveLimits(grant.clientName)}
                    >
                      {isUpdating ? "Saving…" : "Save"}
                    </Button>
                    <Button
                      variant="secondary"
                      disabled={isUpdating}
                      onClick={() => setEditing(null)}
                    >
                      Cancel
                    </Button>
                  </div>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
