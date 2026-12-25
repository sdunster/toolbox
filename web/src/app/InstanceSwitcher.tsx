import {
  kindLabel,
  type InstanceKind,
  type SelectedInstance,
} from "./selectedInstance";

/** The switcher's group order when the user belongs to more than one kind. */
const KIND_ORDER: InstanceKind[] = ["SUPPORT", "FINANCE", "HOUSEHOLD"];

function Option({ instance }: { instance: SelectedInstance }) {
  return <option value={instance.id}>{instance.name}</option>;
}

/**
 * Which instance the signed-in user is currently working, and the way to
 * another. Holds no state: `selected` comes from the address, and what picking
 * one does (usually, going somewhere) is `AppShell`'s to decide. A user who
 * belongs to more than one kind of instance sees them grouped under
 * `<optgroup>`s; anyone with only one kind gets the plain flat list.
 */
export function InstanceSwitcher({
  instances,
  selected,
  onSelect,
}: {
  instances: readonly SelectedInstance[];
  selected: SelectedInstance | null;
  onSelect: (instance: SelectedInstance) => void;
}) {
  if (instances.length === 0) {
    return <p className="text-sm text-ink-muted">No instances</p>;
  }

  function handleChange(instanceId: string) {
    const next = instances.find((i) => i.id === instanceId);
    if (next) onSelect(next);
  }

  const groups = KIND_ORDER.map((kind) => ({
    kind,
    members: instances.filter((i) => i.kind === kind),
  })).filter((g) => g.members.length > 0);
  const grouped = groups.length > 1;

  return (
    <label className="flex items-center gap-2 text-sm">
      <span className="sr-only">Instance</span>
      <select
        aria-label="Instance"
        className="rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-ink"
        value={selected?.id ?? ""}
        onChange={(e) => handleChange(e.target.value)}
      >
        {grouped
          ? groups.map((g) => (
              <optgroup key={g.kind} label={kindLabel(g.kind)}>
                {g.members.map((i) => (
                  <Option key={i.id} instance={i} />
                ))}
              </optgroup>
            ))
          : instances.map((i) => <Option key={i.id} instance={i} />)}
      </select>
      {selected && (
        <span className="rounded-full bg-surface-sunken px-2 py-0.5 text-xs text-ink-muted capitalize">
          {selected.role.toLowerCase()}
        </span>
      )}
    </label>
  );
}
