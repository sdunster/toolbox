import { ButtonLink } from "../components/ui/Button";

/**
 * An address with nothing to show. Says the same whether there is no such
 * instance, the user isn't a member of it, or it has no such page, so it
 * can't be used to find out which instances exist.
 */
export function NothingHere() {
  return (
    <div className="rounded-lg border border-dashed border-line p-10 text-center text-ink-muted">
      <p className="font-medium text-ink">Page not found</p>
      <p className="mt-1 text-sm">
        It may not exist, or you may not have access to it.
      </p>
      <ButtonLink to="/app" variant="secondary" className="mt-4">
        Go to your home page
      </ButtonLink>
    </div>
  );
}
