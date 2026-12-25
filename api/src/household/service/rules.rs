//! Rules: "transactions like this mean that", applied by code to new imports
//! and on demand. They write as source `rule`: over an AI client's value,
//! never over one a person set or confirmed.

use anyhow::{Result, anyhow};

use super::enrichment::{
    EnrichmentInput, EnrichmentWrite, check_patch_refs, raw_patch, write_enrichment,
};
use super::{household_instance, instance_account, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::household;

/// Which transactions a rule applies to: every condition given must hold.
#[derive(Clone, Debug, Default)]
pub struct RuleMatchInput {
    pub description_contains: Option<String>,
    /// The bank's own transaction type and category, exactly.
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub account_id: Option<String>,
    /// Inclusive bounds on the signed amount.
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

/// A rule as a caller gives it, whole.
#[derive(Clone, Debug)]
pub struct RuleInput {
    pub name: String,
    /// Lower runs first; `None` for the default.
    pub priority: Option<i32>,
    pub disabled: bool,
    pub matcher: RuleMatchInput,
    /// The values it sets; at least one.
    pub set: EnrichmentInput,
}

/// What a matcher catches among the transactions already imported.
#[derive(Clone, Debug)]
pub struct RuleMatches {
    pub total: usize,
    /// The newest of them, newest first.
    pub txns: Vec<db::HouseholdTxn>,
}

/// What [`apply`] did.
#[derive(Clone, Debug)]
pub struct RulesApplied {
    /// Transactions looked at.
    pub checked: i32,
    /// Transactions whose enrichment changed.
    pub changed: i32,
    /// It stopped at its write limit: call it again to carry on.
    pub more: bool,
}

/// The most transactions one [`apply`] call changes.
const MAX_RULE_WRITES: usize = 300;
/// The most transactions [`matches`] returns.
const MAX_RULE_MATCH_SAMPLES: i32 = 50;

/// Add a rule. It changes no transaction until [`apply`] is called. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: &RuleInput,
) -> Result<db::HouseholdRule> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let fields = checked_rule(app, &instance, input).await?;
    let existing = app
        .db()
        .list_household_rules_by_instance(&instance.id)
        .await?;
    if existing.len() >= household::rules::MAX_RULES {
        return Err(anyhow!(
            "A household has at most {} rules",
            household::rules::MAX_RULES
        ));
    }
    Ok(app
        .db()
        .create_household_rule(&instance.id, &fields)
        .await?)
}

/// Replace a rule, whole. Values it already set stay. There is no delete, only
/// `disabled`.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: &RuleInput,
) -> Result<db::HouseholdRule> {
    let user = who.require_user()?;
    let current = one(app.db().get_household_rules(&[id]).await?);
    let current = user.member_record("HouseholdRule", id, current, |r| &r.instance_id)?;
    let instance = household_instance(app, &current.instance_id).await?;
    let fields = checked_rule(app, &instance, input).await?;
    app.db().update_household_rule(&current.id, &fields).await?;
    Ok(db::HouseholdRule {
        fields,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

/// Run the enabled rules over every transaction of the household. Safe to
/// repeat: a transaction the rules already agree with is not written. Changes
/// at most [`MAX_RULE_WRITES`] a call. Any member.
pub async fn apply(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
) -> Result<RulesApplied> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let rules = sorted_rules(app, &instance.id).await?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Rule,
        confidence: Some(100),
        user_id: Some(user_id),
    };
    let mut out = RulesApplied {
        checked: 0,
        changed: 0,
        more: false,
    };
    if rules.iter().all(|r| r.fields.disabled) {
        return Ok(out);
    }
    let txns = app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?;
    for txn in txns.into_iter().filter(|t| t.superseded_at.is_none()) {
        if household::rules::apply(&rules, &txn, &txn.enrichment)
            .applied
            .is_empty()
        {
            out.checked += 1;
            continue;
        }
        if out.changed as usize >= MAX_RULE_WRITES {
            out.more = true;
            break;
        }
        out.checked += 1;
        let facts = txn.clone();
        let result = write_enrichment(app, txn, &write, |current| {
            let p = household::rules::apply(&rules, &facts, current);
            Ok((p.enrichment, p.applied, p.skipped))
        })
        .await?;
        if !result.applied.is_empty() {
            out.changed += 1;
        }
    }
    Ok(out)
}

/// A household's rules, in the order they run.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::HouseholdRule>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    sorted_rules(app, &instance.id).await
}

/// Try a matcher before making it a rule: how many transactions it catches,
/// and the newest `limit` of them (at most 50).
pub async fn matches(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    matcher: &RuleMatchInput,
    limit: i32,
) -> Result<RuleMatches> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let matcher = checked_match(app, &instance, matcher).await?;
    let limit = limit.clamp(1, MAX_RULE_MATCH_SAMPLES) as usize;
    let hits: Vec<db::HouseholdTxn> = app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && household::rules::matches(&matcher, t))
        .collect();
    Ok(RuleMatches {
        total: hits.len(),
        txns: hits.into_iter().rev().take(limit).collect(),
    })
}

/// An instance's rules, in the order they run.
pub(super) async fn sorted_rules(
    app: &(impl HasDb + Sync),
    instance_id: &str,
) -> Result<Vec<db::HouseholdRule>> {
    let mut rules = app
        .db()
        .list_household_rules_by_instance(instance_id)
        .await?;
    household::rules::sort(&mut rules);
    Ok(rules)
}

async fn checked_match(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    m: &RuleMatchInput,
) -> Result<db::RuleMatch> {
    let matcher = household::rules::validate_match(&household::rules::RawMatch {
        description_contains: m.description_contains.as_deref(),
        bank_txn_type: m.bank_txn_type.as_deref(),
        bank_category: m.bank_category.as_deref(),
        account_id: m.account_id.as_deref(),
        amount_min_cents: m.amount_min_cents,
        amount_max_cents: m.amount_max_cents,
    })
    .map_err(|e| anyhow!(e))?;
    if let Some(account_id) = &matcher.account_id {
        instance_account(app, &instance.id, account_id).await?;
    }
    Ok(matcher)
}

async fn checked_rule(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    input: &RuleInput,
) -> Result<db::HouseholdRuleFields> {
    let matcher = checked_match(app, instance, &input.matcher).await?;
    let set = raw_patch(&input.set)
        .and_then(|raw| household::enrich::validate_patch(&raw))
        .map_err(|e| anyhow!(e))?;
    check_patch_refs(app, instance, &[&set]).await?;
    household::rules::validate_rule(&input.name, input.priority, input.disabled, matcher, set)
        .map_err(|e| anyhow!(e))
}
