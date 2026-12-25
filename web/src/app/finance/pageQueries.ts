import { localToday } from "../../lib/dates";
import {
  expenseCategoryFromParam,
  financialYearOf,
  type ExpenseCategory,
} from "../../lib/expenses";
import { toPreload, type PageQuery } from "../../lib/pageQuery";
import { presetPeriods } from "../../lib/periods";
import type { PagePreload } from "../pagePreloads";
import billableItemListPageRequest, {
  type BillableItemFilterType,
  type BillableItemListPageQuery,
} from "./__generated__/BillableItemListPageQuery.graphql";
import clientListPageRequest, {
  type ClientListPageQuery,
} from "./__generated__/ClientListPageQuery.graphql";
import expenseListPageRequest, {
  type ExpenseListPageQuery,
} from "./__generated__/ExpenseListPageQuery.graphql";
import financeSettingsPageRequest, {
  type FinanceSettingsPageQuery,
} from "./__generated__/FinanceSettingsPageQuery.graphql";
import invoiceDetailPageRequest, {
  type InvoiceDetailPageQuery,
} from "./__generated__/InvoiceDetailPageQuery.graphql";
import invoiceListPageRequest, {
  type InvoiceFilterType,
  type InvoiceListPageQuery,
} from "./__generated__/InvoiceListPageQuery.graphql";
import projectDetailPageRequest, {
  type ProjectDetailPageQuery,
} from "./__generated__/ProjectDetailPageQuery.graphql";
import projectListPageRequest, {
  type ProjectListPageQuery,
} from "./__generated__/ProjectListPageQuery.graphql";
import reportsPageGstRequest, {
  type ReportBasisType,
  type ReportsPageGstQuery,
} from "./__generated__/ReportsPageGstQuery.graphql";
import reportsPageReceivablesRequest, {
  type ReportsPageReceivablesQuery,
} from "./__generated__/ReportsPageReceivablesQuery.graphql";
import instanceBrandsRequest, {
  type useInstanceBrandsQuery,
} from "./__generated__/useInstanceBrandsQuery.graphql";
import vehicleKmSummaryRequest, {
  type VehicleKmSummaryQuery,
} from "./__generated__/VehicleKmSummaryQuery.graphql";
import { billableItemFilterFromParam, invoiceFilterFromParam } from "./filters";

// `store-and-network` for the lists: they are plain lists or paginated
// connections, so a row created or changed elsewhere isn't spliced into a
// cached copy. Coming back to one shows the cached list instantly and then
// refreshes it.

export const invoiceListQuery: PageQuery<
  InvoiceListPageQuery,
  { instanceId: string; filter: InvoiceFilterType; brandId: string | null }
> = {
  request: invoiceListPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, filter, brandId }) => ({
    instanceId,
    filter,
    brandId,
  }),
};

export const invoiceDetailQuery: PageQuery<
  InvoiceDetailPageQuery,
  { id: string }
> = {
  request: invoiceDetailPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ id }) => ({ id }),
};

export const clientListQuery: PageQuery<
  ClientListPageQuery,
  { instanceId: string; includeArchived: boolean }
> = {
  request: clientListPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, includeArchived }) => ({
    instanceId,
    includeArchived,
  }),
};

export const projectListQuery: PageQuery<
  ProjectListPageQuery,
  { instanceId: string; includeArchived: boolean }
> = {
  request: projectListPageRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, includeArchived }) => ({
    instanceId,
    includeArchived,
  }),
};

export const projectDetailQuery: PageQuery<
  ProjectDetailPageQuery,
  { id: string }
> = {
  request: projectDetailPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ id }) => ({ id }),
};

export const billableItemListQuery: PageQuery<
  BillableItemListPageQuery,
  { instanceId: string; slug: string; filter: BillableItemFilterType }
> = {
  request: billableItemListPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ instanceId, slug, filter }) => ({ instanceId, slug, filter }),
};

export const expenseListQuery: PageQuery<
  ExpenseListPageQuery,
  {
    instanceId: string;
    slug: string;
    category: ExpenseCategory | null;
    brandId: string | null;
  }
> = {
  request: expenseListPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ instanceId, slug, category, brandId }) => ({
    instanceId,
    slug,
    category,
    brandId,
  }),
};

export const vehicleKmQuery: PageQuery<
  VehicleKmSummaryQuery,
  { instanceId: string; financialYear: number }
> = {
  request: vehicleKmSummaryRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, financialYear }) => ({ instanceId, financialYear }),
};

/** The financial year whose km total the expenses page shows. */
export function vehicleKmYear(): number {
  return financialYearOf(localToday()) ?? 0;
}

export const instanceBrandsQuery: PageQuery<
  useInstanceBrandsQuery,
  { slug: string }
> = {
  request: instanceBrandsRequest,
  fetchPolicy: "store-or-network",
  variables: ({ slug }) => ({ slug }),
};

export const financeSettingsQuery: PageQuery<
  FinanceSettingsPageQuery,
  { slug: string }
> = {
  request: financeSettingsPageRequest,
  fetchPolicy: "store-or-network",
  variables: ({ slug }) => ({ slug }),
};

interface GstReportInput {
  from: string;
  to: string;
  basis: ReportBasisType;
  brandId: string | null;
}

export const gstReportQuery: PageQuery<
  ReportsPageGstQuery,
  GstReportInput & { instanceId: string }
> = {
  request: reportsPageGstRequest,
  fetchPolicy: "network-only",
  variables: ({ instanceId, from, to, basis, brandId }) => ({
    instanceId,
    from,
    to,
    basis,
    brandId,
  }),
};

/** What the reports page opens on: last quarter, on a cash basis, for the
 * whole business. */
export function initialReport(): GstReportInput {
  const { from, to } = presetPeriods(localToday())[1];
  return { from, to, basis: "CASH", brandId: null };
}

export const receivablesQuery: PageQuery<
  ReportsPageReceivablesQuery,
  { instanceId: string; brandId: string | null }
> = {
  request: reportsPageReceivablesRequest,
  fetchPolicy: "store-and-network",
  variables: ({ instanceId, brandId }) => ({ instanceId, brandId }),
};

export const pagePreloads: readonly PagePreload[] = [
  {
    path: "invoices",
    queries: ({ instance, search }) => [
      toPreload(invoiceListQuery, {
        instanceId: instance.id,
        filter: invoiceFilterFromParam(search.get("filter")).value,
        brandId: search.get("brand"),
      }),
      toPreload(instanceBrandsQuery, { slug: instance.slug }),
    ],
  },
  {
    path: "invoices/:id",
    queries: ({ params }) => [
      toPreload(invoiceDetailQuery, { id: params.id ?? "" }),
    ],
  },
  {
    path: "clients",
    queries: ({ instance }) => [
      toPreload(clientListQuery, {
        instanceId: instance.id,
        includeArchived: false,
      }),
    ],
  },
  {
    path: "projects",
    queries: ({ instance }) => [
      toPreload(projectListQuery, {
        instanceId: instance.id,
        includeArchived: false,
      }),
    ],
  },
  {
    path: "projects/:id",
    queries: ({ params }) => [
      toPreload(projectDetailQuery, { id: params.id ?? "" }),
    ],
  },
  {
    path: "billable-items",
    queries: ({ instance, search }) => [
      toPreload(billableItemListQuery, {
        instanceId: instance.id,
        slug: instance.slug,
        filter: billableItemFilterFromParam(search.get("filter")).value,
      }),
    ],
  },
  {
    path: "expenses",
    queries: ({ instance, search }) => [
      toPreload(expenseListQuery, {
        instanceId: instance.id,
        slug: instance.slug,
        category: expenseCategoryFromParam(search.get("category")),
        brandId: search.get("brand"),
      }),
      toPreload(vehicleKmQuery, {
        instanceId: instance.id,
        financialYear: vehicleKmYear(),
      }),
      toPreload(instanceBrandsQuery, { slug: instance.slug }),
    ],
  },
  {
    path: "reports",
    queries: ({ instance }) => [
      toPreload(gstReportQuery, {
        instanceId: instance.id,
        ...initialReport(),
      }),
      toPreload(receivablesQuery, {
        instanceId: instance.id,
        brandId: initialReport().brandId,
      }),
      toPreload(instanceBrandsQuery, { slug: instance.slug }),
    ],
  },
  {
    path: "finance-settings",
    ownerOnly: true,
    queries: ({ instance }) => [
      toPreload(financeSettingsQuery, { slug: instance.slug }),
    ],
  },
];
