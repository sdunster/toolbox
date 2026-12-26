//! The upload slot a ticket attachment and an expense receipt both get.

use async_graphql::SimpleObject;

/// A presigned upload slot for `createAttachmentUpload`: `key` is what the
/// client later passes back in `replyToTicket(attachmentKeys:)`;
/// `uploadUrl` is a short-lived presigned PUT the client uploads the file's
/// bytes to directly (never through this API).
#[derive(SimpleObject)]
pub struct AttachmentUpload {
    pub key: String,
    pub upload_url: String,
}
