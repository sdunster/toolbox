import type { ReactNode } from "react";
import { useSelectedInstance } from "./SelectedInstanceContext";
import {
  kindLabel,
  type InstanceKind,
  type SelectedInstance,
} from "./selectedInstance";

/**
 * Renders `children` only when the switcher's selection is an instance of
 * `kind` — otherwise the same dashed "pick an instance" panel
 * `TicketListPage` shows with nothing selected. A kind's queries are
 * meaningless (or an outright validation error) against another kind of
 * instance, so a deep link reached with the wrong kind selected lands here
 * instead of on an error page.
 */
export function RequireInstanceKind({
  kind,
  children,
  purpose,
}: {
  kind: InstanceKind;
  /** Completes "Pick a … instance to …". */
  purpose: string;
  children: (instance: SelectedInstance) => ReactNode;
}) {
  const instance = useSelectedInstance();

  if (!instance || instance.kind !== kind) {
    return (
      <div className="rounded-lg border border-dashed border-line p-10 text-center text-ink-muted">
        <p>
          Pick a {kindLabel(kind).toLowerCase()} instance to {purpose}.
        </p>
        {instance && (
          <p className="mt-1 text-sm">
            {instance.name} is a {kindLabel(instance.kind).toLowerCase()}{" "}
            instance — switch instances in the menu above.
          </p>
        )}
      </div>
    );
  }

  return children(instance);
}
