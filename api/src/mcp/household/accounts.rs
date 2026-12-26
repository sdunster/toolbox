//! A household's bank, card, loan and brokerage accounts.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::accounts::{self, AccountInput, LinkedAccount};
use crate::mcp::args::{Arg, Choice, Every, Flat, Id, Patch, choices, missing, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_accounts",
            "List household accounts",
            "List the accounts of a HOUSEHOLD instance (bank, card, loan and brokerage \
             accounts), open ones by name. Closed accounts are included only when \
             `includeClosed` is true. A receipt names its card by its last four digits: pass \
             them as `cardEnding` to get just the account that card draws on (an empty list \
             means no account records that card yet - ask the user which account it is, then \
             record it with update_household_account's `cardEndings` so nobody has to ask \
             again).",
            list,
        )
        .returns(|| wrap("accounts", json!({ "type": "array", "items": schema() }))),
        Tool::write(
            "create_household_account",
            "Add household account",
            "Add an account to a HOUSEHOLD instance. `name`, `institution` and `accountType` are \
             required; currency defaults to AUD.",
            create,
        )
        .returns(|| wrap("account", schema())),
        Tool::write(
            "update_household_account",
            "Update household account",
            "Change a household account. Only the fields you pass change; an empty string clears \
             an optional one, and `holderPersonIds` replaces the whole list. There is no delete: \
             set `closedOn` instead.",
            update,
        )
        .returns(|| wrap("account", schema()))
        .idempotent(true),
    ]
}

choices! {
    db::HouseholdAccountType {
        Transaction => "TRANSACTION",
        Savings => "SAVINGS",
        Offset => "OFFSET",
        CreditCard => "CREDIT_CARD",
        Mortgage => "MORTGAGE",
        Loan => "LOAN",
        Brokerage => "BROKERAGE",
        Other => "OTHER",
    }
}

const INSTITUTION: &str = "Lowercase slug for the bank or provider, e.g. \"nab\", \"chase\", \
    \"apple\". Imports choose their parser by it.";

tool_args! {
    struct List {
        instance_id: String,
        include_closed: bool,
        card_ending: Option<String> = "The last four digits of a card, e.g. \"5037\".",
    }

    struct Create, missing: ["instanceId", "name", "institution", "accountType"] {
        instance_id: String,
        name: String,
        institution: String = INSTITUTION,
        account_type: db::HouseholdAccountType,
        offsets_account_id: Option<String> = "The MORTGAGE or LOAN account this deposit account \
            offsets.",
        details: Flat<Details>,
    }

    struct Update {
        id: String,
        name: Option<String>,
        institution: Option<String> = INSTITUTION,
        account_type: Option<db::HouseholdAccountType>,
        offsets_account_id: Patch<String> = "The MORTGAGE or LOAN account this deposit account \
            offsets; empty string clears it.",
        details: Flat<Details>,
    }

    /// What an account may leave out. An empty string is an unset one.
    struct Details {
        currency: Patch<String> = "ISO code; defaults to AUD.",
        account_number: Patch<String> = "As the bank prints it; spaces and '-' are stripped. \
            Unique in the household. Imports check a file against it.",
        card_endings: Option<Whole<String>> = "The last four digits of every card that draws on \
            this account, e.g. [\"5037\", \"6600\"] for a physical card and its Apple Pay one: \
            what a receipt prints, so list_household_accounts can find the account from it. \
            Replaces the whole list. No other account may list the same ending.",
        holder_person_ids: Option<Whole<Id>> = "Ids from list_household_people — both people for \
            a joint account.",
        opened_on: Patch<String> = "YYYY-MM-DD.",
        closed_on: Patch<String> = "YYYY-MM-DD; marks it closed or no longer used.",
        notes: Patch<String>,
    }
}

/// A list that replaces the one an account has. Anything else given in its
/// place is refused: ignoring it would say the change was made.
#[derive(Clone, Debug)]
struct Whole<T>(Vec<T>);

impl<T: Arg> Arg for Whole<T> {
    fn schema() -> Value {
        Every::<T>::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        match Every::parse(path, value)? {
            Some(Every(list)) => Ok(Some(Self(list))),
            None => Err(missing(path)),
        }
    }
}

impl Details {
    /// Put over `account`, each one that isn't given left as it is.
    fn apply(self, account: &mut AccountInput) {
        account.currency = self.currency.over(account.currency.take());
        account.account_number = self.account_number.over(account.account_number.take());
        account.opened_on = self.opened_on.over(account.opened_on.take());
        account.closed_on = self.closed_on.over(account.closed_on.take());
        account.notes = self.notes.over(account.notes.take());
        if let Some(Whole(endings)) = self.card_endings {
            account.card_endings = endings;
        }
        if let Some(Whole(people)) = self.holder_person_ids {
            account.holder_person_ids = people.into_iter().map(|id| id.0).collect();
        }
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let ending = args.card_ending.as_deref();
    let found = accounts::list(app, who, &args.instance_id, args.include_closed, ending).await?;
    let found = accounts::linked(app, who, found).await?;
    let found: Vec<_> = found.iter().map(view).collect();
    Ok(json!({ "accounts": found }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let mut input = AccountInput {
        name: args.name,
        institution: args.institution,
        account_type: args.account_type,
        currency: None,
        account_number: None,
        card_endings: vec![],
        holder_person_ids: vec![],
        offsets_account_id: args.offsets_account_id.filter(|id| !id.is_empty()),
        opened_on: None,
        closed_on: None,
        notes: None,
    };
    args.details.0.apply(&mut input);
    let account = accounts::create(app, who, &args.instance_id, &input).await?;
    one(app, *who, account).await
}

/// `accounts::update` replaces the whole account, so what isn't given is taken
/// from the current one.
async fn update(app: &impl ToolApp, who: Writer<'_>, args: Update) -> Result<Value> {
    let Some(current) = accounts::get(app, *who, &args.id).await? else {
        bail!("Account not found (or you are not a member of its household)");
    };
    let input = args.over(current.fields);
    let account = accounts::update(app, who, &current.id, &input).await?;
    one(app, *who, account).await
}

impl Update {
    fn over(self, current: db::HouseholdAccountFields) -> AccountInput {
        let mut input = AccountInput {
            name: self.name.unwrap_or(current.name),
            institution: self.institution.unwrap_or(current.institution),
            account_type: self.account_type.unwrap_or(current.account_type),
            currency: Some(current.currency),
            account_number: current.account_number,
            card_endings: current.card_endings,
            holder_person_ids: current.holder_person_ids,
            offsets_account_id: self.offsets_account_id.over(current.offsets_account_id),
            opened_on: current.opened_on,
            closed_on: current.closed_on,
            notes: current.notes,
        };
        self.details.0.apply(&mut input);
        input
    }
}

async fn one(app: &impl ToolApp, who: Actor<'_>, account: db::HouseholdAccount) -> Result<Value> {
    let account = accounts::linked(app, who, vec![account]).await?;
    Ok(json!({ "account": account.first().map(view) }))
}

fn view(a: &LinkedAccount) -> Value {
    let (account, f) = (&a.account, &a.account.fields);
    let holders = a.holders.iter();
    json!({
        "id": account.id,
        "name": f.name,
        "institution": f.institution,
        "accountType": f.account_type.name(),
        "currency": f.currency,
        "accountNumber": f.account_number,
        "cardEndings": f.card_endings,
        "holders": holders
            .map(|p| json!({ "id": p.id, "name": p.fields.name }))
            .collect::<Vec<_>>(),
        "offsetsAccount": a.offsets.as_ref()
            .map(|o| json!({ "id": o.id, "name": o.fields.name })),
        "openedOn": f.opened_on,
        "closedOn": f.closed_on,
        "notes": f.notes,
        "createdAt": account.created_at,
        "updatedAt": account.updated_at,
    })
}

fn schema() -> Value {
    let named = json!({
        "type": "object",
        "properties": { "id": { "type": "string" }, "name": { "type": "string" } },
    });
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "institution": { "type": "string", "description": "Lowercase slug, e.g. \"nab\"." },
            "accountType": { "type": "string", "enum": db::HouseholdAccountType::names() },
            "currency": { "type": "string", "description": "ISO code, e.g. AUD." },
            "accountNumber": { "type": ["string", "null"] },
            "cardEndings": { "type": "array", "items": { "type": "string" },
                "description": "The last four digits of each card that draws on the account \
                    (a physical card, a wallet's virtual one) - what a receipt prints." },
            "holders": { "type": "array", "items": named },
            "offsetsAccount": { "anyOf": [named, { "type": "null" }] },
            "openedOn": { "type": ["string", "null"], "description": "YYYY-MM-DD." },
            "closedOn": { "type": ["string", "null"], "description": "YYYY-MM-DD; set means closed or no longer used." },
            "notes": { "type": ["string", "null"] },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::args::read_object;

    fn merged(args: Value) -> AccountInput {
        let mut given = args;
        given["id"] = json!("a");
        let current = db::HouseholdAccountFields {
            name: "Everyday".into(),
            institution: "nab".into(),
            account_type: db::HouseholdAccountType::Transaction,
            currency: "AUD".into(),
            account_number: Some("366080922".into()),
            card_endings: vec!["5037".into()],
            holder_person_ids: vec!["p1".into(), "p2".into()],
            offsets_account_id: Some("loan".into()),
            opened_on: Some("2021-12-03".into()),
            closed_on: None,
            notes: Some("debit cards".into()),
        };
        let args: Update = read_object("", &given).unwrap();
        args.over(current)
    }

    #[test]
    fn an_update_keeps_what_it_is_not_given() {
        let account = merged(json!({ "notes": "", "name": "Main" }));
        assert_eq!(account.name, "Main");
        assert_eq!(account.notes, None);
        assert_eq!(account.account_number.as_deref(), Some("366080922"));
        assert_eq!(account.offsets_account_id.as_deref(), Some("loan"));
        assert_eq!(account.holder_person_ids, ["p1", "p2"]);
        assert_eq!(account.card_endings, ["5037"]);
    }

    #[test]
    fn an_update_replaces_a_list_whole() {
        let account = merged(json!({ "cardEndings": ["6600"] }));
        assert_eq!(account.card_endings, ["6600"]);
        let account = merged(json!({
            "cardEndings": [], "holderPersonIds": [], "offsetsAccountId": "",
        }));
        assert!(account.card_endings.is_empty() && account.holder_person_ids.is_empty());
        assert_eq!(account.offsets_account_id, None);
    }

    #[test]
    fn what_is_not_a_list_is_refused_in_the_place_of_one() {
        for bad in [json!(null), json!("5037")] {
            let read = read_object::<Update>("", &json!({ "id": "a", "cardEndings": bad }));
            assert_eq!(
                read.unwrap_err(),
                "Missing or invalid \"cardEndings\" argument"
            );
        }
    }

    #[test]
    fn a_new_account_needs_its_name_bank_and_type() {
        let read = |v: Value| read_object::<Create>("", &v).map(|_| ());
        let missing = |name: &str| Err(format!("Missing or invalid \"{name}\" argument"));
        let mut given = json!({ "instanceId": "i" });
        for (name, value) in [
            ("name", "X"),
            ("institution", "nab"),
            ("accountType", "SAVINGS"),
        ] {
            assert_eq!(read(given.clone()), missing(name));
            given[name] = json!(value);
        }
        assert_eq!(read(given), Ok(()));
    }
}
