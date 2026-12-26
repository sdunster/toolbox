//! Transfers, refunds, splits, finance links and exact AUD amounts. See
//! `household::service::links`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::links;

use super::enrichment::{
    HouseholdEnrichmentInput, HouseholdEnrichmentResult, HouseholdSpread, HouseholdTxnKind,
};
use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

/// What ties a transaction to others, and how it is divided up.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnLinks {
    /// The other side of a transfer between two of the household's
    /// accounts (`linkHouseholdTransfer`); that transaction names this one.
    pub transfer_txn_id: Option<ID>,
    /// On a refund: the purchase it gives money back for
    /// (`linkHouseholdRefund`).
    pub refund_of_txn_id: Option<ID>,
    /// On a purchase: the refunds linked to it.
    pub refunded_by_txn_ids: Vec<ID>,
    /// The parts it is split into (`splitHouseholdTransaction`); they sum
    /// to `amountCents`. Empty when it isn't split.
    pub splits: Vec<HouseholdTxnSplit>,
    /// The invoice or expense in a finance instance this transaction is
    /// the bank's side of (`linkHouseholdFinanceRecord`). Ids only: read
    /// the record itself through the finance API, which needs a
    /// membership of that instance.
    pub finance_link: Option<HouseholdFinanceLink>,
}

/// What a linked finance record is.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdFinanceLinkKind {
    /// Money received against a finalized invoice; the record is the invoice.
    InvoicePayment,
    /// The payment of an expense.
    Expense,
}

impl From<HouseholdFinanceLinkKind> for db::FinanceLinkKind {
    fn from(k: HouseholdFinanceLinkKind) -> Self {
        match k {
            HouseholdFinanceLinkKind::InvoicePayment => Self::InvoicePayment,
            HouseholdFinanceLinkKind::Expense => Self::Expense,
        }
    }
}

/// A transaction's pointer to a record in a finance instance.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFinanceLink {
    /// The finance instance the record is in.
    pub instance_id: ID,
    pub kind: HouseholdFinanceLinkKind,
    /// The invoice's or expense's id.
    pub record_id: ID,
}

/// One part of a split transaction. A value left `null` is the
/// transaction's own.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnSplit {
    /// Signed like the transaction's amount.
    pub amount_cents: i64,
    pub note: Option<String>,
    pub kind: Option<HouseholdTxnKind>,
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub tags: Option<Vec<String>>,
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    pub event_id: Option<ID>,
    /// The days this part covers; `null` is the transaction's own spread,
    /// if it has one.
    pub spread: Option<HouseholdSpread>,
}

impl From<&db::TxnSplit> for HouseholdTxnSplit {
    fn from(s: &db::TxnSplit) -> Self {
        let v = &s.values;
        Self {
            amount_cents: s.amount_cents,
            note: s.note.clone(),
            kind: v.kind.map(Into::into),
            category: v.category.clone(),
            merchant_id: v.merchant_id.clone().map(ID),
            tags: v.tags.clone(),
            beneficiary_person_id: v.beneficiary_person_id.clone().map(ID),
            essential: v.essential,
            business: v.business,
            event_id: v.event_id.clone().map(ID),
            spread: v
                .spread
                .as_ref()
                .and_then(db::SpreadSpec::dates)
                .map(Into::into),
        }
    }
}

impl From<&db::TxnEnrichment> for HouseholdTxnLinks {
    fn from(e: &db::TxnEnrichment) -> Self {
        Self {
            transfer_txn_id: e.transfer_txn_id.clone().map(ID),
            refund_of_txn_id: e.refund_of_txn_id.clone().map(ID),
            refunded_by_txn_ids: e.refunded_by_txn_ids.iter().cloned().map(ID).collect(),
            splits: e.splits.iter().map(Into::into).collect(),
            finance_link: e.finance_link.as_ref().map(|l| HouseholdFinanceLink {
                instance_id: ID(l.instance_id.clone()),
                kind: match l.kind {
                    db::FinanceLinkKind::InvoicePayment => HouseholdFinanceLinkKind::InvoicePayment,
                    db::FinanceLinkKind::Expense => HouseholdFinanceLinkKind::Expense,
                },
                record_id: ID(l.id.clone()),
            }),
        }
    }
}

/// Which link `unlinkHouseholdTransaction` removes.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdLinkKind {
    /// The link to the other side of a transfer; removed from both sides.
    Transfer,
    /// A refund's link to its purchase; name the refund.
    Refund,
}

/// What a link or unlink did.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdLinkResult {
    /// The transactions involved, as they are now — the one named first,
    /// then the other.
    pub transactions: Vec<HouseholdTransaction>,
    /// `false` when they were already linked (or unlinked) like that and
    /// nothing was written.
    pub changed: bool,
}

/// One part of a split.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdSplitInput {
    /// Signed like the transaction's amount (a purchase's parts are
    /// negative); the parts must add up to it exactly.
    pub amount_cents: i64,
    /// What the part is, in a few words (at most 100 characters).
    pub note: Option<String>,
    /// What differs from the transaction's own values.
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
}

/// A pair that looks like one transfer between two accounts.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransferSuggestion {
    /// The money-out side.
    pub from_transaction: HouseholdTransaction,
    /// The money-in side.
    pub to_transaction: HouseholdTransaction,
    pub days_apart: i32,
    /// A reference both descriptions carry — strong evidence when present.
    pub shared_reference: Option<String>,
    /// How many other transactions either side could equally pair with;
    /// `0` means each is the other's only candidate.
    pub alternatives: i32,
}

/// `householdTransferSuggestions`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransferSuggestions {
    /// How many pairs there are in all; `suggestions` holds the first `limit`.
    pub total: i32,
    pub suggestions: Vec<HouseholdTransferSuggestion>,
}

impl From<HouseholdSplitInput> for links::SplitInput {
    fn from(p: HouseholdSplitInput) -> Self {
        Self {
            amount_cents: p.amount_cents,
            note: p.note,
            values: p.values.into(),
        }
    }
}

impl From<HouseholdLinkKind> for links::LinkKind {
    fn from(k: HouseholdLinkKind) -> Self {
        match k {
            HouseholdLinkKind::Transfer => Self::Transfer,
            HouseholdLinkKind::Refund => Self::Refund,
        }
    }
}

impl From<links::Linked> for HouseholdLinkResult {
    fn from(l: links::Linked) -> Self {
        Self {
            transactions: into_all(l.txns),
            changed: l.changed,
        }
    }
}

impl From<links::TransferSuggestions> for HouseholdTransferSuggestions {
    fn from(s: links::TransferSuggestions) -> Self {
        Self {
            total: s.total as i32,
            suggestions: s
                .suggestions
                .into_iter()
                .map(|s| HouseholdTransferSuggestion {
                    from_transaction: s.from.into(),
                    to_transaction: s.to.into(),
                    days_apart: s.days_apart as i32,
                    shared_reference: s.shared_reference,
                    alternatives: s.alternatives as i32,
                })
                .collect(),
        }
    }
}

pub(super) struct HouseholdLinksQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdLinksQuery<A> {
    /// Pairs that look like one transfer between two of the household's
    /// accounts, among the transactions dated `from` to `to` (at most two
    /// years): equal and opposite amounts in the same currency, in
    /// different accounts, at most `maxDaysApart` (≤ 14) days apart, neither
    /// side linked, split or already given another kind. Each transaction
    /// appears in at most one pair — those sharing a reference first, then
    /// the closest in time. Links nothing: accept one with
    /// `linkHouseholdTransfer`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transfer_suggestions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default = 3)] max_days_apart: i32,
        #[graphql(default = 50)] limit: i32,
    ) -> Result<HouseholdTransferSuggestions> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(links::transfer_suggestions(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            &from,
            &to,
            max_days_apart,
            limit,
        )
        .await?
        .into())
    }
}

pub(super) struct HouseholdLinksMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdLinksMutation<A>
{
    /// Link the two sides of one transfer between two of the household's
    /// accounts: money out of one, the same amount into the other (in
    /// another currency, any two opposite amounts), at most 14 days apart.
    /// Each then names the other, and both become kind `TRANSFER` (category
    /// `transfer.internal`), so no report counts either as spending or
    /// income. A proposal like `proposeHouseholdEnrichment` (source `LLM`,
    /// unconfirmed, with a 0–100 confidence): confirm it with
    /// `confirmHouseholdEnrichment`. Refused when either side is already
    /// linked to something else, is split, has a refund link, or has a kind
    /// a person or rule set to anything but `TRANSFER`. Linking the same
    /// pair again changes nothing. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_transfer(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        other_txn_id: ID,
        confidence: i32,
    ) -> Result<HouseholdLinkResult> {
        Ok(links::transfer(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            other_txn_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Link a refund (money in) to the purchase it gives money back for
    /// (money out, dated on or before it), so a report can net one against
    /// the other. The refund becomes kind `REFUND`; the purchase lists it
    /// in `refundedByTxnIds`. A purchase's refunds in its own currency
    /// can't add up to more than it; one in another currency keeps both
    /// amounts, unchecked. A proposal (source `LLM`, unconfirmed,
    /// with a 0–100 confidence), like `linkHouseholdTransfer`. Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_refund(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        refund_txn_id: ID,
        purchase_txn_id: ID,
        confidence: i32,
    ) -> Result<HouseholdLinkResult> {
        Ok(links::refund(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            refund_txn_id.as_str(),
            purchase_txn_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Remove a link — a person's decision that it was wrong. `TRANSFER`
    /// clears both sides; `REFUND` (name the refund) clears it and its
    /// entry on the purchase. Kinds and categories stay as they are, and
    /// can be changed again once unlinked. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn unlink_household_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        link: HouseholdLinkKind,
    ) -> Result<HouseholdLinkResult> {
        Ok(links::unlink(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            link.into(),
        )
        .await?
        .into())
    }

    /// Link one transaction to the record it is the bank's side of in one
    /// of Toolbox's finance instances: `INVOICE_PAYMENT` (money in, against
    /// the finalized invoice `recordId`) or `EXPENSE` (money out, the
    /// expense `recordId`). The caller must be a member of that finance
    /// instance too; a record they can't see is `NOT_FOUND`, like one that
    /// doesn't exist. Only the ids are stored. A proposal (source `LLM`,
    /// unconfirmed, with a 0–100 confidence) that replaces an unconfirmed
    /// link and leaves a confirmed one alone (`skipped`). Changes nothing
    /// in the finance instance. To remove it, `confirmHouseholdEnrichment`
    /// with `clear: [FINANCE]`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_finance_record(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        kind: HouseholdFinanceLinkKind,
        record_id: ID,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(links::link_finance_record(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            kind.into(),
            record_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Record what one transaction in another currency (a US card used in
    /// Australia) came to in AUD, exactly, as a receipt or purchase
    /// confirmation says: `audCents`, a positive magnitude whatever the
    /// transaction's sign. Reports then use it in place of a figure
    /// converted at the day's rate, and the parts of a split share it in
    /// proportion. A proposal (source `LLM`, unconfirmed, with a 0–100
    /// confidence) that replaces an unconfirmed amount and leaves a
    /// confirmed one alone (`skipped`). To remove it,
    /// `confirmHouseholdEnrichment` with `clear: [AUD_AMOUNT]`. Refuses a
    /// transaction already in AUD. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn set_household_aud_amount(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        aud_cents: i64,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(links::set_aud_amount(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            aud_cents,
            confidence,
        )
        .await?
        .into())
    }

    /// Split one transaction into 2–20 parts that add up to its amount
    /// exactly, each signed like it and carrying the enrichment values that
    /// differ from the transaction's own (a supermarket shop that was part
    /// gift). Replaces an unconfirmed split; a confirmed one is left alone
    /// (`skipped`). A proposal (source `LLM`, unconfirmed, with a 0–100
    /// confidence). To remove a split, `confirmHouseholdEnrichment` with
    /// `clear: [SPLITS]`. A linked transfer can't be split. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn split_household_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        parts: Vec<HouseholdSplitInput>,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(links::split(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            &into_all(parts),
            confidence,
        )
        .await?
        .into())
    }
}
