import type { ReactNode } from "react";
import { formatBps } from "../../lib/householdPortfolio";
import { amount } from "./investmentStyles";

/** A heading starting with `#` is a column of figures, aligned right. */
export function Table({
  headings,
  children,
}: {
  headings: string[];
  children: ReactNode;
}) {
  return (
    <div className="overflow-x-auto rounded-lg border border-line">
      <table className="w-full divide-y divide-line-faint">
        <thead className="bg-surface-sunken">
          <tr>
            {headings.map((h) => (
              <th
                key={h}
                className={`px-3 py-2 text-xs font-medium whitespace-nowrap text-ink-muted uppercase ${
                  h.startsWith("#") ? "text-right" : "text-left"
                }`}
              >
                {h.replace(/^#/, "")}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-line-faint">{children}</tbody>
      </table>
    </div>
  );
}

export interface Figures {
  readonly costBaseCents: number;
  readonly investedCents: number;
  readonly marketValueCents?: number | null;
  readonly unrealisedCents?: number | null;
  readonly unrealisedTaxableCents?: number | null;
  readonly realisedCents: number;
  readonly incomeCents: number;
  readonly totalReturnCents?: number | null;
  readonly totalReturnBps?: number | null;
}

function Tile({
  label,
  value,
  detail,
}: {
  label: string;
  value: string;
  detail?: string;
}) {
  return (
    <div className="rounded-lg border border-line bg-surface-raised px-4 py-3">
      <dt className="text-xs font-medium text-ink-muted uppercase">{label}</dt>
      <dd className="mt-1 text-lg font-semibold text-ink-strong tabular-nums">
        {value}
      </dd>
      {detail && <dd className="text-xs text-ink-muted">{detail}</dd>}
    </div>
  );
}

/** The headline figures, in AUD. */
export function FigureTiles({
  figures: f,
  annualisedBps,
}: {
  figures: Figures;
  annualisedBps?: number | null;
}) {
  return (
    <dl className="grid grid-cols-2 gap-3 lg:grid-cols-3 xl:grid-cols-6">
      <Tile label="Market value" value={amount(f.marketValueCents)} />
      <Tile
        label="Cost base"
        value={amount(f.costBaseCents)}
        detail={
          f.investedCents === f.costBaseCents
            ? undefined
            : `Paid ${amount(f.investedCents)}`
        }
      />
      <Tile
        label="Unrealised gain"
        value={amount(f.unrealisedCents)}
        detail={
          f.unrealisedTaxableCents === f.unrealisedCents
            ? undefined
            : `For tax ${amount(f.unrealisedTaxableCents)}`
        }
      />
      <Tile label="Realised gain" value={amount(f.realisedCents)} />
      <Tile label="Dividends" value={amount(f.incomeCents)} />
      <Tile
        label="Total return"
        value={amount(f.totalReturnCents)}
        detail={
          f.totalReturnBps == null
            ? undefined
            : annualisedBps == null
              ? formatBps(f.totalReturnBps)
              : `${formatBps(f.totalReturnBps)}, ${formatBps(annualisedBps)} a year`
        }
      />
    </dl>
  );
}

export function Problems({ problems }: { problems: readonly string[] }) {
  if (problems.length === 0) return null;
  return (
    <div
      role="status"
      className="rounded-lg border border-amber-500 px-4 py-3 text-sm text-ink"
    >
      <p className="font-medium">These figures need checking:</p>
      <ul className="mt-1 list-disc pl-5">
        {problems.map((p) => (
          <li key={p}>{p}</li>
        ))}
      </ul>
    </div>
  );
}
