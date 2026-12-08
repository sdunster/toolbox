import { fetchQuery, graphql, type Environment } from "react-relay";
import type { openReceiptFileQuery } from "./__generated__/openReceiptFileQuery.graphql";
import type { openReceiptForTxnQuery } from "./__generated__/openReceiptForTxnQuery.graphql";

/**
 * Whether a receipt's file is probably one the API will show in a tab (a
 * PDF or an image). Only a hint for whether to open a tab before asking:
 * the API's `viewUrl` is what decides.
 */
export function mayShowInTab(contentType: string | null | undefined): boolean {
  return (
    contentType === "application/pdf" || !!contentType?.startsWith("image/")
  );
}

/**
 * A tab opened now, to be pointed at a link that is still being fetched.
 * Safari only lets a click open a tab while the click is being handled, so
 * the tab has to exist before the request for its address is made.
 */
export function openPendingTab(): {
  go: (url: string) => void;
  close: () => void;
} {
  const tab = window.open("", "_blank");
  if (tab) tab.opener = null;
  return {
    // A blocked popup leaves no tab: show it in this one instead.
    go: (url) =>
      tab ? tab.location.replace(url) : window.location.assign(url),
    close: () => tab?.close(),
  };
}

const fileQuery = graphql`
  query openReceiptFileQuery($instanceId: ID!, $receiptId: ID!) {
    householdReceiptFile(instanceId: $instanceId, receiptId: $receiptId) {
      url
      viewUrl
    }
  }
`;

/** The links for one receipt's file: to show it (if it can be) and to save it. */
export async function receiptFileLinks(
  environment: Environment,
  instanceId: string,
  receiptId: string,
): Promise<{ url: string; viewUrl: string | null }> {
  const d = await fetchQuery<openReceiptFileQuery>(
    environment,
    fileQuery,
    { instanceId, receiptId },
    { fetchPolicy: "network-only" },
  ).toPromise();
  if (!d?.householdReceiptFile.url) throw new Error("no link");
  return {
    url: d.householdReceiptFile.url,
    viewUrl: d.householdReceiptFile.viewUrl ?? null,
  };
}

/**
 * The link that shows a transaction's receipt in a tab: its first receipt
 * with a PDF or an image. `null` when it has none (a receipt that is only
 * its text, or an emailed one).
 */
export async function txnReceiptViewLink(
  environment: Environment,
  instanceId: string,
  txnId: string,
): Promise<string | null> {
  const d = await fetchQuery<openReceiptForTxnQuery>(
    environment,
    graphql`
      query openReceiptForTxnQuery($instanceId: ID!, $ids: [ID!]!) {
        householdReceipts(instanceId: $instanceId, txnIds: $ids) {
          id
          hasFile
          contentType
        }
      }
    `,
    { instanceId, ids: [txnId] },
  ).toPromise();
  const receipt = d?.householdReceipts.find(
    (r) => r.hasFile && mayShowInTab(r.contentType),
  );
  if (!receipt) return null;
  return (await receiptFileLinks(environment, instanceId, receipt.id)).viewUrl;
}
