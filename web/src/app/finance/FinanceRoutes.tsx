import { Route, Routes } from "react-router";
import { NothingHere } from "../NothingHere";
import { BillableItemListPage } from "./BillableItemListPage";
import { ClientListPage } from "./ClientListPage";
import { ExpenseListPage } from "./ExpenseListPage";
import { FinanceSettingsPage } from "./FinanceSettingsPage";
import { InvoiceDetailPage } from "./InvoiceDetailPage";
import { InvoiceListPage } from "./InvoiceListPage";
import { ProjectDetailPage } from "./ProjectDetailPage";
import { ProjectListPage } from "./ProjectListPage";
import { ReportsPage } from "./ReportsPage";

/** A finance instance's pages, relative to `/app/:slug`. */
export default function FinanceRoutes() {
  return (
    <Routes>
      <Route path="invoices" element={<InvoiceListPage />} />
      <Route path="invoices/:id" element={<InvoiceDetailPage />} />
      <Route path="clients" element={<ClientListPage />} />
      <Route path="projects" element={<ProjectListPage />} />
      <Route path="projects/:id" element={<ProjectDetailPage />} />
      <Route path="billable-items" element={<BillableItemListPage />} />
      <Route path="expenses" element={<ExpenseListPage />} />
      <Route path="reports" element={<ReportsPage />} />
      <Route path="finance-settings" element={<FinanceSettingsPage />} />
      <Route path="*" element={<NothingHere />} />
    </Routes>
  );
}
