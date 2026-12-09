//! Receipts: the evidence for a household transaction — see CLAUDE.md's
//! "Receipts" entry. The pure rules: what a receipt may be, what its item
//! list must add up to, how a search is tokenised, and the arithmetic that
//! turns groups of receipt lines into the parts of a split.
//!
//! **Items are evidence, not spending.** A report reads a transaction's
//! split and never its receipt; [`allocate`] is the one bridge between the
//! two, and it only does arithmetic — which lines belong together, and what
//! they mean, is the caller's judgement.

use crate::db::{
    HouseholdReceiptItem, MAX_HOUSEHOLD_RECEIPT_ITEMS, ReceiptDetails, ReceiptLineKind,
};
use crate::finance;

use super::statement::normalize_description;

/// Largest file a receipt may be, uploaded by presigned PUT.
pub const MAX_RECEIPT_BYTES: u64 = 20 * 1024 * 1024;
/// Largest file returned inline (base64 in a response): a Lambda payload is
/// 6 MB, and base64 adds a third.
pub const MAX_INLINE_BYTES: usize = 3 * 1024 * 1024;
/// Largest file *sent* inline (`uploadHouseholdReceipt`). Lower than the
/// download side on purpose: an AI client pays for every byte it sends as
/// tokens — a 700 KB phone photo is roughly 200,000 of them — so the inline
/// path is a fallback for small files and anything bigger is refused with
/// a pointer to the presigned upload, which costs the client nothing.
pub const MAX_INLINE_UPLOAD_BYTES: usize = 1024 * 1024;
/// Longest transcription, in characters.
pub const MAX_TEXT_LEN: usize = 20_000;
/// Longest merchant name, item name or unit.
pub const MAX_NAME_LEN: usize = 200;
pub const MAX_UNIT_LEN: usize = 20;
/// Largest amount a receipt or one of its lines may have, in cents.
pub const MAX_AMOUNT_CENTS: i64 = 100_000_000_000;
/// A search's words: at most this many, each at least this long.
pub const MAX_SEARCH_TOKENS: usize = 5;
pub const MIN_SEARCH_TOKEN_LEN: usize = 2;

/// The file types a receipt may be: PDFs, the image formats a phone or a
/// scanner produces, and an emailed receipt as text, HTML or the message
/// itself. HTML and messages are only ever served as a download — never
/// rendered in the app.
pub const CONTENT_TYPES: [&str; 10] = [
    "application/pdf",
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/heic",
    "image/heif",
    "text/plain",
    "text/html",
    "message/rfc822",
];

/// Whether a receipt's file may be shown in a browser tab rather than
/// saved: a PDF or an image. Text, HTML and a message never are — an
/// emailed receipt comes from anyone, and HTML is only ever a download.
pub fn viewable(content_type: &str) -> bool {
    matches!(
        content_type,
        "application/pdf"
            | "image/jpeg"
            | "image/png"
            | "image/webp"
            | "image/gif"
            | "image/heic"
            | "image/heif"
    )
}

/// `raw` as one of [`CONTENT_TYPES`] (parameters such as a charset dropped).
pub fn check_content_type(raw: &str) -> Result<&'static str, String> {
    let base = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    CONTENT_TYPES
        .into_iter()
        .find(|t| *t == base)
        .ok_or_else(|| {
            format!(
                "a receipt must be one of {} (got {raw:?})",
                CONTENT_TYPES.join(", ")
            )
        })
}

/// What a receipt says, as it arrives.
#[derive(Clone, Debug, Default)]
pub struct RawDetails<'a> {
    pub text: Option<&'a str>,
    pub merchant_name: Option<&'a str>,
    pub purchased_on: Option<&'a str>,
    pub total_cents: Option<i64>,
    pub currency: Option<&'a str>,
}

fn optional(raw: Option<&str>, field: &str, max: usize) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > max {
        return Err(format!("{field} cannot be longer than {max} characters"));
    }
    Ok(Some(trimmed.to_string()))
}

fn check_total(total: i64) -> Result<i64, String> {
    if total <= 0 || total > MAX_AMOUNT_CENTS {
        return Err("totalCents must be more than zero (a receipt's total is a magnitude)".into());
    }
    Ok(total)
}

/// Check and tidy a receipt's details; blank text means none.
pub fn validate_details(raw: &RawDetails<'_>) -> Result<ReceiptDetails, String> {
    let currency = match raw.currency.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let c = c.to_ascii_uppercase();
            crate::db::validate_currency_code(&c)?;
            Some(c)
        }
        None => None,
    };
    Ok(ReceiptDetails {
        text: optional(raw.text, "text", MAX_TEXT_LEN)?,
        merchant_name: optional(raw.merchant_name, "merchantName", MAX_NAME_LEN)?,
        purchased_on: raw
            .purchased_on
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(finance::validate_item_date)
            .transpose()?,
        total_cents: raw.total_cents.map(check_total).transpose()?,
        currency,
    })
}

/// One line of a receipt as it arrives.
#[derive(Clone, Debug)]
pub struct RawItem<'a> {
    pub kind: ReceiptLineKind,
    pub name: &'a str,
    /// A decimal with at most two places (`"1.5"`).
    pub quantity: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub unit_price_cents: Option<i64>,
    pub amount_cents: i64,
}

/// Check a receipt's whole item list and number its lines from 1. The
/// lines must add up to `total_cents` exactly, so a line that was misread
/// or left out is noticed rather than silently lost.
pub fn validate_items(
    instance_id: &str,
    receipt_id: &str,
    date: &str,
    raw: &[RawItem<'_>],
    total_cents: i64,
) -> Result<Vec<HouseholdReceiptItem>, String> {
    check_total(total_cents)?;
    if raw.is_empty() || raw.len() > MAX_HOUSEHOLD_RECEIPT_ITEMS {
        return Err(format!(
            "a receipt has 1 to {MAX_HOUSEHOLD_RECEIPT_ITEMS} lines"
        ));
    }
    let mut items = Vec::with_capacity(raw.len());
    let mut sum: i64 = 0;
    for (i, r) in raw.iter().enumerate() {
        let line = i as u32 + 1;
        let name = optional(Some(r.name), "name", MAX_NAME_LEN)
            .map_err(|e| format!("line {line}: {e}"))?
            .ok_or_else(|| format!("line {line}: name cannot be empty"))?;
        if r.amount_cents.abs() > MAX_AMOUNT_CENTS {
            return Err(format!("line {line}: amountCents is out of range"));
        }
        if r.kind == ReceiptLineKind::Discount && r.amount_cents > 0 {
            return Err(format!(
                "line {line}: a discount's amountCents is negative (it takes money off)"
            ));
        }
        if r.unit_price_cents
            .is_some_and(|p| p.abs() > MAX_AMOUNT_CENTS)
        {
            return Err(format!("line {line}: unitPriceCents is out of range"));
        }
        let quantity_hundredths = r
            .quantity
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(finance::money::parse_quantity)
            .transpose()
            .map_err(|e| format!("line {line}: {e}"))?;
        let unit =
            optional(r.unit, "unit", MAX_UNIT_LEN).map_err(|e| format!("line {line}: {e}"))?;
        sum += r.amount_cents;
        items.push(HouseholdReceiptItem {
            id: HouseholdReceiptItem::id_for(receipt_id, line),
            instance_id: instance_id.to_string(),
            receipt_id: receipt_id.to_string(),
            line,
            date: date.to_string(),
            kind: r.kind,
            name_norm: normalize_description(&name),
            name,
            quantity_hundredths,
            unit,
            unit_price_cents: r.unit_price_cents,
            amount_cents: r.amount_cents,
        });
    }
    if sum != total_cents {
        return Err(format!(
            "the lines add up to {sum} cents, not the receipt's total of {total_cents}: every \
             line that makes up the total must be listed (tax, a tip or a surcharge only when \
             it is added on top, a discount as a negative line)"
        ));
    }
    Ok(items)
}

/// A search's words, normalised like an item's name: every one must appear
/// in a line's name for it to match.
pub fn search_tokens(query: &str) -> Result<Vec<String>, String> {
    let norm = normalize_description(query);
    let tokens: Vec<String> = norm.split(' ').map(str::to_string).collect();
    if norm.is_empty() {
        return Err("query cannot be empty".into());
    }
    if tokens.len() > MAX_SEARCH_TOKENS {
        return Err(format!("a search has at most {MAX_SEARCH_TOKENS} words"));
    }
    if let Some(short) = tokens
        .iter()
        .find(|t| t.chars().count() < MIN_SEARCH_TOKEN_LEN)
    {
        return Err(format!(
            "{short:?} is too short to search for (at least {MIN_SEARCH_TOKEN_LEN} characters \
             a word)"
        ));
    }
    Ok(tokens)
}

/// What [`allocate`] worked out: the transaction's amount shared over the
/// groups, in the order given, and whatever no group took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allocation {
    /// One per group, signed like the transaction's amount; never zero.
    pub group_cents: Vec<i64>,
    /// The lines no group named, signed likewise; zero when there are none.
    pub remainder_cents: i64,
    /// The receipt's lines add up to this…
    pub receipt_total_cents: i64,
    /// …which isn't the transaction's amount, so every part was scaled.
    pub scaled: bool,
}

/// `total × k ÷ n`, rounded half away from zero.
fn cumulative(total: i64, k: i128, n: i128) -> i64 {
    let v = i128::from(total) * k;
    let half = n / 2;
    let q = if v >= 0 {
        (v + half) / n
    } else {
        (v - half) / n
    };
    q as i64
}

/// Share a transaction's amount over groups of its receipt's lines.
///
/// Each group is a list of line numbers; a line belongs to at most one.
/// Product lines no group names are the remainder. A line that isn't a
/// product (tax, a tip, a discount, shipping…) may be put in a group, which
/// then bears it alone; one left out is shared over every product in
/// proportion to its amount. Where the receipt's total isn't the
/// transaction's amount (a card surcharge, a tip added later, another
/// currency) every part is scaled to it, but only when `allow_scaling`.
///
/// The parts are differences of a cumulative figure, like a spread's
/// shares, so they add up to the transaction's amount exactly.
pub fn allocate(
    txn_amount_cents: i64,
    items: &[HouseholdReceiptItem],
    groups: &[Vec<u32>],
    allow_scaling: bool,
) -> Result<Allocation, String> {
    if txn_amount_cents == 0 {
        return Err("a zero-amount transaction can't be split".into());
    }
    if items.is_empty() {
        return Err("the receipt has no items: record them first".into());
    }
    if groups.is_empty() {
        return Err("give at least one group of lines".into());
    }
    let mut owner: std::collections::HashMap<u32, usize> = Default::default();
    for (g, lines) in groups.iter().enumerate() {
        if lines.is_empty() {
            return Err(format!("group {}: it names no lines", g + 1));
        }
        for line in lines {
            if !items.iter().any(|i| i.line == *line) {
                return Err(format!("group {}: the receipt has no line {line}", g + 1));
            }
            if owner.insert(*line, g).is_some() {
                return Err(format!("line {line} is in more than one group"));
            }
        }
    }
    // Per group (the remainder last): its products, and everything in it.
    let n = groups.len();
    let mut products = vec![0i128; n + 1];
    let mut own = vec![0i128; n + 1];
    let mut shared: i128 = 0;
    for item in items {
        let amount = i128::from(item.amount_cents);
        let is_product = item.kind == ReceiptLineKind::Product;
        match owner.get(&item.line) {
            Some(g) => {
                own[*g] += amount;
                if is_product {
                    products[*g] += amount;
                }
            }
            None if is_product => {
                own[n] += amount;
                products[n] += amount;
            }
            None => shared += amount,
        }
    }
    let all_products: i128 = products.iter().sum();
    let total: i128 = own.iter().sum::<i128>() + shared;
    if total <= 0 {
        return Err("the receipt's lines don't add up to more than zero".into());
    }
    if all_products <= 0 {
        return Err("the receipt has no product lines to share the other lines over".into());
    }
    // A group's weight out of `total × all_products`: its own lines, plus
    // its products' share of the shared ones.
    let weights: Vec<i128> = (0..=n)
        .map(|g| own[g] * all_products + shared * products[g])
        .collect();
    for (g, w) in weights.iter().enumerate().take(n) {
        if *w <= 0 {
            return Err(format!(
                "group {}: its lines come to nothing or less",
                g + 1
            ));
        }
    }
    if weights[n] < 0 {
        return Err("the lines no group names come to less than nothing".into());
    }
    let magnitude = txn_amount_cents.abs();
    let scaled = i128::from(magnitude) != total;
    if scaled && !allow_scaling {
        return Err(format!(
            "the receipt's lines add up to {total} cents but the transaction is for \
             {magnitude}: pass allowScaling to share the transaction's amount in the same \
             proportions (right for a surcharge, a tip or another currency), or check this is \
             the right receipt"
        ));
    }
    let whole = total * all_products;
    let mut parts = Vec::with_capacity(n + 1);
    let (mut running, mut before) = (0i128, 0i64);
    for w in &weights {
        running += w;
        let through = cumulative(magnitude, running, whole);
        parts.push((through - before) * txn_amount_cents.signum());
        before = through;
    }
    let remainder_cents = parts.pop().unwrap_or(0);
    if let Some(g) = parts.iter().position(|p| *p == 0) {
        return Err(format!(
            "group {}: its share of the transaction rounds to nothing",
            g + 1
        ));
    }
    Ok(Allocation {
        group_cents: parts,
        remainder_cents,
        receipt_total_cents: total as i64,
        scaled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(line: u32, kind: ReceiptLineKind, amount_cents: i64) -> HouseholdReceiptItem {
        HouseholdReceiptItem {
            id: HouseholdReceiptItem::id_for("r", line),
            instance_id: "i".into(),
            receipt_id: "r".into(),
            line,
            date: "2026-01-10".into(),
            kind,
            name: format!("Line {line}"),
            name_norm: format!("LINE {line}"),
            quantity_hundredths: None,
            unit: None,
            unit_price_cents: None,
            amount_cents,
        }
    }

    fn raw(kind: ReceiptLineKind, name: &str, amount_cents: i64) -> RawItem<'_> {
        RawItem {
            kind,
            name,
            quantity: None,
            unit: None,
            unit_price_cents: None,
            amount_cents,
        }
    }

    use ReceiptLineKind::{Discount, Product, Tax};

    #[test]
    fn content_types_are_an_allowlist() {
        assert_eq!(check_content_type("image/JPEG"), Ok("image/jpeg"));
        assert_eq!(
            check_content_type("text/html; charset=utf-8"),
            Ok("text/html")
        );
        assert!(check_content_type("image/svg+xml").is_err());
        assert!(check_content_type("application/zip").is_err());
        assert!(check_content_type("").is_err());
    }

    #[test]
    fn only_a_pdf_or_an_image_is_shown_in_the_browser() {
        for t in CONTENT_TYPES {
            let shown = viewable(t);
            assert_eq!(
                shown,
                t == "application/pdf" || t.starts_with("image/"),
                "{t}"
            );
        }
        assert!(!viewable("text/html"));
        assert!(!viewable("image/svg+xml"));
    }

    #[test]
    fn details_are_trimmed_and_checked() {
        let d = validate_details(&RawDetails {
            text: Some("  MILK 3.50  "),
            merchant_name: Some(" "),
            purchased_on: Some("2026-01-10"),
            total_cents: Some(350),
            currency: Some("aud"),
        })
        .unwrap();
        assert_eq!(d.text.as_deref(), Some("MILK 3.50"));
        assert_eq!(d.merchant_name, None);
        assert_eq!(d.currency.as_deref(), Some("AUD"));
        for bad in [
            RawDetails {
                purchased_on: Some("10/01/2026"),
                ..Default::default()
            },
            RawDetails {
                total_cents: Some(0),
                ..Default::default()
            },
            RawDetails {
                total_cents: Some(-350),
                ..Default::default()
            },
            RawDetails {
                currency: Some("dollars"),
                ..Default::default()
            },
        ] {
            assert!(validate_details(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn items_must_add_up_to_the_total() {
        let lines = [
            raw(Product, " Milk 2L ", 350),
            raw(Product, "Bread", 400),
            raw(Discount, "Member price", -50),
        ];
        let items = validate_items("i", "r", "2026-01-10", &lines, 700).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "r#001");
        assert_eq!(items[0].name, "Milk 2L");
        assert_eq!(items[0].name_norm, "MILK 2L");
        assert_eq!(items[2].line, 3);
        // A line left out is noticed.
        let err = validate_items("i", "r", "2026-01-10", &lines[..2], 700).unwrap_err();
        assert!(err.contains("750"), "{err}");
        // A discount adds nothing.
        assert!(
            validate_items(
                "i",
                "r",
                "2026-01-10",
                &[raw(Product, "Milk", 300), raw(Discount, "Off", 50)],
                350
            )
            .is_err()
        );
        assert!(validate_items("i", "r", "2026-01-10", &[], 700).is_err());
        assert!(validate_items("i", "r", "2026-01-10", &[raw(Product, " ", 700)], 700).is_err());
    }

    #[test]
    fn a_quantity_is_a_decimal() {
        let mut line = raw(Product, "Apples", 450);
        line.quantity = Some("1.5");
        line.unit = Some("kg");
        let items = validate_items("i", "r", "2026-01-10", &[line.clone()], 450).unwrap();
        assert_eq!(items[0].quantity_hundredths, Some(150));
        assert_eq!(items[0].unit.as_deref(), Some("kg"));
        line.quantity = Some("lots");
        assert!(validate_items("i", "r", "2026-01-10", &[line], 450).is_err());
    }

    #[test]
    fn search_words_are_normalised() {
        assert_eq!(
            search_tokens("  oat   milk ").unwrap(),
            vec!["OAT".to_string(), "MILK".to_string()]
        );
        assert!(search_tokens("  ").is_err());
        assert!(search_tokens("a milk").is_err());
        assert!(search_tokens("one two three four five six").is_err());
    }

    #[test]
    fn groups_take_their_lines_and_the_rest_is_the_remainder() {
        let items = [
            item(1, Product, 1000),
            item(2, Product, 2500),
            item(3, Product, 500),
        ];
        let a = allocate(-4000, &items, &[vec![2], vec![3]], false).unwrap();
        assert_eq!(a.group_cents, vec![-2500, -500]);
        assert_eq!(a.remainder_cents, -1000);
        assert!(!a.scaled);
        // Every product named: no remainder.
        let a = allocate(-4000, &items, &[vec![1, 3], vec![2]], false).unwrap();
        assert_eq!(a.group_cents, vec![-1500, -2500]);
        assert_eq!(a.remainder_cents, 0);
    }

    #[test]
    fn tax_and_discounts_are_shared_over_the_products() {
        // $30 of goods, 10% tax on top: $33.
        let items = [
            item(1, Product, 1000),
            item(2, Product, 2000),
            item(3, Tax, 300),
        ];
        let a = allocate(-3300, &items, &[vec![1]], false).unwrap();
        assert_eq!(a.group_cents, vec![-1100]);
        assert_eq!(a.remainder_cents, -2200);
        // A discount named in a group is that group's alone.
        let items = [
            item(1, Product, 1000),
            item(2, Product, 2000),
            item(3, Discount, -500),
        ];
        let a = allocate(-2500, &items, &[vec![1, 3]], false).unwrap();
        assert_eq!(a.group_cents, vec![-500]);
        assert_eq!(a.remainder_cents, -2000);
        // Left out, it comes off everything in proportion; the parts still
        // add up exactly.
        let a = allocate(-2500, &items, &[vec![1]], false).unwrap();
        assert_eq!(a.group_cents, vec![-833]);
        assert_eq!(a.remainder_cents, -1667);
    }

    #[test]
    fn a_different_amount_is_scaled_only_on_request() {
        let items = [item(1, Product, 1000), item(2, Product, 2000)];
        // A 1.5% card surcharge that isn't on the receipt.
        let err = allocate(-3045, &items, &[vec![1]], false).unwrap_err();
        assert!(err.contains("allowScaling"), "{err}");
        let a = allocate(-3045, &items, &[vec![1]], true).unwrap();
        assert_eq!(a.group_cents, vec![-1015]);
        assert_eq!(a.remainder_cents, -2030);
        assert!(a.scaled);
        assert_eq!(a.receipt_total_cents, 3000);
        // A refund's receipt: the parts are money in.
        let a = allocate(3000, &items, &[vec![1]], false).unwrap();
        assert_eq!(a.group_cents, vec![1000]);
        assert_eq!(a.remainder_cents, 2000);
    }

    #[test]
    fn parts_always_add_up_to_the_transaction() {
        let items = [
            item(1, Product, 333),
            item(2, Product, 333),
            item(3, Product, 334),
            item(4, Tax, 77),
        ];
        for amount in [-1077, -1000, -1, -7, -123_457] {
            let Ok(a) = allocate(amount, &items, &[vec![1], vec![2]], true) else {
                continue;
            };
            assert_eq!(
                a.group_cents.iter().sum::<i64>() + a.remainder_cents,
                amount
            );
        }
    }

    #[test]
    fn bad_groups_are_refused() {
        let items = [
            item(1, Product, 1000),
            item(2, Product, 2000),
            item(3, Discount, -500),
        ];
        // No such line, a line twice, an empty group, a group of nothing.
        assert!(allocate(-2500, &items, &[vec![9]], false).is_err());
        assert!(allocate(-2500, &items, &[vec![1], vec![1]], false).is_err());
        assert!(allocate(-2500, &items, &[vec![]], false).is_err());
        assert!(allocate(-2500, &items, &[vec![3]], false).is_err());
        assert!(allocate(-2500, &items, &[], false).is_err());
        assert!(allocate(0, &items, &[vec![1]], false).is_err());
        assert!(allocate(-2500, &[], &[vec![1]], false).is_err());
        // Only non-product lines: nothing to share them over.
        assert!(allocate(-300, &[item(1, Tax, 300)], &[vec![1]], false).is_err());
    }
}
