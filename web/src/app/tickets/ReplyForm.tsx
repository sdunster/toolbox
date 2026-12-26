import { useState } from "react";
import { graphql, useMutation } from "react-relay";
import type { RecordSourceSelectorProxy } from "relay-runtime";
import type { ReplyFormMutation } from "./__generated__/ReplyFormMutation.graphql";
import type { ReplyFormCreateUploadMutation } from "./__generated__/ReplyFormCreateUploadMutation.graphql";
import { Button } from "../../components/ui/Button";
import { AttachmentPicker } from "./AttachmentPicker";
import { useAttachments } from "./useAttachments";
import {
  relayMutationErrorCode,
  relayMutationErrorMessage,
} from "../../lib/relayMutationError";

/**
 * Reply to the customer. Always sends mail (`replyToTicket`'s primary
 * effect) — see `NoteForm` for the internal-note counterpart, deliberately
 * a *separate* component/box rather than a toggle on this one, per the
 * build plan.
 *
 * The result (a persisted `TicketMessage`, possibly without a
 * `rfcMessageId` if the send failed) isn't predictable ahead of time, so
 * this has no `optimisticResponse` — only an explicit `updater` that
 * appends the real response onto `ticket.messages`, which is a plain list
 * field (not a Relay connection), so `@appendEdge` doesn't apply here; this
 * is the "explicit record update" the build plan calls out as the
 * alternative.
 */
export function ReplyForm({ ticketId }: { ticketId: string }) {
  const [body, setBody] = useState("");
  const [error, setError] = useState<string | null>(null);

  const [commitUpload] = useMutation<ReplyFormCreateUploadMutation>(graphql`
    mutation ReplyFormCreateUploadMutation(
      $ticketId: ID!
      $filename: String!
      $contentType: String!
    ) {
      createAttachmentUpload(
        ticketId: $ticketId
        filename: $filename
        contentType: $contentType
      ) {
        key
        uploadUrl
      }
    }
  `);

  const [commitReply, isReplying] = useMutation<ReplyFormMutation>(graphql`
    mutation ReplyFormMutation(
      $ticketId: ID!
      $body: String!
      $attachmentKeys: [String!]
    ) {
      replyToTicket(
        ticketId: $ticketId
        body: $body
        attachmentKeys: $attachmentKeys
      ) {
        id
        ...MessageItem_message
      }
    }
  `);

  const files = useAttachments(
    (filename, contentType) =>
      new Promise((resolve, reject) => {
        commitUpload({
          variables: { ticketId, filename, contentType },
          onCompleted: (response) => resolve(response.createAttachmentUpload),
          onError: reject,
        });
      }),
  );

  const canSubmit = body.trim().length > 0 && files.ready && !isReplying;

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!canSubmit) return;
    setError(null);

    const updater = (store: RecordSourceSelectorProxy) => {
      const ticketRecord = store.get(ticketId);
      const newMessage = store.getRootField("replyToTicket");
      if (!ticketRecord || !newMessage) return;
      const existing = ticketRecord.getLinkedRecords("messages") ?? [];
      ticketRecord.setLinkedRecords([...existing, newMessage], "messages");
    };

    commitReply({
      variables: { ticketId, body, attachmentKeys: files.keys },
      updater,
      onCompleted: () => {
        setBody("");
        files.clear();
      },
      // CONFLICT is the API refusing a reply nobody could receive (every
      // recipient is undeliverable — see `replyToTicket`): its message names
      // them, which is what the agent needs. Anything else stays generic.
      onError: (err) =>
        setError(
          relayMutationErrorCode(err) === "CONFLICT"
            ? `${relayMutationErrorMessage(err, "Reply refused.")} Your draft is unchanged.`
            : "Failed to send reply. Your draft is unchanged — try again.",
        ),
    });
  }

  return (
    <form
      onSubmit={handleSubmit}
      className="flex flex-col gap-3 rounded-lg border border-line bg-surface p-4"
    >
      <h3 className="text-sm font-semibold text-ink-strong">
        Reply to customer
      </h3>
      <textarea
        aria-label="Reply to customer"
        className="min-h-28 w-full rounded-md border border-line bg-surface px-3 py-2 text-sm text-ink focus:border-accent focus:ring-2 focus:ring-accent/25 focus:outline-none"
        placeholder="Write a reply — this will be emailed to the requester and CCs."
        value={body}
        onChange={(e) => setBody(e.target.value)}
      />

      <AttachmentPicker files={files} />

      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}

      <Button type="submit" disabled={!canSubmit} className="self-start">
        {isReplying ? "Sending…" : "Send reply"}
      </Button>
    </form>
  );
}
