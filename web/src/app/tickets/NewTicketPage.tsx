import { useId, useState } from "react";
import { graphql, useMutation } from "react-relay";
import { useNavigate } from "react-router";
import type { NewTicketPageMutation } from "./__generated__/NewTicketPageMutation.graphql";
import type { NewTicketPageCreateUploadMutation } from "./__generated__/NewTicketPageCreateUploadMutation.graphql";
import { Button, ButtonLink } from "../../components/ui/Button";
import { FormField } from "../../components/ui/FormField";
import TextInput from "../../components/ui/TextInput";
import { inputBase } from "../../components/ui/inputStyles";
import { invalidRecipients, parseRecipients } from "../../lib/broadcast";
import { relayMutationErrorMessage } from "../../lib/relayMutationError";
import { RequireInstanceKind } from "../RequireInstanceKind";
import { useInstancePaths } from "../SelectedInstanceContext";
import { AttachmentPicker } from "./AttachmentPicker";
import { useAttachments } from "./useAttachments";

function invalidMessage(emails: string[]): string | null {
  const invalid = invalidRecipients(emails);
  return invalid.length > 0
    ? `Not an email address: ${invalid.join(", ")}`
    : null;
}

/**
 * Email someone, as a new ticket their answers go into (`openTicket`). Goes to
 * the ticket afterwards, whether or not the email could be sent: the message
 * there says when it wasn't, and sending it again from here would open a
 * second ticket.
 */
function NewTicketForm({ instanceId }: { instanceId: string }) {
  const id = useId();
  const paths = useInstancePaths();
  const navigate = useNavigate();
  const [toText, setToText] = useState("");
  const [ccText, setCcText] = useState("");
  const [subject, setSubject] = useState("");
  const [body, setBody] = useState("");
  const [error, setError] = useState<string | null>(null);

  const [commitUpload] = useMutation<NewTicketPageCreateUploadMutation>(graphql`
    mutation NewTicketPageCreateUploadMutation(
      $instanceId: ID!
      $filename: String!
      $contentType: String!
    ) {
      createNewTicketAttachmentUpload(
        instanceId: $instanceId
        filename: $filename
        contentType: $contentType
      ) {
        key
        uploadUrl
      }
    }
  `);
  const [commit, isSending] = useMutation<NewTicketPageMutation>(graphql`
    mutation NewTicketPageMutation($instanceId: ID!, $input: OpenTicketInput!) {
      openTicket(instanceId: $instanceId, input: $input) {
        ticket {
          id
        }
      }
    }
  `);

  const files = useAttachments(
    (filename, contentType) =>
      new Promise((resolve, reject) => {
        commitUpload({
          variables: { instanceId, filename, contentType },
          onCompleted: (response) =>
            resolve(response.createNewTicketAttachmentUpload),
          onError: reject,
        });
      }),
  );

  const to = parseRecipients(toText);
  const cc = parseRecipients(ccText);
  const toError = invalidMessage(to);
  const ccError = invalidMessage(cc);
  const canSubmit =
    to.length > 0 &&
    !toError &&
    !ccError &&
    subject.trim().length > 0 &&
    body.trim().length > 0 &&
    files.ready &&
    !isSending;

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!canSubmit) return;
    setError(null);
    commit({
      variables: {
        instanceId,
        input: { to, cc, subject, body, attachmentKeys: files.keys },
      },
      // The lists don't have it yet, so each asks again when next opened.
      updater: (store) => store.invalidateStore(),
      onCompleted: (response) =>
        void navigate(paths.ticket(response.openTicket.ticket.id), {
          replace: true,
        }),
      onError: (err) =>
        setError(
          `${relayMutationErrorMessage(err, "The ticket couldn't be opened.")} Your draft is unchanged.`,
        ),
    });
  }

  return (
    <form
      onSubmit={handleSubmit}
      className="mx-auto flex max-w-3xl flex-col gap-4"
    >
      <div>
        <h1 className="text-xl font-semibold text-ink-strong">New ticket</h1>
        <p className="mt-1 text-sm text-ink-muted">
          Emails someone from this instance&rsquo;s support address and opens a
          ticket, assigned to you, that their replies go into. Everyone on the
          email shares the one ticket.
        </p>
      </div>

      <FormField label="To" htmlFor={`${id}-to`} error={toError}>
        <TextInput
          id={`${id}-to`}
          value={toText}
          onChange={(e) => setToText(e.target.value)}
          placeholder="name@example.com, another@example.com"
          autoComplete="off"
        />
      </FormField>
      <FormField label="Cc (optional)" htmlFor={`${id}-cc`} error={ccError}>
        <TextInput
          id={`${id}-cc`}
          value={ccText}
          onChange={(e) => setCcText(e.target.value)}
          autoComplete="off"
        />
      </FormField>
      <FormField label="Subject" htmlFor={`${id}-subject`}>
        <TextInput
          id={`${id}-subject`}
          value={subject}
          onChange={(e) => setSubject(e.target.value)}
        />
      </FormField>
      <FormField label="Message" htmlFor={`${id}-body`}>
        <textarea
          id={`${id}-body`}
          className={`${inputBase} min-h-48`}
          value={body}
          onChange={(e) => setBody(e.target.value)}
        />
      </FormField>
      <AttachmentPicker files={files} />

      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}

      <div className="flex gap-2">
        <Button type="submit" disabled={!canSubmit}>
          {isSending ? "Sending…" : "Send and open ticket"}
        </Button>
        <ButtonLink to={paths.tickets("open")} variant="secondary">
          Cancel
        </ButtonLink>
      </div>
    </form>
  );
}

/** `/app/:slug/tickets/new`. */
export function NewTicketPage() {
  return (
    <RequireInstanceKind kind="SUPPORT" purpose="open a ticket">
      {(instance) => <NewTicketForm instanceId={instance.id} />}
    </RequireInstanceKind>
  );
}
