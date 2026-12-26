//! The `whoami` tool: who the MCP client is acting as, and what they can reach.

use anyhow::Result;
use futures_util::future::try_join;
use serde_json::{Value, json};

use crate::access::Actor;
use crate::account::service::{members, users};

use super::args::tool_args;
use super::typed::{Tool, ToolApp};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "whoami",
            "Who am I",
            "Look up the Toolbox user you are acting as: their id, email, name, \
             whether they are a superuser, and every instance they belong to with their role \
             (OWNER or AGENT) and the instance's kind (SUPPORT for a ticket queue, FINANCE \
             for projects and invoices, HOUSEHOLD for a family's personal finances: \
             accounts and bank transactions). Use this first to learn who you are acting as and \
             which instances you can work in. A superuser without a membership has no access \
             to any instance's tickets or invoices — only to admin functions. `access` says \
             how the user limited this connection when they approved it: `readOnly` means \
             no tool can change anything, and `instances` is LIMITED when only some of the \
             user's instances are reachable (the others are not listed at all).",
            whoami,
        )
        .returns(schema),
    ]
}

tool_args! {
    struct NoArguments {}
}

/// `role` is `OWNER`/`AGENT`; an instance's `kind` (`SUPPORT`/`FINANCE`/
/// `HOUSEHOLD`) is what tells a client which tool families apply there.
/// Deliberately excludes the caller's notification settings (not needed to
/// act), passkeys and connected apps (never something an AI client needs).
///
/// Everything is as **this connection** has it, not as the user does: one
/// limited to some instances has only those (`members::of_user`), and none of a
/// superuser's admin functions (`oauth::limit_auth_info`), so the flag comes
/// from the credential and not from the user's row.
async fn whoami(app: &impl ToolApp, who: Actor<'_>, _: NoArguments) -> Result<Value> {
    let caller = who.require_user()?;
    let (user, memberships) =
        try_join(users::me(app, who), members::of_user(app, who, caller.id)).await?;
    let memberships: Vec<_> = memberships
        .iter()
        .map(|(membership, instance)| {
            json!({
                "role": membership.role.as_str().to_ascii_uppercase(),
                "instance": {
                    "id": instance.id,
                    "name": instance.name,
                    "slug": instance.slug,
                    "kind": instance.kind.as_str().to_ascii_uppercase(),
                },
            })
        })
        .collect();
    let limits = who.limits();
    Ok(json!({
        "user": {
            "id": user.id,
            "email": user.email,
            "name": user.name,
            "enabled": user.enabled,
            "isSuperuser": caller.is_superuser,
            "memberships": memberships,
        },
        "access": {
            "readOnly": limits.read_only,
            "instances": if limits.some_instances { "LIMITED" } else { "ALL" },
        },
    }))
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "access": {
                "type": "object",
                "properties": {
                    "readOnly": { "type": "boolean" },
                    "instances": { "type": "string", "enum": ["ALL", "LIMITED"] },
                },
            },
            "user": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "email": { "type": "string" },
                    "name": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "isSuperuser": { "type": "boolean" },
                    "memberships": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "role": { "type": "string", "enum": ["OWNER", "AGENT"] },
                                "instance": {
                                    "type": "object",
                                    "properties": {
                                        "id": { "type": "string" },
                                        "name": { "type": "string" },
                                        "slug": { "type": "string" },
                                        "kind": { "type": "string", "enum": ["SUPPORT", "FINANCE", "HOUSEHOLD"] },
                                    },
                                },
                            },
                        },
                    },
                },
            },
        },
        "required": ["user", "access"],
    })
}
