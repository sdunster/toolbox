//! Who is asking, and what they may do — knowing nothing about how they asked.
//!
//! An [`Actor`] is the caller of an operation. Its `require_*` methods are the
//! only place a principal is judged: the GraphQL field guards
//! (`graphql::auth::AuthGuard`) call them, and so does code that has to fetch
//! a record before it can tell whose it is ([`User::member_record`]).
//!
//! Each of those methods matches exhaustively over every [`AuthInfo`] variant,
//! with no `_ =>` catch-all. That's deliberate: adding another principal later
//! forces every check here to be revisited, rather than letting it silently
//! fall through to whatever the wildcard happened to do.
//!
//! **Two kinds of refusal.** A `require_*` check fails with `UNAUTHENTICATED`
//! (the wrong credential for this operation), except
//! [`Actor::require_user`], which fails with `FORBIDDEN`. A record in an
//! instance the caller doesn't belong to is `NOT_FOUND`, worded exactly like a
//! record that doesn't exist, so an id can't be probed.
//!
//! **Anything that changes something takes a [`Writer`]**, not an [`Actor`].

use std::ops::Deref;

use crate::auth::{AuthInfo, Membership};
use crate::error::ApiError;

/// What a read-only connection is told when it tries to change something.
pub const READ_ONLY_REFUSAL: &str = "This connection to Toolbox is read-only, so it can't \
    change anything. To make changes, the user has to disconnect it (Settings, Connected AI \
    apps) and connect again with read and write access.";

/// Belongs to the instance, in any role.
pub fn is_member(memberships: &[Membership], instance_id: &str) -> bool {
    memberships.iter().any(|m| m.instance_id == instance_id)
}

/// Belongs to the instance as an owner.
pub fn is_owner(memberships: &[Membership], instance_id: &str) -> bool {
    memberships
        .iter()
        .any(|m| m.instance_id == instance_id && m.is_owner)
}

/// How the user limited the connection the caller came in on, when they
/// approved it. The default is not at all, as for a session on the site.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// It may change nothing: [`Actor::writer`] refuses it.
    pub read_only: bool,
    /// It reaches only some of the user's instances. **For telling the user
    /// so, never to check**: the credential's `memberships` are already only
    /// those (`oauth::limit_auth_info`).
    pub some_instances: bool,
}

/// The caller of an operation: their credential, if they presented one, and
/// the limits of the connection they came in on. Two words, so pass it by
/// value.
#[derive(Clone, Copy)]
pub struct Actor<'a> {
    auth: Option<&'a AuthInfo>,
    limits: Limits,
}

/// A signed-in user, from [`Actor::require_user`].
#[derive(Clone, Copy)]
pub struct User<'a> {
    pub id: &'a str,
    pub memberships: &'a [Membership],
    /// Admin and instance settings only, never access to an instance's
    /// records — see [`Actor::require_superuser`].
    pub is_superuser: bool,
    /// The `mtu_` session token they presented, which signing out revokes.
    /// Absent for a connected app and for an impersonated dev session.
    pub token_id: Option<&'a str>,
    /// Set when they came in through an OAuth grant, whose `memberships` may
    /// be narrowed to some of the user's own (`oauth::limit_auth_info`).
    pub grant_id: Option<&'a str>,
}

/// The holder of a submit capability token, from [`Actor::require_requester`]:
/// the one address and instance it may open a ticket for.
#[derive(Clone, Copy)]
pub struct Requester<'a> {
    pub email: &'a str,
    pub instance_id: &'a str,
}

/// An integration token and the instance it belongs to, from
/// [`Actor::require_api_token`].
#[derive(Clone, Copy)]
pub struct ApiToken<'a> {
    pub token_id: &'a str,
    pub instance_id: &'a str,
}

impl<'a> Actor<'a> {
    /// A caller who reaches everything their credential does, and may change
    /// it unless `read_only`.
    pub fn new(auth: Option<&'a AuthInfo>, read_only: bool) -> Self {
        let limits = Limits {
            read_only,
            ..Limits::default()
        };
        Self::limited(auth, limits)
    }

    /// A caller on a connection with these limits.
    pub fn limited(auth: Option<&'a AuthInfo>, limits: Limits) -> Self {
        Self { auth, limits }
    }

    /// The limits of the connection they came in on.
    pub fn limits(self) -> Limits {
        self.limits
    }

    /// The same caller as someone who may change things: `FORBIDDEN` on a
    /// read-only connection. The only way to get a [`Writer`].
    pub fn writer(self) -> Result<Writer<'a>, ApiError> {
        if self.limits.read_only {
            return Err(ApiError::forbidden(READ_ONLY_REFUSAL));
        }
        Ok(Writer(self))
    }

    /// Any authenticated principal: a `User`, or a `Requester` holding a submit
    /// capability token. **Never `ApiToken`** — an integration token is scoped
    /// to exactly one mutation (`submitVerifiedTicket`, checked by
    /// [`Self::require_api_token`]), not to "anything a logged-in caller could
    /// do"; widening this to admit it would hand a leaked integration token
    /// reach into `createAttachmentUpload` and everything else this guards.
    pub fn require_authenticated(self) -> Result<(), ApiError> {
        match self.auth {
            Some(AuthInfo::User { .. }) | Some(AuthInfo::Requester { .. }) => Ok(()),
            Some(AuthInfo::ApiToken { .. }) | None => {
                Err(ApiError::unauthenticated("Must be authenticated"))
            }
        }
    }

    /// A `User` who belongs (in any role) to this instance. Returns their id.
    pub fn require_member(self, instance_id: &str) -> Result<&'a str, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id, memberships, ..
            }) if is_member(memberships, instance_id) => Ok(id),
            Some(AuthInfo::User { .. })
            | Some(AuthInfo::Requester { .. })
            | Some(AuthInfo::ApiToken { .. })
            | None => Err(ApiError::unauthenticated(
                "Must be a member of this instance",
            )),
        }
    }

    /// A `User` who is an owner of this instance. Returns their id.
    pub fn require_instance_owner(self, instance_id: &str) -> Result<&'a str, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id, memberships, ..
            }) if is_owner(memberships, instance_id) => Ok(id),
            Some(AuthInfo::User { .. })
            | Some(AuthInfo::Requester { .. })
            | Some(AuthInfo::ApiToken { .. })
            | None => Err(ApiError::unauthenticated(
                "Must be an owner of this instance",
            )),
        }
    }

    /// The public submit form's capability token — never a `User`, however
    /// privileged.
    pub fn require_requester(self) -> Result<Requester<'a>, ApiError> {
        match self.auth {
            Some(AuthInfo::Requester { email, instance_id }) => {
                Ok(Requester { email, instance_id })
            }
            Some(AuthInfo::User { .. }) | Some(AuthInfo::ApiToken { .. }) | None => Err(
                ApiError::unauthenticated("Must provide a requester submit token"),
            ),
        }
    }

    /// A `User` with `db::User::superuser` set. Returns their id. **Never
    /// satisfied by membership of an instance, however privileged** — the
    /// superuser boundary in `CLAUDE.md` is admin + instance settings only,
    /// with no implicit ticket access, so this and [`Self::require_member`]/
    /// [`Self::require_instance_owner`] are deliberately disjoint rather than
    /// one implying the other.
    pub fn require_superuser(self) -> Result<&'a str, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id,
                is_superuser: true,
                ..
            }) => Ok(id),
            Some(AuthInfo::User { .. })
            | Some(AuthInfo::Requester { .. })
            | Some(AuthInfo::ApiToken { .. })
            | None => Err(ApiError::unauthenticated("Must be a superuser")),
        }
    }

    /// A `User` who is either an owner of this instance *or* a superuser.
    /// Returns their id. For instance settings (`inboundAddresses`,
    /// `apiTokens`, `addInboundAddress`, `removeInboundAddress`) that an owner
    /// already manages day to day and that a superuser must also be able to
    /// reach for support/admin purposes. Everything *ticket*-facing stays with
    /// [`Self::require_member`]/[`Self::require_instance_owner`] — see
    /// [`Self::require_superuser`].
    pub fn require_owner_or_superuser(self, instance_id: &str) -> Result<&'a str, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id,
                memberships,
                is_superuser,
                ..
            }) if *is_superuser || is_owner(memberships, instance_id) => Ok(id),
            Some(AuthInfo::User { .. })
            | Some(AuthInfo::Requester { .. })
            | Some(AuthInfo::ApiToken { .. })
            | None => Err(ApiError::unauthenticated(
                "Must be an owner of this instance, or a superuser",
            )),
        }
    }

    /// A `User` who belongs (in any role) to this instance *or* is a
    /// superuser. Returns their id. For exactly `Instance.members`: any member
    /// needs the team list to hand a ticket to a colleague, and a superuser's
    /// admin UI manages membership. The member list is not ticket access, so
    /// this does not widen the superuser boundary — a superuser still fails
    /// plain [`Self::require_member`].
    pub fn require_member_or_superuser(self, instance_id: &str) -> Result<&'a str, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id,
                memberships,
                is_superuser,
                ..
            }) if *is_superuser || is_member(memberships, instance_id) => Ok(id),
            Some(AuthInfo::User { .. })
            | Some(AuthInfo::Requester { .. })
            | Some(AuthInfo::ApiToken { .. })
            | None => Err(ApiError::unauthenticated(
                "Must be a member of this instance, or a superuser",
            )),
        }
    }

    /// The instance-scoped `mta_` integration token: satisfied only by
    /// `AuthInfo::ApiToken`, never by a `User` (however privileged) or a
    /// `Requester`. For exactly `submitVerifiedTicket` — see
    /// `AuthInfo::ApiToken`'s doc comment for what it authorises and why
    /// nothing else does.
    pub fn require_api_token(self) -> Result<ApiToken<'a>, ApiError> {
        match self.auth {
            Some(AuthInfo::ApiToken {
                token_id,
                instance_id,
            }) => Ok(ApiToken {
                token_id,
                instance_id,
            }),
            Some(AuthInfo::User { .. }) | Some(AuthInfo::Requester { .. }) | None => {
                Err(ApiError::unauthenticated("Must provide a valid API token"))
            }
        }
    }

    /// Any signed-in user, `FORBIDDEN` for everyone else. The first half of a
    /// per-record check, for an operation that takes only a record's id:
    /// which instance it belongs to is a fact of the record, not something
    /// the caller gets to assert. Usually called *before* the fetch, so that
    /// someone who isn't a user learns nothing about whether the id exists.
    pub fn require_user(self) -> Result<User<'a>, ApiError> {
        match self.auth {
            Some(AuthInfo::User {
                id,
                memberships,
                is_superuser,
                token_id,
                grant_id,
            }) => Ok(User {
                id,
                memberships,
                is_superuser: *is_superuser,
                token_id: token_id.as_deref(),
                grant_id: grant_id.as_deref(),
            }),
            Some(AuthInfo::Requester { .. }) | Some(AuthInfo::ApiToken { .. }) | None => {
                Err(ApiError::forbidden("Must be authenticated as a user"))
            }
        }
    }
}

impl User<'_> {
    /// Belongs to the instance, in any role. False for a superuser without a
    /// membership.
    pub fn is_member(self, instance_id: &str) -> bool {
        is_member(self.memberships, instance_id)
    }

    /// Belongs to the instance as an owner.
    pub fn is_owner(self, instance_id: &str) -> bool {
        is_owner(self.memberships, instance_id)
    }

    /// The second half of a per-record check: `record` as fetched by `id`, if
    /// this user is a member of its instance. One that wasn't found and one in
    /// an instance they don't belong to are the same `NOT_FOUND`, so this
    /// can't be used to probe which ids exist in another instance. `kind` is
    /// the record's name in that error ("Ticket").
    pub fn member_record<T>(
        self,
        kind: &str,
        id: &str,
        record: Option<T>,
        instance_id: impl FnOnce(&T) -> &str,
    ) -> Result<T, ApiError> {
        record
            .filter(|r| self.is_member(instance_id(r)))
            .ok_or_else(|| ApiError::not_found(kind, id))
    }

    /// [`Self::member_record`] for a record that is instance settings (an API
    /// token): this user must own its instance or be a superuser.
    pub fn owner_or_superuser_record<T>(
        self,
        kind: &str,
        id: &str,
        record: Option<T>,
        instance_id: impl FnOnce(&T) -> &str,
    ) -> Result<T, ApiError> {
        record
            .filter(|r| self.is_superuser || self.is_owner(instance_id(r)))
            .ok_or_else(|| ApiError::not_found(kind, id))
    }
}

/// An [`Actor`] whose connection may change things.
///
/// Only [`Actor::writer`] makes one, and it refuses a read-only connection.
/// So a function that changes anything takes a `Writer`, and a read-only
/// connection can't reach it: that is settled by the types, not by each
/// caller remembering to check. A function that only reads takes an `Actor`
/// (which a `Writer` dereferences to).
///
/// It says nothing about *who* the caller is — the function still makes its
/// own `require_*` check.
#[derive(Clone, Copy)]
pub struct Writer<'a>(Actor<'a>);

impl<'a> Deref for Writer<'a> {
    type Target = Actor<'a>;

    fn deref(&self) -> &Actor<'a> {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn user(memberships: &[(&str, bool)], is_superuser: bool) -> AuthInfo {
        AuthInfo::User {
            id: "u1".into(),
            memberships: memberships
                .iter()
                .map(|(instance_id, is_owner)| Membership {
                    instance_id: instance_id.to_string(),
                    is_owner: *is_owner,
                })
                .collect(),
            is_superuser,
            token_id: None,
            grant_id: Some("g1".into()),
        }
    }

    fn requester() -> AuthInfo {
        AuthInfo::Requester {
            email: "r@example.com".into(),
            instance_id: "inst1".into(),
        }
    }

    fn api_token() -> AuthInfo {
        AuthInfo::ApiToken {
            token_id: "tok1".into(),
            instance_id: "inst1".into(),
        }
    }

    /// Every principal, in the order of the truth table's columns.
    fn principals() -> [(&'static str, Option<AuthInfo>); 8] {
        [
            ("nobody", None),
            ("agent", Some(user(&[("inst1", false)], false))),
            ("owner", Some(user(&[("inst1", true)], false))),
            ("owner elsewhere", Some(user(&[("inst2", true)], false))),
            ("superuser", Some(user(&[], true))),
            ("superuser agent", Some(user(&[("inst1", false)], true))),
            ("requester", Some(requester())),
            ("api token", Some(api_token())),
        ]
    }

    type Check = fn(Actor<'_>) -> Result<(), ApiError>;

    #[test]
    fn every_principal_against_every_requirement() {
        use ErrorCode::{Forbidden, Unauthenticated};
        const Y: bool = true;
        const N: bool = false;
        #[rustfmt::skip]
        let table: [(&str, Check, ErrorCode, [bool; 8]); 9] = [
            //                              nobody agent owner elsewhere super super-agent requester token
            ("Must be authenticated",
                |a| a.require_authenticated(),
                Unauthenticated, [N, Y, Y, Y, Y, Y, Y, N]),
            ("Must be a member of this instance",
                |a| a.require_member("inst1").map(drop),
                Unauthenticated, [N, Y, Y, N, N, Y, N, N]),
            ("Must be an owner of this instance",
                |a| a.require_instance_owner("inst1").map(drop),
                Unauthenticated, [N, N, Y, N, N, N, N, N]),
            ("Must provide a requester submit token",
                |a| a.require_requester().map(drop),
                Unauthenticated, [N, N, N, N, N, N, Y, N]),
            ("Must be a superuser",
                |a| a.require_superuser().map(drop),
                Unauthenticated, [N, N, N, N, Y, Y, N, N]),
            ("Must be an owner of this instance, or a superuser",
                |a| a.require_owner_or_superuser("inst1").map(drop),
                Unauthenticated, [N, N, Y, N, Y, Y, N, N]),
            ("Must be a member of this instance, or a superuser",
                |a| a.require_member_or_superuser("inst1").map(drop),
                Unauthenticated, [N, Y, Y, N, Y, Y, N, N]),
            ("Must provide a valid API token",
                |a| a.require_api_token().map(drop),
                Unauthenticated, [N, N, N, N, N, N, N, Y]),
            ("Must be authenticated as a user",
                |a| a.require_user().map(drop),
                Forbidden, [N, Y, Y, Y, Y, Y, N, N]),
        ];
        for (message, check, code, allowed) in table {
            for ((who, auth), allowed) in principals().iter().zip(allowed) {
                // Being read-only never changes who someone is.
                for read_only in [false, true] {
                    match check(Actor::new(auth.as_ref(), read_only)) {
                        Ok(()) => assert!(allowed, "{who} passed {message:?}"),
                        Err(e) => {
                            assert!(!allowed, "{who} failed {message:?}");
                            assert_eq!(e.code, code, "{who}, {message:?}");
                            assert_eq!(e.message, message);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_passed_check_says_who_passed() {
        let owner = user(&[("inst1", true)], true);
        let actor = Actor::new(Some(&owner), false);
        assert_eq!(actor.require_member("inst1").unwrap(), "u1");
        assert_eq!(actor.require_instance_owner("inst1").unwrap(), "u1");
        assert_eq!(actor.require_superuser().unwrap(), "u1");
        assert_eq!(actor.require_owner_or_superuser("inst1").unwrap(), "u1");
        assert_eq!(actor.require_member_or_superuser("inst1").unwrap(), "u1");
        let u = actor.require_user().unwrap();
        assert_eq!((u.id, u.is_superuser, u.grant_id), ("u1", true, Some("g1")));
        assert!(u.is_member("inst1") && u.is_owner("inst1"));
        assert!(!u.is_member("inst2") && !u.is_owner("inst2"));

        let auth = requester();
        let r = Actor::new(Some(&auth), false).require_requester().unwrap();
        assert_eq!((r.email, r.instance_id), ("r@example.com", "inst1"));

        let auth = api_token();
        let t = Actor::new(Some(&auth), false).require_api_token().unwrap();
        assert_eq!((t.token_id, t.instance_id), ("tok1", "inst1"));
    }

    /// A record is just its instance id here.
    fn assert_not_found(result: Result<&str, ApiError>) {
        let e = result.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert_eq!(e.message, "Ticket with ID t1 missing");
    }

    #[test]
    fn a_member_record_needs_membership_and_hides_everything_else() {
        let find = |auth: &AuthInfo, record: Option<&'static str>| {
            Actor::new(Some(auth), false)
                .require_user()
                .unwrap()
                .member_record("Ticket", "t1", record, |r| r)
        };
        let agent = user(&[("inst1", false)], false);
        assert_eq!(find(&agent, Some("inst1")).unwrap(), "inst1");
        assert_not_found(find(&agent, Some("inst2")));
        assert_not_found(find(&agent, None));
        // The superuser boundary: no implicit access to an instance's records.
        assert_not_found(find(&user(&[], true), Some("inst1")));
    }

    #[test]
    fn a_settings_record_needs_an_owner_or_a_superuser() {
        let find = |auth: &AuthInfo, record: Option<&'static str>| {
            Actor::new(Some(auth), false)
                .require_user()
                .unwrap()
                .owner_or_superuser_record("Ticket", "t1", record, |r| r)
        };
        let owner = user(&[("inst1", true)], false);
        let superuser = user(&[], true);
        assert_eq!(find(&owner, Some("inst1")).unwrap(), "inst1");
        assert_eq!(find(&superuser, Some("inst1")).unwrap(), "inst1");
        assert_not_found(find(&owner, Some("inst2")));
        assert_not_found(find(&user(&[("inst1", false)], false), Some("inst1")));
        assert_not_found(find(&superuser, None));
    }

    #[test]
    fn a_read_only_connection_gets_no_writer() {
        let owner = user(&[("inst1", true)], true);
        let refused = Actor::new(Some(&owner), true).writer().err().unwrap();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        assert_eq!(refused.message, READ_ONLY_REFUSAL);

        let writer = Actor::new(Some(&owner), false).writer().ok().unwrap();
        assert_eq!(writer.require_member("inst1").unwrap(), "u1");
    }
}
