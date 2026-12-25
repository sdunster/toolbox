/**
 * Persists the last instance used, by id. Only a default, for an address that
 * names no instance (`/app`, settings, an old link): anywhere else the URL's
 * slug decides.
 */
const SELECTED_INSTANCE_KEY = "mt_selected_instance_id";

export function getStoredSelectedInstanceId(): string | null {
  return localStorage.getItem(SELECTED_INSTANCE_KEY);
}

export function setStoredSelectedInstanceId(instanceId: string): void {
  localStorage.setItem(SELECTED_INSTANCE_KEY, instanceId);
}

/** One of the user's instances, as the shell and its pages need it. */
export interface SelectedInstance {
  id: string;
  slug: string;
  name: string;
  /** The signed-in user's role in this instance — drives owner-only UI
   * (the Deleted list, the full assignee picker) without a separate query. */
  role: "OWNER" | "AGENT";
  /** Support (tickets), finance (projects/invoices) or household (personal
   * finances) — decides which nav and which home page the shell shows. */
  kind: InstanceKind;
}

export type InstanceKind = "SUPPORT" | "FINANCE" | "HOUSEHOLD";

/** Narrows the generated Relay enum (which also admits
 * `"%future added value"`) to the kinds this build knows about — anything
 * unrecognised is treated as support. */
export function toInstanceKind(kind: string): InstanceKind {
  return kind === "FINANCE" || kind === "HOUSEHOLD" ? kind : "SUPPORT";
}

/** A kind's name for people: "Support", "Finance", "Household". */
export function kindLabel(kind: string): string {
  switch (toInstanceKind(kind)) {
    case "FINANCE":
      return "Finance";
    case "HOUSEHOLD":
      return "Household";
    case "SUPPORT":
      return "Support";
  }
}

/** The signed-in user's instances, from `me.memberships`, in its order. */
export function toInstances(
  memberships: ReadonlyArray<{
    readonly role: string;
    readonly instance: {
      readonly id: string;
      readonly name: string;
      readonly slug: string;
      readonly kind: string;
    };
  }>,
): SelectedInstance[] {
  return memberships.map(({ role, instance }) => ({
    id: instance.id,
    name: instance.name,
    slug: instance.slug,
    role: role as "OWNER" | "AGENT",
    kind: toInstanceKind(instance.kind),
  }));
}
