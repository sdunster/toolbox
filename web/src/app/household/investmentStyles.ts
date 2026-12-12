import { formatCents } from "../../lib/money";
import { tw } from "../../lib/tw";

/** Pieces both investment pages use. */

export const link = tw`text-accent underline-offset-2 hover:underline focus-visible:underline`;
export const muted = tw`text-sm text-ink-muted`;
export const errorText = tw`text-sm text-red-600 dark:text-red-400`;
export const td = tw`px-3 py-2 align-top text-sm text-ink`;
export const num = tw`px-3 py-2 text-right align-top text-sm whitespace-nowrap text-ink tabular-nums`;

/** An amount, or a dash when it can't be known yet. */
export function amount(cents: number | null | undefined): string {
  return cents == null ? "–" : formatCents(cents);
}
