import { Route, Routes } from "react-router";
import { NothingHere } from "../NothingHere";
import { HouseholdExplorePage } from "./HouseholdExplorePage";
import { HouseholdHoldingPage } from "./HouseholdHoldingPage";
import { HouseholdInvestmentsPage } from "./HouseholdInvestmentsPage";
import { HouseholdPage } from "./HouseholdPage";
import { HouseholdReviewPage } from "./HouseholdReviewPage";
import { HouseholdTransactionPage } from "./HouseholdTransactionPage";
import { HouseholdTransactionsPage } from "./HouseholdTransactionsPage";

/** A household instance's pages, relative to `/app/:slug`. */
export default function HouseholdRoutes() {
  return (
    <Routes>
      <Route path="household" element={<HouseholdPage />} />
      <Route path="household/review" element={<HouseholdReviewPage />} />
      <Route path="household/explore" element={<HouseholdExplorePage />} />
      <Route
        path="household/transactions"
        element={<HouseholdTransactionsPage />}
      />
      <Route
        path="household/txn/:txnId"
        element={<HouseholdTransactionPage />}
      />
      <Route
        path="household/investments"
        element={<HouseholdInvestmentsPage />}
      />
      <Route
        path="household/investments/:holdingId"
        element={<HouseholdHoldingPage />}
      />
      <Route path="*" element={<NothingHere />} />
    </Routes>
  );
}
