//! The household's people and its accounts.

use crate::db::HasID;

// ── Household (household instances only — see CLAUDE.md's "Household") ────

/// What a [`HouseholdPerson`] is: an adult (an account holder, typically) or
/// a child (a beneficiary of spending, never a holder in practice — not
/// enforced).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HouseholdPersonKind {
    Adult,
    Child,
}

impl HouseholdPersonKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adult => "adult",
            Self::Child => "child",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "adult" => Some(Self::Adult),
            "child" => Some(Self::Child),
            _ => None,
        }
    }
}

/// A `household_person` row: someone in the family — an account holder, or
/// who a transaction was for. Never deleted (transactions will reference
/// people); `archived` hides one from pickers.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdPerson {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdPersonFields,
    /// Only ever written `true`.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `household_person` attribute. Already trimmed and
/// validated.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdPersonFields {
    pub name: String,
    pub kind: HouseholdPersonKind,
}

impl HasID for HouseholdPerson {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What kind of account a [`HouseholdAccount`] is. Stored as `account_type`
/// (`type` is a DynamoDB reserved word).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HouseholdAccountType {
    /// An everyday/transaction account.
    Transaction,
    Savings,
    /// An offset account (also see [`HouseholdAccountFields::offsets_account_id`],
    /// which any deposit account may set).
    Offset,
    CreditCard,
    Mortgage,
    /// Any other loan.
    Loan,
    /// A share-trading/brokerage cash account.
    Brokerage,
    Other,
}

impl HouseholdAccountType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transaction => "transaction",
            Self::Savings => "savings",
            Self::Offset => "offset",
            Self::CreditCard => "credit_card",
            Self::Mortgage => "mortgage",
            Self::Loan => "loan",
            Self::Brokerage => "brokerage",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "transaction" => Self::Transaction,
            "savings" => Self::Savings,
            "offset" => Self::Offset,
            "credit_card" => Self::CreditCard,
            "mortgage" => Self::Mortgage,
            "loan" => Self::Loan,
            "brokerage" => Self::Brokerage,
            "other" => Self::Other,
            _ => return None,
        })
    }

    /// A loan an offset account can reduce the interest on.
    pub fn is_offsettable_loan(self) -> bool {
        matches!(self, Self::Mortgage | Self::Loan)
    }

    /// A deposit account, which may offset a loan.
    pub fn is_deposit(self) -> bool {
        matches!(self, Self::Transaction | Self::Savings | Self::Offset)
    }
}

/// A `household_account` row: one account at one institution, in one
/// currency. Never deleted (transactions will reference it); `closed_on`
/// marks one that is no longer open.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdAccount {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdAccountFields,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `household_account` attribute — `createHouseholdAccount`'s
/// input and `updateHouseholdAccount`'s full replace. Already validated
/// (`household::validate_account_fields`); `None`/empty means absent
/// (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdAccountFields {
    pub name: String,
    /// Lowercase slug (`nab`, `chase`, `apple`) — what an import's parser is
    /// chosen by.
    pub institution: String,
    pub account_type: HouseholdAccountType,
    /// ISO code (`AUD`, `USD`); amounts on the account are in this currency.
    pub currency: String,
    /// The institution's account number, letters and digits only (spaces
    /// and hyphens stripped). An import checks a file's own account number
    /// against it. Unique within the instance.
    pub account_number: Option<String>,
    /// The last four digits of each card that draws on the account (a
    /// physical card, a wallet's virtual one): what a receipt prints.
    /// A string set (`card_endings`), absent when empty. Unique within the
    /// instance, so an ending names one account.
    pub card_endings: Vec<String>,
    /// Ids of the [`HouseholdPerson`]s who hold it — two for a joint account.
    /// A string set (`holder_person_ids`), absent when empty.
    pub holder_person_ids: Vec<String>,
    /// The loan (another account of this instance, a mortgage or loan) this
    /// deposit account offsets.
    pub offsets_account_id: Option<String>,
    /// `YYYY-MM-DD`.
    pub opened_on: Option<String>,
    /// `YYYY-MM-DD`; present means closed (or no longer used).
    pub closed_on: Option<String>,
    pub notes: Option<String>,
}

impl HasID for HouseholdAccount {
    fn id(&self) -> &str {
        &self.id
    }
}
