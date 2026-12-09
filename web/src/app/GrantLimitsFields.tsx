const KIND_LABELS: Record<string, string> = {
  SUPPORT: "Support",
  FINANCE: "Finance",
  HOUSEHOLD: "Household",
};

export interface GrantInstance {
  id: string;
  name: string;
  kind: string;
}

/**
 * The two choices that limit an AI connection — which instances it can reach
 * and whether it can change anything — shared by the consent screen and the
 * "Connected AI apps" editor. `chosen === null` is every instance, including
 * any joined later. `name` keeps the radio groups of several forms on one
 * page apart.
 */
export function GrantLimitsFields({
  name,
  instances,
  chosen,
  onChosenChange,
  readOnly,
  onReadOnlyChange,
}: {
  name: string;
  instances: readonly GrantInstance[];
  chosen: ReadonlySet<string> | null;
  onChosenChange: (next: ReadonlySet<string> | null) => void;
  readOnly: boolean;
  onReadOnlyChange: (next: boolean) => void;
}) {
  const toggleInstance = (id: string) => {
    const next = new Set(chosen ?? []);
    if (!next.delete(id)) next.add(id);
    onChosenChange(next);
  };
  return (
    <>
      {instances.length > 0 && (
        <fieldset className="mt-4 flex flex-col gap-2 text-sm text-ink">
          <legend className="font-medium text-ink-strong">
            What it can reach
          </legend>
          <label className="flex items-center gap-2">
            <input
              type="radio"
              name={`${name}-reach`}
              checked={chosen === null}
              onChange={() => onChosenChange(null)}
            />
            All of my instances, including any I join later
          </label>
          <label className="flex items-center gap-2">
            <input
              type="radio"
              name={`${name}-reach`}
              checked={chosen !== null}
              onChange={() => onChosenChange(new Set())}
            />
            Only the instances I pick
          </label>
          {chosen !== null && (
            <div className="ml-6 flex flex-col gap-1">
              {instances.map((i) => (
                <label key={i.id} className="flex items-center gap-2">
                  <input
                    type="checkbox"
                    checked={chosen.has(i.id)}
                    onChange={() => toggleInstance(i.id)}
                  />
                  {i.name}
                  <span className="text-ink-muted">
                    {KIND_LABELS[i.kind] ?? i.kind}
                  </span>
                </label>
              ))}
              <span className="text-ink-muted">
                {chosen.size === 0
                  ? "Pick at least one."
                  : "It won’t see that the others exist."}
              </span>
            </div>
          )}
        </fieldset>
      )}
      <fieldset className="mt-4 flex flex-col gap-2 text-sm text-ink">
        <legend className="font-medium text-ink-strong">What it can do</legend>
        <label className="flex items-center gap-2">
          <input
            type="radio"
            name={`${name}-access`}
            checked={!readOnly}
            onChange={() => onReadOnlyChange(false)}
          />
          Read and make changes, with my permissions
        </label>
        <label className="flex items-center gap-2">
          <input
            type="radio"
            name={`${name}-access`}
            checked={readOnly}
            onChange={() => onReadOnlyChange(true)}
          />
          Read only: it can look, but not change or send anything
        </label>
      </fieldset>
    </>
  );
}
