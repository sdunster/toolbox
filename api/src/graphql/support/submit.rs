//! Opening a ticket from outside: the public submit form and API tokens. See
//! `support::service::submit`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::support::service::submit;

use super::tickets::Ticket;

/// One instance, exposed publicly and unauthenticated via `publicInstances` —
/// **only** the name and slug, so nothing else about a tenant (its inbound
/// addresses, its members, whether it even has any) leaks to an anonymous
/// caller browsing `/submit`.
#[derive(SimpleObject, Clone, Debug)]
pub struct PublicInstance {
    pub name: String,
    pub slug: String,
}

impl From<db::Instance> for PublicInstance {
    fn from(i: db::Instance) -> Self {
        Self {
            name: i.name,
            slug: i.slug,
        }
    }
}

/// `submitVerifiedTicket`'s result — deliberately narrow, not `Ticket<A>`:
/// an integration token has no business reading back ticket internals
/// (assignee, messages, internal notes) through nested fields just because
/// it opened the ticket. `subject_tag` is the `[#{slug}-{number}]` tag
/// `outbound::tag_subject` stamps on every outbound message for this
/// ticket, handed back so the caller can recognize its own ticket in a
/// downstream inbox without a second query.
#[derive(SimpleObject)]
struct SubmittedTicket {
    id: ID,
    number: i64,
    subject_tag: String,
}

pub(super) struct SubmitQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> SubmitQuery<A> {
    /// Every instance with public ticket submission enabled — the bare
    /// `/submit` list. Unauthenticated by design (this is how an anonymous
    /// visitor finds which organisations accept public tickets), and
    /// deliberately exposes only `name`/`slug`: see [`PublicInstance`]'s doc
    /// comment for why nothing else about a tenant may leak here.
    async fn public_instances(&self, ctx: &Context<'_>) -> Result<Vec<PublicInstance>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = submit::public_instances(&**app).await?;
        Ok(rows.into_iter().map(PublicInstance::from).collect())
    }
}

pub(super) struct SubmitMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> SubmitMutation<A> {
    /// Request a public-submit-form email verification code for `(slug,
    /// email)`. **Always returns `true`**, same anti-enumeration rationale as
    /// [`Self::request_auth_code`] — a bad Turnstile token, an unresolvable
    /// slug, and an instance with public submission disabled are all
    /// indistinguishable from the outside. The code itself is stored in
    /// `ephemeral_state` under `kind: "submit_code"` — never in `login_code`;
    /// see `auth::SUBMIT_CODE_STATE_KIND`'s doc comment for why that
    /// separation is load-bearing, not incidental.
    async fn request_submit_code(
        &self,
        ctx: &Context<'_>,
        slug: String,
        email: String,
        turnstile_token: Option<String>,
    ) -> bool {
        let remote_ip = ctx
            .data_opt::<crate::graphql::ClientIp>()
            .and_then(|ip| ip.0.as_deref());
        submit::request_code(
            &*self.app,
            &slug,
            &email,
            turnstile_token.as_deref(),
            remote_ip,
        )
        .await;
        true
    }

    /// Verify a public-submit-form code and return a short-lived (15 minute)
    /// capability token scoped to exactly `(email, instance_id)` on success —
    /// authorised for `submitTicket` alone, never anything a real user
    /// session can do. **Returns `null` on every failure path**, mirroring
    /// [`Self::verify_auth_code`]. Reads and writes `ephemeral_state` under
    /// `kind: "submit_code"` exclusively — never `login_code` — which is what
    /// makes it structurally impossible for a code minted by
    /// [`Self::request_auth_code`] to be accepted here, or vice versa; see
    /// `tests/submit_code_dynamodb_local.rs` for the regression tests.
    async fn verify_submit_code(
        &self,
        slug: String,
        email: String,
        code: String,
    ) -> Option<String> {
        submit::verify_code(&*self.app, &slug, &email, &code).await
    }

    /// Open a new ticket from the public submit form. **Requester-token
    /// only** — the instance and the requester's email come from the token
    /// (`AuthInfo::Requester`), never from an argument, so this can't be used
    /// to open a ticket in someone else's name or in an instance the token
    /// wasn't scoped to. The requester's own submission becomes the ticket's
    /// first message, stored as `kind: INBOUND` with `fromEmail` set (never
    /// `authorUserId` — no staff member wrote it).
    ///
    /// Sends the requester a brief acknowledgement — with the `Reply-To`
    /// thread already wired up, so the web form's result lands in their
    /// inbox ready to reply to. **Best-effort**: see
    /// `send_system_notification`'s doc comment for why a failure here is
    /// logged, not surfaced — the ticket itself is the primary effect and
    /// already exists by the time this runs; failing the mutation over it
    /// would risk a duplicate submission on retry.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Requester)")]
    async fn submit_ticket(
        &self,
        ctx: &Context<'_>,
        subject: String,
        body: String,
    ) -> Result<Ticket<A>> {
        let row = submit::submit(&*self.app, actor(ctx).writer()?, &subject, &body).await?;
        Ok(Ticket::new(row))
    }

    /// Open a new ticket with a **caller-supplied, trusted** list of
    /// requester (`to`) and CC (`cc`) addresses — the integration-token
    /// counterpart to `submitTicket`. `AuthRequirement::ApiToken` means the
    /// instance comes from the token, never an argument (same reasoning as
    /// `submitTicket`'s `Requester` token), but unlike `submitTicket` the
    /// *addresses* are also taken on the caller's word rather than proven by
    /// an email-verification code — that is the entire point of this
    /// mutation, and why an `mta_` token is instance-owner-or-superuser
    /// minted rather than self-service: whoever holds one can open a ticket
    /// claiming to be any address they name. An external service that has
    /// already verified its own users' addresses (a customer portal behind
    /// its own login, say) is the intended caller.
    ///
    /// `to[0]` is treated as the submitter for the first message's
    /// `fromEmail` — with a caller-supplied list rather than
    /// `submitTicket`'s always-exactly-one-address token, some convention is
    /// needed, and "the primary requester is whichever address the caller
    /// listed first" is the least surprising one available. `to`/`cc` are
    /// normalized ([`normalize_ticket_email`]), deduped, and capped at
    /// [`MAX_VERIFIED_TICKET_RECIPIENTS`] by
    /// [`normalize_verified_recipients`] before anything is written; an
    /// address matching one of this instance's own inbound addresses is
    /// rejected outright (`outbound::is_own_address`) rather than silently
    /// dropped — silently dropping it (the way `build_outbound` treats
    /// `To`/`Cc`) could leave a ticket whose requester is itself, or whose
    /// acknowledgement has nowhere left to go.
    ///
    /// Sends the same best-effort acknowledgement `submitTicket` does (see
    /// `send_system_notification`'s doc comment for the best-effort
    /// reasoning) to every `to`/`cc` address, and the same best-effort
    /// `NewTicket` staff notice, attributed to `to[0]` — there is no user or
    /// requester identity to attribute it to otherwise.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::ApiToken)")]
    async fn submit_verified_ticket(
        &self,
        ctx: &Context<'_>,
        subject: String,
        body: String,
        to: Vec<String>,
        #[graphql(default_with = "Vec::new()")] cc: Vec<String>,
    ) -> Result<SubmittedTicket> {
        let input = submit::VerifiedTicketInput {
            subject,
            body,
            to,
            cc,
        };
        let opened = submit::submit_verified(&*self.app, actor(ctx).writer()?, input).await?;
        Ok(SubmittedTicket {
            id: ID(opened.ticket.id),
            number: opened.ticket.number as i64,
            subject_tag: opened.subject_tag,
        })
    }
}
