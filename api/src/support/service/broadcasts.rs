//! Broadcasts: one announcement emailed to a list, a copy each. CLAUDE.md's
//! "Broadcasts" entry has the rules; the chief one is that **every reply opens
//! a new ticket**, so nothing here gives a broadcast a reply tag, a
//! `ticket_message` row or a `[#slug-n]` subject.
//!
//! **Owners only, never a superuser**, to read as well as to send: it is
//! customer mail, and its replies become tickets.
//!
//! Sending is queued here and done, slowly, by the worker
//! (`crate::broadcast_send`).

use std::collections::HashMap;

use anyhow::{Context as _, Result, anyhow};
use tracing::{info, warn};

use super::support_instance;
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasMail, HasQueue, HasStorage};
use crate::broadcast;
use crate::broadcast_send;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::mail::Handler as _;
use crate::staff_notify;
use crate::storage::Handler as _;
use crate::suppression;

/// Most test addresses one [`send_test`] may mail.
const MAX_TEST_RECIPIENTS: usize = 5;

/// Image types an HTML broadcast may host ([`create_asset_upload`]).
/// No SVG: most mail clients refuse it, and served from the web app's own
/// origin it could run script.
const ASSET_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Largest image [`create_asset_upload`] will presign.
const MAX_ASSET_BYTES: i64 = 5 * 1024 * 1024;

/// A plain-text broadcast to [`send`].
#[derive(Clone, Debug, Default)]
pub struct BroadcastInput {
    pub from_address: String,
    /// Omitted, the instance's own From name.
    pub from_name: Option<String>,
    pub subject: String,
    pub body: String,
    pub recipients: Vec<String>,
}

/// A whole draft, as [`save_draft`] replaces it.
#[derive(Clone, Debug, Default)]
pub struct DraftInput {
    /// The draft to replace; `None` starts a new one.
    pub id: Option<String>,
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: String,
    /// With `html`, its plain-text version; blank derives one.
    pub body: String,
    pub html: Option<String>,
    /// Where each relative image path in `html` was uploaded to.
    pub asset_urls: HashMap<String, String>,
    pub recipients: Vec<String>,
}

/// Where to upload an image (`upload_url`, a presigned PUT) and the permanent
/// public address it will then have (`url`).
#[derive(Clone, Debug)]
pub struct AssetUpload {
    pub upload_url: String,
    pub url: String,
}

/// An instance's broadcasts, newest first: `first` of them, at most 100.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    first: i32,
) -> Result<Vec<db::Broadcast>> {
    who.require_instance_owner(instance_id)?;
    Ok(app
        .db()
        .list_broadcasts(instance_id, first.clamp(0, 100))
        .await?)
}

/// One of an instance's broadcasts; `None` for another instance's.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    id: &str,
) -> Result<Option<db::Broadcast>> {
    who.require_instance_owner(instance_id)?;
    Ok(app
        .db()
        .get_broadcast_consistent(id)
        .await?
        .filter(|b| b.instance_id == instance_id))
}

/// The domains a broadcast from `instance` may be sent from; none for an
/// instance that isn't a support one.
pub async fn from_domains(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance: &db::Instance,
) -> Result<Vec<String>> {
    who.require_instance_owner(&instance.id)?;
    if instance.kind != db::InstanceKind::Support {
        return Ok(Vec::new());
    }
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    Ok(broadcast::instance_mail_domains(&addresses))
}

/// `instance`'s saved From names and addresses, in the order they were added;
/// none for an instance that isn't a support one.
pub fn senders(who: Actor<'_>, instance: &db::Instance) -> Result<Vec<db::BroadcastSender>> {
    who.require_instance_owner(&instance.id)?;
    if instance.kind != db::InstanceKind::Support {
        return Ok(Vec::new());
    }
    Ok(instance.broadcast_senders.clone())
}

/// **Sends customer email that can't be unsent.** Queue a broadcast to every
/// recipient that can be delivered to; it comes back still in progress. All of it
/// is checked first, and one copy built, so a broadcast that could never go out
/// is refused before anything is written. If the first batch can't be queued,
/// this fails and nothing is sent.
pub async fn send(
    app: &(impl HasDb + HasQueue + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: BroadcastInput,
) -> Result<db::Broadcast> {
    let user_id = who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    let no_assets = HashMap::new();
    let valid = broadcast::validate(
        broadcast::BroadcastInput {
            from_address: &input.from_address,
            from_name: input.from_name.as_deref(),
            subject: &input.subject,
            body: &input.body,
            html: None,
            asset_urls: &no_assets,
            recipients: &input.recipients,
        },
        broadcast::Purpose::Send,
        &instance,
        &addresses,
    )?;
    // Build one copy now: a MIME error fails the broadcast here, before
    // anything is queued, rather than failing every batch later. (Copies
    // differ only in their `To:` address.)
    broadcast::build_broadcast_message(&valid, &instance.signature, &valid.recipients[0])?;

    let now = crate::clock::now_sec();
    let rec = db::Broadcast {
        id: crate::dynamodb::new_id(),
        instance_id: instance.id.clone(),
        created_by_user_id: user_id.to_string(),
        created_at: now,
        from_address: valid.from_address.clone(),
        from_name: valid.from_name.clone(),
        reply_to: valid.reply_to.clone(),
        subject: valid.subject.clone(),
        body_text: valid.body.clone(),
        body_html: None,
        draft: false,
        last_test_sent_at: None,
        recipients: with_suppressed(app, &valid.recipients, "sendBroadcast").await,
        send_seq: 0,
        next_batch_at: Some(now),
    };
    app.db().create_broadcast(&rec).await?;
    queue(app, &rec).await?;
    Ok(rec)
}

/// Save a draft, new or replacing one's whole content. **Sends nothing.** Checked
/// like [`send`], except that it may have no recipients yet and images still
/// missing. Clears when it was last tested, since that test no longer shows what
/// would go out. `CONFLICT` if it was sent or deleted in the meantime.
pub async fn save_draft(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: DraftInput,
) -> Result<db::Broadcast> {
    let user_id = who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    let valid = broadcast::validate(
        broadcast::BroadcastInput {
            from_address: &input.from_address,
            from_name: input.from_name.as_deref(),
            subject: &input.subject,
            body: &input.body,
            html: input.html.as_deref(),
            asset_urls: &input.asset_urls,
            recipients: &input.recipients,
        },
        broadcast::Purpose::Draft,
        &instance,
        &addresses,
    )?;
    let existing = match &input.id {
        Some(id) => Some(require_draft(app, &instance, id).await?),
        None => None,
    };
    let rec = db::Broadcast {
        id: existing
            .as_ref()
            .map_or_else(crate::dynamodb::new_id, |b| b.id.clone()),
        instance_id: instance.id.clone(),
        created_by_user_id: existing
            .as_ref()
            .map_or_else(|| user_id.to_string(), |b| b.created_by_user_id.clone()),
        created_at: existing
            .as_ref()
            .map_or_else(crate::clock::now_sec, |b| b.created_at),
        from_address: valid.from_address,
        from_name: valid.from_name,
        reply_to: valid.reply_to,
        subject: valid.subject,
        body_text: valid.body,
        body_html: valid.html,
        draft: true,
        last_test_sent_at: None,
        recipients: valid
            .recipients
            .iter()
            .map(db::BroadcastRecipient::pending)
            .collect(),
        send_seq: 0,
        next_batch_at: None,
    };
    if existing.is_some() {
        if !app.db().update_broadcast_draft(&rec).await? {
            return Err(ApiError::conflict(
                "This draft was sent or deleted while you were editing it",
            )
            .into());
        }
    } else {
        app.db().create_broadcast(&rec).await?;
    }
    Ok(rec)
}

/// **Sends email**, to `to` alone: a copy of a draft as its recipients would get
/// it, marked `[TEST]`, one to each address. None is recorded as a recipient or
/// tracked. A draft with images missing is refused, and so is an address that
/// can't be delivered to. Sending is the whole point, so a send failure is this
/// operation's failure (the addresses before it have been mailed).
pub async fn send_test(
    app: &(impl HasDb + HasMail + Sync),
    who: Writer<'_>,
    instance_id: &str,
    broadcast_id: &str,
    to: &[String],
) -> Result<db::Broadcast> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let mut rec = require_draft(app, &instance, broadcast_id).await?;
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    let valid = validate_draft(&rec, broadcast::Purpose::Test, &instance, &addresses)?;
    let to = broadcast::normalize_recipients(to, &addresses)?;
    if to.len() > MAX_TEST_RECIPIENTS {
        return Err(anyhow!("at most {MAX_TEST_RECIPIENTS} test addresses"));
    }
    suppression::refuse_suppressed(app, &to, &[], "sendBroadcastTest").await?;
    for address in &to {
        let msg = broadcast::build_test_message(&valid, &instance.signature, address)?;
        app.mail()
            .send_raw(&msg.raw, &msg.to, &msg.cc)
            .await
            .with_context(|| format!("sending the test to {address}"))?;
    }
    let now = crate::clock::now_sec();
    if app.db().set_broadcast_test_sent(&rec.id, now).await? {
        rec.last_test_sent_at = Some(now);
    }
    info!(
        broadcast_id = rec.id,
        instance_id = rec.instance_id,
        test_recipients = to.len(),
        "broadcast test sent"
    );
    Ok(rec)
}

/// **Sends customer email that can't be unsent.** Send a draft for real, from here
/// on exactly as [`send`]. Checked again in full first. The draft becomes a sent
/// broadcast in one conditional write, so of two calls the second is `CONFLICT`,
/// never a second send.
pub async fn send_draft(
    app: &(impl HasDb + HasQueue + Sync),
    who: Writer<'_>,
    instance_id: &str,
    broadcast_id: &str,
) -> Result<db::Broadcast> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let mut rec = require_draft(app, &instance, broadcast_id).await?;
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    let valid = validate_draft(&rec, broadcast::Purpose::Send, &instance, &addresses)?;
    // As in `sendBroadcast`: fail on a MIME error now, not in every batch.
    broadcast::build_broadcast_message(&valid, &instance.signature, &valid.recipients[0])?;

    let recipients = with_suppressed(app, &valid.recipients, "sendBroadcastDraft").await;
    let now = crate::clock::now_sec();
    if !app
        .db()
        .start_broadcast_draft(&rec.id, &recipients, now)
        .await?
    {
        return Err(ApiError::conflict("This broadcast has already been sent").into());
    }
    rec.draft = false;
    rec.recipients = recipients;
    rec.created_at = now;
    rec.send_seq = 0;
    rec.next_batch_at = Some(now);
    queue(app, &rec).await?;
    Ok(rec)
}

/// Delete a draft, returning its id. A sent broadcast is a record, so `CONFLICT`.
/// Images uploaded for it stay: they are write-once.
pub async fn delete_draft(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    broadcast_id: &str,
) -> Result<String> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let rec = require_draft(app, &instance, broadcast_id).await?;
    if !app.db().delete_broadcast_draft(&rec.id).await? {
        return Err(ApiError::conflict("This broadcast has already been sent").into());
    }
    Ok(rec.id)
}

/// A presigned upload for one image an HTML broadcast shows. It goes to the
/// **public** assets bucket, served from the web app's origin, and is never
/// deleted, so mail already sent keeps rendering. `size` is signed into the
/// upload, which must match it.
pub async fn create_asset_upload(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    instance_id: &str,
    filename: &str,
    content_type: &str,
    size: i64,
) -> Result<AssetUpload> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let content_type = content_type.trim().to_ascii_lowercase();
    if !ASSET_TYPES.contains(&content_type.as_str()) {
        return Err(anyhow!(
            "{filename}: only PNG, JPEG, GIF and WebP images can be used in a broadcast"
        ));
    }
    if !(1..=MAX_ASSET_BYTES).contains(&size) {
        return Err(anyhow!(
            "{filename}: an image must be at most {} MB",
            MAX_ASSET_BYTES / (1024 * 1024)
        ));
    }
    let name = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let key = format!(
        "email-assets/{}/{}/{}",
        instance.id,
        crate::dynamodb::new_id(),
        crate::storage::sanitize_download_filename(name)
    );
    let upload_url = app
        .storage()
        .presign_put_public_asset(&key, &content_type, size as u64)
        .await?;
    Ok(AssetUpload {
        upload_url,
        url: format!("{}/{key}", staff_notify::app_base_url()),
    })
}

/// Save a From name and address to pick from when drafting. Only a convenience:
/// sending checks the address again. Returns the instance; `CONFLICT` if its list
/// changed meanwhile.
pub async fn add_sender(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    name: &str,
    address: &str,
) -> Result<db::Instance> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    let (name, address) =
        broadcast::validate_sender(name, address, &addresses, &instance.broadcast_senders)?;
    let mut senders = instance.broadcast_senders.clone();
    senders.push(db::BroadcastSender {
        id: crate::dynamodb::new_id(),
        name,
        address,
    });
    save_senders(app, instance, senders).await
}

/// Forget a saved sender. Broadcasts already sent from it are unaffected. Returns
/// the instance, like [`add_sender`].
pub async fn delete_sender(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    sender_id: &str,
) -> Result<db::Instance> {
    who.require_instance_owner(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    let senders: Vec<db::BroadcastSender> = instance
        .broadcast_senders
        .iter()
        .filter(|s| s.id != sender_id)
        .cloned()
        .collect();
    if senders.len() == instance.broadcast_senders.len() {
        return Err(ApiError::not_found("Broadcast sender", sender_id).into());
    }
    save_senders(app, instance, senders).await
}

/// Write `senders` over the list `instance` was read with — `CONFLICT` if it
/// changed in between — and return the instance as it now stands.
async fn save_senders(
    app: &(impl HasDb + Sync),
    mut instance: db::Instance,
    senders: Vec<db::BroadcastSender>,
) -> Result<db::Instance> {
    if !app
        .db()
        .set_broadcast_senders(&instance.id, &instance.broadcast_senders, &senders)
        .await?
    {
        return Err(ApiError::conflict(
            "Saved senders changed while you were editing them — reload and try again",
        )
        .into());
    }
    instance.broadcast_senders = senders;
    Ok(instance)
}

/// A draft of `instance`: `NOT_FOUND` for a missing one and another instance's
/// alike, `CONFLICT` once it has been sent.
async fn require_draft(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    broadcast_id: &str,
) -> Result<db::Broadcast> {
    let rec = app
        .db()
        .get_broadcast_consistent(broadcast_id)
        .await?
        .filter(|b| b.instance_id == instance.id)
        .ok_or_else(|| ApiError::not_found("Broadcast", broadcast_id))?;
    if !rec.draft {
        return Err(ApiError::conflict("This broadcast has already been sent").into());
    }
    Ok(rec)
}

/// Re-validate a stored draft for `purpose`, against the instance as it is now
/// (its domains may have changed since the draft was saved).
fn validate_draft(
    rec: &db::Broadcast,
    purpose: broadcast::Purpose,
    instance: &db::Instance,
    addresses: &[db::InboundAddress],
) -> Result<broadcast::ValidBroadcast> {
    let recipients: Vec<String> = rec.recipients.iter().map(|r| r.email.clone()).collect();
    let no_assets = HashMap::new();
    broadcast::validate(
        broadcast::BroadcastInput {
            from_address: &rec.from_address,
            from_name: Some(&rec.from_name),
            subject: &rec.subject,
            body: &rec.body_text,
            html: rec.body_html.as_deref(),
            asset_urls: &no_assets,
            recipients: &recipients,
        },
        purpose,
        instance,
        addresses,
    )
}

/// Every recipient `pending`, except an address on the suppression list, which is
/// recorded `suppressed` and never sent. Fails open (`crate::suppression`). Each
/// batch checks again before it sends.
async fn with_suppressed(
    app: &(impl HasDb + Sync),
    emails: &[String],
    context: &str,
) -> Vec<db::BroadcastRecipient> {
    let suppressed: HashMap<String, String> = suppression::find_suppressed(app, emails, context)
        .await
        .into_iter()
        .map(|s| (s.email.clone(), suppression::describe(&s)))
        .collect();
    emails
        .iter()
        .map(|email| match suppressed.get(email) {
            Some(why) => db::BroadcastRecipient {
                send_status: db::BroadcastSendStatus::Suppressed,
                error: Some(why.clone()),
                ..db::BroadcastRecipient::pending(email)
            },
            None => db::BroadcastRecipient::pending(email),
        })
        .collect()
}

/// Queue a written broadcast's first batch. If that fails, every pending
/// recipient is recorded `failed`, the broadcast is finished, and this fails:
/// nothing has been sent.
async fn queue(app: &(impl HasDb + HasQueue + Sync), rec: &db::Broadcast) -> Result<()> {
    if let Err(e) = broadcast_send::start(app, &rec.id).await {
        warn!(broadcast_id = rec.id, "could not queue broadcast: {e:#}");
        broadcast_send::fail_pending(app, rec, "the broadcast could not be queued").await;
        if let Err(e) = app.db().set_broadcast_progress(&rec.id, 0, None).await {
            warn!(
                broadcast_id = rec.id,
                "could not finish failed broadcast: {e:#}"
            );
        }
        return Err(anyhow!(
            "the broadcast could not be queued for sending; nothing was sent"
        ));
    }
    info!(
        broadcast_id = rec.id,
        instance_id = rec.instance_id,
        recipients = rec.recipients.len(),
        "broadcast queued"
    );
    Ok(())
}
