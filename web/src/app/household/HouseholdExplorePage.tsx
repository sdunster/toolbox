import { Fragment, Suspense, useMemo, useState, type ReactNode } from "react";
import { graphql } from "react-relay";
import { Link, useSearchParams } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import type { HouseholdExplorePageQuery } from "./__generated__/HouseholdExplorePageQuery.graphql";
import {
  DisclosureButton,
  LazyTxnPanel,
  ReceiptMark,
} from "./HouseholdTxnDetails";
import { LinkedContext } from "./txnDetails";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { formatCents } from "../../lib/money";
import {
  accountLabel,
  daysInclusive,
  isoDaysAgo,
  KIND_LABELS,
} from "../../lib/household";
import {
  axisLabel,
  axisTicks,
  categoryGroup,
  crossTab,
  DIMENSIONS,
  filterLines,
  groupBy,
  lineAmount,
  lineKey,
  monthLabel,
  monthsBetween,
  monthShortLabel,
  monthTotals,
  NONE,
  PERIODS,
  periodRange,
  spreadInCents,
  wholeDollars,
  type Dimension,
  type ExploreFilters,
  type ExploreLine,
  type Group,
  type MonthTotal,
  type PeriodId,
} from "../../lib/householdExplore";

const householdExplorePageQuery = graphql`
  query HouseholdExplorePageQuery(
    $instanceId: ID!
    $from: String!
    $to: String!
    $basis: HouseholdSpendingBasis!
    $fxFrom: String!
    $fxTo: String!
  ) @throwOnFieldError {
    householdFxRates(instanceId: $instanceId, from: $fxFrom, to: $fxTo) {
      date
      rate
    }
    householdReceiptCounts(instanceId: $instanceId) {
      txnId
      count
    }
    householdSpendingLines(
      instanceId: $instanceId
      from: $from
      to: $to
      basis: $basis
    ) {
      spreadOutCents
      lines {
        part
        date
        spread {
          from
          to
          until
          wholeAmountCents
        }
        amountCents
        kind
        category
        merchantId
        beneficiaryPersonId
        eventId
        business
        spending
        transaction {
          id
          postedDate
          description
          accountId
          amountCents
          currency
          provisional
        }
      }
      unconverted {
        currency
        count
        amountCents
      }
    }
    householdAccounts(instanceId: $instanceId, includeClosed: true) {
      id
      name
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
    }
    householdMerchants(instanceId: $instanceId) {
      id
      name
    }
    householdEvents(instanceId: $instanceId, includeArchived: true) {
      id
      name
      description
    }
    householdCategories {
      id
      group
      label
    }
  }
`;

type Data = HouseholdExplorePageQuery["response"];
type ApiLine = Data["householdSpendingLines"]["lines"][number];

/** How many transactions the table shows before "Show more". */
const PAGE = 100;
/** How many rows a ranked list shows before "Show all". */
const TOP = 10;

const panel = "flex flex-col gap-3 rounded-lg border border-line p-4";
const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";
const linkButton =
  "text-sm text-accent underline-offset-2 hover:underline focus-visible:underline";

/** When a payment that covers a period is counted. */
type Basis = "SPREAD" | "PAID";

function isPeriod(id: string | null): id is PeriodId {
  return PERIODS.some((p) => p.id === id);
}

/** What the page calls each dimension in a filter chip. */
const DIMENSION_LABELS: Record<Dimension, string> = {
  month: "Month",
  category: "Category",
  event: "Event",
  merchant: "Merchant",
  person: "For",
  account: "Account",
};

interface Names {
  account: ReadonlyMap<string, string>;
  person: ReadonlyMap<string, string>;
  merchant: ReadonlyMap<string, string>;
  event: ReadonlyMap<string, string>;
  category: ReadonlyMap<string, string>;
  /** A category group's own name (`food` → "Food"). */
  categoryGroup: ReadonlyMap<string, string>;
}

/** What a filter's value reads as. */
function valueLabel(d: Dimension, value: string, names: Names): string {
  if (value === NONE) {
    return {
      month: "",
      category: "No category",
      event: "No event (baseline)",
      merchant: "No merchant",
      person: "The household",
      account: "Account not known",
    }[d];
  }
  switch (d) {
    case "month":
      return monthLabel(value);
    case "category":
      return (
        names.category.get(value) ?? names.categoryGroup.get(value) ?? value
      );
    case "event":
      return names.event.get(value) ?? value;
    case "merchant":
      return names.merchant.get(value) ?? value;
    case "person":
      return names.person.get(value) ?? value;
    case "account":
      return names.account.get(value) ?? value;
  }
}

function StatTile({
  label,
  value,
  note,
}: {
  label: string;
  value: string;
  note?: string;
}) {
  return (
    <div className="flex min-w-36 flex-1 flex-col gap-1 rounded-lg border border-line p-4">
      <span className="text-xs text-ink-muted">{label}</span>
      <span className="text-2xl font-semibold text-ink-strong tabular-nums">
        {value}
      </span>
      {note && <span className="text-xs text-ink-muted">{note}</span>}
    </div>
  );
}

// The month chart's geometry, in viewBox units (the SVG scales to its box).
const CHART = {
  width: 760,
  height: 260,
  left: 52,
  right: 8,
  top: 12,
  bottom: 34,
};
const BAR_MAX = 24;
const GAP = 2;

/** A column from `y0` down to `y1`, rounded at its data end only. */
function column(x: number, w: number, base: number, end: number): string {
  const r = Math.min(4, w / 2, Math.abs(end - base));
  const up = end < base ? 1 : -1;
  return [
    `M${x},${base}`,
    `V${end + up * r}`,
    `Q${x},${end} ${x + r},${end}`,
    `H${x + w - r}`,
    `Q${x + w},${end} ${x + w},${end + up * r}`,
    `V${base}`,
    "Z",
  ].join(" ");
}

/**
 * Spending by month as columns — baseline with one-off events stacked on
 * top. A month is a button: it filters the rest of the page to that month.
 */
function MonthChart({
  months,
  selected,
  stacked,
  onSelect,
}: {
  months: readonly MonthTotal[];
  selected: string | undefined;
  /** Whether baseline and events are told apart (spending) or drawn as one. */
  stacked: boolean;
  onSelect: (month: string) => void;
}) {
  const [hover, setHover] = useState<number | null>(null);
  const totals = months.map((m) => m.baseline + m.events);
  const max = Math.max(0, ...totals);
  const min = Math.min(0, ...totals);
  const up = axisTicks(max);
  const step = up.length > 1 ? up[1] : axisTicks(-min)[1];
  const ticks = [...up];
  for (let t = -step; min < 0 && t > min - step; t -= step) ticks.unshift(t);
  const top = ticks[ticks.length - 1];
  const bottom = ticks[0];
  const plotW = CHART.width - CHART.left - CHART.right;
  const plotH = CHART.height - CHART.top - CHART.bottom;
  const y = (v: number) =>
    CHART.top + (top === bottom ? plotH : ((top - v) / (top - bottom)) * plotH);
  const band = plotW / Math.max(1, months.length);
  const barW = Math.min(BAR_MAX, band * 0.6);
  const hovered = hover === null ? null : months[hover];

  return (
    <div className="relative">
      <svg
        viewBox={`0 0 ${CHART.width} ${CHART.height}`}
        className="h-auto w-full"
        role="group"
        aria-label="Amount by month"
      >
        {ticks.map((t) => (
          <g key={t}>
            <line
              x1={CHART.left}
              x2={CHART.width - CHART.right}
              y1={y(t)}
              y2={y(t)}
              className={t === 0 ? "stroke-line-strong" : "stroke-line-faint"}
              strokeWidth={1}
            />
            <text
              x={CHART.left - 8}
              y={y(t) + 4}
              textAnchor="end"
              className="fill-ink-muted text-[11px] tabular-nums"
            >
              {axisLabel(t, Math.max(top, -bottom))}
            </text>
          </g>
        ))}
        {months.map((m, i) => {
          const x = CHART.left + band * i + (band - barW) / 2;
          const total = totals[i];
          const split = stacked && m.baseline > 0 && m.events > 0;
          const dim = selected !== undefined && selected !== m.month;
          const year = m.month.slice(0, 4);
          const showYear = i === 0 || m.month.endsWith("-01");
          return (
            <g
              key={m.month}
              role="button"
              tabIndex={0}
              aria-pressed={selected === m.month}
              aria-label={`${monthLabel(m.month)}: ${wholeDollars(total)}`}
              className="cursor-pointer outline-none"
              onClick={() => onSelect(m.month)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(m.month);
                }
              }}
              onPointerEnter={() => setHover(i)}
              onPointerLeave={() => setHover((h) => (h === i ? null : h))}
              onFocus={() => setHover(i)}
              onBlur={() => setHover((h) => (h === i ? null : h))}
            >
              <rect
                x={CHART.left + band * i}
                y={CHART.top}
                width={band}
                height={plotH + CHART.bottom}
                className={
                  hover === i || selected === m.month
                    ? "fill-surface-raised"
                    : "fill-transparent"
                }
              />
              <g opacity={dim ? 0.35 : 1}>
                {split ? (
                  <>
                    <rect
                      x={x}
                      y={y(m.baseline)}
                      width={barW}
                      height={Math.max(0, y(0) - y(m.baseline))}
                      className="fill-chart-1"
                    />
                    {y(m.baseline) - GAP - y(total) > 0 && (
                      <path
                        d={column(x, barW, y(m.baseline) - GAP, y(total))}
                        className="fill-chart-2"
                      />
                    )}
                  </>
                ) : (
                  total !== 0 && (
                    <path
                      d={column(x, barW, y(0), y(total))}
                      className={
                        stacked && m.events > 0 && m.baseline <= 0
                          ? "fill-chart-2"
                          : "fill-chart-1"
                      }
                    />
                  )
                )}
              </g>
              <text
                x={CHART.left + band * i + band / 2}
                y={CHART.height - CHART.bottom + 14}
                textAnchor="middle"
                className={`text-[11px] ${
                  selected === m.month
                    ? "fill-ink-strong font-semibold"
                    : "fill-ink-muted"
                }`}
              >
                {monthShortLabel(m.month)}
              </text>
              {showYear && (
                <text
                  x={CHART.left + band * i + band / 2}
                  y={CHART.height - CHART.bottom + 28}
                  textAnchor="middle"
                  className="fill-ink-muted text-[11px]"
                >
                  {year}
                </text>
              )}
            </g>
          );
        })}
      </svg>
      {hovered && hover !== null && (
        <div
          role="status"
          className="pointer-events-none absolute top-0 z-10 flex -translate-x-1/2 flex-col gap-0.5 rounded-md border border-line bg-surface px-3 py-2 text-xs whitespace-nowrap shadow-md"
          style={{
            left: `${((CHART.left + band * (hover + 0.5)) / CHART.width) * 100}%`,
          }}
        >
          <span className="text-ink-muted">{monthLabel(hovered.month)}</span>
          <span className="text-sm font-semibold text-ink-strong tabular-nums">
            {wholeDollars(hovered.baseline + hovered.events)}
          </span>
          {stacked && hovered.events !== 0 && (
            <>
              <span className="flex items-center gap-1.5 text-ink">
                <span className="h-0.5 w-3 bg-chart-1" />
                <span className="tabular-nums">
                  {wholeDollars(hovered.baseline)}
                </span>
                <span className="text-ink-muted">baseline</span>
              </span>
              <span className="flex items-center gap-1.5 text-ink">
                <span className="h-0.5 w-3 bg-chart-2" />
                <span className="tabular-nums">
                  {wholeDollars(hovered.events)}
                </span>
                <span className="text-ink-muted">one-off events</span>
              </span>
            </>
          )}
          <span className="text-ink-muted">
            {hovered.count} {hovered.count === 1 ? "line" : "lines"}
          </span>
        </div>
      )}
    </div>
  );
}

interface RankedRow {
  /** The filter value clicking it sets. */
  value: string;
  label: string;
  /** A line under the label (an event's description). */
  note?: string | null;
  cents: number;
  count: number;
}

/**
 * Ranked horizontal bars, one hue: a name, a bar and an amount per row,
 * largest first. A row is a button that filters the page to it.
 */
function RankedBars({
  rows,
  selected,
  onSelect,
  empty,
}: {
  rows: readonly RankedRow[];
  selected: string | undefined;
  onSelect: (value: string) => void;
  empty: string;
}) {
  const [all, setAll] = useState(false);
  if (rows.length === 0) {
    return <p className="text-sm text-ink-muted">{empty}</p>;
  }
  const scale = Math.max(...rows.map((r) => Math.abs(r.cents)), 1);
  // A selected row stays in view even when it ranks below the cut.
  const shown = all
    ? rows
    : rows.filter((r, i) => i < TOP || r.value === selected);
  return (
    <div className="flex flex-col gap-1">
      <ul className="flex flex-col">
        {shown.map((r) => {
          const on = selected === r.value;
          return (
            <li key={r.value}>
              <button
                type="button"
                aria-pressed={on}
                title={`${r.label}: ${formatCents(r.cents)} over ${r.count} ${
                  r.count === 1 ? "line" : "lines"
                }`}
                onClick={() => onSelect(r.value)}
                className={`grid w-full cursor-pointer grid-cols-[minmax(0,2fr)_minmax(0,3fr)_6.5rem] items-center gap-3 rounded-md px-2 py-1.5 text-left hover:bg-surface-raised focus-visible:bg-surface-raised ${
                  on ? "bg-surface-raised" : ""
                } ${selected !== undefined && !on ? "opacity-50" : ""}`}
              >
                <span className="flex min-w-0 flex-col">
                  <span
                    className={`truncate text-sm ${
                      on ? "font-semibold text-ink-strong" : "text-ink"
                    }`}
                  >
                    {r.label}
                  </span>
                  {r.note && (
                    <span className="truncate text-xs text-ink-muted">
                      {r.note}
                    </span>
                  )}
                </span>
                <span className="flex h-3 items-center">
                  <span
                    className="h-3 rounded-r-sm bg-chart-1"
                    style={{
                      width: `${(Math.abs(r.cents) / scale) * 100}%`,
                      minWidth: r.cents === 0 ? 0 : 2,
                    }}
                  />
                </span>
                <span className="text-right text-sm text-ink tabular-nums">
                  {wholeDollars(r.cents)}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {rows.length > TOP && (
        <button
          type="button"
          className={`${linkButton} self-start px-2`}
          onClick={() => setAll((v) => !v)}
        >
          {all ? `Show the top ${TOP}` : `Show all ${rows.length}`}
        </button>
      )}
    </div>
  );
}

function Panel({
  title,
  aside,
  children,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className={panel}>
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-base font-semibold text-ink-strong">{title}</h2>
        {aside}
      </div>
      {children}
    </section>
  );
}

function toLine(l: ApiLine): ExploreLine {
  return {
    txnId: l.transaction.id,
    part: l.part ?? null,
    date: l.date,
    paidDate: l.transaction.postedDate,
    spread: l.spread
      ? {
          from: l.spread.from,
          to: l.spread.to,
          until: l.spread.until,
          wholeCents: l.spread.wholeAmountCents,
        }
      : null,
    cents: l.amountCents,
    kind: l.kind ?? null,
    category: l.category ?? null,
    merchantId: l.merchantId ?? null,
    personId: l.beneficiaryPersonId ?? null,
    eventId: l.eventId ?? null,
    accountId: l.transaction.accountId ?? null,
    business: l.business,
    spending: l.spending,
  };
}

function Content({
  instanceId,
  period,
  basis,
  filters,
  setParam,
  setFilters,
  clearFilters,
}: {
  instanceId: string;
  period: PeriodId;
  basis: Basis;
  filters: ExploreFilters;
  setParam: (key: Dimension | "kind", value: string | undefined) => void;
  /** Several filters in one step; `undefined` removes one. */
  setFilters: (patch: Partial<Record<Dimension, string | undefined>>) => void;
  clearFilters: () => void;
}) {
  const paths = useInstancePaths();
  // Today is fixed for the life of the page so the query's variables stay
  // stable.
  const [today] = useState(() => isoDaysAgo(0));
  const range = periodRange(period, today);
  const data = useRetryableLazyLoadQuery<HouseholdExplorePageQuery>(
    householdExplorePageQuery,
    // Two years of rates (the most the API reads at once), for the AUD
    // equivalent of a linked transaction in an opened row.
    { instanceId, ...range, basis, fxFrom: isoDaysAgo(730), fxTo: today },
    { fetchPolicy: "store-and-network" },
  );
  const [shown, setShown] = useState(PAGE);
  // The lines whose details are showing.
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const toggleOpen = (key: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (!next.delete(key)) next.add(key);
      return next;
    });

  const names: Names = useMemo(
    () => ({
      account: new Map(data.householdAccounts.map((a) => [a.id, a.name])),
      person: new Map(data.householdPeople.map((p) => [p.id, p.name])),
      merchant: new Map(data.householdMerchants.map((m) => [m.id, m.name])),
      event: new Map(data.householdEvents.map((e) => [e.id, e.name])),
      category: new Map(data.householdCategories.map((c) => [c.id, c.label])),
      categoryGroup: new Map(
        data.householdCategories.map((c) => [
          c.group,
          c.label.split(":")[0].trim(),
        ]),
      ),
    }),
    [data],
  );
  // What an opened row's details need. The page holds lines, not whole
  // transactions, so every one is fetched by id when its row is opened.
  const details = useMemo(
    () => ({
      instanceId,
      known: new Map(),
      account: names.account,
      rates: data.householdFxRates.map((r) => ({ date: r.date, rate: r.rate })),
      receipts: new Map(
        data.householdReceiptCounts.map((r) => [r.txnId, r.count]),
      ),
    }),
    [instanceId, names, data.householdFxRates, data.householdReceiptCounts],
  );
  const eventNote = new Map(
    data.householdEvents.map((e) => [e.id, e.description]),
  );
  const apiLines = data.householdSpendingLines.lines;
  const lines = useMemo(() => apiLines.map(toLine), [apiLines]);
  const amountOf = (l: ExploreLine) => lineAmount(l, filters);
  const months = monthsBetween(range.from, range.to);

  const matching = filterLines(lines, filters);
  const total = matching.reduce((sum, l) => sum + amountOf(l), 0);
  const baseline = matching
    .filter((l) => l.eventId === null)
    .reduce((sum, l) => sum + amountOf(l), 0);
  const moneyIn = matching.reduce((sum, l) => sum + Math.max(0, l.cents), 0);
  const moneyOut = matching.reduce((sum, l) => sum + Math.max(0, -l.cents), 0);
  const monthCount = filters.month ? 1 : months.length;

  // Each list leaves its own dimension unfiltered, so the selected row sits
  // among its neighbours instead of alone.
  const rowsFor = (
    d: Dimension,
    keyOf: (l: ExploreLine) => string | null,
    noneLabel: string,
  ): RankedRow[] =>
    groupBy(filterLines(lines, filters, d), keyOf, amountOf).map(
      (g: Group) => ({
        value: g.key ?? NONE,
        label: g.key === null ? noneLabel : valueLabel(d, g.key, names),
        note: d === "event" && g.key !== null ? eventNote.get(g.key) : null,
        cents: g.cents,
        count: g.count,
      }),
    );

  // Categories: groups first; inside a chosen group, its own categories.
  const chosenGroup =
    filters.category && filters.category !== NONE
      ? categoryGroup(filters.category)
      : undefined;
  const categoryRows = chosenGroup
    ? rowsFor("category", (l) => l.category, "No category").filter(
        (r) => r.value !== NONE && categoryGroup(r.value) === chosenGroup,
      )
    : rowsFor(
        "category",
        (l) => (l.category === null ? null : categoryGroup(l.category)),
        "No category",
      );

  // Money by kind, whatever the spending filters say — narrowed only by
  // month and account, which apply to every kind.
  const kindRows = groupBy(
    lines.filter(
      (l) =>
        (!filters.month || l.date.startsWith(filters.month)) &&
        (!filters.account || l.accountId === filters.account),
    ),
    (l) => l.kind,
    (l) => l.cents,
  )
    .map((g) => {
      const of = lines.filter(
        (l) =>
          l.kind === g.key &&
          (!filters.month || l.date.startsWith(filters.month)) &&
          (!filters.account || l.accountId === filters.account),
      );
      return {
        key: g.key,
        count: g.count,
        moneyIn: of.reduce((s, l) => s + Math.max(0, l.cents), 0),
        moneyOut: of.reduce((s, l) => s + Math.max(0, -l.cents), 0),
      };
    })
    .sort((a, b) => b.moneyIn + b.moneyOut - (a.moneyIn + a.moneyOut));
  const unclassified = kindRows.find((k) => k.key === null);
  const business = lines
    .filter(
      (l) =>
        l.business &&
        (l.kind === "SPEND" || l.kind === "REFUND") &&
        (!filters.month || l.date.startsWith(filters.month)),
    )
    .reduce((sum, l) => sum - l.cents, 0);

  // Person against category group, whatever person or category is chosen:
  // the table is where those two are picked, so it shows them all.
  const byPerson = crossTab(
    filterLines(lines, { ...filters, person: undefined, category: undefined }),
    (l) => (l.category === null ? null : categoryGroup(l.category)),
    (l) => l.personId,
    amountOf,
  );

  const toggle = (d: Dimension | "kind") => (value: string) => {
    setShown(PAGE);
    setParam(d, filters[d] === value ? undefined : value);
  };
  const active = [
    ...(filters.kind
      ? [
          {
            key: "kind" as const,
            label: `Showing: ${
              filters.kind === NONE
                ? "No kind yet"
                : (KIND_LABELS[filters.kind] ?? filters.kind)
            }`,
          },
        ]
      : []),
    ...DIMENSIONS.flatMap((d) => {
      const v = filters[d];
      return v === undefined
        ? []
        : [
            {
              key: d,
              label: `${DIMENSION_LABELS[d]}: ${valueLabel(d, v, names)}`,
            },
          ];
    }),
  ];
  const txnByLine = new Map(
    apiLines.map((l) => [l.transaction.id, l.transaction]),
  );
  // What the spreads moved across the period's edges, so a total can be
  // read knowing it.
  const spreadIn = spreadInCents(lines, range.from, range.to);
  const spreadOut = data.householdSpendingLines.spreadOutCents;
  // Spending entered from receipts that no bank export has shown yet.
  const provisionalSpend = apiLines
    .filter((l) => l.spending && l.transaction.provisional)
    .reduce((sum, l) => sum - l.amountCents, 0);
  const table = [...matching].sort(
    (a, b) => b.date.localeCompare(a.date) || a.cents - b.cents,
  );
  const what = filters.kind
    ? filters.kind === NONE
      ? "No kind yet"
      : (KIND_LABELS[filters.kind] ?? filters.kind)
    : "Spending";

  return (
    <div className="flex flex-col gap-6">
      {active.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          {active.map((f) => (
            <button
              key={f.key}
              type="button"
              onClick={() => {
                setShown(PAGE);
                setParam(f.key, undefined);
              }}
              className="inline-flex cursor-pointer items-center gap-1.5 rounded-full border border-line-strong bg-surface-raised px-3 py-1 text-sm text-ink hover:border-accent"
              title="Remove this filter"
            >
              {f.label}
              <span aria-hidden className="text-ink-muted">
                ×
              </span>
            </button>
          ))}
          <button type="button" className={linkButton} onClick={clearFilters}>
            Clear all
          </button>
        </div>
      )}

      <div className="flex flex-wrap gap-3">
        {filters.kind ? (
          <>
            <StatTile label="Money in" value={wholeDollars(moneyIn)} />
            <StatTile label="Money out" value={wholeDollars(moneyOut)} />
            <StatTile label="Net" value={wholeDollars(moneyIn - moneyOut)} />
            <StatTile label="Lines" value={String(matching.length)} />
          </>
        ) : (
          <>
            <StatTile
              label="Spending"
              value={wholeDollars(total)}
              note="Net of refunds"
            />
            <StatTile
              label="Baseline spending"
              value={wholeDollars(baseline)}
              note="Without one-off events"
            />
            <StatTile
              label="Baseline per month"
              value={wholeDollars(baseline / monthCount)}
              note={
                monthCount === 1
                  ? "One month"
                  : `Average over ${monthCount} months`
              }
            />
            <StatTile
              label="One-off events"
              value={wholeDollars(total - baseline)}
            />
            {business !== 0 && (
              <StatTile
                label="Business spending"
                value={wholeDollars(business)}
                note="Counted apart, in no chart"
              />
            )}
          </>
        )}
      </div>

      {(unclassified || data.householdSpendingLines.unconverted.length > 0) && (
        <p className="text-sm text-ink-muted">
          Not counted:{" "}
          {[
            unclassified &&
              `${unclassified.count} ${
                unclassified.count === 1 ? "line has" : "lines have"
              } no kind yet (${wholeDollars(unclassified.moneyOut)} out, ${wholeDollars(unclassified.moneyIn)} in)`,
            ...data.householdSpendingLines.unconverted.map(
              (u) =>
                `${u.count} ${u.currency} ${
                  u.count === 1 ? "line has" : "lines have"
                } no exchange rate (${formatCents(u.amountCents)} ${u.currency})`,
            ),
          ]
            .filter(Boolean)
            .join("; ")}
          .
        </p>
      )}

      {provisionalSpend !== 0 && (
        <p className="text-sm text-ink-muted">
          {wholeDollars(provisionalSpend)} of the period&rsquo;s spending is
          provisional: entered from a receipt and not yet seen in a bank export.
        </p>
      )}

      {(spreadIn !== 0 || spreadOut !== 0) && (
        <p className="text-sm text-ink-muted">
          Payments that cover a period are counted over its days, not when they
          were paid:{" "}
          {[
            spreadIn !== 0 &&
              `${wholeDollars(spreadIn)} of this spending was paid outside these dates`,
            spreadOut !== 0 &&
              `${wholeDollars(spreadOut)} paid within them is counted outside`,
          ]
            .filter(Boolean)
            .join("; ")}
          .
        </p>
      )}

      <Panel
        title={`${what} by month`}
        aside={
          !filters.kind && (
            <span className="flex items-center gap-4 text-xs text-ink-muted">
              <span className="flex items-center gap-1.5">
                <span className="size-2.5 rounded-xs bg-chart-1" />
                Baseline
              </span>
              <span className="flex items-center gap-1.5">
                <span className="size-2.5 rounded-xs bg-chart-2" />
                One-off events
              </span>
            </span>
          )
        }
      >
        <MonthChart
          months={monthTotals(
            filterLines(lines, filters, "month"),
            months,
            amountOf,
          )}
          selected={filters.month}
          stacked={!filters.kind}
          onSelect={toggle("month")}
        />
        <details className="text-sm">
          <summary className="cursor-pointer text-ink-muted">
            Show as a table
          </summary>
          <table className="mt-2 w-full max-w-xl divide-y divide-line-faint">
            <thead>
              <tr>
                <th className={th}>Month</th>
                <th className={`${th} text-right`}>Baseline</th>
                <th className={`${th} text-right`}>One-off events</th>
                <th className={`${th} text-right`}>Total</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line-faint">
              {monthTotals(
                filterLines(lines, filters, "month"),
                months,
                amountOf,
              ).map((m) => (
                <tr key={m.month}>
                  <td className={td}>{monthLabel(m.month)}</td>
                  <td className={`${td} text-right tabular-nums`}>
                    {formatCents(m.baseline)}
                  </td>
                  <td className={`${td} text-right tabular-nums`}>
                    {formatCents(m.events)}
                  </td>
                  <td className={`${td} text-right tabular-nums`}>
                    {formatCents(m.baseline + m.events)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </details>
      </Panel>

      <div className="grid gap-6 lg:grid-cols-2">
        <Panel
          title={
            chosenGroup
              ? `Categories in ${names.categoryGroup.get(chosenGroup) ?? chosenGroup}`
              : "Categories"
          }
          aside={
            chosenGroup && (
              <button
                type="button"
                className={linkButton}
                onClick={() => {
                  setShown(PAGE);
                  // From one category back to its group; from a group to all.
                  setParam(
                    "category",
                    filters.category === chosenGroup ? undefined : chosenGroup,
                  );
                }}
              >
                {filters.category === chosenGroup
                  ? "All categories"
                  : `All of ${names.categoryGroup.get(chosenGroup) ?? chosenGroup}`}
              </button>
            )
          }
        >
          <RankedBars
            rows={categoryRows}
            selected={
              filters.category === chosenGroup ? undefined : filters.category
            }
            onSelect={(value) => {
              setShown(PAGE);
              setParam(
                "category",
                filters.category === value ? chosenGroup : value,
              );
            }}
            empty="Nothing in this selection."
          />
        </Panel>

        <Panel title="Events">
          <RankedBars
            rows={rowsFor("event", (l) => l.eventId, "No event (baseline)")}
            selected={filters.event}
            onSelect={toggle("event")}
            empty="Nothing in this selection."
          />
        </Panel>

        <Panel title="Merchants">
          <RankedBars
            rows={rowsFor("merchant", (l) => l.merchantId, "No merchant")}
            selected={filters.merchant}
            onSelect={toggle("merchant")}
            empty="Nothing in this selection."
          />
        </Panel>

        <div className="flex flex-col gap-6">
          <Panel title="Who it was for">
            <RankedBars
              rows={rowsFor("person", (l) => l.personId, "The household")}
              selected={filters.person}
              onSelect={toggle("person")}
              empty="Nothing in this selection."
            />
          </Panel>
          <Panel title="Accounts">
            <RankedBars
              rows={rowsFor("account", (l) => l.accountId, "Account not known")}
              selected={filters.account}
              onSelect={toggle("account")}
              empty="Nothing in this selection."
            />
          </Panel>
        </div>
      </div>

      <Panel title="Each person, by category">
        <p className="text-sm text-ink-muted">
          Who the money was for. Anything not marked as one person&rsquo;s is
          the household&rsquo;s. Pick a figure to see what is in it.
        </p>
        {byPerson.rows.length === 0 ? (
          <p className="text-sm text-ink-muted">Nothing in this selection.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full divide-y divide-line-faint">
              <thead>
                <tr>
                  <th className={th}>Category</th>
                  {byPerson.cols.map((c) => (
                    <th key={c.key ?? NONE} className={`${th} text-right`}>
                      <button
                        type="button"
                        aria-pressed={filters.person === (c.key ?? NONE)}
                        className={`${linkButton} text-xs font-medium uppercase`}
                        onClick={() => toggle("person")(c.key ?? NONE)}
                      >
                        {c.key === null
                          ? "The household"
                          : valueLabel("person", c.key, names)}
                      </button>
                    </th>
                  ))}
                  <th className={`${th} text-right`}>Everyone</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line-faint">
                {byPerson.rows.map((r) => (
                  <tr key={r.key ?? NONE}>
                    <td className={td}>
                      {r.key === null
                        ? "No category"
                        : valueLabel("category", r.key, names)}
                    </td>
                    {byPerson.cols.map((c) => {
                      const cents = byPerson.cell(r.key, c.key);
                      const on =
                        filters.person === (c.key ?? NONE) &&
                        filters.category === (r.key ?? NONE);
                      return (
                        <td
                          key={c.key ?? NONE}
                          className={`${td} text-right tabular-nums ${
                            on ? "bg-surface-raised" : ""
                          }`}
                        >
                          {cents === 0 ? (
                            <span className="text-ink-muted">–</span>
                          ) : (
                            <button
                              type="button"
                              aria-pressed={on}
                              className={linkButton}
                              onClick={() => {
                                setShown(PAGE);
                                setFilters(
                                  on
                                    ? { person: undefined, category: undefined }
                                    : {
                                        person: c.key ?? NONE,
                                        category: r.key ?? NONE,
                                      },
                                );
                              }}
                            >
                              {wholeDollars(cents)}
                            </button>
                          )}
                        </td>
                      );
                    })}
                    <td className={`${td} text-right tabular-nums`}>
                      {wholeDollars(r.cents)}
                    </td>
                  </tr>
                ))}
              </tbody>
              <tfoot>
                <tr className="border-t border-line-strong">
                  <td className={`${td} font-semibold`}>Total</td>
                  {byPerson.cols.map((c) => (
                    <td
                      key={c.key ?? NONE}
                      className={`${td} text-right font-semibold tabular-nums`}
                    >
                      {wholeDollars(c.cents)}
                    </td>
                  ))}
                  <td className={`${td} text-right font-semibold tabular-nums`}>
                    {wholeDollars(
                      byPerson.rows.reduce((sum, r) => sum + r.cents, 0),
                    )}
                  </td>
                </tr>
                <tr>
                  <td className={`${td} text-ink-muted`}>Per month</td>
                  {byPerson.cols.map((c) => (
                    <td
                      key={c.key ?? NONE}
                      className={`${td} text-right text-ink-muted tabular-nums`}
                    >
                      {wholeDollars(c.cents / monthCount)}
                    </td>
                  ))}
                  <td
                    className={`${td} text-right text-ink-muted tabular-nums`}
                  >
                    {wholeDollars(
                      byPerson.rows.reduce((sum, r) => sum + r.cents, 0) /
                        monthCount,
                    )}
                  </td>
                </tr>
              </tfoot>
            </table>
          </div>
        )}
      </Panel>

      <Panel title="All money, by kind">
        <p className="text-sm text-ink-muted">
          Only spending, net of refunds, is in the figures above. Pick a kind to
          look at it instead.
        </p>
        <div className="overflow-x-auto">
          <table className="w-full max-w-2xl divide-y divide-line-faint">
            <thead>
              <tr>
                <th className={th}>Kind</th>
                <th className={`${th} text-right`}>Lines</th>
                <th className={`${th} text-right`}>Money in</th>
                <th className={`${th} text-right`}>Money out</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line-faint">
              {kindRows.map((k) => {
                const value = k.key ?? NONE;
                const on = filters.kind === value;
                return (
                  <tr key={value} className={on ? "bg-surface-raised" : ""}>
                    <td className={td}>
                      <button
                        type="button"
                        aria-pressed={on}
                        className={linkButton}
                        onClick={() => toggle("kind")(value)}
                      >
                        {k.key === null
                          ? "No kind yet"
                          : (KIND_LABELS[k.key] ?? k.key)}
                      </button>
                    </td>
                    <td className={`${td} text-right tabular-nums`}>
                      {k.count}
                    </td>
                    <td className={`${td} text-right tabular-nums`}>
                      {formatCents(k.moneyIn)}
                    </td>
                    <td className={`${td} text-right tabular-nums`}>
                      {formatCents(k.moneyOut)}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </Panel>

      <section className="flex flex-col gap-3">
        <h2 className="text-base font-semibold text-ink-strong">
          Transactions
        </h2>
        <p className="text-sm text-ink-muted">
          {table.length} {table.length === 1 ? "line" : "lines"} behind the
          figures above, newest first, in AUD. A split transaction is one line
          per part, and a payment spread over a period one line per month. Open
          a line to see everything about its transaction.
        </p>
        {table.length > 0 && (
          <div className="overflow-x-auto rounded-lg border border-line">
            <table className="w-full divide-y divide-line-faint">
              <thead className="bg-surface-sunken">
                <tr>
                  <th className={`${th} w-8`} />
                  {[
                    "Date",
                    "Description",
                    "Account",
                    "Category",
                    "Merchant",
                    "For",
                    "Event",
                  ].map((h) => (
                    <th key={h} className={th}>
                      {h}
                    </th>
                  ))}
                  <th className={`${th} text-right`}>Amount</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line-faint">
                {table.slice(0, shown).map((l) => {
                  const t = txnByLine.get(l.txnId);
                  const key = lineKey(l);
                  const isOpen = open.has(key);
                  const receipts = details.receipts.get(l.txnId) ?? 0;
                  return (
                    <Fragment key={key}>
                      <tr>
                        <td className={`${td} pr-0`}>
                          <DisclosureButton
                            open={isOpen}
                            label={`Details of ${t?.description ?? l.txnId}`}
                            onToggle={() => toggleOpen(key)}
                          />
                        </td>
                        <td className={`${td} whitespace-nowrap`}>{l.date}</td>
                        <td className={td}>
                          <Link
                            to={paths.householdTxn(l.txnId)}
                            className={linkButton}
                          >
                            {t?.description ?? l.txnId}
                          </Link>
                          {receipts > 0 && (
                            <ReceiptMark
                              instanceId={instanceId}
                              txnId={l.txnId}
                              count={receipts}
                            />
                          )}
                          {t?.provisional && (
                            <span className="ml-2 text-xs text-ink-muted">
                              provisional
                            </span>
                          )}
                          {l.part !== null && (
                            <span className="ml-2 text-xs text-ink-muted">
                              part {l.part + 1} of a split
                            </span>
                          )}
                          {l.spread && (
                            <span className="block text-xs text-ink-muted">
                              {daysInclusive(l.date, l.spread.until)} of the{" "}
                              {daysInclusive(l.spread.from, l.spread.to)} days
                              that {formatCents(l.spread.wholeCents)} paid on{" "}
                              {l.paidDate} covers ({l.spread.from} to{" "}
                              {l.spread.to})
                            </span>
                          )}
                        </td>
                        <td className={td}>
                          {accountLabel(names.account, l.accountId)}
                        </td>
                        <td className={td}>
                          {l.category
                            ? (names.category.get(l.category) ?? l.category)
                            : ""}
                        </td>
                        <td className={td}>
                          {l.merchantId
                            ? (names.merchant.get(l.merchantId) ?? l.merchantId)
                            : ""}
                        </td>
                        <td className={td}>
                          {l.personId
                            ? (names.person.get(l.personId) ?? l.personId)
                            : ""}
                        </td>
                        <td className={td}>
                          {l.eventId
                            ? (names.event.get(l.eventId) ?? l.eventId)
                            : ""}
                        </td>
                        <td
                          className={`${td} text-right whitespace-nowrap tabular-nums`}
                        >
                          {formatCents(l.cents)}
                          {t &&
                            t.currency !== "AUD" &&
                            l.part === null &&
                            !l.spread && (
                              <span className="block text-xs text-ink-muted">
                                {formatCents(t.amountCents)} {t.currency}
                              </span>
                            )}
                        </td>
                      </tr>
                      {isOpen && (
                        <tr>
                          <td className={`${td} pt-0`} colSpan={9}>
                            <LinkedContext value={details}>
                              <LazyTxnPanel id={l.txnId} names={names} />
                            </LinkedContext>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
        {table.length > shown && (
          <button
            type="button"
            className={`${linkButton} self-start`}
            onClick={() => setShown((n) => n + PAGE)}
          >
            Show {Math.min(PAGE, table.length - shown)} more
          </button>
        )}
      </section>
    </div>
  );
}

/**
 * `/app/:slug/household/explore` — the household's spending, to look around in:
 * by month (baseline and one-off events), category, event, merchant,
 * beneficiary and account, each list a set of buttons that narrow all the
 * others, with the transactions behind whatever is selected underneath.
 * Read-only, and its state lives in the URL so a selection can be linked
 * to. Every figure is added up from `householdSpendingLines` — the API
 * decides what a line is and whether it is spending; this page only
 * groups.
 */
export function HouseholdExplorePage() {
  const [params, setParams] = useSearchParams();
  const periodParam = params.get("period");
  const period: PeriodId = isPeriod(periodParam) ? periodParam : "12m";
  const basis: Basis = params.get("basis") === "paid" ? "PAID" : "SPREAD";
  const filters: ExploreFilters = {};
  for (const d of DIMENSIONS) {
    const v = params.get(d);
    if (v) filters[d] = v;
  }
  const kind = params.get("kind");
  if (kind) filters.kind = kind;

  const setParam = (key: string, value: string | undefined) => {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (value === undefined) next.delete(key);
        else next.set(key, value);
        return next;
      },
      { replace: true },
    );
  };
  const setFilters = (
    patch: Partial<Record<Dimension, string | undefined>>,
  ) => {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        for (const [key, value] of Object.entries(patch)) {
          if (value === undefined) next.delete(key);
          else next.set(key, value);
        }
        return next;
      },
      { replace: true },
    );
  };
  const clearFilters = () => {
    setParams(
      {
        ...(period === "12m" ? {} : { period }),
        ...(basis === "PAID" ? { basis: "paid" } : {}),
      },
      { replace: true },
    );
  };

  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="explore its spending">
      {(instance) => (
        <div className="flex flex-col gap-6">
          <div className="flex flex-wrap items-end justify-between gap-3">
            <div className="flex flex-col gap-1">
              <h1 className="text-xl font-semibold text-ink-strong">Explore</h1>
              <p className="text-sm text-ink-muted">
                Click a month, category, event or anything else to narrow the
                rest of the page; click it again to let go.
              </p>
            </div>
            <div className="flex flex-wrap items-center gap-4">
              <label className="flex items-center gap-2 text-sm text-ink-muted">
                Count
                <select
                  value={basis}
                  onChange={(e) => {
                    setParam(
                      "basis",
                      e.target.value === "PAID" ? "paid" : undefined,
                    );
                  }}
                  title="A payment that covers a period — a year's insurance — can be counted over those days, or all on the day it was paid"
                  className="rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-ink"
                >
                  <option value="SPREAD">Over the period covered</option>
                  <option value="PAID">When paid</option>
                </select>
              </label>
              <label className="flex items-center gap-2 text-sm text-ink-muted">
                Period
                <select
                  value={period}
                  onChange={(e) => {
                    setParams(
                      (prev) => {
                        const next = new URLSearchParams(prev);
                        next.set("period", e.target.value);
                        // A month outside the new period would match nothing.
                        next.delete("month");
                        return next;
                      },
                      { replace: true },
                    );
                  }}
                  className="rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-ink"
                >
                  {PERIODS.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </div>
          <RelayErrorBoundary canRetry>
            <Suspense fallback={<LoadingIndicator />}>
              <Content
                key={`${instance.id}:${period}:${basis}`}
                instanceId={instance.id}
                period={period}
                basis={basis}
                filters={filters}
                setParam={setParam}
                setFilters={setFilters}
                clearFilters={clearFilters}
              />
            </Suspense>
          </RelayErrorBoundary>
        </div>
      )}
    </RequireInstanceKind>
  );
}
