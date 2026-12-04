import { useState } from "react";
import { graphql, useMutation } from "react-relay";
import type {
  ReportBasisType,
  TaxWorkbookCardMutation,
} from "./__generated__/TaxWorkbookCardMutation.graphql";
import { Button } from "../../components/ui/Button";
import { Card } from "../../components/ui/Card";
import { FormField } from "../../components/ui/FormField";
import { inputBase } from "../../components/ui/inputStyles";
import { formatFinancialYear } from "../../lib/expenses";
import { workbookYears } from "../../lib/periods";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";

/**
 * "Tax year workbook": one financial year as an `.xlsx` for the
 * accountant — a Summary by the lines of the ATO's Business and
 * professional items schedule, with the itemised sheets behind it
 * (`downloadTaxWorkbook`). Covers the whole business, never one brand. The
 * mutation hands back a presigned `Content-Disposition: attachment` URL;
 * following it in the same tab downloads the file, like
 * `InvoiceDownloadButton`.
 */
export function TaxWorkbookCard({
  instanceId,
  today,
}: {
  instanceId: string;
  /** `YYYY-MM-DD`, local. */
  today: string;
}) {
  const { years, defaultYear } = workbookYears(today);
  const [year, setYear] = useState(defaultYear);
  const [basis, setBasis] = useState<ReportBasisType>("CASH");
  const [error, setError] = useState<string | null>(null);
  const [commit, isPending] = useMutation<TaxWorkbookCardMutation>(graphql`
    mutation TaxWorkbookCardMutation(
      $instanceId: ID!
      $financialYear: Int!
      $basis: ReportBasisType!
    ) {
      downloadTaxWorkbook(
        instanceId: $instanceId
        financialYear: $financialYear
        basis: $basis
      )
    }
  `);

  function download() {
    setError(null);
    commit({
      variables: { instanceId, financialYear: year, basis },
      onCompleted: (data) => window.location.assign(data.downloadTaxWorkbook),
      onError: (err) =>
        setError(
          relayMutationErrorMessage(err, "Failed to prepare the workbook."),
        ),
    });
  }

  return (
    <Card>
      <h2 className="mb-4 text-sm font-semibold tracking-wide text-ink-muted uppercase">
        Tax year workbook
      </h2>
      <p className="mb-3 text-sm text-ink-muted">
        A spreadsheet for your accountant: income, cost of sales and expenses
        totalled by the lines of the tax return&apos;s business schedule, with
        every sale, payment, expense, asset and vehicle trip behind them. For
        the whole business, whatever brand is picked above.
      </p>
      <div className="flex flex-wrap items-end gap-4">
        <div className="w-40">
          <FormField label="Financial year" htmlFor="workbook-year">
            <select
              id="workbook-year"
              className={inputBase}
              value={year}
              onChange={(e) => setYear(Number(e.target.value))}
            >
              {years.map((y) => (
                <option key={y} value={y}>
                  FY {formatFinancialYear(y)}
                </option>
              ))}
            </select>
          </FormField>
        </div>
        <div className="w-56">
          <FormField label="Count income" htmlFor="workbook-basis">
            <select
              id="workbook-basis"
              className={inputBase}
              value={basis}
              onChange={(e) => setBasis(e.target.value as ReportBasisType)}
            >
              <option value="CASH">When paid (cash)</option>
              <option value="ACCRUAL">When invoiced (accrual)</option>
            </select>
          </FormField>
        </div>
        <Button disabled={isPending} onClick={download}>
          {isPending ? "Preparing workbook…" : "Download workbook (.xlsx)"}
        </Button>
      </div>
      {error && (
        <p role="alert" className="mt-2 text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
    </Card>
  );
}
