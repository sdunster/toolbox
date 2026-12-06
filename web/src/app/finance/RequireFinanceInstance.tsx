import type { ReactNode } from "react";
import type { SelectedInstance } from "../selectedInstance";
import { RequireInstanceKind } from "../RequireInstanceKind";

/** [`RequireInstanceKind`] for a finance instance. */
export function RequireFinanceInstance({
  children,
  purpose,
}: {
  /** Completes "Pick a finance instance to …". */
  purpose: string;
  children: (instance: SelectedInstance) => ReactNode;
}) {
  return (
    <RequireInstanceKind kind="FINANCE" purpose={purpose}>
      {children}
    </RequireInstanceKind>
  );
}
