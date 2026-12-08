import { useState } from "react";
import {
  fetchQuery,
  graphql,
  useFragment,
  useRelayEnvironment,
} from "react-relay";
import type { HouseholdReceiptList_receipts$key } from "./__generated__/HouseholdReceiptList_receipts.graphql";
import type { HouseholdReceiptListFileQuery } from "./__generated__/HouseholdReceiptListFileQuery.graphql";
import { formatCents } from "../../lib/money";

const linkClass =
  "text-accent underline-offset-2 hover:underline focus-visible:underline";
const th = "px-3 py-2 text-left text-xs font-medium uppercase text-ink-muted";
const td = "px-3 py-2 align-top text-sm text-ink";

/**
 * A receipt's file: asks for a short-lived link when clicked and opens it.
 * The file is only ever downloaded, never rendered in the app.
 */
function ReceiptDownload({
  instanceId,
  receiptId,
  label,
}: {
  instanceId: string;
  receiptId: string;
  label: string;
}) {
  const environment = useRelayEnvironment();
  const [failed, setFailed] = useState(false);
  const open = () => {
    setFailed(false);
    fetchQuery<HouseholdReceiptListFileQuery>(
      environment,
      graphql`
        query HouseholdReceiptListFileQuery($instanceId: ID!, $receiptId: ID!) {
          householdReceiptFile(instanceId: $instanceId, receiptId: $receiptId) {
            url
          }
        }
      `,
      { instanceId, receiptId },
    )
      .toPromise()
      .then((d) => {
        if (d?.householdReceiptFile.url) {
          window.open(d.householdReceiptFile.url, "_blank", "noopener");
        } else {
          setFailed(true);
        }
      })
      .catch(() => setFailed(true));
  };
  return (
    <>
      <button type="button" onClick={open} className={linkClass}>
        {label}
      </button>
      {failed && (
        <span className="ml-2 text-ink-muted">Couldn&rsquo;t be loaded.</span>
      )}
    </>
  );
}

/**
 * A transaction's receipts: what each says, its lines, and the file as a
 * download. The transcription is the merchant's words, shown as text only.
 */
export function HouseholdReceiptList({
  instanceId,
  receipts,
  fallbackCurrency,
}: {
  instanceId: string;
  receipts: HouseholdReceiptList_receipts$key;
  /** The transaction's currency, for a receipt that names none. */
  fallbackCurrency: string;
}) {
  const list = useFragment(
    graphql`
      fragment HouseholdReceiptList_receipts on HouseholdReceipt
      @relay(plural: true) {
        id
        hasFile
        filename
        text
        merchantName
        purchasedOn
        totalCents
        currency
        items {
          line
          kind
          name
          quantity
          unit
          amountCents
        }
      }
    `,
    receipts,
  );
  return (
    <>
      {list.map((r) => {
        const facts: [string, React.ReactNode][] = [
          ["Merchant", r.merchantName],
          ["Purchased", r.purchasedOn],
          [
            "Total",
            r.totalCents != null &&
              `${formatCents(r.totalCents)} ${r.currency ?? fallbackCurrency}`,
          ],
          [
            "File",
            r.hasFile && (
              <ReceiptDownload
                instanceId={instanceId}
                receiptId={r.id}
                label={r.filename ?? "Download"}
              />
            ),
          ],
        ];
        return (
          <div
            key={r.id}
            className="flex flex-col gap-3 rounded-lg border border-line p-4"
          >
            <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-6 gap-y-1.5 text-sm">
              {facts
                .filter(([, v]) => v !== null && v !== undefined && v !== false)
                .map(([k, v]) => (
                  <div key={k} className="contents">
                    <dt className="text-ink-muted">{k}</dt>
                    <dd className="text-ink">{v}</dd>
                  </div>
                ))}
            </dl>
            {r.items.length > 0 && (
              <div className="overflow-x-auto rounded-lg border border-line">
                <table className="w-full divide-y divide-line-faint">
                  <thead className="bg-surface-sunken">
                    <tr>
                      <th className={th}>Item</th>
                      <th className={th}>Quantity</th>
                      <th className={`${th} text-right`}>Amount</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line-faint">
                    {r.items.map((i) => (
                      <tr key={i.line}>
                        <td className={td}>
                          {i.name}
                          {i.kind !== "PRODUCT" && (
                            <span className="ml-2 text-xs text-ink-muted">
                              {i.kind.toLowerCase()}
                            </span>
                          )}
                        </td>
                        <td className={td}>
                          {[i.quantity, i.unit].filter(Boolean).join(" ")}
                        </td>
                        <td
                          className={`${td} text-right font-mono whitespace-nowrap`}
                        >
                          {formatCents(i.amountCents)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            {r.text && (
              <details>
                <summary className="cursor-pointer text-sm text-accent">
                  What it says
                </summary>
                <pre className="mt-2 rounded-md bg-surface-sunken p-3 font-mono text-xs whitespace-pre-wrap text-ink">
                  {r.text}
                </pre>
              </details>
            )}
          </div>
        );
      })}
    </>
  );
}
