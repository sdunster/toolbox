//! Transactions: listing, searching and counting what needs attention. See
//! `household::service::transactions`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::transactions;
use crate::{db, household};

use super::enrichment::{
    HouseholdEnrichmentValues, HouseholdFieldProvenance, HouseholdTxnKind, provenance_of,
};
use super::links::HouseholdTxnLinks;
use crate::graphql::convert::{id_strings, into_all};

/// One transaction (`household_txn`) — what the bank's export says, never
/// edited.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransaction {
    pub id: ID,
    /// Always set on an imported transaction. On a provisional one, the
    /// account it is expected to be paid from — `null` when that wasn't
    /// known; matching it to its bank transaction settles it.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`.
    pub posted_date: String,
    /// Signed from the account's perspective (a purchase is negative), in
    /// `currency`.
    pub amount_cents: i64,
    pub currency: String,
    /// As the bank wrote it.
    pub description: String,
    pub balance_after_cents: Option<i64>,
    /// The bank's own type (`EFTPOS DEBIT`), category and merchant name.
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    /// The import that added it, and its line in that file; `null` for a
    /// transaction entered by hand (`manual`).
    pub batch_id: Option<ID>,
    pub line_no: Option<i32>,
    /// Entered from a receipt and still waiting for its bank transaction
    /// (`createHouseholdProvisionalTransaction`): counted as spending like
    /// any other, but nothing a bank has said yet.
    pub provisional: bool,
    /// Entered by hand rather than imported — still `true` once it has
    /// been matched or voided (when `provisional` is `false`).
    pub manual: bool,
    /// What a manual transaction was entered from, as its creator gave it.
    pub source_ref: Option<String>,
    /// On a manual transaction that was matched: the imported transaction
    /// that took its place, with its values and receipts.
    pub matched_txn_id: Option<ID>,
    /// Unix seconds; set on a manual transaction that was voided.
    pub voided_at: Option<i64>,
    pub void_reason: Option<String>,
    /// On an imported transaction: the provisional one matched to it.
    pub provisional_match: Option<HouseholdProvisionalMatchInfo>,
    /// What it means — see `proposeHouseholdEnrichment`. Every field is
    /// `null`/empty until something sets it.
    #[graphql(flatten)]
    pub enrichment: HouseholdEnrichmentValues,
    /// Its links to other transactions and its split, if any.
    #[graphql(flatten)]
    pub links: HouseholdTxnLinks,
    /// Where each set enrichment field came from.
    pub provenance: Vec<HouseholdFieldProvenance>,
    /// Set while a person has flagged it for follow-up
    /// (`flagHouseholdFollowUp`): they want to be asked about it.
    pub follow_up: Option<HouseholdFollowUp>,
}

/// The provisional transaction an imported one took over from.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalMatchInfo {
    pub provisional_txn_id: ID,
    /// 0–100: how sure whoever matched them was.
    pub confidence: i32,
    /// Unix seconds.
    pub matched_at: i64,
}

/// A person's "ask me about this one" mark on a transaction.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFollowUp {
    /// What they want to be asked, if they said.
    pub note: Option<String>,
    /// Unix seconds.
    pub flagged_at: i64,
    pub flagged_by_user_id: Option<ID>,
}

impl From<db::HouseholdTxn> for HouseholdTransaction {
    fn from(t: db::HouseholdTxn) -> Self {
        let provisional = t.is_provisional();
        Self {
            id: ID(t.id),
            account_id: t.account_id.map(ID),
            posted_date: t.posted_date,
            amount_cents: t.amount_cents,
            currency: t.currency,
            description: t.raw_description,
            balance_after_cents: t.balance_after_cents,
            bank_txn_type: t.bank_txn_type,
            bank_category: t.bank_category,
            bank_merchant: t.bank_merchant,
            provisional,
            manual: t.manual.is_some(),
            batch_id: t.manual.is_none().then(|| ID(t.batch_id.clone())),
            line_no: t.manual.is_none().then_some(t.line_no as i32),
            source_ref: t.manual.as_ref().and_then(|m| m.source_ref.clone()),
            matched_txn_id: t
                .manual
                .as_ref()
                .and_then(|m| m.matched_txn_id.clone())
                .map(ID),
            voided_at: t
                .manual
                .as_ref()
                .and_then(|m| m.voided_at)
                .map(|v| v as i64),
            void_reason: t.manual.as_ref().and_then(|m| m.void_reason.clone()),
            provisional_match: t.matched.as_ref().map(|m| HouseholdProvisionalMatchInfo {
                provisional_txn_id: ID(m.provisional_txn_id.clone()),
                confidence: m.confidence.into(),
                matched_at: m.matched_at as i64,
            }),
            provenance: provenance_of(&t.enrichment),
            follow_up: t.enrichment.follow_up.as_ref().map(|f| HouseholdFollowUp {
                note: f.note.clone(),
                flagged_at: f.flagged_at as i64,
                flagged_by_user_id: f.flagged_by_user_id.clone().map(ID),
            }),
            links: (&t.enrichment).into(),
            enrichment: (&t.enrichment).into(),
        }
    }
}

/// What `householdTransactions` narrows its listing by; every condition
/// given must hold.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdTransactionFilter {
    /// Words (at most 8, ignoring case and order) looked for in everything
    /// the transaction is known by: the bank's description and merchant
    /// name, its merchant, tags and split notes, its receipts' merchant
    /// names, and the lines on its receipts. Each must appear in its own
    /// text or, with the others, in one receipt line
    /// (`householdTransactionSearchLines` says which).
    pub search: Option<String>,
    /// Words (at most 8) that must each appear in the description or the
    /// bank's merchant name, ignoring case and order.
    pub description_contains: Option<String>,
    /// Bounds on the amount's magnitude, in cents, inclusive: the sign is
    /// ignored, so a purchase of -42.10 and its refund both match 4210.
    /// Give both the same to look for one amount.
    pub min_amount_cents: Option<i64>,
    pub max_amount_cents: Option<i64>,
    /// Only transactions given this merchant.
    pub merchant_id: Option<ID>,
    /// `true`: only those with a receipt; `false`: only those without.
    pub has_receipt: Option<bool>,
    /// Only transactions of this kind.
    pub kind: Option<HouseholdTxnKind>,
    /// A category id (`food.groceries`), or a group (`food`) for every
    /// category in it. A split transaction matches when any part does.
    pub category: Option<String>,
    /// Only transactions of this event (any part of a split one).
    pub event_id: Option<ID>,
    /// Only transactions for this person (any part of a split one).
    pub beneficiary_person_id: Option<ID>,
    /// Only the transactions this statement import added.
    pub batch_id: Option<ID>,
    /// `true`: money in only; `false`: money out only.
    pub money_in: Option<bool>,
    /// `true`: only those with a value still waiting for a person's yes;
    /// `false`: only those with none.
    pub unconfirmed: Option<bool>,
    /// `true`: only those flagged for follow-up; `false`: only the others.
    pub flagged: Option<bool>,
    /// `true`: only open provisional transactions; `false`: only the
    /// bank's.
    pub provisional: Option<bool>,
    /// Only those that need this attention (`householdTransactionIssueCounts`
    /// says how many each issue has).
    pub issue: Option<HouseholdTxnIssue>,
}

/// A receipt line that made a transaction match a search.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSearchLine {
    pub txn_id: ID,
    pub receipt_id: ID,
    /// 1-based, in the receipt's order.
    pub line: i32,
    pub name: String,
    /// As printed, in the receipt's currency.
    pub amount_cents: i64,
}

/// Something about a transaction that still needs attention. A check is
/// dismissed for one transaction with a tag: `no-link` (an unlinked
/// transfer, refund or business expense that is right as it is),
/// `no-receipt` or `no-spread`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdTxnIssue {
    /// No kind yet, so counted nowhere.
    NoKind,
    /// Spending or a refund with no category (or a split part without one).
    NoCategory,
    /// A transfer not linked to its other side (a transfer to an account
    /// nobody imports belongs in `transfer.external`).
    UnlinkedTransfer,
    /// Money in, as spending or a refund, not linked to its purchase.
    UnlinkedRefund,
    /// Spending of $100 or more in a category that calls for a receipt
    /// (or business spending) with none attached.
    MissingReceipt,
    /// Spending of $200 or more in a category usually paid for a period
    /// (insurance, registration, rates, water, accounting) that isn't
    /// spread.
    NotSpread,
    /// Entered by hand and not yet matched to its bank transaction.
    Provisional,
    /// Another currency with neither an exact AUD amount nor a rate.
    Unconverted,
    /// Flagged for follow-up.
    Flagged,
    /// Business spending not linked to an expense in a finance instance.
    BusinessUnlinked,
}

impl From<HouseholdTxnIssue> for household::issues::Issue {
    fn from(i: HouseholdTxnIssue) -> Self {
        use household::issues::Issue as I;
        match i {
            HouseholdTxnIssue::NoKind => I::NoKind,
            HouseholdTxnIssue::NoCategory => I::NoCategory,
            HouseholdTxnIssue::UnlinkedTransfer => I::UnlinkedTransfer,
            HouseholdTxnIssue::UnlinkedRefund => I::UnlinkedRefund,
            HouseholdTxnIssue::MissingReceipt => I::MissingReceipt,
            HouseholdTxnIssue::NotSpread => I::NotSpread,
            HouseholdTxnIssue::Provisional => I::Provisional,
            HouseholdTxnIssue::Unconverted => I::Unconverted,
            HouseholdTxnIssue::Flagged => I::Flagged,
            HouseholdTxnIssue::BusinessUnlinked => I::BusinessUnlinked,
        }
    }
}

impl From<household::issues::Issue> for HouseholdTxnIssue {
    fn from(i: household::issues::Issue) -> Self {
        use household::issues::Issue as I;
        match i {
            I::NoKind => Self::NoKind,
            I::NoCategory => Self::NoCategory,
            I::UnlinkedTransfer => Self::UnlinkedTransfer,
            I::UnlinkedRefund => Self::UnlinkedRefund,
            I::MissingReceipt => Self::MissingReceipt,
            I::NotSpread => Self::NotSpread,
            I::Provisional => Self::Provisional,
            I::Unconverted => Self::Unconverted,
            I::Flagged => Self::Flagged,
            I::BusinessUnlinked => Self::BusinessUnlinked,
        }
    }
}

/// How many transactions in a range have one issue.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnIssueCount {
    pub issue: HouseholdTxnIssue,
    pub count: i32,
}

impl From<(household::issues::Issue, i32)> for HouseholdTxnIssueCount {
    fn from((issue, count): (household::issues::Issue, i32)) -> Self {
        Self {
            issue: issue.into(),
            count,
        }
    }
}

impl From<HouseholdTransactionFilter> for transactions::TransactionFilter {
    fn from(f: HouseholdTransactionFilter) -> Self {
        Self {
            search: f.search,
            description_contains: f.description_contains,
            min_amount_cents: f.min_amount_cents,
            max_amount_cents: f.max_amount_cents,
            merchant_id: f.merchant_id.map(|i| i.0),
            has_receipt: f.has_receipt,
            kind: f.kind.map(Into::into),
            category: f.category,
            event_id: f.event_id.map(|i| i.0),
            beneficiary_person_id: f.beneficiary_person_id.map(|i| i.0),
            batch_id: f.batch_id.map(|i| i.0),
            money_in: f.money_in,
            unconfirmed: f.unconfirmed,
            flagged: f.flagged,
            provisional: f.provisional,
            issue: f.issue.map(Into::into),
        }
    }
}

impl From<transactions::SearchLine> for HouseholdSearchLine {
    fn from(l: transactions::SearchLine) -> Self {
        Self {
            txn_id: ID(l.txn_id),
            receipt_id: ID(l.item.receipt_id),
            line: l.item.line as i32,
            name: l.item.name,
            amount_cents: l.item.amount_cents,
        }
    }
}

pub(super) struct HouseholdTransactionsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdTransactionsQuery<A> {
    /// The instance's transactions with these ids (at most 100), in the
    /// order asked — how a client reads the other side of a link
    /// (`transferTxnId`, `refundOfTxnId`). An id that is missing or belongs
    /// to another instance is left out. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transactions_by_id(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        ids: Vec<ID>,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            transactions::by_id(&**app, actor(ctx), instance_id.as_str(), &id_strings(ids)).await?,
        ))
    }

    /// A household instance's transactions dated `from..=to` (`YYYY-MM-DD`,
    /// at most two years), oldest first — every account's, or one's —
    /// optionally narrowed by `filter` (a search, amount, merchant, receipt…).
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
        filter: Option<HouseholdTransactionFilter>,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            transactions::list(
                &**app,
                actor(ctx),
                instance_id.as_str(),
                account_id.as_ref().map(|a| a.as_str()),
                &from,
                &to,
                &filter.unwrap_or_default().into(),
            )
            .await?,
        ))
    }

    /// The receipt lines that make a household instance's transactions
    /// dated `from..=to` match `householdTransactions(filter: { search })`
    /// — why each is in the list. None for a transaction whose own text
    /// (description, merchant, tags…) already has every word, and none at
    /// all without a `search`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transaction_search_lines(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
        search: Option<String>,
    ) -> Result<Vec<HouseholdSearchLine>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            transactions::search_lines(
                &**app,
                actor(ctx),
                instance_id.as_str(),
                account_id.as_ref().map(|a| a.as_str()),
                &from,
                &to,
                search.as_deref(),
            )
            .await?,
        ))
    }

    /// How many of a household instance's transactions dated `from..=to`
    /// (at most two years; every account's, or one's) need each kind of
    /// attention — every issue listed, zeros included. List them with
    /// `householdTransactions(filter: { issue })`. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transaction_issue_counts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
    ) -> Result<Vec<HouseholdTxnIssueCount>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            transactions::issue_counts(
                &**app,
                actor(ctx),
                instance_id.as_str(),
                account_id.as_ref().map(|a| a.as_str()),
                &from,
                &to,
            )
            .await?,
        ))
    }
}
