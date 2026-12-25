import type { ReactNode } from "react";
import { ButtonLink } from "../components/ui/Button";
import { useSelectedInstance } from "./SelectedInstanceContext";
import {
  kindLabel,
  type InstanceKind,
  type SelectedInstance,
} from "./selectedInstance";

/**
 * Renders `children` only when the selected instance is of `kind` — otherwise
 * a dashed panel saying which kind the page needs, with a way home. A kind's
 * queries are meaningless (or an outright validation error) against another
 * kind of instance, so an address naming the wrong one lands here instead of
 * on an error page.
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
        <ButtonLink to="/app" variant="secondary" className="mt-4">
          Go to your home page
        </ButtonLink>
      </div>
    );
  }

  return children(instance);
}
