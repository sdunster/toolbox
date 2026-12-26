//! Broadcasts, their drafts and saved senders. See
//! `support::service::broadcasts`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::account::users::User;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, UserId};
use crate::graphql::instance::Instance;
use crate::support::service::broadcasts;

use super::delivery::DeliveryStatusType;

/// A saved broadcast sender — see `db::BroadcastSender`.
#[derive(SimpleObject, Clone, Debug, PartialEq, Eq)]
pub struct BroadcastSender {
    pub id: ID,
    pub name: String,
    pub address: String,
}

impl From<db::BroadcastSender> for BroadcastSender {
    fn from(s: db::BroadcastSender) -> Self {
        Self {
            id: ID(s.id),
            name: s.name,
            address: s.address,
        }
    }
}

/// `sendBroadcast`'s argument. `fromName` defaults to the instance's own
/// from-name. See `broadcast::validate` for every rule.
#[derive(InputObject, Clone, Debug)]
pub struct SendBroadcastInput {
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: String,
    pub body: String,
    pub recipients: Vec<String>,
}

/// `saveBroadcastDraft`'s argument: the whole draft, every time (a full
/// replace, like `updateFinanceSettings`). `id` absent creates a new
/// draft. `html` absent makes it a plain-text broadcast; with `html`,
/// `body` is the optional plain-text version (blank derives one). See
/// `broadcast::validate` and `broadcast_html::process`.
#[derive(InputObject, Clone, Debug)]
pub struct SaveBroadcastDraftInput {
    pub id: Option<ID>,
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: String,
    #[graphql(default)]
    pub body: String,
    pub html: Option<String>,
    /// Uploaded images for the HTML's relative references
    /// (`createBroadcastAssetUpload`), applied by rewriting them to `url`.
    #[graphql(default)]
    pub asset_urls: Vec<BroadcastAssetUrlInput>,
    #[graphql(default)]
    pub recipients: Vec<String>,
}

impl From<SendBroadcastInput> for broadcasts::BroadcastInput {
    fn from(i: SendBroadcastInput) -> Self {
        Self {
            from_address: i.from_address,
            from_name: i.from_name,
            subject: i.subject,
            body: i.body,
            recipients: i.recipients,
        }
    }
}

impl From<SaveBroadcastDraftInput> for broadcasts::DraftInput {
    fn from(i: SaveBroadcastDraftInput) -> Self {
        Self {
            id: i.id.map(|id| id.to_string()),
            from_address: i.from_address,
            from_name: i.from_name,
            subject: i.subject,
            body: i.body,
            html: i.html,
            asset_urls: i.asset_urls.into_iter().map(|a| (a.path, a.url)).collect(),
            recipients: i.recipients,
        }
    }
}

/// One relative image path in a draft's HTML (`images/logo.png`) and the
/// public URL its file was uploaded to.
#[derive(InputObject, Clone, Debug)]
pub struct BroadcastAssetUrlInput {
    pub path: String,
    pub url: String,
}

/// `BroadcastRecipient.sendStatus` — see `db::BroadcastSendStatus`.
#[derive(Enum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum BroadcastSendStatusType {
    Pending,
    Sending,
    Sent,
    Failed,
    Suppressed,
}

impl From<db::BroadcastSendStatus> for BroadcastSendStatusType {
    fn from(s: db::BroadcastSendStatus) -> Self {
        match s {
            db::BroadcastSendStatus::Pending => Self::Pending,
            db::BroadcastSendStatus::Sending => Self::Sending,
            db::BroadcastSendStatus::Sent => Self::Sent,
            db::BroadcastSendStatus::Failed => Self::Failed,
            db::BroadcastSendStatus::Suppressed => Self::Suppressed,
        }
    }
}

/// One recipient of a broadcast: what happened when it was sent
/// (`sendStatus`/`error`), and what SES reported afterwards
/// (`deliveryStatus`/`deliveryDetail`, `null` until an event arrives — see
/// `broadcast_events`).
#[derive(SimpleObject, Clone, Debug, PartialEq)]
#[graphql(name = "BroadcastRecipient")]
pub struct BroadcastRecipientInfo {
    pub email: String,
    pub send_status: BroadcastSendStatusType,
    pub error: Option<String>,
    pub delivery_status: Option<DeliveryStatusType>,
    pub delivery_detail: Option<String>,
    pub delivery_updated_at: Option<i64>,
    /// When SES first saw this copy opened (its tracking pixel loaded) —
    /// approximate: some mail apps load images up front, others block them.
    pub opened_at: Option<i64>,
    /// When SES first saw a link in this copy followed.
    pub clicked_at: Option<i64>,
}

impl From<db::BroadcastRecipient> for BroadcastRecipientInfo {
    fn from(r: db::BroadcastRecipient) -> Self {
        Self {
            email: r.email,
            send_status: r.send_status.into(),
            error: r.error,
            delivery_status: r.delivery_status.map(Into::into),
            delivery_detail: r.delivery_detail,
            delivery_updated_at: r.delivery_updated_at.map(|t| t as i64),
            opened_at: r.first_opened_at.map(|t| t as i64),
            clicked_at: r.first_clicked_at.map(|t| t as i64),
        }
    }
}

/// A `broadcast` row — see CLAUDE.md's "Broadcasts" entry. Reached only
/// through owner-guarded fields (`Instance.broadcasts`, `sendBroadcast`).
#[derive(Debug, PartialEq)]
pub struct Broadcast<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Broadcast,
}

impl<A: App + HasDb + Send + Sync> Broadcast<A> {
    pub fn new(rec: db::Broadcast) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }

    fn count(&self, f: impl Fn(&db::BroadcastRecipient) -> bool) -> i32 {
        self.rec.recipients.iter().filter(|r| f(r)).count() as i32
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Broadcast<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Broadcast<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn from_address(&self) -> &str {
        &self.rec.from_address
    }
    /// Named `sender_name`, not `from_name` — see `Instance.fromName`'s
    /// comment for the async-graphql quirk.
    #[graphql(name = "fromName")]
    async fn sender_name(&self) -> &str {
        &self.rec.from_name
    }
    async fn reply_to(&self) -> &str {
        &self.rec.reply_to
    }
    async fn subject(&self) -> &str {
        &self.rec.subject
    }
    /// The plain-text body — for an HTML broadcast, its own plain-text
    /// version, empty when it uses one derived from the HTML.
    async fn body(&self) -> &str {
        &self.rec.body_text
    }
    /// An HTML broadcast's body as it is (or will be) sent: sanitized, with
    /// every uploaded image at its hosted URL (`broadcast_html::process`).
    /// `null` for a plain-text broadcast. Render it only somewhere it can't
    /// run as the viewer — the web app uses a sandboxed `<iframe>`.
    async fn html(&self) -> Option<&str> {
        self.rec.body_html.as_deref()
    }
    /// Relative images in `html` with no uploaded file yet. A draft with any
    /// can't be test-sent or sent.
    async fn missing_assets(&self) -> Vec<String> {
        self.rec
            .body_html
            .as_deref()
            .map(crate::broadcast_html::missing_assets)
            .unwrap_or_default()
    }
    /// Saved but not sent (`saveBroadcastDraft`) — nothing is queued until
    /// `sendBroadcastDraft`.
    async fn is_draft(&self) -> bool {
        self.rec.draft
    }
    /// When a test copy of this version of the draft was last sent
    /// (`sendBroadcastTest`); `null` if never, or if it was edited since.
    async fn last_test_sent_at(&self) -> Option<i64> {
        self.rec.last_test_sent_at.map(|t| t as i64)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn recipients(&self) -> Vec<BroadcastRecipientInfo> {
        self.rec
            .recipients
            .iter()
            .cloned()
            .map(BroadcastRecipientInfo::from)
            .collect()
    }
    async fn recipient_count(&self) -> i32 {
        self.rec.recipients.len() as i32
    }
    /// Still sending: more batches are queued. The worker sends
    /// `broadcast::BATCH_SIZE` recipients every
    /// `broadcast::BATCH_INTERVAL_SECS` — see `crate::broadcast_send`.
    async fn in_progress(&self) -> bool {
        self.rec.in_progress()
    }
    /// Waiting for a later batch.
    async fn pending_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Pending)
    }
    /// When the next batch is due (epoch seconds); `null` once done.
    async fn next_batch_at(&self) -> Option<i64> {
        self.rec.next_batch_at.map(|t| t as i64)
    }
    /// When the last pending recipient is expected to be sent (epoch
    /// seconds), at the current pace; `null` once done.
    async fn estimated_finish_at(&self) -> Option<i64> {
        let pending = self
            .rec
            .recipients
            .iter()
            .filter(|r| r.send_status == db::BroadcastSendStatus::Pending)
            .count();
        self.rec
            .next_batch_at
            .map(|at| (at + crate::broadcast_send::estimated_duration_secs(pending)) as i64)
    }
    async fn sent_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Sent)
    }
    async fn failed_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Failed)
    }
    /// Skipped because the address is on the suppression list.
    async fn suppressed_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Suppressed)
    }
    async fn delivered_count(&self) -> i32 {
        self.count(|r| r.delivery_status == Some(db::DeliveryStatus::Delivered))
    }
    /// Bounced or rejected — either way, it never arrived.
    async fn bounced_count(&self) -> i32 {
        self.count(|r| {
            matches!(
                r.delivery_status,
                Some(db::DeliveryStatus::Bounced | db::DeliveryStatus::Rejected)
            )
        })
    }
    async fn complained_count(&self) -> i32 {
        self.count(|r| r.delivery_status == Some(db::DeliveryStatus::Complained))
    }
    /// Recipients whose copy SES saw opened — approximate, see
    /// `BroadcastRecipient.openedAt`.
    async fn opened_count(&self) -> i32 {
        self.count(|r| r.first_opened_at.is_some())
    }
    async fn clicked_count(&self) -> i32 {
        self.count(|r| r.first_clicked_at.is_some())
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn created_by(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(self.rec.created_by_user_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load createdBy via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
}

/// `createBroadcastAssetUpload`'s result: PUT the file's bytes to
/// `uploadUrl` (with the same `Content-Type`, and exactly the declared
/// size), then reference it as `url` — its permanent public address.
#[derive(SimpleObject)]
struct BroadcastAssetUpload {
    upload_url: String,
    url: String,
}

pub(super) struct BroadcastsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    BroadcastsMutation<A>
{
    /// Send a broadcast email from a support instance: one copy per
    /// recipient, each addressed to that recipient alone, from an address on
    /// one of the instance's own domains. **Sends customer email that cannot
    /// be unsent.** See CLAUDE.md's "Broadcasts" entry and `crate::broadcast`
    /// for the rules, chiefly: a reply opens a *new* ticket for its sender —
    /// one per reply, never a shared one — because a broadcast carries no
    /// reply tag, no stored Message-ID and no `[#slug-n]` subject.
    ///
    /// **Owner-only — not superuser.** Mass mail from an instance's domain is
    /// both a reputation risk (owner, like `addInboundAddress`) and customer
    /// communication whose replies become tickets (the ticket side of the
    /// superuser boundary). A finance, deleted or missing instance is
    /// `NOT_FOUND`, per the kind-isolation rule.
    ///
    /// **Queues, doesn't send.** Everything is validated (and one copy
    /// test-built) here; suppressed addresses (`crate::suppression`) are recorded
    /// `SUPPRESSED`; the row is written with every other recipient `PENDING`
    /// and the first batch is queued for the worker, which sends
    /// `broadcast::BATCH_SIZE` recipients every `broadcast::BATCH_INTERVAL_SECS`
    /// (`crate::broadcast_send`). The result comes back `inProgress`. If the
    /// batch can't be queued, the pending recipients are recorded `FAILED`
    /// and the mutation fails — nothing has been sent.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: SendBroadcastInput,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Save a broadcast draft — create one (`input.id` absent) or replace
    /// one's content. **Sends nothing.** A draft is how an HTML broadcast is
    /// built up: paste or upload the HTML, upload each image it reports
    /// missing (`createBroadcastAssetUpload`, then save again with
    /// `assetUrls`), send yourself a test (`sendBroadcastTest`), and only
    /// then send it (`sendBroadcastDraft`). See CLAUDE.md's "Broadcasts".
    ///
    /// Validated like `sendBroadcast` (`broadcast::validate` with
    /// `Purpose::Draft`), except the recipient list may be empty and images
    /// may be missing — `Broadcast.missingAssets` lists them. Saving clears
    /// `lastTestSentAt`: that test no longer shows what would go out. Same
    /// owner-only guard and `NOT_FOUND` posture as `sendBroadcast`; a draft
    /// sent in the meantime is `CONFLICT`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn save_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: SaveBroadcastDraftInput,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::save_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Send a test copy of a saved draft to `to` (at most 5 addresses, the
    /// owner's own, typically) — built exactly as the real copies will be,
    /// subject prefixed `[TEST]`. **Sends email**, but only to `to`: never
    /// to the draft's recipients, never recorded as one of them, and not
    /// tagged for delivery tracking. A draft with missing images is refused,
    /// and so is a suppressed test address (`CONFLICT`, naming it — pick
    /// another). Sending is this mutation's whole effect, so a send failure
    /// fails it. Records `lastTestSentAt`. Same guard and posture as
    /// `saveBroadcastDraft`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast_test(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
        to: Vec<String>,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send_test(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
            &to,
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Send a saved draft for real: the same as `sendBroadcast` from here
    /// on (one copy per recipient, queued and sent in paced batches, a
    /// reply opens a new ticket). **Sends customer email that cannot be
    /// unsent.** Re-validated in full first (`Purpose::Send`: at least one
    /// recipient, no missing image). The draft turns into the sent
    /// broadcast in one conditional write, so a second call — a double
    /// click — is `CONFLICT`, never a second send. Same guard and posture as
    /// `saveBroadcastDraft`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Delete a draft broadcast. A sent broadcast is a record and can't be
    /// deleted (`CONFLICT`). Same guard and posture as `saveBroadcastDraft`.
    /// Its uploaded images stay where they are — they're write-once.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn delete_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
    ) -> Result<ID> {
        let id = broadcasts::delete_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
        )
        .await?;
        Ok(ID(id))
    }

    /// Presign an upload of one image an HTML broadcast shows. The file goes
    /// to the **public** email-assets bucket under
    /// `email-assets/{instance_id}/{random}/{filename}` and is served from the
    /// web app's own origin at `url` — permanently: assets are write-once and
    /// never deleted, so mail already sent keeps rendering. PNG, JPEG, GIF or
    /// WebP, at most 5 MB (`size` is signed into the upload, which must match
    /// it). Same owner-only guard and `NOT_FOUND` posture as `sendBroadcast`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn create_broadcast_asset_upload(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        filename: String,
        content_type: String,
        size: i64,
    ) -> Result<BroadcastAssetUpload> {
        let upload = broadcasts::create_asset_upload(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &filename,
            &content_type,
            size,
        )
        .await?;
        Ok(BroadcastAssetUpload {
            upload_url: upload.upload_url,
            url: upload.url,
        })
    }

    /// Save a From name + address to pick from when drafting a broadcast
    /// (`Instance.broadcastSenders`), e.g. `SES Activity Updates
    /// <updates@seslogin.com>`. Sends nothing. The address must pass the
    /// same check `sendBroadcast` applies to a From address
    /// (`broadcast::validate_sender`); `sendBroadcast` still re-checks it at
    /// send time, so a sender whose domain is later removed is refused then
    /// rather than trusted. Returns the instance, so a client's cached
    /// `broadcastSenders` updates in place.
    ///
    /// Owner-only — not superuser — like `sendBroadcast`, the only thing a
    /// sender is for. A finance, deleted or missing instance is
    /// `NOT_FOUND`; a concurrent change to the list is `CONFLICT`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn add_broadcast_sender(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
        address: String,
    ) -> Result<Instance<A>> {
        let row = broadcasts::add_sender(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
            &address,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Remove a saved broadcast sender. Same guard and `NOT_FOUND`/`CONFLICT`
    /// posture as `addBroadcastSender`; an unknown `senderId` is `NOT_FOUND`.
    /// Past broadcasts are unaffected — each one stores the From it was
    /// actually sent with.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn delete_broadcast_sender(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        sender_id: ID,
    ) -> Result<Instance<A>> {
        let row = broadcasts::delete_sender(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            sender_id.as_str(),
        )
        .await?;
        Ok(Instance::new(row))
    }
}
