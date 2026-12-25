//! Household instances: a family's personal finances — see CLAUDE.md's
//! "Household" entry. The modules here hold the pure rules (validation, the
//! importers, dedup, reports); [`service`] holds the operations, which
//! authorise the caller, load rows and call them.

pub mod apple;
pub mod balance;
pub mod capital_one;
pub mod category;
pub mod chase;
pub mod checklist;
pub mod coverage;
pub mod enrich;
pub mod event;
pub mod filter;
pub mod fx;
pub mod import;
pub mod issues;
pub mod links;
pub mod nab;
pub mod ofx;
pub mod portfolio;
pub mod portfolio_workbook;
pub mod provisional;
pub mod receipt;
pub mod rules;
pub mod search;
pub mod service;
pub mod spread;
pub mod statement;
pub mod summary;

use crate::db::{
    self, HouseholdAccount, HouseholdAccountFields, HouseholdAccountType, HouseholdPerson,
    HouseholdPersonFields, HouseholdPersonKind,
};

/// Longest name (a person's or an account's), in characters.
pub const MAX_NAME_LEN: usize = 100;
/// Longest institution slug.
pub const MAX_INSTITUTION_LEN: usize = 40;
/// Longest account number once spaces and hyphens are stripped — an IBAN's
/// maximum, comfortably above any Australian or US account number.
pub const MAX_ACCOUNT_NUMBER_LEN: usize = 34;
/// Most card endings one account may list.
pub const MAX_CARD_ENDINGS: usize = 10;
/// Longest free-text note on an account.
pub const MAX_NOTES_LEN: usize = 2000;

fn require_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("name cannot be empty".into());
    }
    if trimmed.chars().count() > MAX_NAME_LEN {
        return Err(format!(
            "name cannot be longer than {MAX_NAME_LEN} characters"
        ));
    }
    Ok(trimmed.to_string())
}

/// Trim an optional text field; blank means none.
fn optional_text(raw: Option<&str>, field: &str, max: usize) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > max {
        return Err(format!("{field} cannot be longer than {max} characters"));
    }
    Ok(Some(trimmed.to_string()))
}

/// A merchant's name, trimmed and checked against the instance's others
/// (case-insensitively; `self_id` is the merchant being renamed).
pub fn validate_merchant_name(
    raw: &str,
    self_id: Option<&str>,
    merchants: &[db::HouseholdMerchant],
) -> Result<String, String> {
    let name = require_name(raw)?;
    let lower = name.to_lowercase();
    if let Some(other) = merchants
        .iter()
        .find(|m| Some(m.id.as_str()) != self_id && m.name.to_lowercase() == lower)
    {
        return Err(format!(
            "there is already a merchant called {:?} ({})",
            other.name, other.id
        ));
    }
    Ok(name)
}

/// A person's fields, trimmed and checked.
pub fn validate_person_fields(
    name: &str,
    kind: HouseholdPersonKind,
) -> Result<HouseholdPersonFields, String> {
    Ok(HouseholdPersonFields {
        name: require_name(name)?,
        kind,
    })
}

/// An institution slug: lowercased, `[a-z0-9_-]`, e.g. `nab`, `capital_one`.
/// It's what an import picks its parser by, so it has to be exact.
pub fn normalize_institution(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("institution cannot be empty".into());
    }
    if s.len() > MAX_INSTITUTION_LEN
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "{:?} is not a valid institution (letters, digits, '_' and '-' only, e.g. \"nab\")",
            raw.trim()
        ));
    }
    Ok(s)
}

/// An account number with spaces and hyphens stripped (`36-608-0922` →
/// `366080922`, matching how a NAB export prints it); letters and digits
/// only. Blank means none.
pub fn normalize_account_number(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let s: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() > MAX_ACCOUNT_NUMBER_LEN || !s.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!(
            "{:?} is not a valid account number (letters and digits; spaces and '-' are ignored)",
            raw.trim()
        ));
    }
    Ok(Some(s))
}

/// A card ending as a receipt prints it — `5037`, `*5037`, `•••• 5037`,
/// `xxxx-5037` — as its four digits. Anything else is refused.
pub fn normalize_card_ending(raw: &str) -> Result<String, String> {
    let digits: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '*' | '•' | '-' | 'x' | 'X' | '.'))
        .collect();
    if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
        Ok(digits)
    } else {
        Err(format!(
            "{:?} is not a card ending (the last four digits, e.g. \"5037\")",
            raw.trim()
        ))
    }
}

fn optional_date(raw: Option<&str>, field: &str) -> Result<Option<String>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => crate::finance::validate_item_date(s)
            .map(Some)
            .map_err(|e| format!("{field}: {e}")),
    }
}

/// `createHouseholdAccount`/`updateHouseholdAccount`'s input, before
/// validation.
#[derive(Clone, Debug, Default)]
pub struct AccountInput<'a> {
    pub name: &'a str,
    pub institution: &'a str,
    pub account_type: Option<HouseholdAccountType>,
    /// Absent or blank means `AUD`.
    pub currency: Option<&'a str>,
    pub account_number: Option<&'a str>,
    pub card_endings: &'a [String],
    pub holder_person_ids: &'a [String],
    pub offsets_account_id: Option<&'a str>,
    pub opened_on: Option<&'a str>,
    pub closed_on: Option<&'a str>,
    pub notes: Option<&'a str>,
}

/// Validate an account against the instance's other rows: `self_id` is the
/// account being updated (`None` on create), `accounts` every account of the
/// instance (it may include `self_id`'s own row), `people` every person.
///
/// - holders must be people of this instance (deduplicated, order kept);
/// - an account number must be unique among the instance's accounts;
/// - card endings are four digits, at most [`MAX_CARD_ENDINGS`], and no other
///   account of the instance may list the same one;
/// - `offsetsAccountId` must name another account of this instance that is a
///   mortgage or loan, and only a deposit account (transaction, savings,
///   offset) can offset one;
/// - `closedOn` can't be before `openedOn`.
pub fn validate_account_fields(
    input: &AccountInput<'_>,
    self_id: Option<&str>,
    accounts: &[HouseholdAccount],
    people: &[HouseholdPerson],
) -> Result<HouseholdAccountFields, String> {
    let name = require_name(input.name)?;
    let institution = normalize_institution(input.institution)?;
    let account_type = input
        .account_type
        .ok_or_else(|| "accountType is required".to_string())?;
    let currency = match input.currency.map(str::trim).filter(|s| !s.is_empty()) {
        None => "AUD".to_string(),
        Some(c) => {
            let c = c.to_ascii_uppercase();
            db::validate_currency_code(&c)?;
            c
        }
    };
    let account_number = normalize_account_number(input.account_number)?;
    if let Some(number) = &account_number
        && let Some(other) = accounts.iter().find(|a| {
            Some(a.id.as_str()) != self_id && a.fields.account_number.as_ref() == Some(number)
        })
    {
        return Err(format!(
            "account number {number} is already used by account {:?}",
            other.fields.name
        ));
    }

    let mut card_endings: Vec<String> = Vec::new();
    for raw in input.card_endings {
        let ending = normalize_card_ending(raw)?;
        if !card_endings.contains(&ending) {
            card_endings.push(ending);
        }
    }
    card_endings.sort();
    if card_endings.len() > MAX_CARD_ENDINGS {
        return Err(format!(
            "an account can list at most {MAX_CARD_ENDINGS} card endings"
        ));
    }
    for ending in &card_endings {
        if let Some(other) = accounts
            .iter()
            .find(|a| Some(a.id.as_str()) != self_id && a.fields.card_endings.contains(ending))
        {
            return Err(format!(
                "card ending {ending} already belongs to account {:?}",
                other.fields.name
            ));
        }
    }

    let mut holder_person_ids: Vec<String> = Vec::new();
    for id in input.holder_person_ids {
        let id = id.trim();
        if !people.iter().any(|p| p.id == id) {
            return Err(format!("holder {id:?} is not a person of this household"));
        }
        if !holder_person_ids.iter().any(|h| h == id) {
            holder_person_ids.push(id.to_string());
        }
    }

    let offsets_account_id = match input
        .offsets_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(target_id) => {
            if Some(target_id) == self_id {
                return Err("an account can't offset itself".into());
            }
            let target = accounts.iter().find(|a| a.id == target_id).ok_or_else(|| {
                format!("offsetsAccountId {target_id:?} is not an account of this household")
            })?;
            if !target.fields.account_type.is_offsettable_loan() {
                return Err(format!(
                    "{:?} is not a mortgage or loan, so nothing can offset it",
                    target.fields.name
                ));
            }
            if !account_type.is_deposit() {
                return Err(
                    "only a transaction, savings or offset account can offset a loan".into(),
                );
            }
            Some(target_id.to_string())
        }
    };

    let opened_on = optional_date(input.opened_on, "openedOn")?;
    let closed_on = optional_date(input.closed_on, "closedOn")?;
    if let (Some(o), Some(c)) = (&opened_on, &closed_on)
        && c < o
    {
        return Err(format!("closedOn {c} is before openedOn {o}"));
    }

    Ok(HouseholdAccountFields {
        name,
        institution,
        account_type,
        currency,
        account_number,
        card_endings,
        holder_person_ids,
        offsets_account_id,
        opened_on,
        closed_on,
        notes: optional_text(input.notes, "notes", MAX_NOTES_LEN)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str) -> HouseholdPerson {
        HouseholdPerson {
            id: id.into(),
            instance_id: "inst".into(),
            fields: HouseholdPersonFields {
                name: id.into(),
                kind: HouseholdPersonKind::Adult,
            },
            archived: false,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn account(id: &str, t: HouseholdAccountType, number: Option<&str>) -> HouseholdAccount {
        HouseholdAccount {
            id: id.into(),
            instance_id: "inst".into(),
            fields: HouseholdAccountFields {
                name: format!("Account {id}"),
                institution: "nab".into(),
                account_type: t,
                currency: "AUD".into(),
                account_number: number.map(Into::into),
                card_endings: vec![],
                holder_person_ids: vec![],
                offsets_account_id: None,
                opened_on: None,
                closed_on: None,
                notes: None,
            },
            created_at: 0,
            updated_at: 0,
        }
    }

    fn input<'a>(holders: &'a [String]) -> AccountInput<'a> {
        AccountInput {
            name: "  Everyday ",
            institution: " NAB ",
            account_type: Some(HouseholdAccountType::Transaction),
            holder_person_ids: holders,
            ..Default::default()
        }
    }

    #[test]
    fn card_endings_are_four_digits_unique_and_sorted() {
        for (raw, want) in [
            ("5037", "5037"),
            ("•••• 6600", "6600"),
            ("xxxx-0042", "0042"),
        ] {
            assert_eq!(normalize_card_ending(raw).unwrap(), want);
        }
        for bad in ["", "123", "12345", "abcd", "50 3"] {
            assert!(normalize_card_ending(bad).is_err(), "{bad}");
        }
        let endings = ["6600".to_string(), "5037".to_string(), "*5037".to_string()];
        let mut i = input(&[]);
        i.card_endings = &endings;
        let f = validate_account_fields(&i, None, &[], &[]).unwrap();
        assert_eq!(f.card_endings, vec!["5037", "6600"]);

        // Another account's ending is refused; the account's own is not.
        let mut other = account("a1", HouseholdAccountType::CreditCard, None);
        other.fields.card_endings = vec!["5037".into()];
        let err = validate_account_fields(&i, None, &[other.clone()], &[]).unwrap_err();
        assert!(err.contains("5037") && err.contains("Account a1"), "{err}");
        validate_account_fields(&i, Some("a1"), &[other], &[]).unwrap();

        let many: Vec<String> = (0..=MAX_CARD_ENDINGS).map(|n| format!("{n:04}")).collect();
        i.card_endings = &many;
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
    }

    #[test]
    fn defaults_and_normalises() {
        let f = validate_account_fields(&input(&[]), None, &[], &[]).unwrap();
        assert_eq!(f.name, "Everyday");
        assert_eq!(f.institution, "nab");
        assert_eq!(f.currency, "AUD");
        assert_eq!(f.account_number, None);
        assert!(f.holder_person_ids.is_empty());
    }

    #[test]
    fn account_number_is_stripped_and_unique() {
        let mut i = input(&[]);
        i.account_number = Some("36-608 0922");
        let f = validate_account_fields(&i, None, &[], &[]).unwrap();
        assert_eq!(f.account_number.as_deref(), Some("366080922"));

        let existing = [account(
            "a1",
            HouseholdAccountType::Savings,
            Some("366080922"),
        )];
        assert!(validate_account_fields(&i, None, &existing, &[]).is_err());
        // Its own number on update is fine.
        assert!(validate_account_fields(&i, Some("a1"), &existing, &[]).is_ok());

        i.account_number = Some("12/34");
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        i.account_number = Some("  ");
        assert_eq!(
            validate_account_fields(&i, None, &[], &[])
                .unwrap()
                .account_number,
            None
        );
    }

    #[test]
    fn holders_must_exist_and_are_deduplicated() {
        let people = [person("p1"), person("p2")];
        let holders = vec!["p1".to_string(), "p2".to_string(), "p1".to_string()];
        let f = validate_account_fields(&input(&holders), None, &[], &people).unwrap();
        assert_eq!(f.holder_person_ids, vec!["p1", "p2"]);
        let stranger = vec!["p9".to_string()];
        assert!(validate_account_fields(&input(&stranger), None, &[], &people).is_err());
    }

    #[test]
    fn offsets_only_a_loan_from_a_deposit_account() {
        let accounts = [
            account("loan", HouseholdAccountType::Mortgage, None),
            account("sav", HouseholdAccountType::Savings, None),
        ];
        let mut i = input(&[]);
        i.offsets_account_id = Some("loan");
        let f = validate_account_fields(&i, Some("me"), &accounts, &[]).unwrap();
        assert_eq!(f.offsets_account_id.as_deref(), Some("loan"));

        i.offsets_account_id = Some("sav");
        assert!(validate_account_fields(&i, Some("me"), &accounts, &[]).is_err());
        i.offsets_account_id = Some("missing");
        assert!(validate_account_fields(&i, Some("me"), &accounts, &[]).is_err());
        i.offsets_account_id = Some("loan");
        assert!(validate_account_fields(&i, Some("loan"), &accounts, &[]).is_err());
        i.account_type = Some(HouseholdAccountType::CreditCard);
        assert!(validate_account_fields(&i, Some("me"), &accounts, &[]).is_err());
    }

    #[test]
    fn dates_and_currency() {
        let mut i = input(&[]);
        i.currency = Some("usd");
        i.opened_on = Some("2021-12-03");
        i.closed_on = Some("2026-01-01");
        let f = validate_account_fields(&i, None, &[], &[]).unwrap();
        assert_eq!(f.currency, "USD");
        assert_eq!(f.closed_on.as_deref(), Some("2026-01-01"));

        i.closed_on = Some("2020-01-01");
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        i.closed_on = Some("2026-2-1");
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        i.closed_on = None;
        i.currency = Some("US");
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
    }

    #[test]
    fn required_fields() {
        let mut i = input(&[]);
        i.account_type = None;
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        let mut i = input(&[]);
        i.name = "  ";
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        let mut i = input(&[]);
        i.institution = "N A B";
        assert!(validate_account_fields(&i, None, &[], &[]).is_err());
        assert!(validate_person_fields(" ", HouseholdPersonKind::Child).is_err());
        assert_eq!(
            validate_person_fields(" Sam ", HouseholdPersonKind::Adult)
                .unwrap()
                .name,
            "Sam"
        );
    }
}
