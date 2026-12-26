import { Navigate, Route, Routes } from "react-router";
import { BroadcastPage } from "../broadcast/BroadcastPage";
import { NothingHere } from "../NothingHere";
import { NewTicketPage } from "../tickets/NewTicketPage";
import { TicketListPage } from "../tickets/TicketListPage";
import { TicketThreadPage } from "../tickets/TicketThreadPage";

/** A support instance's pages, relative to `/app/:slug`. */
export default function SupportRoutes() {
  return (
    <Routes>
      <Route path="tickets" element={<Navigate to="open" replace />} />
      <Route
        path="tickets/open"
        element={
          <TicketListPage
            status="OPEN"
            title="Open tickets"
            emptyMessage="No open tickets — the queue is clear."
          />
        }
      />
      <Route
        path="tickets/closed"
        element={
          <TicketListPage
            status="CLOSED"
            title="Closed tickets"
            emptyMessage="No closed tickets yet."
          />
        }
      />
      <Route
        path="tickets/all"
        element={
          <TicketListPage
            status="ALL"
            title="All tickets"
            emptyMessage="No tickets yet."
          />
        }
      />
      <Route
        path="tickets/mine"
        element={
          <TicketListPage
            status="ALL"
            assignedToMe
            title="Assigned to me"
            emptyMessage="Nothing assigned to you right now."
          />
        }
      />
      <Route
        path="tickets/deleted"
        element={
          <TicketListPage
            status="DELETED"
            title="Deleted tickets"
            emptyMessage="No deleted tickets."
          />
        }
      />
      <Route path="tickets/new" element={<NewTicketPage />} />
      <Route path="tickets/:id" element={<TicketThreadPage />} />
      <Route path="broadcast" element={<BroadcastPage />} />
      <Route path="*" element={<NothingHere />} />
    </Routes>
  );
}
