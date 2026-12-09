//! Provisional transactions: a purchase entered from its receipt before the
//! bank's export has it — see CLAUDE.md's "Provisional transactions" entry.
//! The pure rules: what one may be, which imported transactions could be
//! its bank side, and how the two become one when they are matched.
//!
//! **The imported transaction survives a match.** It is the bank's fact,
//! with the identity every later import is compared against; the
//! provisional one is superseded, and what it knew — its enrichment, its
//! receipts — moves across ([`merge`]). **The server never matches by
//! itself**: [`suggest`] only lists candidates.

use crate::db::{
    EnrichmentSource, HouseholdAccount, HouseholdTxn, ManualTxn, TxnEnrichment, TxnSplit,
};
use crate::finance;

use super::enrich::{self, Field};
use super::statement::normalize_description;

/// Longest description, source reference and void reason, in characters.
pub const MAX_DESCRIPTION_LEN: usize = 200;
pub const MAX_SOURCE_REF_LEN: usize = 300;
pub const MAX_VOID_REASON_LEN: usize = 200;
/// Largest amount, in cents either way.
pub const MAX_AMOUNT_CENTS: i64 = 100_000_000_000;
/// How far apart a provisional transaction and its bank side may be dated
/// to be suggested as a pair: a card purchase posts a few days after it was
/// made, and a receipt is occasionally dated a day after the charge.
pub const MATCH_WINDOW_DAYS: i64 = 7;
/// An open provisional transaction is stale once its account's imports
/// reach this many days past it: its bank side should have turned up.
pub const STALE_AFTER_DAYS: i64 = 7;

/// A provisional transaction as it arrives.
#[derive(Clone, Debug)]
pub struct RawProvisional<'a> {
    /// `YYYY-MM-DD`, the day of the purchase.
    pub date: &'a str,
    /// Signed from the account's side: a purchase is negative.
    pub amount_cents: i64,
    /// Defaults to the account's; required when no account is given.
    pub currency: Option<&'a str>,
    pub description: &'a str,
    pub source_ref: Option<&'a str>,
}

fn text(raw: &str, field: &str, max: usize) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > max {
        return Err(format!("{field} cannot be longer than {max} characters"));
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

/// Check a provisional transaction and build its row (not yet enriched).
/// `account` is where its bank transaction is expected, `None` when that
/// isn't known (matching it settles it). `today` (`YYYY-MM-DD`) bounds the
/// date: a receipt is never from the future, bar a day's slack for time
/// zones.
pub fn build(
    id: &str,
    instance_id: &str,
    account: Option<&HouseholdAccount>,
    raw: &RawProvisional<'_>,
    created_by_user_id: Option<&str>,
    now: u64,
    today: &str,
) -> Result<HouseholdTxn, String> {
    let date = finance::validate_item_date(raw.date)?;
    if finance::report::days_between(today, &date) > 1 {
        return Err(format!("{date} is in the future"));
    }
    if let Some(account) = account
        && account
            .fields
            .closed_on
            .as_deref()
            .is_some_and(|closed| closed < date.as_str())
    {
        return Err(format!(
            "account {} was closed before {date}",
            account.fields.name
        ));
    }
    if raw.amount_cents == 0 || raw.amount_cents.abs() > MAX_AMOUNT_CENTS {
        return Err(
            "amountCents must not be zero: negative for a purchase, positive for money in".into(),
        );
    }
    let currency = match raw.currency.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let c = c.to_ascii_uppercase();
            crate::db::validate_currency_code(&c)?;
            c
        }
        None => match account {
            Some(a) => a.fields.currency.clone(),
            None => return Err("currency is required when no account is given".into()),
        },
    };
    let description = text(raw.description, "description", MAX_DESCRIPTION_LEN)?
        .ok_or_else(|| "description cannot be empty".to_string())?;
    let source_ref = match raw.source_ref {
        Some(r) => text(r, "sourceRef", MAX_SOURCE_REF_LEN)?,
        None => None,
    };
    Ok(HouseholdTxn {
        id: id.to_string(),
        instance_id: instance_id.to_string(),
        account_id: account.map(|a| a.id.clone()),
        // After the day's imported rows (`#0001`…), and unique.
        posted_key: format!("{date}#m{id}"),
        posted_date: date,
        amount_cents: raw.amount_cents,
        currency,
        description_norm: normalize_description(&description),
        raw_description: description,
        balance_after_cents: None,
        bank_txn_type: None,
        bank_category: None,
        bank_merchant: None,
        fingerprint: String::new(),
        fingerprint_version: 0,
        occurrence_idx: 0,
        batch_id: String::new(),
        line_no: 0,
        created_at: now,
        superseded_at: None,
        superseded_by: None,
        manual: Some(ManualTxn {
            source_ref,
            created_by_user_id: created_by_user_id.map(str::to_string),
            matched_txn_id: None,
            voided_at: None,
            void_reason: None,
        }),
        matched: None,
        enrichment: TxnEnrichment::default(),
        enrichment_version: 0,
    })
}

/// What `updateHouseholdProvisionalTransaction` may correct; `None` leaves
/// a field as it is. The account is passed to [`edit`] separately (it is
/// an object, not a string), and `sourceRef` can't change at all — it is
/// the idempotency key the row's reservation was written under.
#[derive(Clone, Debug, Default)]
pub struct ProvisionalEdit<'a> {
    pub date: Option<&'a str>,
    pub amount_cents: Option<i64>,
    pub currency: Option<&'a str>,
    pub description: Option<&'a str>,
}

impl ProvisionalEdit<'_> {
    pub fn is_empty(&self) -> bool {
        self.date.is_none()
            && self.amount_cents.is_none()
            && self.currency.is_none()
            && self.description.is_none()
    }
}

/// An open provisional transaction with `changes` applied, and the
/// enrichment fields that had to follow (a split's parts, scaled to a new
/// amount). `account` is the account it should have afterwards — the
/// current one unless the caller is changing it.
///
/// Everything goes through [`build`] again, so a corrected row is held to
/// exactly what a new one is. **A currency is never defaulted here**: an
/// edit that names none keeps the row's own, even when the account
/// changes, so moving a purchase to another card never silently
/// re-denominates it.
///
/// Values that were made *about* the old figures aren't carried over
/// quietly: an exact AUD amount, or a finance link whose direction a new
/// sign would contradict, is refused (the caller clears it first); a
/// split is scaled pro rata to the new amount, or refused if a part would
/// round to nothing.
pub fn edit(
    current: &HouseholdTxn,
    account: Option<&HouseholdAccount>,
    changes: &ProvisionalEdit<'_>,
    today: &str,
) -> Result<(HouseholdTxn, Vec<Field>), String> {
    let manual = current
        .manual
        .as_ref()
        .ok_or("only a provisional transaction can be edited")?;
    if current.superseded_at.is_some() {
        return Err(if manual.voided_at.is_some() {
            "it was voided, and a voided transaction can't be edited".to_string()
        } else {
            "it was matched to an imported transaction: edit the imported one's meaning \
             instead, or unmatch it first"
                .to_string()
        });
    }
    let mut next = build(
        &current.id,
        &current.instance_id,
        account,
        &RawProvisional {
            date: changes.date.unwrap_or(&current.posted_date),
            amount_cents: changes.amount_cents.unwrap_or(current.amount_cents),
            currency: Some(changes.currency.unwrap_or(&current.currency)),
            description: changes.description.unwrap_or(&current.raw_description),
            source_ref: manual.source_ref.as_deref(),
        },
        manual.created_by_user_id.as_deref(),
        current.created_at,
        today,
    )?;
    next.manual = current.manual.clone();
    next.enrichment = current.enrichment.clone();
    next.enrichment_version = current.enrichment_version;

    let amount_changed = next.amount_cents != current.amount_cents;
    let currency_changed = next.currency != current.currency;
    let e = &current.enrichment;
    if (amount_changed || currency_changed) && e.aud_cents.is_some() {
        return Err(
            "it carries an exact AUD amount worked out from the old figures: clear it first \
             (confirm_household_enrichment with clear: [AUD_AMOUNT], the user's decision), \
             then set it again"
                .into(),
        );
    }
    if e.finance_link.is_some() && next.amount_cents.signum() != current.amount_cents.signum() {
        return Err(
            "it is linked to a finance record, which fixes whether it is money in or out: \
             remove the link first (confirm_household_enrichment with clear: [FINANCE])"
                .into(),
        );
    }
    let mut changed = Vec::new();
    if amount_changed && !e.splits.is_empty() {
        let scaled = scale_splits(&e.splits, current.amount_cents, next.amount_cents).ok_or(
            "its split can't follow the new amount (a part would round to nothing): clear the \
             split first, or split it again afterwards",
        )?;
        next.enrichment.splits = scaled;
        changed.push(Field::Splits);
    }
    Ok((next, changed))
}

pub fn validate_void_reason(reason: Option<&str>) -> Result<Option<String>, String> {
    match reason {
        Some(r) => text(r, "reason", MAX_VOID_REASON_LEN),
        None => Ok(None),
    }
}

/// Whether an imported transaction could be anybody's bank side at all:
/// live, not already matched, and not one half of a linked transfer.
pub fn is_matchable(bank: &HouseholdTxn) -> bool {
    bank.manual.is_none()
        && bank.superseded_at.is_none()
        && bank.matched.is_none()
        && bank.enrichment.transfer_txn_id.is_none()
}

/// How good a candidate pair is; smaller is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Closeness {
    /// The provisional one named another account (never set when it named
    /// none: every account is as likely).
    pub other_account: bool,
    pub days_apart: i64,
}

/// How close `bank` is to being `provisional`'s bank side, `None` when it
/// can't be suggested: the same amount in the same currency, dated within
/// [`MATCH_WINDOW_DAYS`]. A pair that differs in amount (a tip, a
/// surcharge, another currency) is never suggested — it can only be matched
/// by naming both.
pub fn closeness(provisional: &HouseholdTxn, bank: &HouseholdTxn) -> Option<Closeness> {
    if !provisional.is_provisional() || !is_matchable(bank) {
        return None;
    }
    if bank.currency != provisional.currency || bank.amount_cents != provisional.amount_cents {
        return None;
    }
    let days_apart =
        finance::report::days_between(&provisional.posted_date, &bank.posted_date).abs();
    (days_apart <= MATCH_WINDOW_DAYS).then_some(Closeness {
        other_account: provisional
            .account_id
            .as_ref()
            .is_some_and(|a| bank.account_id.as_ref() != Some(a)),
        days_apart,
    })
}

/// The imported transactions that could be `provisional`'s bank side,
/// closest first, as indexes into `bank`.
pub fn candidates(provisional: &HouseholdTxn, bank: &[HouseholdTxn]) -> Vec<usize> {
    let mut found: Vec<(Closeness, &str, usize)> = bank
        .iter()
        .enumerate()
        .filter_map(|(i, b)| closeness(provisional, b).map(|c| (c, b.posted_key.as_str(), i)))
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, i)| i).collect()
}

/// Candidate pairs `(provisional, bank)` as indexes, each transaction in at
/// most one, the closest pairs taken first. For a person or their AI client
/// to accept; nothing here is a decision.
pub fn suggest(provisionals: &[HouseholdTxn], bank: &[HouseholdTxn]) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(Closeness, &str, &str, usize, usize)> = Vec::new();
    for (p, provisional) in provisionals.iter().enumerate() {
        for (b, candidate) in bank.iter().enumerate() {
            if let Some(c) = closeness(provisional, candidate) {
                pairs.push((
                    c,
                    provisional.posted_key.as_str(),
                    candidate.posted_key.as_str(),
                    p,
                    b,
                ));
            }
        }
    }
    pairs.sort();
    let mut used_p = vec![false; provisionals.len()];
    let mut used_b = vec![false; bank.len()];
    let mut out = Vec::new();
    for (_, _, _, p, b) in pairs {
        if !used_p[p] && !used_b[b] {
            used_p[p] = true;
            used_b[b] = true;
            out.push((p, b));
        }
    }
    out.sort();
    out
}

/// Whether an open provisional transaction has waited too long: the
/// imports of its account are complete through `covered_through`
/// (`YYYY-MM-DD`), which is [`STALE_AFTER_DAYS`] or more past it, and it is
/// still unmatched — so it is probably being counted twice, or never
/// reached the account. For one with no account, `covered_through` is how
/// far every account it could be in is covered ([`covered_through_any`]).
pub fn is_stale(provisional: &HouseholdTxn, covered_through: Option<&str>) -> bool {
    provisional.is_provisional()
        && covered_through.is_some_and(|through| {
            finance::report::days_between(&provisional.posted_date, through) >= STALE_AFTER_DAYS
        })
}

/// How far the imports reach of every account an account-less provisional
/// transaction could have been paid from — the open accounts in its
/// currency, given as `(account, covered through)` — which is the earliest
/// of them: it is only stale once none of them could still be hiding its
/// bank side. `None` when any of them has no imports, or there are none.
pub fn covered_through_any<'a>(
    provisional: &HouseholdTxn,
    accounts: impl IntoIterator<Item = (&'a HouseholdAccount, Option<&'a str>)>,
) -> Option<&'a str> {
    let mut earliest: Option<&str> = None;
    let mut any = false;
    for (account, covered) in accounts {
        if account.fields.currency != provisional.currency
            || account
                .fields
                .closed_on
                .as_deref()
                .is_some_and(|closed| closed < provisional.posted_date.as_str())
        {
            continue;
        }
        any = true;
        let covered = covered?;
        earliest = Some(earliest.map_or(covered, |e| e.min(covered)));
    }
    if any { earliest } else { None }
}

/// What [`merge`] made of a pair.
#[derive(Clone, Debug, PartialEq)]
pub struct Merged {
    /// The imported transaction's enrichment after the match.
    pub enrichment: TxnEnrichment,
    /// Fields taken from the provisional transaction.
    pub taken: Vec<Field>,
    /// Fields the provisional one had that the imported one kept its own
    /// value for, because a person set or confirmed it.
    pub kept: Vec<Field>,
    /// The amounts differ, so the provisional one's split was scaled to
    /// the imported one's amount.
    pub splits_scaled: bool,
    /// …or couldn't be (a part would round to nothing) and was left behind.
    pub splits_dropped: bool,
}

/// Why a pair can't be matched, if it can't.
pub fn check_pair(
    provisional: &HouseholdTxn,
    bank: &HouseholdTxn,
    allow_amount_difference: bool,
) -> Result<(), String> {
    if provisional.manual.is_none() {
        return Err(format!(
            "{} is an imported transaction, not a provisional one",
            provisional.id
        ));
    }
    if !provisional.is_provisional() {
        return Err(format!(
            "provisional transaction {} was already matched or voided",
            provisional.id
        ));
    }
    if bank.manual.is_some() {
        return Err(format!(
            "{} is a provisional transaction: match it to one a bank's export supplied",
            bank.id
        ));
    }
    if bank.superseded_at.is_some() {
        return Err(format!("transaction {} was superseded", bank.id));
    }
    if let Some(m) = &bank.matched {
        return Err(format!(
            "transaction {} is already matched to provisional transaction {}",
            bank.id, m.provisional_txn_id
        ));
    }
    if bank.enrichment.transfer_txn_id.is_some() {
        return Err(format!(
            "transaction {} is one side of a linked transfer, not a purchase",
            bank.id
        ));
    }
    let p = &provisional.enrichment;
    if p.transfer_txn_id.is_some()
        || p.refund_of_txn_id.is_some()
        || !p.refunded_by_txn_ids.is_empty()
    {
        return Err(format!(
            "provisional transaction {} is linked to another transaction: unlink it first",
            provisional.id
        ));
    }
    if provisional.amount_cents.signum() != bank.amount_cents.signum() {
        return Err("one is money in and the other money out".into());
    }
    let same =
        provisional.currency == bank.currency && provisional.amount_cents == bank.amount_cents;
    if !same && !allow_amount_difference {
        return Err(format!(
            "the provisional transaction is for {} {} cents and the imported one for {} {}: \
             pass allowAmountDifference if they are the same purchase (a tip, a surcharge, \
             another currency) — the imported amount is the one kept",
            provisional.currency, provisional.amount_cents, bank.currency, bank.amount_cents
        ));
    }
    Ok(())
}

/// Copy one field's value and its provenance from `from` to `to`.
pub fn copy_field(to: &mut TxnEnrichment, from: &TxnEnrichment, field: Field) {
    match field {
        Field::Kind => to.kind = from.kind,
        Field::Category => to.category = from.category.clone(),
        Field::Merchant => to.merchant_id = from.merchant_id.clone(),
        Field::Tags => to.tags = from.tags.clone(),
        Field::Beneficiary => to.beneficiary_person_id = from.beneficiary_person_id.clone(),
        Field::Essential => to.essential = from.essential,
        Field::Business => to.business = from.business,
        Field::Event => to.event_id = from.event_id.clone(),
        Field::Splits => to.splits = from.splits.clone(),
        Field::Finance => to.finance_link = from.finance_link.clone(),
        Field::Spread => to.spread = from.spread.clone(),
        Field::AudAmount => to.aud_cents = from.aud_cents,
        // Never carried: `check_pair` refuses a linked provisional.
        Field::Transfer | Field::Refund => {}
    }
    match from.prov.get(field.as_str()) {
        Some(p) => {
            to.prov.insert(field.as_str().to_string(), p.clone());
        }
        None => {
            to.prov.remove(field.as_str());
        }
    }
}

/// `parts` (summing to `from`) scaled to sum to `to` exactly, in the same
/// proportions — differences of a cumulative figure, like a spread's
/// shares. `None` when a part would round to nothing.
fn scale_splits(parts: &[TxnSplit], from: i64, to: i64) -> Option<Vec<TxnSplit>> {
    if from == 0 {
        return None;
    }
    let (from, to) = (i128::from(from), i128::from(to));
    let mut out = Vec::with_capacity(parts.len());
    let (mut running, mut before) = (0i128, 0i128);
    for part in parts {
        running += i128::from(part.amount_cents);
        let n = to * running;
        let half = from.abs() / 2;
        // Half away from zero, whatever the signs.
        let through = if (n >= 0) == (from > 0) {
            (n.abs() + half) / from.abs()
        } else {
            -((n.abs() + half) / from.abs())
        };
        let amount = (through - before) as i64;
        if amount == 0 || amount.signum() != (to.signum() as i64) {
            return None;
        }
        out.push(TxnSplit {
            amount_cents: amount,
            ..part.clone()
        });
        before = through;
    }
    Some(out)
}

/// The imported transaction's enrichment once `provisional` is matched to
/// it (a pair [`check_pair`] allows).
///
/// **The provisional one's values win** — over nothing at all, an AI
/// client's guess, and a rule alike — because they were made with the
/// receipt in hand and the imported one's only with the bank's
/// description. That is the one place a rule's value gives way to an AI
/// client's. **A person's decision never gives way**: a field of the
/// imported transaction that a person set or confirmed is kept, and so is
/// a kind its refund link pins. Each field arrives with its own provenance,
/// so what was unconfirmed is still in the review queue afterwards.
///
/// **A purchase entered in AUD and matched to a transaction in another
/// currency gives it its exact AUD amount** (`enrich::set_aud_amount`, at
/// the match's `confidence`): the receipt's figure is what the purchase
/// came to in AUD, which no exchange rate reproduces.
pub fn merge(provisional: &HouseholdTxn, bank: &HouseholdTxn, confidence: u8) -> Merged {
    let (from, current) = (&provisional.enrichment, &bank.enrichment);
    let mut enrichment = current.clone();
    let (mut taken, mut kept) = (Vec::new(), Vec::new());
    let (mut splits_scaled, mut splits_dropped) = (false, false);
    for field in Field::ALL {
        if matches!(field, Field::Transfer | Field::Refund) || !enrich::is_set(from, field) {
            continue;
        }
        let decided = current
            .prov
            .get(field.as_str())
            .is_some_and(|p| p.confirmed || p.source == EnrichmentSource::Human);
        let pinned = field == Field::Kind
            && enrich::pinned_kind(current).is_some_and(|k| from.kind != Some(k));
        if (decided && enrich::is_set(current, field)) || pinned {
            kept.push(field);
            continue;
        }
        let before = enrichment.clone();
        copy_field(&mut enrichment, from, field);
        if field == Field::Splits && provisional.amount_cents != bank.amount_cents {
            match scale_splits(&from.splits, provisional.amount_cents, bank.amount_cents) {
                Some(parts) => {
                    enrichment.splits = parts;
                    splits_scaled = true;
                }
                None => {
                    enrichment = before;
                    splits_dropped = true;
                    continue;
                }
            }
        } else if field == Field::Splits && provisional.currency != bank.currency {
            // The same number in another currency: the parts stand as they are.
            splits_scaled = true;
        }
        if enrichment != before {
            taken.push(field);
        }
    }
    if provisional.currency == "AUD" && bank.currency != "AUD" && provisional.amount_cents != 0 {
        match enrich::set_aud_amount(&enrichment, provisional.amount_cents.abs(), confidence) {
            enrich::AudOutcome::Applied(e) => {
                enrichment = *e;
                taken.push(Field::AudAmount);
            }
            enrich::AudOutcome::Skipped => kept.push(Field::AudAmount),
            enrich::AudOutcome::Unchanged => {}
        }
    }
    if enrichment.follow_up.is_none() {
        enrichment.follow_up = from.follow_up.clone();
    }
    Merged {
        enrichment,
        taken,
        kept,
        splits_scaled,
        splits_dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        EnrichmentPatch, FieldProvenance, HouseholdAccountFields, HouseholdAccountType,
        ProvisionalMatch, TxnKind,
    };

    fn account() -> HouseholdAccount {
        HouseholdAccount {
            id: "a1".into(),
            instance_id: "i1".into(),
            fields: HouseholdAccountFields {
                name: "Card".into(),
                institution: "nab".into(),
                account_type: HouseholdAccountType::CreditCard,
                currency: "AUD".into(),
                account_number: None,
                card_endings: Vec::new(),
                holder_person_ids: Vec::new(),
                offsets_account_id: None,
                opened_on: None,
                closed_on: None,
                notes: None,
            },
            created_at: 0,
            updated_at: 0,
        }
    }

    fn raw<'a>(date: &'a str, amount_cents: i64) -> RawProvisional<'a> {
        RawProvisional {
            date,
            amount_cents,
            currency: None,
            description: " Bunnings  Warehouse ",
            source_ref: Some("<msg-1@example.test>"),
        }
    }

    fn provisional(id: &str, date: &str, amount: i64) -> HouseholdTxn {
        build(
            id,
            "i1",
            Some(&account()),
            &raw(date, amount),
            Some("u1"),
            100,
            "2026-02-01",
        )
        .unwrap()
    }

    fn bank(id: &str, account: &str, date: &str, amount: i64) -> HouseholdTxn {
        HouseholdTxn {
            id: id.into(),
            account_id: Some(account.into()),
            posted_date: date.into(),
            posted_key: format!("{date}#0001"),
            amount_cents: amount,
            fingerprint: format!("fp-{id}"),
            fingerprint_version: 1,
            batch_id: "b1".into(),
            line_no: 1,
            manual: None,
            ..provisional(id, date, amount)
        }
    }

    fn prov(source: EnrichmentSource, confirmed: bool) -> FieldProvenance {
        FieldProvenance {
            source,
            confidence: 90,
            confirmed,
            rule_id: None,
        }
    }

    fn with(mut e: TxnEnrichment, field: Field, p: FieldProvenance) -> TxnEnrichment {
        e.prov.insert(field.as_str().to_string(), p);
        e
    }

    #[test]
    fn a_provisional_row_is_built_and_checked() {
        let t = provisional("p1", "2026-01-10", -3300);
        assert!(t.is_provisional());
        assert_eq!(t.currency, "AUD");
        assert_eq!(t.raw_description, "Bunnings  Warehouse");
        assert_eq!(t.description_norm, "BUNNINGS WAREHOUSE");
        assert_eq!(t.posted_key, "2026-01-10#mp1");
        // After any imported row of the day, before the next day's.
        assert!(t.posted_key.as_str() > "2026-01-10#9999");
        assert!(t.posted_key.as_str() < "2026-01-10~");
        // The same source is the same reservation, whatever the row's id.
        assert_eq!(t.key_id(), provisional("p2", "2026-01-11", -1).key_id());
        let mut anonymous = raw("2026-01-10", -3300);
        anonymous.source_ref = None;
        let a = build(
            "p3",
            "i1",
            Some(&account()),
            &anonymous,
            None,
            0,
            "2026-02-01",
        )
        .unwrap();
        assert_eq!(a.key_id(), "i1#manual#id#p3");

        let a = account();
        for bad in [
            raw("2026-02-05", -3300),
            raw("10/01/2026", -3300),
            raw("2026-01-10", 0),
        ] {
            assert!(
                build("p", "i1", Some(&a), &bad, None, 0, "2026-02-01").is_err(),
                "{bad:?}"
            );
        }
        let mut blank = raw("2026-01-10", -3300);
        blank.description = "  ";
        assert!(build("p", "i1", Some(&a), &blank, None, 0, "2026-02-01").is_err());
        let mut usd = raw("2026-01-10", -3300);
        usd.currency = Some("usd");
        assert_eq!(
            build("p", "i1", Some(&a), &usd, None, 0, "2026-02-01")
                .unwrap()
                .currency,
            "USD"
        );
        let mut closed = account();
        closed.fields.closed_on = Some("2025-12-31".into());
        assert!(
            build(
                "p",
                "i1",
                Some(&closed),
                &raw("2026-01-10", -3300),
                None,
                0,
                "2026-02-01"
            )
            .is_err()
        );
    }

    fn usd_account() -> HouseholdAccount {
        let mut a = account();
        a.fields.currency = "USD".into();
        a
    }

    /// A provisional row entered on a USD card without naming a currency —
    /// the mistake `edit` exists to correct.
    fn on_usd_card(amount: i64) -> HouseholdTxn {
        build(
            "t1",
            "i1",
            Some(&usd_account()),
            &raw("2026-01-30", amount),
            Some("u1"),
            100,
            "2026-02-01",
        )
        .unwrap()
    }

    #[test]
    fn a_wrong_currency_is_corrected_in_place() {
        let t = on_usd_card(-20510);
        assert_eq!(t.currency, "USD");
        let (fixed, changed) = edit(
            &t,
            Some(&usd_account()),
            &ProvisionalEdit {
                currency: Some("aud"),
                ..Default::default()
            },
            "2026-02-01",
        )
        .unwrap();
        assert_eq!(fixed.currency, "AUD");
        assert!(changed.is_empty());
        // Everything else, identity included, is as it was.
        assert_eq!(fixed.id, t.id);
        assert_eq!(fixed.amount_cents, -20510);
        assert_eq!(fixed.posted_key, t.posted_key);
        assert_eq!(fixed.created_at, t.created_at);
        assert_eq!(fixed.manual, t.manual);
        assert_eq!(fixed.account_id, t.account_id);
        assert_eq!(fixed.key_id(), t.key_id());
    }

    #[test]
    fn an_edit_never_defaults_the_currency() {
        let t = on_usd_card(-20510);
        // Moving it to an AUD account leaves it in USD unless told otherwise.
        let (moved, _) = edit(
            &t,
            Some(&account()),
            &ProvisionalEdit {
                description: Some("Bunnings"),
                ..Default::default()
            },
            "2026-02-01",
        )
        .unwrap();
        assert_eq!(moved.account_id.as_deref(), Some("a1"));
        assert_eq!(moved.currency, "USD");
        assert_eq!(moved.raw_description, "Bunnings");
        assert_eq!(moved.description_norm, normalize_description("Bunnings"));
    }

    #[test]
    fn a_new_date_moves_the_sort_key_and_is_checked_like_a_new_row() {
        let t = on_usd_card(-20510);
        let (moved, _) = edit(
            &t,
            Some(&usd_account()),
            &ProvisionalEdit {
                date: Some("2026-01-02"),
                amount_cents: Some(-100),
                ..Default::default()
            },
            "2026-02-01",
        )
        .unwrap();
        assert_eq!(moved.posted_date, "2026-01-02");
        assert_eq!(moved.posted_key, "2026-01-02#mt1");
        assert_eq!(moved.amount_cents, -100);
        let refused = |changes: ProvisionalEdit<'_>| {
            edit(&t, Some(&usd_account()), &changes, "2026-02-01").unwrap_err()
        };
        assert!(
            refused(ProvisionalEdit {
                date: Some("2026-03-01"),
                ..Default::default()
            })
            .contains("future")
        );
        assert!(
            refused(ProvisionalEdit {
                amount_cents: Some(0),
                ..Default::default()
            })
            .contains("amountCents")
        );
        assert!(
            refused(ProvisionalEdit {
                description: Some("  "),
                ..Default::default()
            })
            .contains("description")
        );
        assert!(
            refused(ProvisionalEdit {
                currency: Some("dollars"),
                ..Default::default()
            })
            .contains("currency")
        );
    }

    #[test]
    fn only_an_open_provisional_row_can_be_edited() {
        let changes = ProvisionalEdit {
            currency: Some("AUD"),
            ..Default::default()
        };
        let imported = bank("b1", "a1", "2026-01-30", -20510);
        assert!(edit(&imported, Some(&account()), &changes, "2026-02-01").is_err());

        let mut matched = on_usd_card(-20510);
        matched.superseded_at = Some(200);
        matched.manual.as_mut().unwrap().matched_txn_id = Some("b1".into());
        let e = edit(&matched, Some(&usd_account()), &changes, "2026-02-01").unwrap_err();
        assert!(e.contains("matched"), "{e}");

        let mut voided = on_usd_card(-20510);
        voided.superseded_at = Some(200);
        voided.manual.as_mut().unwrap().voided_at = Some(200);
        let e = edit(&voided, Some(&usd_account()), &changes, "2026-02-01").unwrap_err();
        assert!(e.contains("voided"), "{e}");
    }

    #[test]
    fn a_split_follows_a_corrected_amount_and_an_aud_amount_must_be_cleared() {
        let mut t = on_usd_card(-1000);
        t.enrichment.splits = vec![
            TxnSplit {
                amount_cents: -600,
                note: None,
                values: EnrichmentPatch::default(),
            },
            TxnSplit {
                amount_cents: -400,
                note: None,
                values: EnrichmentPatch::default(),
            },
        ];
        let (fixed, changed) = edit(
            &t,
            Some(&usd_account()),
            &ProvisionalEdit {
                amount_cents: Some(-2000),
                ..Default::default()
            },
            "2026-02-01",
        )
        .unwrap();
        assert_eq!(changed, vec![Field::Splits]);
        let parts: Vec<i64> = fixed
            .enrichment
            .splits
            .iter()
            .map(|p| p.amount_cents)
            .collect();
        assert_eq!(parts, vec![-1200, -800]);

        // Too small to carry two parts: refused, not silently dropped.
        assert!(
            edit(
                &t,
                Some(&usd_account()),
                &ProvisionalEdit {
                    amount_cents: Some(-1),
                    ..Default::default()
                },
                "2026-02-01",
            )
            .is_err()
        );

        let mut aud = on_usd_card(-1000);
        aud.enrichment.aud_cents = Some(1500);
        let e = edit(
            &aud,
            Some(&usd_account()),
            &ProvisionalEdit {
                currency: Some("AUD"),
                ..Default::default()
            },
            "2026-02-01",
        )
        .unwrap_err();
        assert!(e.contains("AUD amount"), "{e}");
        // Changing something else leaves it be.
        assert!(
            edit(
                &aud,
                Some(&usd_account()),
                &ProvisionalEdit {
                    description: Some("x"),
                    ..Default::default()
                },
                "2026-02-01",
            )
            .is_ok()
        );
    }

    #[test]
    fn a_finance_link_fixes_the_direction() {
        let mut t = on_usd_card(-1000);
        t.enrichment.finance_link = Some(crate::db::TxnFinanceLink {
            instance_id: "f1".into(),
            kind: crate::db::FinanceLinkKind::Expense,
            id: "e1".into(),
        });
        let flip = ProvisionalEdit {
            amount_cents: Some(1000),
            ..Default::default()
        };
        assert!(edit(&t, Some(&usd_account()), &flip, "2026-02-01").is_err());
        let same = ProvisionalEdit {
            amount_cents: Some(-1200),
            ..Default::default()
        };
        assert!(edit(&t, Some(&usd_account()), &same, "2026-02-01").is_ok());
    }

    #[test]
    fn a_provisional_row_may_name_no_account() {
        let mut r = raw("2026-01-10", -3300);
        // Without an account there is no currency to default to.
        assert!(
            build("p", "i1", None, &r, None, 0, "2026-02-01")
                .unwrap_err()
                .contains("currency")
        );
        r.currency = Some("aud");
        let t = build("p", "i1", None, &r, None, 0, "2026-02-01").unwrap();
        assert_eq!(t.account_id, None);
        assert_eq!(t.instance_id, "i1");
        assert_eq!(t.currency, "AUD");
        assert!(t.is_provisional());
        // Every account is as likely: candidates are ranked by date alone.
        let rows = [
            bank("b1", "a1", "2026-01-12", -3300),
            bank("b2", "a2", "2026-01-11", -3300),
        ];
        assert_eq!(candidates(&t, &rows), vec![1, 0]);
        assert!(check_pair(&t, &rows[0], false).is_ok());
    }

    #[test]
    fn an_account_less_one_is_stale_only_once_every_account_is_past_it() {
        let mut r = raw("2026-01-10", -3300);
        r.currency = Some("AUD");
        let t = build("p", "i1", None, &r, None, 0, "2026-02-01").unwrap();
        let a1 = account();
        let mut a2 = account();
        a2.id = "a2".into();
        let mut usd = account();
        usd.id = "a3".into();
        usd.fields.currency = "USD".into();
        let mut closed = account();
        closed.id = "a4".into();
        closed.fields.closed_on = Some("2025-12-31".into());
        // The earliest of the accounts it could be in; another currency's
        // and one closed before it don't count.
        let through = covered_through_any(
            &t,
            [
                (&a1, Some("2026-01-20")),
                (&a2, Some("2026-01-17")),
                (&usd, None),
                (&closed, None),
            ],
        );
        assert_eq!(through, Some("2026-01-17"));
        assert!(is_stale(&t, through));
        // One with no imports could still be hiding it.
        assert_eq!(
            covered_through_any(&t, [(&a1, Some("2026-01-20")), (&a2, None)]),
            None
        );
        assert_eq!(covered_through_any(&t, [(&usd, Some("2026-03-01"))]), None);
    }

    #[test]
    fn candidates_are_the_same_amount_a_few_days_apart() {
        let p = provisional("p1", "2026-01-10", -3300);
        let rows = [
            bank("b1", "a1", "2026-01-12", -3300),
            bank("b2", "a2", "2026-01-10", -3300),
            bank("b3", "a1", "2026-01-30", -3300),
            bank("b4", "a1", "2026-01-11", -3301),
            bank("b5", "a1", "2026-01-09", -3300),
        ];
        // The named account first, then by how close; never a different
        // amount or one outside the window.
        assert_eq!(candidates(&p, &rows), vec![4, 0, 1]);
        // Not one that is taken, superseded or a transfer.
        let mut taken = bank("b6", "a1", "2026-01-10", -3300);
        taken.matched = Some(ProvisionalMatch {
            provisional_txn_id: "other".into(),
            confidence: 90,
            matched_at: 0,
            matched_by_user_id: None,
            before: TxnEnrichment::default(),
        });
        let mut gone = bank("b7", "a1", "2026-01-10", -3300);
        gone.superseded_at = Some(1);
        let mut transfer = bank("b8", "a1", "2026-01-10", -3300);
        transfer.enrichment.transfer_txn_id = Some("x".into());
        assert!(candidates(&p, &[taken, gone, transfer, p.clone()]).is_empty());
    }

    #[test]
    fn suggestions_pair_each_transaction_once() {
        let ps = [
            provisional("p1", "2026-01-10", -3300),
            provisional("p2", "2026-01-12", -3300),
            provisional("p3", "2026-01-12", -999),
        ];
        let rows = [
            bank("b1", "a1", "2026-01-13", -3300),
            bank("b2", "a1", "2026-01-11", -3300),
        ];
        // p2↔b1 (a day apart) and p1↔b2 (a day apart); p3 has nothing.
        assert_eq!(suggest(&ps, &rows), vec![(0, 1), (1, 0)]);
        assert!(suggest(&ps[2..], &rows).is_empty());
    }

    #[test]
    fn stale_once_imports_have_passed_it() {
        let p = provisional("p1", "2026-01-10", -3300);
        assert!(!is_stale(&p, None));
        assert!(!is_stale(&p, Some("2026-01-16")));
        assert!(is_stale(&p, Some("2026-01-17")));
        let mut done = p.clone();
        done.superseded_at = Some(1);
        assert!(!is_stale(&done, Some("2026-03-01")));
    }

    #[test]
    fn pairs_that_cannot_be_matched_are_refused() {
        let p = provisional("p1", "2026-01-10", -3300);
        let b = bank("b1", "a1", "2026-01-12", -3300);
        assert!(check_pair(&p, &b, false).is_ok());
        // Two imported ones, two provisional ones, the wrong way round.
        assert!(check_pair(&b, &b, false).is_err());
        assert!(check_pair(&p, &p, false).is_err());
        // A different amount only on request; never a different direction.
        let dearer = bank("b2", "a1", "2026-01-12", -3350);
        assert!(
            check_pair(&p, &dearer, false)
                .unwrap_err()
                .contains("allowAmountDifference")
        );
        assert!(check_pair(&p, &dearer, true).is_ok());
        let mut usd = b.clone();
        usd.currency = "USD".into();
        assert!(check_pair(&p, &usd, false).is_err());
        assert!(check_pair(&p, &usd, true).is_ok());
        assert!(check_pair(&p, &bank("b3", "a1", "2026-01-12", 3300), true).is_err());
        // Already done, or linked elsewhere.
        let mut matched = p.clone();
        matched.superseded_at = Some(1);
        assert!(check_pair(&matched, &b, false).is_err());
        let mut linked = p.clone();
        linked.enrichment.refund_of_txn_id = Some("x".into());
        assert!(check_pair(&linked, &b, false).is_err());
        let mut transfer = b.clone();
        transfer.enrichment.transfer_txn_id = Some("x".into());
        assert!(check_pair(&p, &transfer, false).is_err());
    }

    #[test]
    fn the_receipts_values_win_except_over_a_person() {
        let mut p = provisional("p1", "2026-01-10", -3300);
        p.enrichment.kind = Some(TxnKind::Spend);
        p.enrichment.category = Some("home.maintenance".into());
        p.enrichment.merchant_id = Some("m-receipt".into());
        p.enrichment.tags = vec!["garden".into()];
        for f in [Field::Kind, Field::Category, Field::Merchant, Field::Tags] {
            p.enrichment = with(p.enrichment, f, prov(EnrichmentSource::Llm, false));
        }
        let mut b = bank("b1", "a1", "2026-01-12", -3300);
        // A rule's category gives way; a person's merchant doesn't.
        b.enrichment.category = Some("shopping.general".into());
        b.enrichment = with(
            b.enrichment,
            Field::Category,
            prov(EnrichmentSource::Rule, false),
        );
        b.enrichment.merchant_id = Some("m-person".into());
        b.enrichment = with(
            b.enrichment,
            Field::Merchant,
            prov(EnrichmentSource::Human, true),
        );
        b.enrichment.essential = Some(true);
        b.enrichment = with(
            b.enrichment,
            Field::Essential,
            prov(EnrichmentSource::Rule, false),
        );

        let m = merge(&p, &b, 90);
        assert_eq!(m.taken, vec![Field::Kind, Field::Category, Field::Tags]);
        assert_eq!(m.kept, vec![Field::Merchant]);
        assert_eq!(m.enrichment.category.as_deref(), Some("home.maintenance"));
        assert_eq!(m.enrichment.prov["category"].source, EnrichmentSource::Llm);
        assert_eq!(m.enrichment.merchant_id.as_deref(), Some("m-person"));
        assert!(m.enrichment.prov["merchant"].confirmed);
        // What the receipt said nothing about is left as it was.
        assert_eq!(m.enrichment.essential, Some(true));
        assert_eq!(
            m.enrichment.prov["essential"].source,
            EnrichmentSource::Rule
        );
        // A confirmed rule value is a person's decision too.
        b.enrichment = with(
            b.enrichment,
            Field::Category,
            prov(EnrichmentSource::Rule, true),
        );
        assert!(merge(&p, &b, 90).kept.contains(&Field::Category));
        // Nothing to bring: nothing changes.
        let empty = provisional("p2", "2026-01-10", -3300);
        let m = merge(&empty, &b, 90);
        assert_eq!(m.enrichment, b.enrichment);
        assert!(m.taken.is_empty() && m.kept.is_empty());
    }

    #[test]
    fn a_split_follows_the_imported_amount() {
        let part = |amount_cents: i64, category: &str| TxnSplit {
            amount_cents,
            note: None,
            values: EnrichmentPatch {
                category: Some(category.into()),
                ..Default::default()
            },
        };
        let mut p = provisional("p1", "2026-01-10", -3000);
        p.enrichment.splits = vec![part(-1000, "a"), part(-2000, "b")];
        p.enrichment = with(
            p.enrichment,
            Field::Splits,
            prov(EnrichmentSource::Llm, false),
        );
        // The same amount: carried as it is.
        let m = merge(&p, &bank("b1", "a1", "2026-01-12", -3000), 90);
        assert_eq!(m.enrichment.splits, p.enrichment.splits);
        assert!(!m.splits_scaled && !m.splits_dropped);
        // A surcharge on the card: scaled, still adding up.
        let m = merge(&p, &bank("b2", "a1", "2026-01-12", -3045), 90);
        let amounts: Vec<i64> = m.enrichment.splits.iter().map(|s| s.amount_cents).collect();
        assert_eq!(amounts, vec![-1015, -2030]);
        assert_eq!(m.enrichment.splits[1].values.category.as_deref(), Some("b"));
        assert!(m.splits_scaled);
        assert_eq!(m.taken, vec![Field::Splits]);
        // A refund's parts are money in, and scale the same way.
        let mut refund = provisional("p3", "2026-01-10", 3000);
        refund.enrichment.splits = vec![part(1000, "a"), part(2000, "b")];
        let m = merge(&refund, &bank("b3", "a1", "2026-01-12", 2999), 90);
        let amounts: Vec<i64> = m.enrichment.splits.iter().map(|s| s.amount_cents).collect();
        assert_eq!(amounts, vec![1000, 1999]);
        // A part that would round to nothing: the split stays behind.
        let mut tiny = provisional("p4", "2026-01-10", -3000);
        tiny.enrichment.splits = vec![part(-1, "a"), part(-2999, "b")];
        let m = merge(&tiny, &bank("b4", "a1", "2026-01-12", -100), 90);
        assert!(m.enrichment.splits.is_empty());
        assert!(m.splits_dropped && m.taken.is_empty());
        // A confirmed split on the imported side is the person's.
        let mut b = bank("b5", "a1", "2026-01-12", -3000);
        b.enrichment.splits = vec![part(-1500, "x"), part(-1500, "y")];
        b.enrichment = with(
            b.enrichment,
            Field::Splits,
            prov(EnrichmentSource::Llm, true),
        );
        let m = merge(&p, &b, 90);
        assert_eq!(m.kept, vec![Field::Splits]);
        assert_eq!(m.enrichment.splits, b.enrichment.splits);
    }

    #[test]
    fn an_aud_receipt_gives_a_foreign_card_its_exact_amount() {
        // Bought for A$33.00 on a USD card that later shows US$21.45.
        let p = provisional("p1", "2026-01-10", -3300);
        let mut b = bank("b1", "a1", "2026-01-12", -2145);
        b.currency = "USD".into();
        let m = merge(&p, &b, 85);
        assert_eq!(m.enrichment.aud_cents, Some(3300));
        assert_eq!(m.taken, vec![Field::AudAmount]);
        let set = &m.enrichment.prov["aud_amount"];
        assert_eq!(
            (set.source, set.confidence, set.confirmed),
            (EnrichmentSource::Llm, 85, false)
        );
        // An amount a person confirmed on the imported side stays.
        b.enrichment.aud_cents = Some(3299);
        b.enrichment = with(
            b.enrichment,
            Field::AudAmount,
            prov(EnrichmentSource::Llm, true),
        );
        let m = merge(&p, &b, 85);
        assert_eq!(m.enrichment.aud_cents, Some(3299));
        assert_eq!(m.kept, vec![Field::AudAmount]);
        // The same currency on both sides: nothing to add.
        let m = merge(&p, &bank("b2", "a1", "2026-01-12", -3300), 85);
        assert_eq!(m.enrichment.aud_cents, None);
    }
}
