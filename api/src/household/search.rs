//! The transaction list's search (`householdTransactions(filter: { search
//! })`): words looked for in everything a transaction is known by — the
//! bank's description and merchant name, the merchants it was given, its
//! tags and split notes, its receipts' merchant names — and in the lines of
//! its receipts.
//!
//! Pure: the caller reads the rows.

use std::collections::HashMap;

use crate::db::{HouseholdReceipt, HouseholdReceiptItem, HouseholdTxn};
use crate::household::filter::MAX_FILTER_WORDS;
use crate::household::statement::normalize_description;

/// A search's words, normalised; never empty.
#[derive(Clone, Debug)]
pub struct Search {
    words: Vec<String>,
}

/// Why a transaction matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit<'a> {
    /// Its own text has every word.
    Text,
    /// These receipt lines each supply the words its own text lacks.
    Lines(Vec<&'a HouseholdReceiptItem>),
}

impl Search {
    /// `None` when there is nothing to look for.
    pub fn parse(search: Option<&str>) -> Result<Option<Self>, String> {
        let words: Vec<String> = search
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_uppercase)
            .collect();
        if words.len() > MAX_FILTER_WORDS {
            return Err(format!("search takes at most {MAX_FILTER_WORDS} words"));
        }
        Ok((!words.is_empty()).then_some(Self { words }))
    }

    /// Every word must be in the transaction's own text or in **one** line:
    /// "bunnings drill" finds a drill bought at Bunnings, while "chocolate
    /// milk" doesn't find a receipt with a chocolate bar and a bottle of
    /// milk.
    fn hit<'a>(&self, text: &str, lines: &[&'a HouseholdReceiptItem]) -> Option<Hit<'a>> {
        let missing: Vec<&str> = self
            .words
            .iter()
            .map(String::as_str)
            .filter(|w| !text.contains(w))
            .collect();
        if missing.is_empty() {
            return Some(Hit::Text);
        }
        let found: Vec<&HouseholdReceiptItem> = lines
            .iter()
            .copied()
            .filter(|l| missing.iter().all(|w| l.name_norm.contains(w)))
            .collect();
        (!found.is_empty()).then_some(Hit::Lines(found))
    }
}

/// What a search looks in besides the transactions themselves, by
/// transaction.
#[derive(Default)]
pub struct Index {
    merchants: HashMap<String, String>,
    receipt_merchants: HashMap<String, Vec<String>>,
    lines: HashMap<String, Vec<HouseholdReceiptItem>>,
}

impl Index {
    /// `merchants` is `(id, name)`. A line counts only while its receipt is
    /// attached and still lists it.
    pub fn new(
        merchants: impl IntoIterator<Item = (String, String)>,
        receipts: &[HouseholdReceipt],
        items: Vec<HouseholdReceiptItem>,
    ) -> Self {
        let mut index = Self {
            merchants: merchants.into_iter().collect(),
            ..Default::default()
        };
        let mut live: HashMap<&str, &HouseholdReceipt> = HashMap::new();
        for r in receipts.iter().filter(|r| r.removed_at.is_none()) {
            live.insert(&r.id, r);
            if let Some(name) = &r.details.merchant_name {
                index
                    .receipt_merchants
                    .entry(r.txn_id.clone())
                    .or_default()
                    .push(name.clone());
            }
        }
        for i in items {
            if let Some(r) = live
                .get(i.receipt_id.as_str())
                .filter(|r| i.line <= r.item_count)
            {
                index.lines.entry(r.txn_id.clone()).or_default().push(i);
            }
        }
        for lines in index.lines.values_mut() {
            lines.sort_by(|a, b| (&a.receipt_id, a.line).cmp(&(&b.receipt_id, b.line)));
        }
        index
    }

    pub fn hit(&self, search: &Search, txn: &HouseholdTxn) -> Option<Hit<'_>> {
        let lines: Vec<&HouseholdReceiptItem> =
            self.lines.get(&txn.id).into_iter().flatten().collect();
        search.hit(&self.text(txn), &lines)
    }

    /// Everything the transaction itself is known by, normalised, one piece
    /// a line (a word has no whitespace, so none matches across two).
    fn text(&self, txn: &HouseholdTxn) -> String {
        let e = &txn.enrichment;
        let mut parts: Vec<&str> = vec![&txn.description_norm];
        parts.extend(txn.bank_merchant.as_deref());
        parts.extend(e.tags.iter().map(String::as_str));
        parts.extend(e.splits.iter().filter_map(|s| s.note.as_deref()));
        parts.extend(
            e.splits
                .iter()
                .filter_map(|s| s.values.tags.as_ref())
                .flatten()
                .map(String::as_str),
        );
        parts.extend(
            e.merchant_id
                .iter()
                .chain(
                    e.splits
                        .iter()
                        .filter_map(|s| s.values.merchant_id.as_ref()),
                )
                .filter_map(|id| self.merchants.get(id))
                .map(String::as_str),
        );
        parts.extend(
            self.receipt_merchants
                .get(&txn.id)
                .into_iter()
                .flatten()
                .map(String::as_str),
        );
        parts
            .into_iter()
            .map(normalize_description)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ReceiptLineKind;

    fn line(n: u32, name: &str) -> HouseholdReceiptItem {
        HouseholdReceiptItem {
            id: HouseholdReceiptItem::id_for("r", n),
            instance_id: "i".into(),
            receipt_id: "r".into(),
            line: n,
            date: "2026-12-01".into(),
            kind: ReceiptLineKind::Product,
            name: name.into(),
            name_norm: normalize_description(name),
            quantity_hundredths: None,
            unit: None,
            unit_price_cents: None,
            amount_cents: 100,
        }
    }

    fn lines_hit(search: &str, text: &str, lines: &[HouseholdReceiptItem]) -> Option<Vec<u32>> {
        let refs: Vec<&HouseholdReceiptItem> = lines.iter().collect();
        Search::parse(Some(search))
            .unwrap()
            .unwrap()
            .hit(text, &refs)
            .map(|h| match h {
                Hit::Text => vec![],
                Hit::Lines(l) => l.iter().map(|i| i.line).collect(),
            })
    }

    #[test]
    fn words_come_from_the_text_and_one_line() {
        let lines = [
            line(1, "Chocolate bar"),
            line(2, "Milk 2L"),
            line(3, "Milk 1L"),
        ];
        let text = "WOOLWORTHS 1234";
        assert_eq!(lines_hit("woolworths", text, &lines), Some(vec![]));
        assert_eq!(lines_hit("milk", text, &lines), Some(vec![2, 3]));
        assert_eq!(lines_hit("2l woolworths", text, &lines), Some(vec![2]));
        assert_eq!(lines_hit("chocolate milk", text, &lines), None);
        assert_eq!(lines_hit("bunnings milk", text, &lines), None);
    }

    #[test]
    fn blank_is_no_search_and_too_many_words_are_refused() {
        assert!(Search::parse(None).unwrap().is_none());
        assert!(Search::parse(Some("  ")).unwrap().is_none());
        assert!(Search::parse(Some("a b c d e f g h i")).is_err());
    }
}
