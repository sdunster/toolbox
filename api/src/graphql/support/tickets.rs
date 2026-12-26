//! Tickets, their messages and attachments. See `support::service::tickets`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::account::users::User;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, InstanceId, UserId};
use crate::graphql::instance::Instance;
use crate::graphql::pagination::connection;
use crate::graphql::upload::AttachmentUpload;
use crate::page::TwoWayPageRequest;
use crate::storage::Handler as _;
use crate::support::service::tickets;

use super::delivery::{MessageDeliveryInfo, UndeliverableEmail};
use super::loaders::TicketDeliveriesKey;

/// `ticket.status`, exposed over GraphQL. Also `setTicketStatus`'s argument
/// type — deleting/restoring a ticket is just `setTicketStatus(DELETED)` /
/// `setTicketStatus(OPEN)`, not a separate mutation, since the three states
/// are exactly `TicketStatus`'s three variants.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketStatusType {
    Open,
    Closed,
    Deleted,
}

impl From<db::TicketStatus> for TicketStatusType {
    fn from(s: db::TicketStatus) -> Self {
        match s {
            db::TicketStatus::Open => Self::Open,
            db::TicketStatus::Closed => Self::Closed,
            db::TicketStatus::Deleted => Self::Deleted,
        }
    }
}

impl From<TicketStatusType> for db::TicketStatus {
    fn from(s: TicketStatusType) -> Self {
        match s {
            TicketStatusType::Open => Self::Open,
            TicketStatusType::Closed => Self::Closed,
            TicketStatusType::Deleted => Self::Deleted,
        }
    }
}

/// `tickets(status:)`'s filter — a superset of [`TicketStatusType`] with
/// `ALL` (every non-deleted ticket, the `instance_visible` GSI). `DELETED` is
/// the explicit, owner-only way to reach deleted tickets — enforced in the
/// `tickets` resolver, not by the schema.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketStatusFilterType {
    Open,
    Closed,
    All,
    Deleted,
}

impl TicketStatusFilterType {
    /// The status to list; `None` for every ticket that isn't deleted.
    fn status(self) -> Option<db::TicketStatus> {
        match self {
            Self::Open => Some(db::TicketStatus::Open),
            Self::Closed => Some(db::TicketStatus::Closed),
            Self::All => None,
            Self::Deleted => Some(db::TicketStatus::Deleted),
        }
    }
}

/// `searchTickets`' answer, and how far it can be trusted.
pub struct TicketSearchResult<A: App + HasDb + Send + Sync> {
    tickets: Vec<Ticket<A>>,
    match_count: usize,
    searched_count: usize,
    complete: bool,
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> TicketSearchResult<A> {
    /// The matches, newest activity first: at most 100 of them.
    async fn tickets(&self) -> &[Ticket<A>] {
        &self.tickets
    }

    /// How many tickets matched, including any past the 100 returned.
    async fn match_count(&self) -> usize {
        self.match_count
    }

    /// How many tickets were searched.
    async fn searched_count(&self) -> usize {
        self.searched_count
    }

    /// Whether that was every ticket there is. `false` means older tickets
    /// were not looked at and may match.
    async fn complete(&self) -> bool {
        self.complete
    }
}

/// `ticket_message.kind`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketMessageKindType {
    Inbound,
    Reply,
    Note,
    System,
}

impl From<db::TicketMessageKind> for TicketMessageKindType {
    fn from(k: db::TicketMessageKind) -> Self {
        match k {
            db::TicketMessageKind::Inbound => Self::Inbound,
            db::TicketMessageKind::Reply => Self::Reply,
            db::TicketMessageKind::Note => Self::Note,
            db::TicketMessageKind::System => Self::System,
        }
    }
}

/// One `ticket_message.attachments` entry, exposed over GraphQL. Generic
/// over `A` for the same reason as [`User`]/[`Ticket`] — `downloadUrl`
/// needs `ctx.data_unchecked::<Arc<A>>().storage()` to mint a presigned GET.
///
/// `downloadUrl` is a short-lived presigned S3 GET — resolved fresh on every
/// read, per [`crate::storage::PRESIGN_EXPIRY`], rather than stored, so a
/// link handed to a client is never valid longer than that window.
#[derive(Debug, PartialEq)]
pub struct Attachment<A: App + HasStorage + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Attachment,
}

impl<A: App + HasStorage + Send + Sync> Attachment<A> {
    pub fn new(rec: db::Attachment) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasStorage + Send + Sync> Clone for Attachment<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasStorage + Send + Sync + 'static> Attachment<A> {
    async fn filename(&self) -> &str {
        &self.rec.filename
    }
    async fn content_type(&self) -> &str {
        &self.rec.content_type
    }
    async fn size(&self) -> i64 {
        self.rec.size as i64
    }
    async fn download_url(&self, ctx: &Context<'_>) -> Result<String> {
        let app = ctx.data_unchecked::<Arc<A>>();
        app.storage().presign_get(&self.rec.s3_key).await
    }
}

/// A `ticket_message` row, exposed over GraphQL. Reachable only through
/// [`Ticket::messages`] (never listed independently), which is where the
/// internal-note visibility rule is enforced.
#[derive(Debug, PartialEq)]
pub struct TicketMessage<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::TicketMessage,
}

impl<A: App + HasDb + Send + Sync> TicketMessage<A> {
    pub fn new(rec: db::TicketMessage) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync + 'static> TicketMessage<A> {
    /// This message's `message_delivery` rows (per-recipient delivery and
    /// the message's engagement), from the whole ticket's rows loaded once
    /// per request. Empty for a message we didn't send (`inbound`, `note`)
    /// and for one sent before tracking existed.
    async fn delivery_rows(&self, ctx: &Context<'_>) -> Result<Vec<db::MessageDeliveryRow>> {
        let Some(ses_id) = self
            .rec
            .rfc_message_id
            .as_deref()
            .and_then(db::ses_message_id_from_rfc)
        else {
            return Ok(vec![]);
        };
        if !matches!(
            self.rec.kind,
            db::TicketMessageKind::Reply | db::TicketMessageKind::System
        ) {
            return Ok(vec![]);
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rows = loader
            .load_one(TicketDeliveriesKey(ID(self.rec.ticket_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load deliveries via DataLoader: {}", e))?
            .unwrap_or_default();
        Ok(rows
            .into_iter()
            .filter(|row| match row {
                db::MessageDeliveryRow::Recipient(d) => d.ses_message_id == ses_id,
                db::MessageDeliveryRow::Engagement(e) => e.ses_message_id == ses_id,
            })
            .collect())
    }

    async fn engagement(&self, ctx: &Context<'_>) -> Result<Option<db::MessageEngagement>> {
        Ok(self
            .delivery_rows(ctx)
            .await?
            .into_iter()
            .find_map(|row| match row {
                db::MessageDeliveryRow::Engagement(e) => Some(e),
                db::MessageDeliveryRow::Recipient(_) => None,
            }))
    }
}

impl<A: App + HasDb + Send + Sync> Clone for TicketMessage<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> TicketMessage<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn ticket_id(&self) -> ID {
        ID(self.rec.ticket_id.clone())
    }
    async fn kind(&self) -> TicketMessageKindType {
        self.rec.kind.into()
    }
    async fn author_user_id(&self) -> Option<ID> {
        self.rec.author_user_id.clone().map(ID)
    }
    /// The message's author, for `reply`/`note` messages — `null` for
    /// `inbound`/`system`. Dataloaded (see `graphql::dataloader`): a thread
    /// with several staff replies resolves every author in one `BatchGetItem`,
    /// not one per message.
    async fn author(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let Some(uid) = &self.rec.author_user_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(uid.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load author via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
    async fn from_email(&self) -> Option<&str> {
        self.rec.from_email.as_deref()
    }
    async fn to_emails(&self) -> &[String] {
        &self.rec.to_emails
    }
    async fn cc_emails(&self) -> &[String] {
        &self.rec.cc_emails
    }
    async fn body_text(&self) -> Option<&str> {
        self.rec.body_text.as_deref()
    }
    async fn body_html(&self) -> Option<&str> {
        self.rec.body_html.as_deref()
    }
    async fn rfc_message_id(&self) -> Option<&str> {
        self.rec.rfc_message_id.as_deref()
    }
    /// What the mail provider reported for each recipient of this message —
    /// delivered, delayed, bounced (with the remote server's reason),
    /// rejected or marked as spam — from SES events (`ticket_delivery`).
    /// Empty for a message we didn't send (`inbound`, `note`), for one sent
    /// before tracking existed, and until the first event arrives. Loaded
    /// once per ticket, not per message.
    async fn deliveries(&self, ctx: &Context<'_>) -> Result<Vec<MessageDeliveryInfo>> {
        Ok(self
            .delivery_rows(ctx)
            .await?
            .into_iter()
            .filter_map(|row| match row {
                db::MessageDeliveryRow::Recipient(d) => Some(MessageDeliveryInfo::from(d)),
                db::MessageDeliveryRow::Engagement(_) => None,
            })
            .collect())
    }
    /// When SES first saw this message opened (its tracking pixel loaded),
    /// from SES events (`ticket_delivery`). For the message as a whole, never
    /// a particular recipient: every To/Cc address gets the same copy, so SES
    /// can't say which of them opened it. Approximate either way — some mail
    /// apps load images up front (an "open" nobody read), others block them.
    /// `null` for a message we didn't send, or one not opened yet.
    async fn opened_at(&self, ctx: &Context<'_>) -> Result<Option<i64>> {
        Ok(self
            .engagement(ctx)
            .await?
            .and_then(|e| e.first_opened_at)
            .map(|t| t as i64))
    }
    /// When SES first saw a link in this message followed — for the message
    /// as a whole, like `openedAt`.
    async fn clicked_at(&self, ctx: &Context<'_>) -> Result<Option<i64>> {
        Ok(self
            .engagement(ctx)
            .await?
            .and_then(|e| e.first_clicked_at)
            .map(|t| t as i64))
    }
    async fn in_reply_to(&self) -> Option<&str> {
        self.rec.in_reply_to.as_deref()
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn attachments(&self) -> Vec<Attachment<A>> {
        self.rec
            .attachments
            .iter()
            .cloned()
            .map(Attachment::new)
            .collect()
    }
}

/// A `ticket` row, exposed over GraphQL to its instance's members — and, for
/// exactly the fields resolvable off `self.rec` plus [`Ticket::messages`]'s
/// filtered view, to the requester who opened it (see [`QueryRoot::ticket`]'s
/// doc comment for why a `Requester` principal can reach a `Ticket` at all,
/// given the build plan's "a Requester token can only call submitTicket,
/// never read anything" — this is the one documented exception, needed to
/// give a requester any way to see their own ticket's thread, and it never
/// weakens the internal-note rule).
#[derive(Debug, PartialEq)]
pub struct Ticket<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Ticket,
}

impl<A: App + HasDb + Send + Sync> Ticket<A> {
    pub fn new(rec: db::Ticket) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Ticket<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> Ticket<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn instance_id(&self) -> ID {
        ID(self.rec.instance_id.clone())
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment for why this
    /// matters on a list page (a page of tickets across several instances,
    /// once cross-instance views exist, would otherwise N+1).
    async fn instance(&self, ctx: &Context<'_>) -> Result<Instance<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .map(Instance::new)
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))
    }
    async fn number(&self) -> i64 {
        self.rec.number as i64
    }
    async fn subject(&self) -> &str {
        &self.rec.subject
    }
    async fn status(&self) -> TicketStatusType {
        self.rec.status.into()
    }
    async fn requester_emails(&self) -> &[String] {
        &self.rec.requester_emails
    }
    async fn cc_emails(&self) -> &[String] {
        &self.rec.cc_emails
    }
    /// Which of `requesterEmails`/`ccEmails` Toolbox will not mail, because
    /// SES reported a hard bounce or a spam complaint for them — replies and
    /// notices skip these. Members only (`FORBIDDEN` otherwise): it's for
    /// the agent deciding who to contact, not for a requester's view.
    async fn undeliverable_emails(&self, ctx: &Context<'_>) -> Result<Vec<UndeliverableEmail>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = tickets::undeliverable_emails(&**app, actor(ctx), &self.rec).await?;
        Ok(rows.into_iter().map(UndeliverableEmail::from).collect())
    }
    async fn assignee_user_id(&self) -> Option<ID> {
        self.rec.assignee_user_id.clone().map(ID)
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn assignee(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let Some(uid) = &self.rec.assignee_user_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(uid.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load assignee via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
    async fn last_activity_at(&self) -> i64 {
        self.rec.last_activity_at as i64
    }

    /// Whether any message in this ticket's thread carries an attachment.
    ///
    /// Denormalised onto the ticket precisely so a list row can show a
    /// paperclip without fetching `messages { attachments }` for every row on
    /// the page — that is one extra query per ticket, on the screen agents
    /// spend their day on.
    async fn has_attachments(&self) -> bool {
        self.rec.has_attachments
    }

    /// Every message on this ticket, oldest first — the thread view's data
    /// source. **Internal notes (`kind: NOTE`) are filtered out for anyone
    /// but a member of this ticket's instance** — enforced here, not only in
    /// the web UI, per the build plan's hard requirement that a note must
    /// never be visible to a requester. A caller who is neither a member of
    /// this instance nor the requester who opened this specific ticket gets
    /// `FORBIDDEN`, not a filtered (possibly empty) list — this field must
    /// not become a way to probe whether a ticket id exists.
    async fn messages(&self, ctx: &Context<'_>) -> Result<Vec<TicketMessage<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = tickets::messages(&**app, actor(ctx), &self.rec).await?;
        Ok(rows.into_iter().map(TicketMessage::new).collect())
    }
}

pub(super) struct TicketsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> TicketsQuery<A> {
    /// One of the four ticket listing views, as a Relay connection ordered
    /// newest-activity-first. `status` defaults to `OPEN`; `DELETED` is
    /// owner-only (the explicit way to reach a soft-deleted ticket) —
    /// checked here, not by a static guard, since it depends on the `status`
    /// argument's value. `assignedTo`, when given, takes priority over
    /// `status`'s usual GSI choice and queries `instance_assignee` instead,
    /// narrowed by `status` via a `FilterExpression` when it isn't `ALL` (see
    /// `db::TicketListFilter`'s doc comment).
    ///
    /// **No `search` argument**: filtering a page after reading it would look
    /// like search while silently missing matches outside that page. Use
    /// `searchTickets`, which reads them all and says if it couldn't.
    #[allow(clippy::too_many_arguments)]
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn tickets(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default_with = "TicketStatusFilterType::Open")] status: TicketStatusFilterType,
        assigned_to: Option<ID>,
        after: Option<String>,
        before: Option<String>,
        first: Option<i32>,
        last: Option<i32>,
    ) -> Result<Connection<String, Ticket<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let input = tickets::ListTicketsInput {
            status: status.status(),
            assigned_to: assigned_to.map(|id| id.to_string()),
            page: TwoWayPageRequest {
                first,
                last,
                after,
                before,
            },
        };
        let page = tickets::list(&**app, actor(ctx), instance_id.as_str(), input).await?;
        Ok(connection(page, Ticket::new))
    }

    /// Find tickets by number (`42`, `#42`, `[#acme-42]`), subject, or
    /// requester/CC address. Every word must match, in any order, ignoring
    /// case. **Message text is not searched.** `status` defaults to `ALL`
    /// (every ticket that isn't deleted); `DELETED` is owner-only, like
    /// `tickets`. An instance with more tickets than one search reads has its
    /// most recently active ones searched, and `complete` is then `false`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn search_tickets(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        query: String,
        #[graphql(default_with = "TicketStatusFilterType::All")] status: TicketStatusFilterType,
    ) -> Result<TicketSearchResult<A>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let found = tickets::search(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            &query,
            status.status(),
        )
        .await?;
        Ok(TicketSearchResult {
            tickets: found.tickets.into_iter().map(Ticket::new).collect(),
            match_count: found.match_count,
            searched_count: found.searched_count,
            complete: found.complete,
        })
    }

    /// Fetch a single ticket by id. Reachable by a member of its instance, or
    /// by the `Requester` who opened it (matching `instance_id` *and*
    /// `requester_emails`) — see [`Ticket`]'s doc comment for why a
    /// `Requester` can reach this at all. Anyone else — including a member of
    /// a *different* instance, or a requester who isn't on this ticket —
    /// gets `null`, identically to a nonexistent id, so this can't be used to
    /// probe which ticket ids exist in another instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn ticket(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Ticket<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = tickets::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(row.map(Ticket::new))
    }
}

/// Who to email, and what, to open a ticket with `openTicket`.
#[derive(InputObject)]
pub struct OpenTicketInput {
    /// The ticket's requesters. At least one.
    to: Vec<String>,
    #[graphql(default)]
    cc: Vec<String>,
    subject: String,
    /// Plain text.
    body: String,
    /// Keys from `createNewTicketAttachmentUpload`, at most 10 MB in all.
    #[graphql(default)]
    attachment_keys: Vec<String>,
}

pub struct OpenedTicket<A: App + HasDb + HasStorage + Send + Sync> {
    ticket: Ticket<A>,
    email_sent: bool,
}

/// What `openTicket` opened.
#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> OpenedTicket<A> {
    async fn ticket(&self) -> &Ticket<A> {
        &self.ticket
    }

    /// Whether the email went out.
    async fn email_sent(&self) -> bool {
        self.email_sent
    }
}

pub(super) struct TicketsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> TicketsMutation<A> {
    /// Mint a presigned S3 PUT into `pending/{instance_id}/{nanoid}/{filename}`
    /// for an agent to upload an attachment to, ahead of attaching it to a
    /// reply with `replyToTicket(attachmentKeys:)`. Member-only, using the
    /// same per-ticket authorization as every other ticket mutation (the
    /// `ticketId` argument exists only to derive — and check membership of
    /// — the owning instance; the key itself is instance-scoped, not
    /// ticket-scoped, since the upload happens before any message row
    /// exists to scope it to). The upload is not attached to anything until
    /// `replyToTicket` moves it; an upload that's never attached expires out
    /// of `pending/` on its own (see the build plan's `s3_mail.tf` sketch —
    /// a 1-day lifecycle rule on that prefix).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn create_attachment_upload(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        filename: String,
        content_type: String,
    ) -> Result<AttachmentUpload> {
        let upload = tickets::create_attachment_upload(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            &filename,
            &content_type,
        )
        .await?;
        Ok(AttachmentUpload {
            key: upload.key,
            upload_url: upload.upload_url,
        })
    }

    /// `createAttachmentUpload` for a ticket that isn't open yet, to attach
    /// with `openTicket`. Members of the instance only.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_new_ticket_attachment_upload(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        filename: String,
        content_type: String,
    ) -> Result<AttachmentUpload> {
        let upload = tickets::create_new_ticket_attachment_upload(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &filename,
            &content_type,
        )
        .await?;
        Ok(AttachmentUpload {
            key: upload.key,
            upload_url: upload.upload_url,
        })
    }

    /// **Sends email.** Open a ticket by writing to someone: the email is its
    /// first message (`kind: REPLY`), from the instance's own address and
    /// signed like any reply, and the answers to it go into the ticket, which
    /// is assigned to the caller. Everyone in `to` and `cc` (at most 20)
    /// shares the one ticket. Any member may.
    ///
    /// If the email can't be sent the ticket stays and `emailSent` is
    /// `false`: calling this again would open a second ticket, so send it
    /// again with `replyToTicket`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn open_ticket(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: OpenTicketInput,
    ) -> Result<OpenedTicket<A>> {
        let opened = tickets::open(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            tickets::OpenTicketInput {
                to: input.to,
                cc: input.cc,
                subject: input.subject,
                body: input.body,
                attachment_keys: input.attachment_keys,
            },
        )
        .await?;
        Ok(OpenedTicket {
            ticket: Ticket::new(opened.ticket),
            email_sent: opened.email_sent,
        })
    }

    /// Reply to a ticket as a member (agent/owner): persists the reply
    /// (`kind: REPLY`), bumps the ticket's activity, builds the outbound
    /// RFC 5322 message (`crate::outbound`) and sends it via
    /// `crate::mail::Handler::send_raw`, then stamps the returned message id
    /// onto the row so a further reply — from either side — threads
    /// correctly.
    ///
    /// `attachmentKeys`, when given, are `pending/…` keys returned by prior
    /// `createAttachmentUpload` calls. Each is validated with
    /// `inbound::attachments::is_pending_key_for_instance` against *this*
    /// ticket's instance before being moved into place — a caller cannot
    /// attach an arbitrary S3 key, including another instance's pending
    /// upload, this way. Moved (and the message row's `attachments`
    /// stamped) *before* the send is attempted, so a send failure still
    /// leaves a fully-formed, attachment-bearing row behind — consistent
    /// with the "the row survives" reasoning below. They go with the email, and
    /// are refused before anything is written if they add up to more than 10 MB.
    ///
    /// **On a send failure, this mutation returns `Err` — but the
    /// `ticket_message` row it already created is *not* rolled back.**
    /// What the agent typed is the durable record of what they tried to
    /// say; a transient SES/network failure shouldn't erase it and force a
    /// retype. But the caller must be told delivery didn't happen — a
    /// silent success here would let an agent believe a customer received a
    /// reply that never left the building — so the failure surfaces as a
    /// mutation error rather than a quietly-`null` `rfcMessageId` on an
    /// otherwise-successful response. The persisted-but-unsent row (no
    /// `rfcMessageId`) doubles as the audit trail an operator needs to spot
    /// and retry a failed send. Contrast `submit_ticket`'s acknowledgement
    /// and `set_ticket_status`'s notice, both best-effort: those mutations'
    /// primary effect already succeeded by the time mail is attempted, so a
    /// failure there is logged, not surfaced.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn reply_to_ticket(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        body: String,
        attachment_keys: Option<Vec<String>>,
    ) -> Result<TicketMessage<A>> {
        let keys = attachment_keys.unwrap_or_default();
        let row = tickets::reply(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            &body,
            &keys,
        )
        .await?;
        Ok(TicketMessage::new(row))
    }

    /// Add an internal note to a ticket. Member-only, same per-ticket
    /// authorization as every other ticket mutation. Stored as `kind: NOTE`,
    /// which `Ticket.messages` filters out for anyone but a member of this
    /// ticket's instance — see that field's doc comment. **Never emailed,
    /// now or ever**: this mutation never calls `send_system_notification`
    /// or `mail::Handler::send_raw`, unlike `submit_ticket` (an
    /// acknowledgement), `set_ticket_status` (a close/reopen notice), and
    /// `reply_to_ticket` (the `REPLY` itself) — pinned by
    /// `tests/outbound_mail_dynamodb_local.rs`'s
    /// `internal_note_sends_no_mail`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_internal_note(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        body: String,
    ) -> Result<TicketMessage<A>> {
        let row =
            tickets::add_note(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &body).await?;
        Ok(TicketMessage::new(row))
    }

    /// Change a ticket's status — `OPEN`/`CLOSED`/`DELETED`. Deleting and
    /// restoring a ticket are just this mutation with `DELETED`/`OPEN`: see
    /// `db::TicketUpdateShape::SetStatusAndAssignee`'s doc comment for why
    /// that one variant, not a bespoke delete/restore code path, is what
    /// keeps the three composite marker attributes consistent. A no-op
    /// transition (already at the requested status) still succeeds, returning
    /// the ticket unchanged, rather than erroring — idempotent by design
    /// (and, since it returns before reaching the mail step below, sends no
    /// notice either).
    ///
    /// A close or a reopen (including restoring a deleted ticket) mails
    /// requesters/CCs a brief notice — see `outbound::status_notice_body`.
    /// Deleting one does not: see that function's doc comment. The same
    /// "not into `DELETED`" carve-out applies to the best-effort staff
    /// notice below.
    ///
    /// `quiet: true` ("close quietly" in the web app) suppresses that
    /// customer notice — for a ticket the customer doesn't need to hear about
    /// (spam that isn't worth deleting, a thread that already ended with a
    /// "thanks"). It affects customer mail only: the staff notice is sent
    /// exactly as it would be otherwise.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn set_ticket_status(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        status: TicketStatusType,
        #[graphql(default)] quiet: bool,
    ) -> Result<Ticket<A>> {
        let row = tickets::set_status(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            status.into(),
            quiet,
        )
        .await?;
        Ok(Ticket::new(row))
    }

    /// Assign (or, with `userId: null`, unassign) a ticket. The target user,
    /// when assigning, must themselves be a member of this ticket's
    /// instance — assigning to an outsider would be silently useless (they
    /// could never see it via the "assigned to me" filter, which is itself
    /// instance-scoped). **Sends no customer mail**: which agent owns a
    /// ticket is internal bookkeeping the requester has no reason to be
    /// notified about — see the "Outbound mail" entry in `CLAUDE.md`. It
    /// *does* send a best-effort staff notice, but only to the new and
    /// previous assignee (never the rest of the team) — see
    /// `staff_notify`'s module doc — and only when the assignee actually
    /// changes (a self-assign, or reassigning to the current assignee,
    /// notifies nobody).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn assign_ticket(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        user_id: Option<ID>,
    ) -> Result<Ticket<A>> {
        let assignee = user_id.as_ref().map(|id| id.as_str());
        let row = tickets::assign(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            assignee,
        )
        .await?;
        Ok(Ticket::new(row))
    }

    /// Add a requester (a "To" recipient) to a ticket. **Sends no mail at
    /// all** — customer or staff — see `CLAUDE.md`'s "Outbound mail" and
    /// "Staff notifications" entries; unlike `assignTicket` (which does send
    /// a staff notice), who's on a ticket's requester/CC list is internal
    /// bookkeeping nobody is notified about.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_ticket_requester(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::add_requester(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
                .await?;
        Ok(Ticket::new(row))
    }

    /// Remove a requester from a ticket. Refuses to remove the last one — a
    /// ticket must always have someone to reply to. **Sends no mail at
    /// all** — see [`Self::add_ticket_requester`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_ticket_requester(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::remove_requester(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
                .await?;
        Ok(Ticket::new(row))
    }

    /// Add a CC recipient to a ticket. **Sends no mail at all** — see
    /// [`Self::add_ticket_requester`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_ticket_cc(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::add_cc(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email).await?;
        Ok(Ticket::new(row))
    }

    /// Remove a CC recipient from a ticket. Unlike requesters, CCs may go to
    /// zero — there is no "must keep at least one" rule for them.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_ticket_cc(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row = tickets::remove_cc(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
            .await?;
        Ok(Ticket::new(row))
    }
}
