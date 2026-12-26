//! Opening a ticket: from the public submit form, whose sender first proves
//! their address with an emailed code, or by another service holding one of
//! the instance's integration tokens.

use anyhow::{Result, anyhow};
use tracing::{info, warn};

use super::{notices, one, require_text, support_instance};
use crate::access::{ApiToken, Requester, Writer};
use crate::app::{App, HasDb, HasMail};
use crate::auth;
use crate::db;
use crate::db::prelude::*;
use crate::mail::Handler as _;
use crate::outbound;
use crate::recipients::normalize_verified_recipients;
use crate::staff_notify::{self, Performer, StaffEvent};

/// A ticket to open with [`submit_verified`].
#[derive(Clone, Debug, Default)]
pub struct VerifiedTicketInput {
    pub subject: String,
    pub body: String,
    /// Its requesters; the first one is taken as who wrote `body`.
    pub to: Vec<String>,
    pub cc: Vec<String>,
}

/// A ticket opened with an integration token, and the `[#slug-n]` its emails'
/// subjects carry.
#[derive(Clone, Debug)]
pub struct VerifiedTicket {
    pub ticket: db::Ticket,
    pub subject_tag: String,
}

/// Every instance with public submission on. **Takes no caller**: it is how
/// an anonymous visitor finds who accepts tickets. So an interface must show
/// no more of each than its name and slug.
pub async fn public_instances(app: &(impl HasDb + Sync)) -> Result<Vec<db::Instance>> {
    let mut instances = app.db().list_instances().await?;
    instances.retain(accepts_public_tickets);
    Ok(instances)
}

fn accepts_public_tickets(i: &db::Instance) -> bool {
    i.public_submission_enabled && !i.deleted && i.kind == db::InstanceKind::Support
}

/// Email a code that proves `email` is the caller's, to open a ticket in the
/// public instance `slug` names. **Takes no caller**, being for someone with no
/// credential, and **returns nothing whatever happened**: a failed Turnstile
/// challenge, an unknown slug, an instance not open to the public, the rate limit
/// and a failed send are only logged, so none can be told from success.
///
/// The code is kept under `auth::SUBMIT_CODE_STATE_KIND`, never with the login
/// codes; that constant's doc comment says why it matters.
pub async fn request_code(
    app: &(impl HasDb + HasMail + Sync),
    slug: &str,
    email: &str,
    turnstile_token: Option<&str>,
    remote_ip: Option<&str>,
) {
    match crate::turnstile::verify(turnstile_token, remote_ip).await {
        Ok(true) => {}
        Ok(false) => {
            info!("Turnstile challenge failed for request_submit_code");
            return;
        }
        Err(e) => {
            warn!("Turnstile error in request_submit_code: {:#}", e);
            return;
        }
    }

    let instance_id = match app.db().get_instance_id_by_slug(slug).await {
        Ok(Some(id)) => id,
        Ok(None) => return,
        Err(e) => {
            warn!("DB error resolving slug in request_submit_code: {:#}", e);
            return;
        }
    };

    let instance = match app.db().get_instances(&[&instance_id]).await {
        Ok(rows) => match one(rows) {
            Some(i) if accepts_public_tickets(&i) => i,
            _ => {
                info!(
                    "request_submit_code: instance not public or missing id={}",
                    instance_id
                );
                return;
            }
        },
        Err(e) => {
            warn!("DB error fetching instance in request_submit_code: {:#}", e);
            return;
        }
    };

    let now = crate::clock::now_sec();
    let state_id = auth::submit_code_state_id(&instance_id, email);

    // Rate limit: at most one code per LOGIN_CODE_RATE_LIMIT_S per
    // (instance, email) — same window as the login-code flow.
    let existing = match app.db().get_ephemeral_state(&state_id).await {
        Ok(existing) => existing,
        Err(e) => {
            warn!("DB error in request_submit_code: {:#}", e);
            return;
        }
    };
    if let Some(existing) = &existing
        && let Ok(payload) = serde_json::from_str::<auth::SubmitCodePayload>(&existing.payload)
        && now < payload.last_sent_at + auth::LOGIN_CODE_RATE_LIMIT_S
    {
        info!(
            "Rate limit hit for request_submit_code instance={} email={}",
            instance_id, email
        );
        return;
    }

    let code = crate::nonce::generate_code(auth::LOGIN_CODE_DIGITS);

    // Log only in debug builds, so a code never reaches a production log.
    #[cfg(debug_assertions)]
    info!(
        "Submit code for instance slug={} email={}: {}",
        slug, email, code
    );

    let payload = match serde_json::to_string(&auth::SubmitCodePayload {
        code_hash: auth::hash_token(&code),
        attempts: 0,
        last_sent_at: now,
    }) {
        Ok(p) => p,
        Err(e) => {
            warn!("Failed to serialize submit code payload: {:#}", e);
            return;
        }
    };
    let expires_at = crate::expire::ExpirePolicy::SubmitCode.expires_at(now);

    // Only in place of what was just read, so of several requests at once one
    // stores a code.
    match app
        .db()
        .replace_ephemeral_state(
            existing.as_ref().map(|e| e.payload.as_str()),
            &state_id,
            auth::SUBMIT_CODE_STATE_KIND,
            &payload,
            expires_at,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            info!(
                "request_submit_code: another request came first instance={} email={}",
                instance_id, email
            );
            return;
        }
        Err(e) => {
            warn!("Failed to store submit code: {:#}", e);
            return;
        }
    }

    let subject = format!("Your {} verification code", instance.name);
    let body = format!(
        "Your verification code is: {code}\n\n\
         This code expires in 10 minutes. Do not share it.\n\n\
         If you did not request this code, you can ignore this email."
    );

    info!(instance_id = %instance_id, "Sending submit code to {}", email);
    if let Err(e) = app.mail().send_plain_text(email, &subject, &body).await {
        warn!("Failed to send submit code email to {}: {:#}", email, e);
    }
}

/// Exchange a code from [`request_code`] for a 15-minute token that can open
/// tickets as `email` in that one instance, and do nothing else
/// (`AuthInfo::Requester`). **Takes no caller**, and is `None` on every failure,
/// so a wrong code, an expired one and one never sent look the same. An attempt is
/// counted before the code is compared.
pub async fn verify_code(
    app: &(impl App + HasDb + Sync),
    slug: &str,
    email: &str,
    code: &str,
) -> Option<String> {
    let instance_id = match app.db().get_instance_id_by_slug(slug).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            info!("verify_submit_code: unknown slug={}", slug);
            return None;
        }
        Err(e) => {
            warn!("DB error resolving slug in verify_submit_code: {:#}", e);
            return None;
        }
    };

    let now = crate::clock::now_sec();
    let state_id = auth::submit_code_state_id(&instance_id, email);

    let counted = match count_attempt(app, &state_id, now).await {
        Ok(Some(counted)) => counted,
        Ok(None) => {
            info!(
                "verify_submit_code: no code, an expired one or too many attempts for \
                 instance={} email={}",
                instance_id, email
            );
            return None;
        }
        Err(e) => {
            warn!("Error in verify_submit_code: {:#}", e);
            return None;
        }
    };

    if counted.code_hash != auth::hash_token(code) {
        info!("verify_submit_code: wrong code for email={}", email);
        return None;
    }

    // One code gives one token: only the request that used it up goes on.
    match use_up_code(app, &state_id, &counted.code_hash).await {
        Ok(true) => {}
        Ok(false) => {
            info!("verify_submit_code: code already used for email={}", email);
            return None;
        }
        Err(e) => {
            warn!("Error using up a submit code: {:#}", e);
            return None;
        }
    }

    match auth::issue_submit_token(app, email, &instance_id).await {
        Ok(token) => {
            info!(
                "Issued submit token for instance={} email={}",
                instance_id, email
            );
            Some(token)
        }
        Err(e) => {
            warn!("Failed to issue submit token: {:#}", e);
            None
        }
    }
}

/// Count an attempt at the code in `state_id` and return it as it then is.
/// `None`, counting nothing, when there is no code, it has expired or it has had
/// every attempt it gets.
///
/// Each write replaces exactly what was read, so attempts made at once are all
/// counted: one that loses to another reads again, and each loss means another
/// was counted or the code is gone, so there are only so many to lose to.
async fn count_attempt(
    app: &(impl HasDb + Sync),
    state_id: &str,
    now: u64,
) -> Result<Option<auth::SubmitCodePayload>> {
    for _ in 0..=auth::LOGIN_CODE_MAX_ATTEMPTS {
        let Some(state) = app
            .db()
            .get_ephemeral_state(state_id)
            .await?
            .filter(|s| s.kind == auth::SUBMIT_CODE_STATE_KIND && now < s.expires_at)
        else {
            return Ok(None);
        };
        let mut payload: auth::SubmitCodePayload = serde_json::from_str(&state.payload)?;
        if payload.attempts >= auth::LOGIN_CODE_MAX_ATTEMPTS {
            return Ok(None);
        }
        payload.attempts += 1;
        if app
            .db()
            .replace_ephemeral_state(
                Some(&state.payload),
                state_id,
                auth::SUBMIT_CODE_STATE_KIND,
                &serde_json::to_string(&payload)?,
                state.expires_at,
            )
            .await?
        {
            return Ok(Some(payload));
        }
    }
    Ok(None)
}

/// Delete the code in `state_id`, if it is still the one hashing to `code_hash`.
/// `true` for exactly one caller. Tries again when only the attempts counted
/// have changed, which a wrong guess made meanwhile does.
async fn use_up_code(app: &(impl HasDb + Sync), state_id: &str, code_hash: &str) -> Result<bool> {
    for _ in 0..=auth::LOGIN_CODE_MAX_ATTEMPTS {
        let Some(state) = app.db().get_ephemeral_state(state_id).await? else {
            return Ok(false);
        };
        let payload: auth::SubmitCodePayload = serde_json::from_str(&state.payload)?;
        if payload.code_hash != code_hash {
            return Ok(false);
        }
        if app
            .db()
            .take_ephemeral_state(state_id, &state.payload)
            .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Open a ticket from the public form. For the holder of a submit token only: the
/// instance and the requester's address are the token's, never arguments.
///
/// **Emails the requester an acknowledgement**, then a notice to the staff who
/// want one. The ticket exists by then, so a failure of either is only logged.
pub async fn submit(
    app: &(impl App + HasDb + HasMail + Send + Sync),
    who: Writer<'_>,
    subject: &str,
    body: &str,
) -> Result<db::Ticket> {
    let Requester { email, instance_id } = who.require_requester()?;
    let subject = require_text(subject, "subject")?;
    let body = require_text(body, "body")?;

    let instance = support_instance(app, instance_id).await?;

    let ticket = open_ticket(app, &instance, subject, body, &[email.to_string()], &[]).await?;

    notices::send(
        app,
        &ticket,
        &[email.to_string()],
        &[],
        outbound::ACKNOWLEDGEMENT_BODY,
        "submit_ticket",
    )
    .await;

    // Best-effort staff notice — see `staff_notify`'s module doc. A new
    // ticket is always unassigned, so there is no assignee category to
    // pass through.
    staff_notify::notify_staff(
        app,
        &ticket,
        None,
        StaffEvent::NewTicket {
            requester_email: email,
        },
        Performer::Email(email),
        Some(body),
    )
    .await;

    info!(
        "Ticket submitted: instance={} ticket={} number={}",
        instance.id, ticket.id, ticket.number
    );
    Ok(ticket)
}

/// Open a ticket for whoever the caller says, with an integration token: the
/// instance is the token's, but the addresses are taken on the caller's word,
/// with no emailed code. That trust is what the token is for (a service that has
/// already verified its own users).
///
/// The addresses are normalized, deduplicated and capped, so a leaked token isn't
/// a bulk-mail relay (`recipients::normalize_verified_recipients`). One of the
/// instance's own inbound addresses is refused rather than dropped, which could
/// leave a ticket whose requester is itself.
///
/// **Emails the acknowledgement to every address**, then staff who want one a
/// notice, both only logged when they fail, as for [`submit`].
pub async fn submit_verified(
    app: &(impl App + HasDb + HasMail + Send + Sync),
    who: Writer<'_>,
    input: VerifiedTicketInput,
) -> Result<VerifiedTicket> {
    let ApiToken {
        token_id,
        instance_id,
    } = who.require_api_token()?;
    let subject = require_text(&input.subject, "subject")?;
    let body = require_text(&input.body, "body")?;
    let (to, cc) = normalize_verified_recipients(&input.to, &input.cc)?;

    let instance = support_instance(app, instance_id).await?;

    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    if let Some(own) = to
        .iter()
        .chain(cc.iter())
        .find(|addr| outbound::is_own_address(&addresses, addr))
    {
        return Err(anyhow!(
            "{own:?} is one of this instance's own inbound addresses and cannot be a requester or CC"
        ));
    }

    let ticket = open_ticket(app, &instance, subject, body, &to, &cc).await?;

    notices::send(
        app,
        &ticket,
        &to,
        &cc,
        outbound::ACKNOWLEDGEMENT_BODY,
        "submit_verified_ticket",
    )
    .await;

    // Best-effort staff notice — see `staff_notify`'s module doc, and
    // `VerifiedTicketInput::to` for why `to[0]` is the attributed
    // requester. A new ticket is always unassigned, so there is no
    // assignee category to pass through.
    staff_notify::notify_staff(
        app,
        &ticket,
        None,
        StaffEvent::NewTicket {
            requester_email: &to[0],
        },
        Performer::Email(&to[0]),
        Some(body),
    )
    .await;

    info!(
        "Verified ticket submitted: instance={} ticket={} number={} token={}",
        instance.id, ticket.id, ticket.number, token_id
    );
    Ok(VerifiedTicket {
        subject_tag: db::ticket_subject_tag(&instance.slug, ticket.number),
        ticket,
    })
}

/// What [`submit`] and [`submit_verified`] both write: the ticket, under the
/// instance's next number, and the submitter's own words as its first message
/// (`Inbound`, from `requester_emails[0]`, no staff author). Emails nobody; the
/// two callers do that, each in their own words.
async fn open_ticket(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    subject: &str,
    body: &str,
    requester_emails: &[String],
    cc_emails: &[String],
) -> Result<db::Ticket> {
    let number = app.db().increment_ticket_counter(&instance.id).await?;
    let ticket = app
        .db()
        .create_ticket(&instance.id, number, subject, requester_emails, cc_emails)
        .await?;

    app.db()
        .create_ticket_message(
            &ticket.id,
            db::TicketMessageKind::Inbound,
            None,
            Some(&requester_emails[0]),
            &[],
            &[],
            Some(body),
            None,
            None,
            None,
        )
        .await?;

    Ok(ticket)
}
