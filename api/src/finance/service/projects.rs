//! Looking a project up on a caller's behalf.

use anyhow::Result;

use super::one;
use crate::access::Actor;
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;

/// The per-record authorization every operation on a project uses: fetch it
/// by id, then require the caller to be a member of *its* instance. A
/// project that doesn't exist, and one that exists but belongs to an
/// instance the caller isn't a member of, are reported identically —
/// `NOT_FOUND` — so this can't be used to probe another instance's projects.
/// Superusers get **no** access here — they don't pass a membership check
/// either, matching the existing superuser boundary (CLAUDE.md): a superuser
/// has no implicit access to any instance's projects/items/invoices.
pub async fn require_project_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::Project> {
    // Checked before the fetch, so a non-user caller learns nothing about
    // whether `id` exists.
    let user = who.require_user()?;
    let project = one(app.db().get_projects(&[id]).await?);
    Ok(user.member_record("Project", id, project, |r| &r.instance_id)?)
}
