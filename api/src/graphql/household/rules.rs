//! Rules: "transactions like this mean that". See `household::service::rules`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::rules;

use super::enrichment::{HouseholdEnrichmentInput, HouseholdEnrichmentValues};
use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

/// A rule's spread: a number of months from each transaction's posted
/// date — forward from it, or back to it when `backward`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpreadMonths {
    pub months: i32,
    pub backward: bool,
}

/// Which transactions a rule applies to: every condition given must hold.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdRuleMatchInput {
    /// Text the bank's description contains, ignoring case and spacing; at
    /// least 3 characters.
    pub description_contains: Option<String>,
    /// The bank's own transaction type, exactly (ignoring case).
    pub bank_txn_type: Option<String>,
    /// The bank's own category, exactly (ignoring case).
    pub bank_category: Option<String>,
    /// Only this account.
    pub account_id: Option<ID>,
    /// Inclusive bounds on the signed amount (a purchase is negative).
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

/// A rule, whole: `updateHouseholdRule` replaces every part.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdRuleInput {
    pub name: String,
    /// 0–10,000, default 100. Lower runs first, and for each field the
    /// first matching rule wins.
    pub priority: Option<i32>,
    /// A disabled rule is kept but never applied.
    #[graphql(default)]
    pub disabled: bool,
    #[graphql(name = "match")]
    pub matcher: HouseholdRuleMatchInput,
    /// The enrichment values it sets; at least one.
    pub set: HouseholdEnrichmentInput,
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRuleMatch {
    pub description_contains: Option<String>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub account_id: Option<ID>,
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

/// "Transactions like this mean that": applied by code to new imports and
/// on demand, as source `RULE`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRule {
    pub id: ID,
    pub name: String,
    pub priority: i32,
    pub disabled: bool,
    #[graphql(name = "match")]
    pub matcher: HouseholdRuleMatch,
    pub set: HouseholdEnrichmentValues,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdRule> for HouseholdRule {
    fn from(r: db::HouseholdRule) -> Self {
        let f = r.fields;
        Self {
            id: ID(r.id),
            name: f.name,
            priority: f.priority,
            disabled: f.disabled,
            matcher: HouseholdRuleMatch {
                description_contains: f.matcher.description_contains,
                bank_txn_type: f.matcher.bank_txn_type,
                bank_category: f.matcher.bank_category,
                account_id: f.matcher.account_id.map(ID),
                amount_min_cents: f.matcher.amount_min_cents,
                amount_max_cents: f.matcher.amount_max_cents,
            },
            set: HouseholdEnrichmentValues {
                kind: f.set.kind.map(Into::into),
                category: f.set.category,
                merchant_id: f.set.merchant_id.map(ID),
                tags: f.set.tags.unwrap_or_default(),
                beneficiary_person_id: f.set.beneficiary_person_id.map(ID),
                essential: f.set.essential,
                business: f.set.business,
                event_id: f.set.event_id.map(ID),
                spread: None,
                spread_months: match f.set.spread {
                    Some(db::SpreadSpec::Months { months, backward }) => {
                        Some(HouseholdSpreadMonths {
                            months: months as i32,
                            backward,
                        })
                    }
                    _ => None,
                },
                aud_cents: None,
            },
            created_at: r.created_at as i64,
            updated_at: r.updated_at as i64,
        }
    }
}

/// What a matcher catches among the transactions already imported.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRuleMatches {
    /// How many transactions match.
    pub total: i32,
    /// The newest of them, newest first.
    pub transactions: Vec<HouseholdTransaction>,
}

/// What `applyHouseholdRules` did.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRulesApplied {
    /// Transactions looked at.
    pub checked: i32,
    /// Transactions whose enrichment changed.
    pub changed: i32,
    /// The call stopped at its write limit: call it again to carry on.
    pub more: bool,
}

impl From<HouseholdRuleMatchInput> for rules::RuleMatchInput {
    fn from(m: HouseholdRuleMatchInput) -> Self {
        Self {
            description_contains: m.description_contains,
            bank_txn_type: m.bank_txn_type,
            bank_category: m.bank_category,
            account_id: m.account_id.map(|i| i.0),
            amount_min_cents: m.amount_min_cents,
            amount_max_cents: m.amount_max_cents,
        }
    }
}

impl From<HouseholdRuleInput> for rules::RuleInput {
    fn from(r: HouseholdRuleInput) -> Self {
        Self {
            name: r.name,
            priority: r.priority,
            disabled: r.disabled,
            matcher: r.matcher.into(),
            set: r.set.into(),
        }
    }
}

impl From<rules::RuleMatches> for HouseholdRuleMatches {
    fn from(m: rules::RuleMatches) -> Self {
        Self {
            total: m.total as i32,
            transactions: into_all(m.txns),
        }
    }
}

impl From<rules::RulesApplied> for HouseholdRulesApplied {
    fn from(r: rules::RulesApplied) -> Self {
        Self {
            checked: r.checked,
            changed: r.changed,
            more: r.more,
        }
    }
}

pub(super) struct HouseholdRulesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdRulesQuery<A> {
    /// A household instance's rules, in the order they run. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_rules(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdRule>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            rules::list(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }

    /// What a rule's `match` would catch among the transactions already
    /// imported: the total, and the newest `limit` (≤ 50). Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_rule_matches(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(name = "match")] matcher: HouseholdRuleMatchInput,
        #[graphql(default = 20)] limit: i32,
    ) -> Result<HouseholdRuleMatches> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(rules::matches(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            &matcher.into(),
            limit,
        )
        .await?
        .into())
    }
}

pub(super) struct HouseholdRulesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdRulesMutation<A>
{
    /// Add a rule: transactions matching `match` get the values in `set`,
    /// as source `RULE`. New imports are enriched by the rules as they
    /// arrive; creating a rule changes no existing transaction —
    /// `applyHouseholdRules` does. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_rule(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdRuleInput,
    ) -> Result<HouseholdRule> {
        Ok(rules::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &input.into(),
        )
        .await?
        .into())
    }

    /// Replace a rule, whole (`disabled: true` switches it off; there is no
    /// delete). Values it already set on transactions stay. Any member;
    /// `NOT_FOUND` for one that's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_rule(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdRuleInput,
    ) -> Result<HouseholdRule> {
        Ok(
            rules::update(&*self.app, actor(ctx).writer()?, id.as_str(), &input.into())
                .await?
                .into(),
        )
    }

    /// Run the enabled rules over every transaction of the instance. A rule
    /// replaces an AI client's unconfirmed value, never one a person set or
    /// confirmed. Safe to repeat; changes at most 300 transactions a call
    /// (`more` says to call again). Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn apply_household_rules(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<HouseholdRulesApplied> {
        Ok(
            rules::apply(&*self.app, actor(ctx).writer()?, instance_id.as_str())
                .await?
                .into(),
        )
    }
}
