//! Integration tests for `account::service` called directly — no GraphQL
//! schema, so no field guard runs — against **DynamoDB Local**. Covers:
//!
//!   - administration refuses everyone but a superuser, changing nothing;
//!   - what a signed-in user does for themselves refuses nobody, a requester
//!     and an integration token, and, where it could extend a connection's
//!     reach, a connected app;
//!   - someone else's passkey or connected app is refused exactly like one that
//!     doesn't exist, superusers included;
//!   - signing in by emailed code and signing out; a passkey challenge can't
//!     be used by another user or for the other ceremony;
//!   - a connection approved, narrowed and revoked;
//!   - a superuser creating a user and an instance, and managing who is in it.
//!
//! What each operation does in detail is covered over GraphQL in the other
//! auth, admin and OAuth tests.
//!
//! The client-id signing key comes from the process environment, so every
//! test that reads or sets it holds one `tokio::sync::Mutex` across all its
//! `.await`s (see CLAUDE.md's house rule on env-touching tests).
//!
//! # Running this test
//!
//! ```sh
//! make local-up
//! make local-tables
//! cd api
//! set -a && . ../local/local.env && set +a
//! cargo test --test account_service_dynamodb_local
//! ```
//!
//! Skips itself when no reachable local DynamoDB is configured, like every
//! other `*_dynamodb_local.rs` file.

mod common;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use common::mcp::{TestApp, local_db_prefix, unique, unique_email};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, MutexGuard};
use toolbox::access::{Actor, Writer};
use toolbox::account::service::instances::{self, InstanceInput, NewInstance};
use toolbox::account::service::oauth_grants::{self, Approval};
use toolbox::account::service::users::{self, UserInput};
use toolbox::account::service::{login, members, passkeys};
use toolbox::app;
use toolbox::auth::{self, AuthInfo, Membership};
use toolbox::db;
use toolbox::db::prelude::*;
use toolbox::dynamodb;
use toolbox::error::{ApiError, ErrorCode};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;
use toolbox::oauth;
use toolbox::oauth_http;
use webauthn_rs::prelude::Webauthn;

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

const REDIRECT: &str = "https://client.example/callback";
const RESOURCE: &str = "https://toolbox.test/mcp";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

/// Hold the env lock, with the client-id signing secret set.
async fn env() -> MutexGuard<'static, ()> {
    let guard = ENV_LOCK.lock().await;
    // SAFETY: every test in this file that reads this variable holds
    // `ENV_LOCK` across its whole body.
    unsafe { std::env::set_var(oauth::CLIENT_ID_SECRET_ENV, "account-service-secret") };
    guard
}

/// A real user, and who they are when signed in.
struct Person {
    id: String,
    email: String,
    auth: AuthInfo,
}

struct World {
    app: TestApp,
    webauthn: Webauthn,
    instance: db::Instance,
    owner: Person,
    agent: Person,
    superuser: Person,
}

async fn person(db: &dynamodb::Handler, label: &str, in_instance: Option<(&str, bool)>) -> Person {
    let email = unique_email(label);
    let id = db.create_user(&email, label).await.unwrap().id;
    let mut memberships = vec![];
    if let Some((instance_id, is_owner)) = in_instance {
        let role = if is_owner {
            db::MembershipRole::Owner
        } else {
            db::MembershipRole::Agent
        };
        db.create_membership(&id, instance_id, role).await.unwrap();
        memberships.push(Membership {
            instance_id: instance_id.into(),
            is_owner,
        });
    }
    let auth = AuthInfo::User {
        id: id.clone(),
        memberships,
        is_superuser: label == "superuser",
        token_id: None,
        grant_id: None,
    };
    Person { id, email, auth }
}

async fn new_instance(db: &dynamodb::Handler) -> db::Instance {
    let slug = unique("account-slug").to_lowercase().replace('_', "x");
    db.create_instance(
        &unique("account"),
        &format!("{slug}x"),
        "Account",
        "",
        false,
        db::InstanceKind::Support,
    )
    .await
    .unwrap()
}

/// An instance with an owner and an agent, and a superuser who belongs to
/// nothing. `None` (skip) without a local DynamoDB.
async fn setup() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let db = dynamodb::Handler::new(&prefix, false).await;
    let instance = new_instance(&db).await;
    let owner = person(&db, "owner", Some((&instance.id, true))).await;
    let agent = person(&db, "agent", Some((&instance.id, false))).await;
    let superuser = person(&db, "superuser", None).await;
    db.update_user(&superuser.id, db::UserUpdateShape::SetSuperuser(true))
        .await
        .unwrap();
    Some(World {
        app: app::new(
            db,
            mockmail::Handler::new(),
            mockstorage::Storage::new(),
            mockqueue::Queue::new(),
            0,
        ),
        webauthn: app::build_webauthn().unwrap(),
        instance,
        owner,
        agent,
        superuser,
    })
}

impl World {
    fn requester(&self) -> AuthInfo {
        AuthInfo::Requester {
            email: "requester@example.com".into(),
            instance_id: self.instance.id.clone(),
        }
    }

    fn api_token(&self) -> AuthInfo {
        AuthInfo::ApiToken {
            token_id: "token".into(),
            instance_id: self.instance.id.clone(),
        }
    }

    async fn stored_user(&self, id: &str) -> db::User {
        let rows = self.app.db.get_users(&[id]).await.unwrap();
        rows.into_iter().next().flatten().unwrap()
    }

    async fn stored_instance(&self, id: &str) -> db::Instance {
        let rows = self.app.db.get_instances(&[id]).await.unwrap();
        rows.into_iter().next().flatten().unwrap()
    }

    /// A connected app and a passkey belonging to `user_id`.
    async fn grant_and_passkey(&self, user_id: &str) -> (String, String) {
        let (grant, _, _) = oauth::mint_grant(
            user_id,
            "client",
            "Fictional AI",
            REDIRECT,
            RESOURCE,
            oauth::DEFAULT_SCOPE,
            toolbox::clock::now_sec(),
        );
        self.app.db.create_oauth_grant(&grant).await.unwrap();
        let passkey_id = unique("passkey");
        self.app
            .db
            .create_webauthn_credential(&passkey_id, user_id, "Laptop", "{}")
            .await
            .unwrap();
        (grant.id, passkey_id)
    }
}

/// `person` as an OAuth connection of theirs would act, limited to
/// `instance_ids` if given.
fn connected(person: &Person, instance_ids: Option<&[String]>) -> AuthInfo {
    let AuthInfo::User {
        id,
        memberships,
        is_superuser,
        ..
    } = person.auth.clone()
    else {
        unreachable!()
    };
    let (memberships, is_superuser) =
        oauth::limit_auth_info(memberships, is_superuser, instance_ids);
    AuthInfo::User {
        id,
        memberships,
        is_superuser,
        token_id: None,
        grant_id: Some("grant".into()),
    }
}

fn read_write(auth: &AuthInfo) -> Actor<'_> {
    Actor::new(Some(auth), false)
}

fn writer(auth: &AuthInfo) -> Writer<'_> {
    read_write(auth).writer().ok().unwrap()
}

fn code(e: &anyhow::Error) -> ErrorCode {
    e.downcast_ref::<ApiError>()
        .map_or(ErrorCode::Internal, |e| e.code)
}

fn registered_client() -> String {
    let key = oauth::client_id_key_from_env().unwrap();
    oauth::encode_client_id(
        &key,
        &oauth::ClientRegistration {
            client_name: "Fictional AI".into(),
            redirect_uris: vec![REDIRECT.into()],
            iat: 0,
        },
    )
}

fn approval() -> Approval {
    Approval {
        client_id: registered_client(),
        redirect_uri: REDIRECT.into(),
        code_challenge: BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes())),
        code_challenge_method: "S256".into(),
        resource: Some(RESOURCE.into()),
        ..Default::default()
    }
}

fn an_instance() -> NewInstance {
    NewInstance {
        name: "New place".into(),
        slug: format!("a{}z", unique("new").to_lowercase().replace('_', "x")),
        from_name: None,
        signature: None,
        public_submission_enabled: false,
        kind: db::InstanceKind::Finance,
    }
}

/// `(what, the code it failed with)`, or `None` if it was allowed.
type Attempts = Vec<(&'static str, Option<ErrorCode>)>;

macro_rules! attempts {
    ($($what:literal => $call:expr),* $(,)?) => {
        vec![$(($what, $call.await.err().map(|e| code(&e)))),*]
    };
}

#[track_caller]
fn assert_all(attempts: &Attempts, expected: Option<ErrorCode>, who: &str) {
    for (what, got) in attempts {
        assert_eq!(*got, expected, "{what} as {who}");
    }
}

/// Every operation that takes a superuser, on the instance and its agent.
async fn administration(w: &World, who: Writer<'_>) -> Attempts {
    let (app, id, user) = (&w.app, w.instance.id.as_str(), w.agent.id.as_str());
    let input = InstanceInput {
        name: "Renamed".into(),
        ..Default::default()
    };
    let changed = UserInput {
        name: "Renamed".into(),
        email: unique_email("renamed"),
        enabled: true,
    };
    let role = db::MembershipRole::Owner;
    attempts![
        "instances::list" => instances::list(app, *who),
        "instances::get" => instances::get(app, *who, id),
        "instances::create" => instances::create(app, who, an_instance()),
        "instances::update" => instances::update(app, who, id, input),
        "instances::set_deleted" => instances::set_deleted(app, who, id, true),
        "users::list" => users::list(app, *who),
        "users::get" => users::get(app, *who, user),
        "users::create" => users::create(app, who, &unique_email("new"), "New"),
        "users::update" => users::update(app, who, user, changed),
        "members::set_role" => members::set_role(app, who, id, user, role),
        "members::remove" => members::remove(app, who, id, user),
        "members::add" => members::add(app, who, id, user, role),
        "users::delete" => users::delete(app, who, user),
    ]
}

/// What a connected app may not do for its user, since each could extend its
/// reach.
async fn needs_own_session(w: &World, who: Writer<'_>, grant_id: &str) -> Attempts {
    let app = &w.app;
    attempts![
        "passkeys::begin_registration" => passkeys::begin_registration(app, who, &w.webauthn),
        "passkeys::finish_registration" =>
            passkeys::finish_registration(app, who, &w.webauthn, "none", "{}", "Phone"),
        "oauth_grants::approve" => oauth_grants::approve(app, who, approval()),
        "oauth_grants::update" => oauth_grants::update(app, who, grant_id, None, false),
    ]
}

/// The rest of what a signed-in user does for themselves.
async fn own_account(w: &World, who: Writer<'_>, user_id: &str) -> Attempts {
    let app = &w.app;
    let mut attempts = attempts![
        "instances::by_slug" => instances::by_slug(app, *who, &w.instance.slug),
        "instances::by_id" => instances::by_id(app, *who, &w.instance.id),
        "members::of_user" => members::of_user(app, *who, user_id),
        "passkeys::list" => passkeys::list(app, *who, user_id),
        "oauth_grants::list" => oauth_grants::list(app, *who, user_id),
    ];
    let request = oauth_grants::authorization_request(*who, &registered_client(), REDIRECT);
    attempts.push((
        "oauth_grants::authorization_request",
        request.err().map(|e| code(&e)),
    ));
    attempts
}

/// The changes to one passkey and one connected app, last because they delete
/// them.
async fn own_things(w: &World, who: Writer<'_>, grant_id: &str, passkey_id: &str) -> Attempts {
    let app = &w.app;
    attempts![
        "passkeys::rename" => passkeys::rename(app, who, passkey_id, "Renamed"),
        "passkeys::delete" => passkeys::delete(app, who, passkey_id),
        "oauth_grants::revoke" => oauth_grants::revoke(app, who, grant_id),
    ]
}

#[tokio::test]
async fn administration_takes_a_superuser() {
    let Some(w) = setup().await else { return };
    let (requester, api_token) = (w.requester(), w.api_token());
    // Limited to some instances, a superuser's connection isn't one.
    let limited = connected(&w.superuser, Some(std::slice::from_ref(&w.instance.id)));
    for (name, auth) in [
        ("nobody", None),
        ("a requester", Some(&requester)),
        ("an integration token", Some(&api_token)),
        ("an agent", Some(&w.agent.auth)),
        ("an owner", Some(&w.owner.auth)),
        ("a superuser's limited connection", Some(&limited)),
    ] {
        let who = Actor::new(auth, false).writer().ok().unwrap();
        assert_all(
            &administration(&w, who).await,
            Some(ErrorCode::Unauthenticated),
            name,
        );
    }

    // None of that did anything.
    let agent = w.stored_user(&w.agent.id).await;
    assert!(agent.enabled);
    assert_eq!(
        (agent.name.as_str(), &agent.email),
        ("agent", &w.agent.email)
    );
    let instance = w.stored_instance(&w.instance.id).await;
    assert!(!instance.deleted);
    assert_eq!(instance.name, w.instance.name);
    let team = members::list(&w.app, read_write(&w.owner.auth), &w.instance.id)
        .await
        .unwrap();
    assert_eq!(team.len(), 2);
    let role = team.iter().find(|m| m.user.id == w.agent.id).unwrap().role;
    assert_eq!(role, db::MembershipRole::Agent);

    // The same list, in the same order, as someone who may.
    let who = writer(&w.superuser.auth);
    assert_all(&administration(&w, who).await, None, "a superuser");
}

#[tokio::test]
async fn an_account_is_for_its_own_signed_in_user() {
    let Some(w) = setup().await else { return };
    let _env = env().await;
    let app = &w.app;
    let (grant_id, passkey_id) = w.grant_and_passkey(&w.agent.id).await;
    let (requester, api_token) = (w.requester(), w.api_token());

    use ErrorCode::{Forbidden, Internal, Unauthenticated};
    for (name, auth, refused, me, can_log_out) in [
        ("nobody", None, Unauthenticated, Unauthenticated, false),
        ("a requester", Some(&requester), Forbidden, Internal, true),
        (
            "an integration token",
            Some(&api_token),
            Unauthenticated,
            Unauthenticated,
            false,
        ),
    ] {
        let who = Actor::new(auth, false).writer().ok().unwrap();
        let refused = Some(refused);
        assert_all(&needs_own_session(&w, who, &grant_id).await, refused, name);
        assert_all(&own_account(&w, who, &w.agent.id).await, refused, name);
        assert_all(
            &own_things(&w, who, &grant_id, &passkey_id).await,
            refused,
            name,
        );
        let got = users::me(app, *who).await.unwrap_err();
        assert_eq!(code(&got), me, "{name}");
        assert_eq!(login::logout(app, who).await.is_ok(), can_log_out, "{name}");
        let team = members::list(app, *who, &w.instance.id).await.unwrap_err();
        assert_eq!(code(&team), Unauthenticated, "{name}");
    }

    // A connected app acts as its user, but can't extend its own reach, however
    // much it may do.
    let agents = connected(&w.agent, None);
    let superusers = connected(&w.superuser, None);
    for (name, auth) in [("the agent's app", &agents), ("a superuser's", &superusers)] {
        assert_all(
            &needs_own_session(&w, writer(auth), &grant_id).await,
            Some(Forbidden),
            name,
        );
    }
    let kept = app.db.get_oauth_grant(&grant_id).await.unwrap().unwrap();
    assert!(!kept.read_only && kept.instance_ids.is_none());
    let who = writer(&agents);
    assert_eq!(users::me(app, *who).await.unwrap().id, w.agent.id);
    assert_all(&own_account(&w, who, &w.agent.id).await, None, "their app");

    let who = writer(&w.agent.auth);
    assert_all(&own_account(&w, who, &w.agent.id).await, None, "the agent");
    assert!(oauth_grants::approve(app, who, approval()).await.is_ok());
    assert_all(
        &own_things(&w, who, &grant_id, &passkey_id).await,
        None,
        "the agent",
    );
}

#[tokio::test]
async fn someone_elses_things_look_like_ones_that_do_not_exist() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let (grant_id, passkey_id) = w.grant_and_passkey(&w.agent.id).await;

    for (name, auth) in [
        ("an owner", &w.owner.auth),
        ("a superuser", &w.superuser.auth),
    ] {
        let who = writer(auth);
        let mut answers = Vec::new();
        for (passkey, grant) in [(passkey_id.as_str(), grant_id.as_str()), ("none", "none")] {
            answers.push([
                passkeys::rename(app, who, passkey, "Mine").await.err(),
                passkeys::delete(app, who, passkey).await.err(),
                oauth_grants::update(app, who, grant, None, true)
                    .await
                    .err(),
                oauth_grants::revoke(app, who, grant).await.err(),
            ]);
        }
        let [theirs, nonexistent] = answers.try_into().unwrap();
        for (a, b) in theirs.into_iter().zip(nonexistent) {
            let (a, b) = (a.unwrap(), b.unwrap());
            assert_eq!(
                (code(&a), a.to_string()),
                (code(&b), b.to_string()),
                "{name}"
            );
        }

        let refused = passkeys::list(app, *who, &w.agent.id).await.unwrap_err();
        assert_eq!(code(&refused), ErrorCode::Forbidden, "{name}");
        let refused = oauth_grants::list(app, *who, &w.agent.id)
            .await
            .unwrap_err();
        assert_eq!(code(&refused), ErrorCode::Forbidden, "{name}");
        // Which instances someone is in is a superuser's to know, not a
        // colleague's.
        let theirs = members::of_user(app, *who, &w.agent.id).await;
        assert_eq!(theirs.is_ok(), name == "a superuser", "{name}");
    }

    let who = read_write(&w.agent.auth);
    let mine = passkeys::list(app, who, &w.agent.id).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].name, "Laptop");
    let mine = oauth_grants::list(app, who, &w.agent.id).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert!(!mine[0].read_only);
}

#[tokio::test]
async fn an_instance_is_shown_only_to_those_in_it() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let (id, slug) = (w.instance.id.as_str(), w.instance.slug.as_str());
    let outsider = person(&app.db, "outsider", None).await;
    for (name, auth, by_slug, team) in [
        ("an agent", &w.agent.auth, true, true),
        ("an owner", &w.owner.auth, true, true),
        ("an outsider", &outsider.auth, false, false),
        // Who is in it is a superuser's to manage; the instance isn't theirs.
        ("a superuser", &w.superuser.auth, false, true),
    ] {
        let who = read_write(auth);
        let found = instances::by_slug(app, who, slug).await.unwrap();
        assert_eq!(found.is_some(), by_slug, "{name}");
        let found = instances::by_id(app, who, id).await.unwrap();
        assert_eq!(found.is_some(), by_slug, "{name}");
        let listed = members::list(app, who, id).await;
        assert_eq!(listed.is_ok(), team, "{name}");
    }

    // A connection limited to another instance doesn't learn of this one.
    let other = new_instance(&app.db).await;
    app.db
        .create_membership(&w.agent.id, &other.id, db::MembershipRole::Agent)
        .await
        .unwrap();
    let both = Person {
        id: w.agent.id.clone(),
        email: w.agent.email.clone(),
        auth: AuthInfo::User {
            id: w.agent.id.clone(),
            memberships: [id, &other.id]
                .map(|instance_id| Membership {
                    instance_id: instance_id.into(),
                    is_owner: false,
                })
                .into(),
            is_superuser: false,
            token_id: None,
            grant_id: None,
        },
    };
    let limited = connected(&both, Some(std::slice::from_ref(&other.id)));
    let seen = async |auth: &AuthInfo| {
        let rows = members::of_user(app, read_write(auth), &w.agent.id).await;
        let mut ids: Vec<String> = rows.unwrap().into_iter().map(|(_, i)| i.id).collect();
        ids.sort();
        ids
    };
    let mut all = vec![id.to_string(), other.id.clone()];
    all.sort();
    assert_eq!(seen(&both.auth).await, all);
    assert_eq!(seen(&limited).await, vec![other.id.clone()]);
    let found = instances::by_slug(app, read_write(&limited), slug).await;
    assert!(found.unwrap().is_none());
    let found = instances::by_id(app, read_write(&limited), id).await;
    assert!(found.unwrap().is_none());

    // Deleted, it is gone for its members too.
    instances::set_deleted(app, writer(&w.superuser.auth), id, true)
        .await
        .unwrap();
    let found = instances::by_slug(app, read_write(&both.auth), slug).await;
    assert!(found.unwrap().is_none());
    let found = instances::by_id(app, read_write(&both.auth), id).await;
    assert!(found.unwrap().is_none());
    assert_eq!(seen(&both.auth).await, vec![other.id]);
}

/// The code in the one email sent since the last call.
fn emailed_code(w: &World, to: &str) -> String {
    let sent = w.app.mail.sent();
    w.app.mail.clear();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, to);
    let (_, rest) = sent[0].body.split_once("Your login code is: ").unwrap();
    rest[..6].to_string()
}

#[tokio::test]
async fn signing_in_by_code_and_out_again() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let email = w.agent.email.as_str();
    let request = async |email: &str| login::request_code(app, email, None, None).await;

    // Nothing is sent to anyone who can't sign in.
    let disabled = person(&app.db, "disabled", None).await;
    let off = db::UserUpdateShape::Fields {
        name: "disabled",
        enabled: false,
    };
    app.db.update_user(&disabled.id, off).await.unwrap();
    for nobody in [&unique_email("unknown"), &disabled.email, "not an address"] {
        request(nobody).await;
        assert_eq!(login::verify_code(app, nobody, "123456").await, None);
    }
    assert!(app.mail.sent().is_empty());

    // Case and spaces around the address don't matter, and a second request
    // straight after sends nothing.
    request(&format!(" {} ", email.to_uppercase())).await;
    request(email).await;
    let right = emailed_code(&w, email);
    let wrong = if right == "000000" {
        "111111"
    } else {
        "000000"
    };
    assert_eq!(login::verify_code(app, email, wrong).await, None);
    let token = login::verify_code(app, &email.to_uppercase(), &right)
        .await
        .unwrap();
    // A code works once.
    assert_eq!(login::verify_code(app, email, &right).await, None);

    let session = auth::verify_token(app, &token).await.ok().unwrap();
    let who = writer(&session);
    assert_eq!(users::me(app, *who).await.unwrap().id, w.agent.id);

    // Signing out ends the session presented and no other.
    request(email).await;
    let second = login::verify_code(app, email, &emailed_code(&w, email)).await;
    login::logout(app, who).await.unwrap();
    assert!(auth::verify_token(app, &token).await.is_err());
    assert!(auth::verify_token(app, &second.unwrap()).await.is_ok());

    // Five wrong guesses use a code up.
    request(email).await;
    let right = emailed_code(&w, email);
    let wrong = if right == "000000" {
        "111111"
    } else {
        "000000"
    };
    for _ in 0..5 {
        assert_eq!(login::verify_code(app, email, wrong).await, None);
    }
    assert_eq!(login::verify_code(app, email, &right).await, None);
}

#[tokio::test]
async fn a_passkey_challenge_is_for_one_user_and_one_purpose() {
    let Some(w) = setup().await else { return };
    let (app, webauthn) = (&w.app, &w.webauthn);
    let agent = writer(&w.agent.auth);
    let registering = passkeys::begin_registration(app, agent, webauthn)
        .await
        .unwrap();
    let options: Value = serde_json::from_str(&registering.options_json).unwrap();
    assert_eq!(options["user"]["name"], w.agent.email);
    assert_eq!(options["authenticatorSelection"]["residentKey"], "required");
    let signing_in = passkeys::begin_login(app, webauthn).await.unwrap();

    let finish = async |who, id: &str| {
        let done = passkeys::finish_registration(app, who, webauthn, id, "{}", "Phone").await;
        done.unwrap_err().to_string()
    };
    assert_eq!(
        finish(writer(&w.owner.auth), &registering.id).await,
        "Challenge belongs to a different user"
    );
    assert_eq!(
        finish(agent, &signing_in.id).await,
        "Invalid challenge kind"
    );
    let not_found = "Registration challenge not found or expired";
    assert_eq!(finish(agent, "none").await, not_found);
    // Refused for what the browser said, so the challenge itself was theirs.
    let answered = finish(agent, &registering.id).await;
    assert!(answered.starts_with("Failed to parse credential"));

    // Refusals, not errors. Only a sign-in's own challenge is used up by one.
    for (id, kept) in [
        (registering.id.as_str(), true),
        (signing_in.id.as_str(), false),
        ("none", false),
    ] {
        let done = passkeys::finish_login(app, webauthn, id, "{}").await;
        assert_eq!(done.unwrap(), None, "{id}");
        let left = app.db.get_webauthn_state(id).await.unwrap();
        assert_eq!(left.is_some(), kept, "{id}");
    }
}

#[tokio::test]
async fn a_passkey_answer_that_doesnt_verify_is_refused_and_uses_up_its_challenge() {
    let Some(w) = setup().await else { return };
    let (app, webauthn) = (&w.app, &w.webauthn);
    let cred_id = nanoid::nanoid!(32);
    let zeros = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let passkey = json!({ "cred": {
        "cred_id": cred_id,
        "cred": { "type_": "ES256", "key": { "EC_EC2": {
            "curve": "SECP256R1", "x": zeros, "y": zeros } } },
        "counter": 0, "transports": null, "user_verified": true,
        "backup_eligible": true, "backup_state": true, "registration_policy": "preferred",
        "extensions": {}, "attestation": { "data": "None", "metadata": "None" },
        "attestation_format": "none" } });
    app.db
        .create_webauthn_credential(&cred_id, &w.agent.id, "Phone", &passkey.to_string())
        .await
        .unwrap();
    let answer = json!({
        "id": cred_id, "rawId": cred_id, "type": "public-key", "extensions": {},
        "response": {
            "authenticatorData": "AAAA", "clientDataJSON": "e30", "signature": "AAAA",
            "userHandle": "AAAAAAAAAAAAAAAAAAAAAA" } });
    let begun = passkeys::begin_login(app, webauthn).await.unwrap();
    let done = passkeys::finish_login(app, webauthn, &begun.id, &answer.to_string()).await;
    assert_eq!(done.unwrap(), None);
    assert_eq!(app.db.get_webauthn_state(&begun.id).await.unwrap(), None);
    // It got as far as the signature: the passkey is known, and wasn't used.
    let stored = app.db.get_webauthn_credential(&cred_id).await.unwrap();
    assert_eq!(stored.unwrap().last_used_at, None);
}

/// A failed read is an error, so the page doesn't blame the passkey.
#[tokio::test]
async fn a_database_failure_is_not_a_refused_passkey() {
    let failing = app::new(
        toolbox::mockdb::Handler::new(),
        mockmail::Handler::new(),
        mockstorage::Storage::new(),
        mockqueue::Queue::new(),
        0,
    );
    let webauthn = app::build_webauthn().unwrap();
    let done = passkeys::finish_login(&failing, &webauthn, "any", "{}").await;
    assert!(done.is_err());
}

#[tokio::test]
async fn a_connection_is_approved_then_narrowed_then_revoked() {
    let Some(w) = setup().await else { return };
    let _env = env().await;
    let app = &w.app;
    let who = writer(&w.owner.auth);

    let shown = oauth_grants::authorization_request(*who, &registered_client(), REDIRECT).unwrap();
    assert_eq!(shown.client_name, "Fictional AI");
    assert_eq!(shown.redirect_host, "client.example");

    let refused = [
        Approval {
            instance_ids: Some(vec!["not-mine".into()]),
            ..approval()
        },
        Approval {
            redirect_uri: "https://elsewhere.example/".into(),
            ..approval()
        },
        Approval {
            client_id: "made-up".into(),
            ..approval()
        },
        Approval {
            code_challenge_method: "plain".into(),
            ..approval()
        },
    ];
    for input in refused {
        assert!(oauth_grants::approve(app, who, input).await.is_err());
    }

    let input = Approval {
        state: Some("xyz".into()),
        ..approval()
    };
    let client_id = input.client_id.clone();
    let url = oauth_grants::approve(app, who, input).await.unwrap();
    let url = url::Url::parse(&url).unwrap();
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs["state"], "xyz");
    let form = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", &pairs["code"]),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
            ("resource", RESOURCE),
        ])
        .finish();
    let key = oauth::client_id_key_from_env();
    let reply = oauth_http::token(app, key.as_ref(), None, form.as_bytes()).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(body["token_type"], json!("Bearer"));
    let access = body["access_token"].as_str().unwrap();

    let grants = oauth_grants::list(app, *who, &w.owner.id).await.unwrap();
    assert_eq!(grants.len(), 1);
    let id = grants[0].id.as_str();
    let verified = oauth::verify_access(app, access, RESOURCE).await;
    let verified = verified.ok().unwrap();
    assert!(!verified.read_only && !verified.instance_limited);

    // Narrowed, its next request is.
    let not_mine = Some(vec!["not-mine".to_string()]);
    assert!(
        oauth_grants::update(app, who, id, not_mine, true)
            .await
            .is_err()
    );
    let mine = vec![w.instance.id.clone()];
    let row = oauth_grants::update(app, who, id, Some(mine.clone()), true)
        .await
        .unwrap();
    assert_eq!((row.instance_ids, row.read_only), (Some(mine), true));
    let verified = oauth::verify_access(app, access, RESOURCE).await;
    let verified = verified.ok().unwrap();
    assert!(verified.read_only && verified.instance_limited);
    // It can't undo that.
    let itself = writer(&verified.auth_info);
    let refused = oauth_grants::update(app, itself, id, None, false).await;
    assert_eq!(code(&refused.unwrap_err()), ErrorCode::Forbidden);

    oauth_grants::revoke(app, who, id).await.unwrap();
    assert!(oauth::verify_access(app, access, RESOURCE).await.is_err());
    let left = oauth_grants::list(app, *who, &w.owner.id).await.unwrap();
    assert!(left.is_empty());
}

#[tokio::test]
async fn a_superuser_makes_a_user_and_an_instance_and_puts_one_in_the_other() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let who = writer(&w.superuser.auth);

    let email = unique_email("newcomer");
    let user = users::create(
        app,
        who,
        &format!(" {}", email.to_uppercase()),
        " Newcomer ",
    )
    .await
    .unwrap();
    assert_eq!(
        (user.email.as_str(), user.name.as_str()),
        (&*email, "Newcomer")
    );
    assert!(user.enabled && !user.superuser);
    let again = users::create(app, who, &email, "Again").await.unwrap_err();
    assert_eq!(code(&again), ErrorCode::Conflict);

    let input = an_instance();
    let instance = instances::create(app, who, input.clone()).await.unwrap();
    assert_eq!(instance.from_name, "New place");
    assert_eq!(instance.kind, db::InstanceKind::Finance);
    let again = instances::create(app, who, input).await.unwrap_err();
    assert_eq!(code(&again), ErrorCode::Conflict);
    let public = InstanceInput {
        name: "New place".into(),
        public_submission_enabled: true,
        ..Default::default()
    };
    assert!(
        instances::update(app, who, &instance.id, public)
            .await
            .is_err()
    );

    let (id, user_id) = (instance.id.as_str(), user.id.as_str());
    let role = async || {
        let team = members::list(app, *who, id).await.unwrap();
        team.first().map(|m| (m.user.id.clone(), m.role))
    };
    let agent = db::MembershipRole::Agent;
    let owner = db::MembershipRole::Owner;
    members::add(app, who, id, user_id, agent).await.unwrap();
    assert_eq!(role().await, Some((user.id.clone(), agent)));
    let again = members::add(app, who, id, user_id, owner).await;
    assert_eq!(code(&again.unwrap_err()), ErrorCode::Conflict);
    members::set_role(app, who, id, user_id, owner)
        .await
        .unwrap();
    assert_eq!(role().await, Some((user.id.clone(), owner)));
    members::remove(app, who, id, user_id).await.unwrap();
    assert_eq!(role().await, None);
    for gone in [
        members::remove(app, who, id, user_id).await,
        members::set_role(app, who, id, user_id, agent).await,
        members::add(app, who, id, "no-such-user", agent).await,
        members::add(app, who, "no-such-instance", user_id, agent).await,
    ] {
        assert_eq!(code(&gone.unwrap_err()), ErrorCode::NotFound);
    }

    // A superuser can't lock themselves out.
    let me = w.superuser.id.as_str();
    let off = UserInput {
        name: "Me".into(),
        email: w.superuser.email.clone(),
        enabled: false,
    };
    let refused = users::update(app, who, me, off).await.unwrap_err();
    assert_eq!(code(&refused), ErrorCode::Forbidden);
    let refused = users::delete(app, who, me).await.unwrap_err();
    assert_eq!(code(&refused), ErrorCode::Forbidden);
    assert!(w.stored_user(me).await.enabled);

    // Deleting a user leaves the row, disabled and in nothing.
    let gone = users::delete(app, who, &w.agent.id).await.unwrap();
    assert!(!gone.enabled);
    assert!(!w.stored_user(&w.agent.id).await.enabled);
    let left = app.db.list_memberships_by_user(&w.agent.id).await.unwrap();
    assert!(left.is_empty());
}
