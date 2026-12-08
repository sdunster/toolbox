//! The household category list: fixed in code, not per-instance
//! configuration, so totals stay comparable over the years and between
//! tools. Two levels, `group.leaf` (`food.groceries`); only a leaf can be
//! assigned.
//!
//! A category says what money was *for*; whether a transaction counts as
//! spending at all is its `kind` (`db::TxnKind`), set separately.
//!
//! **Renaming or removing one** needs an entry in [`RENAMED`], so
//! [`canonical`] keeps reading the old id on stored rows. Adding one is a
//! line in [`CATEGORIES`]; nothing else mirrors the list — the web and the
//! MCP tools read it from the API (`householdCategories`).

/// One assignable category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Category {
    /// `group.leaf`, what a transaction stores.
    pub id: &'static str,
    pub group_label: &'static str,
    pub label: &'static str,
}

const fn c(id: &'static str, group_label: &'static str, label: &'static str) -> Category {
    Category {
        id,
        group_label,
        label,
    }
}

/// Every category, in display order.
pub const CATEGORIES: &[Category] = &[
    c("income.salary", "Income", "Salary and wages"),
    c("income.business", "Income", "Business income"),
    c("income.dividends", "Income", "Dividends and distributions"),
    c("income.interest", "Income", "Interest earned"),
    c("income.government", "Income", "Government payments"),
    c("income.rewards", "Income", "Cashback and rewards"),
    c(
        "income.container_deposit",
        "Income",
        "Container deposit refunds",
    ),
    c("income.other", "Income", "Other income"),
    c("housing.mortgage_interest", "Housing", "Mortgage interest"),
    c("housing.rent", "Housing", "Rent"),
    c("housing.rates", "Housing", "Council rates and levies"),
    c("housing.maintenance", "Housing", "Repairs and maintenance"),
    c("housing.improvements", "Housing", "Home improvements"),
    c("housing.furnishings", "Housing", "Furniture and homeware"),
    c("housing.tools", "Housing", "Tools"),
    c("housing.garden_equipment", "Housing", "Garden equipment"),
    c("utilities.electricity", "Utilities", "Electricity"),
    c("utilities.gas", "Utilities", "Gas"),
    c("utilities.water", "Utilities", "Water"),
    c("utilities.internet", "Utilities", "Internet"),
    c("utilities.phone", "Utilities", "Phone"),
    c(
        "utilities.subscriptions",
        "Utilities",
        "Software and service subscriptions",
    ),
    c("food.groceries", "Food", "Groceries"),
    c("food.eating_out", "Food", "Restaurants and takeaway"),
    c("food.alcohol", "Food", "Alcohol"),
    c("transport.fuel", "Transport", "Fuel"),
    c("transport.public", "Transport", "Public transport"),
    c("transport.parking_tolls", "Transport", "Parking and tolls"),
    c("transport.rideshare", "Transport", "Taxis and rideshare"),
    c(
        "transport.vehicle_maintenance",
        "Transport",
        "Vehicle servicing and repairs",
    ),
    c(
        "transport.registration",
        "Transport",
        "Registration and licences",
    ),
    c("insurance.home", "Insurance", "Home and contents insurance"),
    c("insurance.vehicle", "Insurance", "Vehicle insurance"),
    c("insurance.health", "Insurance", "Health insurance"),
    c("insurance.life", "Insurance", "Life and income protection"),
    c("insurance.other", "Insurance", "Other insurance"),
    c("health.medical", "Health", "Doctors and medical"),
    c("health.dental", "Health", "Dental"),
    c("health.pharmacy", "Health", "Pharmacy"),
    c("health.fitness", "Health", "Gym and fitness"),
    c("kids.childcare", "Kids", "Childcare"),
    c("kids.education", "Kids", "School fees and education"),
    c("kids.activities", "Kids", "Activities and sport"),
    c("kids.clothing", "Kids", "Kids' clothing"),
    c("kids.other", "Kids", "Other kids' costs"),
    c("shopping.clothing", "Shopping", "Clothing and accessories"),
    c(
        "shopping.electronics",
        "Shopping",
        "Electronics and technology",
    ),
    c("shopping.gifts", "Shopping", "Gifts"),
    c("shopping.other", "Shopping", "Other shopping"),
    c(
        "entertainment.subscriptions",
        "Entertainment",
        "Subscriptions",
    ),
    c(
        "entertainment.events",
        "Entertainment",
        "Events and attractions",
    ),
    c("entertainment.hobbies", "Entertainment", "Hobbies"),
    c(
        "entertainment.media",
        "Entertainment",
        "Books, games and media",
    ),
    c("travel.flights", "Travel", "Flights"),
    c("travel.accommodation", "Travel", "Accommodation"),
    c("travel.other", "Travel", "Other travel"),
    c("personal.care", "Personal", "Personal care"),
    c("personal.pets", "Personal", "Pets"),
    c("personal.donations", "Personal", "Donations"),
    c("personal.education", "Personal", "Courses and study"),
    c("financial.bank_fees", "Financial", "Bank fees"),
    c(
        "financial.interest_charged",
        "Financial",
        "Other interest charged",
    ),
    c("financial.tax", "Financial", "Tax payments"),
    c("financial.accounting", "Financial", "Accounting and advice"),
    c("financial.super", "Financial", "Superannuation"),
    c("business.expenses", "Business", "Business expenses"),
    c("investment.shares", "Investment", "Shares and ETFs"),
    c("investment.other", "Investment", "Other investments"),
    c(
        "transfer.internal",
        "Transfers",
        "Between household accounts",
    ),
    c("transfer.external", "Transfers", "To or from someone else"),
    c("other.cash", "Other", "Cash withdrawals"),
    c("other.misc", "Other", "Miscellaneous"),
];

/// Old id → current id, for categories renamed or merged after rows were
/// written with them.
const RENAMED: &[(&str, &str)] = &[];

/// The current category for `id` (case-insensitive, trimmed), following
/// renames; `None` if there never was one.
pub fn canonical(id: &str) -> Option<&'static Category> {
    let id = id.trim().to_ascii_lowercase();
    let id = RENAMED
        .iter()
        .find(|(old, _)| *old == id)
        .map_or(id.as_str(), |(_, new)| new);
    CATEGORIES.iter().find(|c| c.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_two_level_slugs() {
        let mut seen = std::collections::HashSet::new();
        for c in CATEGORIES {
            assert!(seen.insert(c.id), "duplicate {}", c.id);
            let (group, leaf) = c.id.split_once('.').expect(c.id);
            for part in [group, leaf] {
                assert!(
                    !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                    "{}",
                    c.id
                );
            }
            assert!(!c.label.is_empty() && !c.group_label.is_empty());
        }
    }

    #[test]
    fn every_rename_lands_on_a_category() {
        for (old, new) in RENAMED {
            assert!(
                CATEGORIES.iter().all(|c| c.id != *old),
                "{old} still exists"
            );
            assert!(canonical(new).is_some(), "{new}");
        }
    }

    #[test]
    fn canonical_is_forgiving_about_case_only() {
        assert_eq!(canonical(" Food.Groceries ").unwrap().id, "food.groceries");
        assert!(canonical("food").is_none());
        assert!(canonical("food.nope").is_none());
        assert!(canonical("").is_none());
    }
}
