import {
  Fragment,
  Suspense,
  useDeferredValue,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { graphql } from "react-relay";
import { Link, useSearchParams } from "react-router";
import { useInstancePaths } from "../SelectedInstanceContext";
import type { HouseholdTransactionsPageNamesQuery } from "./__generated__/HouseholdTransactionsPageNamesQuery.graphql";
import type {
  HouseholdTransactionsPageQuery,
  HouseholdTransactionFilter,
} from "./__generated__/HouseholdTransactionsPageQuery.graphql";
import {
  Aud,
  DisclosureButton,
  ReceiptMark,
  TxnPanel,
} from "./HouseholdTxnDetails";
import {
  fieldValues,
  LinkedContext,
  txnLink,
  type Names,
  type Txn,
} from "./txnDetails";
import { useRetryableLazyLoadQuery } from "../../components/useRetryableLazyLoadQuery";
import RelayErrorBoundary from "../../components/RelayErrorBoundary";
import LoadingIndicator from "../../components/LoadingIndicator";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { formatCents } from "../../lib/money";
import { accountLabel, isoDaysAgo, KIND_LABELS } from "../../lib/household";
import {
  earliestFrom,
  FILTER_PARAMS,
  hasFilters,
  ISSUES,
  parseTxnListParams,
  type TxnListQuery,
} from "../../lib/householdTransactions";

const namesQuery = graphql`
  query HouseholdTransactionsPageNamesQuery($instanceId: ID!)
  @throwOnFieldError {
    householdAccounts(instanceId: $instanceId, includeClosed: true) {
      id
      name
      closedOn
    }
    householdPeople(instanceId: $instanceId, includeArchived: true) {
      id
      name
      archived
    }
    householdMerchants(instanceId: $instanceId) {
      id
      name
    }
    householdEvents(instanceId: $instanceId, includeArchived: true) {
      id
      name
      archived
    }
    householdCategories {
      id
      group
      label
    }
    householdImportBatches(instanceId: $instanceId) {
      id
      accountId
      filename
      rangeStart
      rangeEnd
    }
  }
`;

const transactionsQuery = graphql`
  query HouseholdTransactionsPageQuery(
    $instanceId: ID!
    $accountId: ID
    $from: String!
    $to: String!
    $rateFrom: String!
    $filter: HouseholdTransactionFilter
    $search: String
  ) @throwOnFieldError {
    householdTransactions(
      instanceId: $instanceId
      accountId: $accountId
      from: $from
      to: $to
      filter: $filter
    ) {
      ...HouseholdReviewTxn_txn @relay(mask: false)
      provisional
    }
    householdFxRates(instanceId: $instanceId, from: $rateFrom, to: $to) {
      date
      rate
    }
    householdReceiptCounts(instanceId: $instanceId) {
      txnId
      count
    }
    householdTransactionSearchLines(
      instanceId: $instanceId
      accountId: $accountId
      from: $from
      to: $to
      search: $search
    ) {
      txnId
      receiptId
      line
      name
      amountCents
    }
    householdTransactionIssueCounts(
      instanceId: $instanceId
      accountId: $accountId
      from: $from
      to: $to
    ) {
      issue
      count
    }
  }
`;

const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";
const control =
  "rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-ink";
const linkButton =
  "text-sm text-accent underline-offset-2 hover:underline focus-visible:underline";

/** How many rows are shown before "Show more". */
const PAGE = 200;

type Row = Txn & { readonly provisional: boolean };

/**
 * What ties a transaction to others: each linked transaction a link to its
 * own page, then the split and finance link in a few words.
 */
function TxnLinks({ t }: { t: Txn }) {
  const paths = useInstancePaths();
  const linked = [
    ...(t.transferTxnId
      ? [
          {
            id: t.transferTxnId,
            label: t.amountCents < 0 ? "Transfer to" : "Transfer from",
          },
        ]
      : []),
    ...(t.refundOfTxnId ? [{ id: t.refundOfTxnId, label: "Refund of" }] : []),
    ...t.refundedByTxnIds.map((id) => ({ id, label: "Refunded by" })),
  ];
  const rest = [
    t.splits.length > 0 ? `Split ×${t.splits.length}` : null,
    t.financeLink
      ? t.financeLink.kind === "EXPENSE"
        ? "Business expense"
        : "Invoice payment"
      : null,
  ].filter(Boolean);
  return (
    <span className="flex flex-col gap-0.5">
      {linked.map((l) => (
        <Link
          key={`${l.label}:${l.id}`}
          to={paths.householdTxn(l.id)}
          className={`${txnLink} whitespace-nowrap`}
        >
          {l.label} →
        </Link>
      ))}
      {rest.length > 0 && <span>{rest.join(", ")}</span>}
    </span>
  );
}

function Select({
  label,
  value,
  onChange,
  children,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  children: ReactNode;
}) {
  return (
    <label className="flex flex-col gap-1 text-xs text-ink-muted">
      {label}
      <select
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className={control}
      >
        {children}
      </select>
    </label>
  );
}

/** Any / Yes / No, for a yes-or-no parameter. */
function YesNo({
  label,
  value,
  onChange,
  yes = "Yes",
  no = "No",
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  yes?: string;
  no?: string;
}) {
  return (
    <Select label={label} value={value} onChange={onChange}>
      <option value="">Any</option>
      <option value="yes">{yes}</option>
      <option value="no">{no}</option>
    </Select>
  );
}

/**
 * A text box that writes to the URL a moment after typing stops, so each
 * keystroke isn't a request.
 */
function DebouncedInput({
  label,
  value,
  onChange,
  placeholder,
  className,
  inputMode,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  className?: string;
  inputMode?: "decimal";
}) {
  const [text, setText] = useState(value);
  const [synced, setSynced] = useState(value);
  // The URL changed under us (a link, "Clear filters"): show what it says.
  if (value !== synced) {
    setSynced(value);
    setText(value);
  }
  useEffect(() => {
    if (text === value) return;
    const t = setTimeout(() => onChange(text), 400);
    return () => clearTimeout(t);
  }, [text, value, onChange]);
  return (
    <label
      className={`flex flex-col gap-1 text-xs text-ink-muted ${className ?? ""}`}
    >
      {label}
      <input
        type="search"
        value={text}
        placeholder={placeholder}
        inputMode={inputMode}
        aria-label={label}
        onChange={(e) => setText(e.target.value)}
        className={control}
      />
    </label>
  );
}

function Filters({
  instanceId,
  params,
  set,
  clear,
}: {
  instanceId: string;
  params: URLSearchParams;
  set: (patch: Record<string, string | undefined>) => void;
  clear: () => void;
}) {
  const data = useRetryableLazyLoadQuery<HouseholdTransactionsPageNamesQuery>(
    namesQuery,
    { instanceId },
    { fetchPolicy: "store-and-network" },
  );
  const v = (k: string) => params.get(k) ?? "";
  const on = (k: string) => (value: string) =>
    set({ [k]: value === "" ? undefined : value });

  const groups = useMemo(() => {
    const byGroup = new Map<
      string,
      { label: string; ids: [string, string][] }
    >();
    for (const c of data.householdCategories) {
      const [groupLabel, leafLabel] = c.label.includes(":")
        ? c.label.split(":").map((s) => s.trim())
        : [c.group, c.label];
      const g = byGroup.get(c.group) ?? { label: groupLabel, ids: [] };
      g.ids.push([c.id, leafLabel]);
      byGroup.set(c.group, g);
    }
    return [...byGroup.entries()];
  }, [data.householdCategories]);

  const batches = data.householdImportBatches.filter(
    (b) => !v("account") || b.accountId === v("account"),
  );
  const accountName = new Map(
    data.householdAccounts.map((a) => [a.id, a.name]),
  );

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-end gap-3">
        <DebouncedInput
          label="Search"
          value={v("q")}
          onChange={on("q")}
          placeholder="Descriptions, merchants, tags, receipt items"
          className="min-w-64 flex-1"
        />
        <label className="flex flex-col gap-1 text-xs text-ink-muted">
          From
          <input
            type="date"
            value={v("from")}
            onChange={(e) => on("from")(e.target.value)}
            className={control}
          />
        </label>
        <label className="flex flex-col gap-1 text-xs text-ink-muted">
          To
          <input
            type="date"
            value={v("to")}
            onChange={(e) => on("to")(e.target.value)}
            className={control}
          />
        </label>
        <Select
          label="Account"
          value={v("account")}
          onChange={(a) =>
            // A statement belongs to one account.
            set({ account: a || undefined, batch: undefined })
          }
        >
          <option value="">Every account</option>
          {data.householdAccounts.map((a) => (
            <option key={a.id} value={a.id}>
              {a.name}
              {a.closedOn ? " (closed)" : ""}
            </option>
          ))}
        </Select>
        <Select label="Order" value={v("order")} onChange={on("order")}>
          <option value="">Newest first</option>
          <option value="oldest">Oldest first</option>
        </Select>
      </div>
      <div className="flex flex-wrap items-end gap-3">
        <Select label="Kind" value={v("kind")} onChange={on("kind")}>
          <option value="">Any</option>
          {Object.entries(KIND_LABELS).map(([k, label]) => (
            <option key={k} value={k}>
              {label}
            </option>
          ))}
        </Select>
        <Select
          label="Category"
          value={v("category")}
          onChange={on("category")}
        >
          <option value="">Any</option>
          {groups.map(([group, g]) => (
            <optgroup key={group} label={g.label}>
              <option value={group}>All of {g.label}</option>
              {g.ids.map(([id, label]) => (
                <option key={id} value={id}>
                  {label}
                </option>
              ))}
            </optgroup>
          ))}
        </Select>
        <Select
          label="Merchant"
          value={v("merchant")}
          onChange={on("merchant")}
        >
          <option value="">Any</option>
          {[...data.householdMerchants]
            .sort((a, b) => a.name.localeCompare(b.name))
            .map((m) => (
              <option key={m.id} value={m.id}>
                {m.name}
              </option>
            ))}
        </Select>
        <Select label="Event" value={v("event")} onChange={on("event")}>
          <option value="">Any</option>
          {data.householdEvents.map((e) => (
            <option key={e.id} value={e.id}>
              {e.name}
              {e.archived ? " (archived)" : ""}
            </option>
          ))}
        </Select>
        <Select label="For" value={v("person")} onChange={on("person")}>
          <option value="">Anyone</option>
          {data.householdPeople.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
              {p.archived ? " (archived)" : ""}
            </option>
          ))}
        </Select>
        <Select
          label="Statement"
          value={v("batch")}
          onChange={(b) => {
            const batch = data.householdImportBatches.find((x) => x.id === b);
            // A statement's own dates, so the whole of it shows.
            set(
              batch
                ? {
                    batch: b,
                    account: batch.accountId,
                    from: batch.rangeStart ?? undefined,
                    to: batch.rangeEnd ?? undefined,
                  }
                : { batch: undefined },
            );
          }}
        >
          <option value="">Any</option>
          {batches.map((b) => (
            <option key={b.id} value={b.id}>
              {b.filename}
              {v("account") ? "" : ` (${accountName.get(b.accountId) ?? ""})`}
            </option>
          ))}
        </Select>
      </div>
      <div className="flex flex-wrap items-end gap-3">
        <Select label="Money" value={v("dir")} onChange={on("dir")}>
          <option value="">In and out</option>
          <option value="in">In</option>
          <option value="out">Out</option>
        </Select>
        <DebouncedInput
          label="At least $"
          value={v("min")}
          onChange={on("min")}
          inputMode="decimal"
          className="w-28"
        />
        <DebouncedInput
          label="At most $"
          value={v("max")}
          onChange={on("max")}
          inputMode="decimal"
          className="w-28"
        />
        <YesNo
          label="Receipt"
          value={v("receipt")}
          onChange={on("receipt")}
          yes="Has one"
          no="Has none"
        />
        <YesNo
          label="Waiting for a yes"
          value={v("unconfirmed")}
          onChange={on("unconfirmed")}
          yes="Unconfirmed"
          no="All confirmed"
        />
        <YesNo
          label="Follow-up"
          value={v("flagged")}
          onChange={on("flagged")}
          yes="Flagged"
          no="Not flagged"
        />
        <YesNo
          label="Provisional"
          value={v("provisional")}
          onChange={on("provisional")}
          yes="Entered by hand"
          no="From the bank"
        />
        {hasFilters(params) && (
          <button
            type="button"
            onClick={clear}
            className={`${linkButton} self-center`}
          >
            Clear filters
          </button>
        )}
      </div>
    </div>
  );
}

/** Each row's description, kind, category and merchant in a few words. */
function WhatItIs({ t, names }: { t: Txn; names: Names }) {
  const values = fieldValues(t, names);
  const main = values.filter((f) =>
    ["KIND", "CATEGORY", "MERCHANT"].includes(f.field),
  );
  const chips = values.filter((f) =>
    ["BENEFICIARY", "EVENT", "SPREAD", "BUSINESS", "TAGS"].includes(f.field),
  );
  const waiting = values.some((f) => f.waiting);
  return (
    <span title={waiting ? "Not yet confirmed" : undefined}>
      {main.map((f) => f.text).join(" · ")}
      {waiting && <span className="ml-1 text-xs text-ink-muted">(?)</span>}
      {(chips.length > 0 || t.followUp) && (
        <span className="block text-xs text-ink-muted">
          {[
            ...chips.map((f) => f.text),
            ...(t.followUp ? ["Flagged for follow-up"] : []),
          ].join(" · ")}
        </span>
      )}
    </span>
  );
}

/**
 * How many transactions in the range need each kind of attention, each a
 * button that lists them (and again to let go), with what the chosen one
 * means and how to dismiss it.
 */
function NeedsAttention({
  counts,
  issue,
  setIssue,
}: {
  counts: readonly { readonly issue: string; readonly count: number }[];
  issue: string | undefined;
  setIssue: (issue: string | undefined) => void;
}) {
  const count = new Map(counts.map((c) => [c.issue, c.count]));
  const chosen = ISSUES.find((i) => i.id === issue);
  const shown = ISSUES.filter(
    (i) => (count.get(i.id) ?? 0) > 0 || i.id === issue,
  );
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-line bg-surface-sunken p-3">
      <div className="flex flex-wrap items-baseline gap-x-4 gap-y-1 text-sm">
        <span className="font-medium text-ink-strong">Needs attention</span>
        {shown.length === 0 ? (
          <span className="text-ink-muted">Nothing in this range.</span>
        ) : (
          shown.map((i) => (
            <button
              key={i.id}
              type="button"
              aria-pressed={i.id === issue}
              title={i.help}
              onClick={() => setIssue(i.id === issue ? undefined : i.id)}
              className={`${linkButton} ${i.id === issue ? "font-semibold" : ""}`}
            >
              {i.label} ({count.get(i.id) ?? 0})
            </button>
          ))
        )}
      </div>
      {chosen && <p className="text-xs text-ink-muted">{chosen.help}</p>}
    </div>
  );
}

function Results({
  instanceId,
  query,
  names,
  setIssue,
  setFrom,
}: {
  instanceId: string;
  query: TxnListQuery;
  names: Names;
  setIssue: (issue: string | undefined) => void;
  setFrom: (from: string) => void;
}) {
  const paths = useInstancePaths();
  const rateFrom = new Date(
    Date.parse(`${query.from}T00:00:00Z`) - 14 * 86_400_000,
  )
    .toISOString()
    .slice(0, 10);
  const data = useRetryableLazyLoadQuery<HouseholdTransactionsPageQuery>(
    transactionsQuery,
    {
      instanceId,
      accountId: query.accountId,
      from: query.from,
      to: query.to,
      rateFrom,
      filter: query.filter as HouseholdTransactionFilter,
      search: query.filter.search ?? null,
    },
    { fetchPolicy: "store-and-network" },
  );
  const [shown, setShown] = useState(PAGE);
  // The rows whose details are showing.
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      return next;
    });

  const txns: readonly Row[] = useMemo(
    () =>
      query.newestFirst
        ? [...data.householdTransactions].reverse()
        : data.householdTransactions,
    [data.householdTransactions, query.newestFirst],
  );
  const linked = useMemo(
    () => ({
      instanceId,
      known: new Map<string, Txn>(txns.map((t) => [t.id, t])),
      account: names.account,
      rates: data.householdFxRates.map((r) => ({
        date: r.date,
        rate: r.rate,
      })),
      receipts: new Map(
        data.householdReceiptCounts.map((r) => [r.txnId, r.count]),
      ),
    }),
    [instanceId, txns, names.account, data],
  );

  // The receipt lines that made a row match the search.
  const matched = useMemo(() => {
    type Line = (typeof data.householdTransactionSearchLines)[number];
    const byTxn = new Map<string, Line[]>();
    for (const l of data.householdTransactionSearchLines) {
      const lines = byTxn.get(l.txnId);
      if (lines) lines.push(l);
      else byTxn.set(l.txnId, [l]);
    }
    return byTxn;
  }, [data]);
  const earliest = earliestFrom(query.to);

  const aud = txns.filter((t) => t.currency === "AUD");
  const moneyIn = aud.reduce((s, t) => s + Math.max(0, t.amountCents), 0);
  const moneyOut = aud.reduce((s, t) => s + Math.max(0, -t.amountCents), 0);
  const foreign = txns.length - aud.length;

  return (
    <LinkedContext value={linked}>
      <section className="flex flex-col gap-3">
        <NeedsAttention
          counts={data.householdTransactionIssueCounts}
          issue={query.filter.issue}
          setIssue={setIssue}
        />
        <p className="text-sm text-ink-muted">
          {txns.length} {txns.length === 1 ? "transaction" : "transactions"}{" "}
          from {query.from} to {query.to}
          {aud.length > 0 && (
            <>
              : {formatCents(moneyIn)} in, {formatCents(moneyOut)} out
              {foreign > 0
                ? ` in AUD, plus ${foreign} in another currency`
                : ""}
            </>
          )}
          . Open a row for everything known about it.
          {query.filter.search && query.from > earliest && (
            <>
              {" "}
              <button
                type="button"
                className={linkButton}
                onClick={() => setFrom(earliest)}
              >
                Search back to {earliest}
              </button>
            </>
          )}
        </p>
        {txns.length > 0 && (
          <div className="overflow-x-auto rounded-lg border border-line">
            <table className="w-full divide-y divide-line-faint">
              <thead className="bg-surface-sunken">
                <tr>
                  <th className={`${th} w-8`} />
                  <th className={th}>Date</th>
                  <th className={th}>Account</th>
                  <th className={th}>Description</th>
                  <th className={th}>What it is</th>
                  <th className={th}>Links</th>
                  <th className={`${th} text-right`}>Amount</th>
                  <th className={`${th} text-right`}>Balance</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line-faint">
                {txns.slice(0, shown).map((t) => {
                  const isOpen = open.has(t.id);
                  const count = linked.receipts.get(t.id) ?? 0;
                  return (
                    <Fragment key={t.id}>
                      <tr>
                        <td className={`${td} pr-0`}>
                          <DisclosureButton
                            open={isOpen}
                            label={`Details of ${t.description}`}
                            onToggle={() => toggle(t.id)}
                          />
                        </td>
                        <td className={`${td} whitespace-nowrap`}>
                          {t.postedDate}
                        </td>
                        <td className={td}>
                          {accountLabel(names.account, t.accountId)}
                        </td>
                        <td className={td}>
                          <Link
                            to={paths.householdTxn(t.id)}
                            className={txnLink}
                          >
                            {t.description}
                          </Link>
                          {count > 0 && (
                            <ReceiptMark
                              instanceId={instanceId}
                              txnId={t.id}
                              count={count}
                            />
                          )}
                          {t.provisional && (
                            <span className="ml-2 text-xs text-ink-muted">
                              provisional
                            </span>
                          )}
                          {matched.has(t.id) && (
                            <ul
                              aria-label="Matching receipt items"
                              className="mt-0.5 text-xs text-ink-muted"
                            >
                              {matched.get(t.id)!.map((l) => (
                                <li key={`${l.receiptId}:${l.line}`}>
                                  {l.name} · {formatCents(l.amountCents)}
                                </li>
                              ))}
                            </ul>
                          )}
                        </td>
                        <td className={td}>
                          <WhatItIs t={t} names={names} />
                        </td>
                        <td className={td}>
                          <TxnLinks t={t} />
                        </td>
                        <td
                          className={`${td} text-right font-mono whitespace-nowrap`}
                        >
                          {formatCents(t.amountCents)}
                          {t.currency !== "AUD" ? ` ${t.currency}` : ""}
                          <Aud
                            block
                            cents={t.amountCents}
                            currency={t.currency}
                            date={t.postedDate}
                            exact={t.audCents}
                          />
                        </td>
                        <td className={`${td} text-right font-mono`}>
                          {t.balanceAfterCents == null
                            ? ""
                            : formatCents(t.balanceAfterCents)}
                        </td>
                      </tr>
                      {isOpen && (
                        <tr>
                          <td className={`${td} pt-0`} colSpan={8}>
                            <TxnPanel t={t} names={names} />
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
        {txns.length > shown && (
          <button
            type="button"
            className={`${linkButton} self-start`}
            onClick={() => setShown((n) => n + PAGE)}
          >
            Show {Math.min(PAGE, txns.length - shown)} more
          </button>
        )}
      </section>
    </LinkedContext>
  );
}

/** The names every row and filter needs, then the list itself. */
function Content({
  instanceId,
  query,
  setIssue,
  setFrom,
}: {
  instanceId: string;
  query: TxnListQuery;
  setIssue: (issue: string | undefined) => void;
  setFrom: (from: string) => void;
}) {
  const data = useRetryableLazyLoadQuery<HouseholdTransactionsPageNamesQuery>(
    namesQuery,
    { instanceId },
    { fetchPolicy: "store-or-network" },
  );
  const names: Names = useMemo(
    () => ({
      account: new Map(data.householdAccounts.map((a) => [a.id, a.name])),
      person: new Map(data.householdPeople.map((p) => [p.id, p.name])),
      merchant: new Map(data.householdMerchants.map((m) => [m.id, m.name])),
      event: new Map(data.householdEvents.map((e) => [e.id, e.name])),
      category: new Map(data.householdCategories.map((c) => [c.id, c.label])),
    }),
    [data],
  );
  if (query.problem) {
    return (
      <p className="text-sm text-red-600 dark:text-red-400">{query.problem}</p>
    );
  }
  return (
    <Results
      key={JSON.stringify(query)}
      instanceId={instanceId}
      query={query}
      names={names}
      setIssue={setIssue}
      setFrom={setFrom}
    />
  );
}

/**
 * `/app/:slug/household/transactions` — every transaction, in date order, narrowed
 * by what the URL says: an account, a statement, an event, a search
 * (which looks in receipt lines too), a category and more, so other pages link here with a filter
 * already chosen. Each row opens to the same details panel as the review
 * and explore pages. The API does the filtering
 * (`householdTransactions(filter:)`), at most two years at a time.
 */
export function HouseholdTransactionsPage() {
  const [params, setParams] = useSearchParams();
  const [today] = useState(() => isoDaysAgo(0));
  const query = parseTxnListParams(params, today);
  // The last results stay on screen while the next ones load.
  const deferred = useDeferredValue(query, query);
  const deferredKey = JSON.stringify(deferred);
  const stale = deferredKey !== JSON.stringify(query);

  const set = (patch: Record<string, string | undefined>) =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        for (const [k, value] of Object.entries(patch)) {
          if (value === undefined || value === "") next.delete(k);
          else next.set(k, value);
        }
        return next;
      },
      { replace: true },
    );
  const clear = () =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        for (const k of FILTER_PARAMS) next.delete(k);
        return next;
      },
      { replace: true },
    );

  return (
    <RequireInstanceKind kind="HOUSEHOLD" purpose="see its transactions">
      {(instance) => (
        <div className="flex flex-col gap-6">
          <h1 className="text-xl font-semibold text-ink-strong">
            Transactions
          </h1>
          <RelayErrorBoundary canRetry>
            <Suspense fallback={<LoadingIndicator />}>
              <Filters
                instanceId={instance.id}
                params={params}
                set={set}
                clear={clear}
              />
              <div className={stale ? "opacity-60 transition-opacity" : ""}>
                <Content
                  key={instance.id}
                  instanceId={instance.id}
                  query={deferred}
                  setIssue={(issue) => set({ issue })}
                  setFrom={(from) => set({ from })}
                />
              </div>
            </Suspense>
          </RelayErrorBoundary>
        </div>
      )}
    </RequireInstanceKind>
  );
}
