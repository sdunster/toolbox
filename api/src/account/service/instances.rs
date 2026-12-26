//! Instances themselves: finding one's own by slug, and a superuser's
//! administration of them all. What is *in* an instance is its product's
//! business, and out of a superuser's reach.
//!
//! An instance's kind is set when it's created and never changes, and nor does
//! its slug here: it is in the subject of every ticket email already sent.

use anyhow::{Result, anyhow};

use super::{one, require_instance, require_name, signed_in};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// An instance to create.
#[derive(Clone, Debug)]
pub struct NewInstance {
    pub name: String,
    pub slug: String,
    /// `None` or blank is the instance's name.
    pub from_name: Option<String>,
    pub signature: Option<String>,
    /// Only a support instance can take public submissions.
    pub public_submission_enabled: bool,
    pub kind: db::InstanceKind,
}

/// Everything about an instance that [`update`] sets.
#[derive(Clone, Debug, Default)]
pub struct InstanceInput {
    pub name: String,
    pub from_name: String,
    pub signature: String,
    pub public_submission_enabled: bool,
}

/// The instance a slug names, if the caller is a member. An unknown slug, a
/// deleted instance and somebody else's are all `None`, so slugs can't be
/// probed.
pub async fn by_slug(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    slug: &str,
) -> Result<Option<db::Instance>> {
    signed_in(who)?;
    let Some(instance_id) = app.db().get_instance_id_by_slug(slug).await? else {
        return Ok(None);
    };
    by_id(app, who, &instance_id).await
}

/// [`by_slug`] for its id: `None` unless the caller is a member, a superuser
/// included.
pub async fn by_id(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Instance>> {
    if !signed_in(who)?.is_member(id) {
        return Ok(None);
    }
    Ok(one(app.db().get_instances(&[id]).await?).filter(|i| !i.deleted))
}

/// Every instance by name, deleted ones included, since this is where one is
/// found to restore. Superuser.
pub async fn list(app: &(impl HasDb + Sync), who: Actor<'_>) -> Result<Vec<db::Instance>> {
    who.require_superuser()?;
    let mut instances = app.db().list_instances().await?;
    instances.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(instances)
}

/// One instance, deleted or not, or `None` if there's no such id. Superuser.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Instance>> {
    who.require_superuser()?;
    Ok(one(app.db().get_instances(&[id]).await?))
}

/// Create an instance, with nobody in it. Superuser. A slug already taken is
/// `CONFLICT`; the check and the write are apart, so two at once can both pass
/// it (SCHEMA.md's slug-uniqueness race).
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    input: NewInstance,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let name = require_name(&input.name)?;
    let slug = input.slug.trim().to_string();
    db::validate_slug(&slug).map_err(ApiError::forbidden)?;
    if app.db().get_instance_id_by_slug(&slug).await?.is_some() {
        return Err(ApiError::conflict(format!("slug {slug:?} is already taken")).into());
    }
    let from_name = input
        .from_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let signature = input.signature.unwrap_or_default();
    check_public_submission(input.public_submission_enabled, input.kind)?;
    let created = app
        .db()
        .create_instance(
            name,
            &slug,
            from_name,
            &signature,
            input.public_submission_enabled,
            input.kind,
        )
        .await?;
    Ok(created)
}

/// Replace an instance's name, from-name, signature and whether the public can
/// open tickets in it. Superuser.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: InstanceInput,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let name = require_name(&input.name)?;
    let current = require_instance(app, id).await?;
    check_public_submission(input.public_submission_enabled, current.kind)?;
    app.db()
        .update_instance(
            id,
            db::InstanceUpdateShape::Fields {
                name,
                from_name: &input.from_name,
                signature: &input.signature,
                public_submission_enabled: input.public_submission_enabled,
            },
        )
        .await?;
    Ok(db::Instance {
        name: name.to_string(),
        from_name: input.from_name,
        signature: input.signature,
        public_submission_enabled: input.public_submission_enabled,
        ..current
    })
}

/// Hide an instance from everyone in it, or bring it back; nothing in it is
/// removed. Superuser. One already in that state is left alone.
pub async fn set_deleted(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    deleted: bool,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let current = require_instance(app, id).await?;
    if current.deleted != deleted {
        app.db()
            .update_instance(id, db::InstanceUpdateShape::SetDeleted(deleted))
            .await?;
    }
    Ok(db::Instance { deleted, ..current })
}

fn check_public_submission(enabled: bool, kind: db::InstanceKind) -> Result<()> {
    if enabled && kind != db::InstanceKind::Support {
        return Err(anyhow!(
            "publicSubmissionEnabled only applies to a support instance"
        ));
    }
    Ok(())
}
