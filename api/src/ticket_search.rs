//! Ticket search (`searchTickets`): which tickets a few typed words mean.
//!
//! DynamoDB can't search text, so `support::service::tickets::search` reads an instance's tickets
//! (newest activity first, at most [`MAX_SEARCHED`]) and this module matches
//! them. What it can't cover it says: the result reports how many tickets were
//! searched and whether that was all of them.
//!
//! A ticket is searched by its number, subject, and requester and CC
//! addresses. **Message text is not searched** — it lives in a row per
//! message, and reading every thread for one search is a different order of
//! cost. The UI and the MCP tool both say so.
//!
//! Pure: the caller reads the rows.

use crate::db::Ticket;
use crate::outbound::parse_subject_tag;

/// The most tickets one search reads. A ticket row is well under 1 KB, so this
/// is a few megabytes at the very most, and far more tickets than any instance
/// has.
pub const MAX_SEARCHED: usize = 5_000;

/// The most matches one search returns; the count is always of all of them.
pub const MAX_RESULTS: usize = 100;

const MAX_WORDS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Term {
    /// `#42`, or a whole subject tag (`[#acme-42]`): that ticket and no other.
    Number(u64),
    /// Lowercased. A bare `42` is also ticket 42.
    Text(String),
}

/// What someone typed; never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketSearch {
    terms: Vec<Term>,
}

impl TicketSearch {
    pub fn parse(query: &str) -> Result<Self, String> {
        let terms: Vec<Term> = query.split_whitespace().map(term).collect();
        if terms.is_empty() {
            return Err("Enter something to search for".to_string());
        }
        if terms.len() > MAX_WORDS {
            return Err(format!("A search takes at most {MAX_WORDS} words"));
        }
        Ok(Self { terms })
    }

    /// Every word must be found, each anywhere in the ticket's own fields, in
    /// any order and ignoring case.
    pub fn matches(&self, ticket: &Ticket) -> bool {
        let mut text = ticket.subject.to_lowercase();
        for email in ticket.requester_emails.iter().chain(&ticket.cc_emails) {
            // On a line of its own, so no word can match across two fields.
            text.push('\n');
            text.push_str(&email.to_lowercase());
        }
        self.terms.iter().all(|t| match t {
            Term::Number(n) => ticket.number == *n,
            Term::Text(word) => text.contains(word.as_str()) || word.parse() == Ok(ticket.number),
        })
    }
}

fn term(word: &str) -> Term {
    let number = word
        .strip_prefix('#')
        .and_then(|n| n.parse().ok())
        .or_else(|| parse_subject_tag(word).map(|(_, n)| n));
    match number {
        Some(n) => Term::Number(n),
        None => Term::Text(word.to_lowercase()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TicketStatus;

    fn ticket(number: u64, subject: &str) -> Ticket {
        Ticket {
            id: format!("t{number}"),
            instance_id: "i".into(),
            number,
            subject: subject.into(),
            status: TicketStatus::Open,
            requester_emails: vec!["pat@customer.example.com".into()],
            cc_emails: vec!["boss@other.example.com".into()],
            assignee_user_id: None,
            reply_token: "secret".into(),
            created_at: 0,
            updated_at: 0,
            last_activity_at: 0,
            has_attachments: false,
        }
    }

    fn finds(query: &str, t: &Ticket) -> bool {
        TicketSearch::parse(query).unwrap().matches(t)
    }

    #[test]
    fn every_word_must_be_somewhere_in_the_ticket() {
        let t = ticket(42, "Printer is on FIRE");
        assert!(finds("fire printer", &t));
        assert!(finds("pat@customer printer", &t));
        assert!(finds("Boss@Other.example.com", &t));
        assert!(!finds("printer water", &t));
        // Never the token that authorises a reply.
        assert!(!finds("secret", &t));
    }

    #[test]
    fn a_number_finds_its_ticket() {
        let t = ticket(42, "Printer");
        for q in ["42", "#42", "[#acme-42]", "[#ridge-line-42]"] {
            assert!(finds(q, &t), "{q}");
        }
        assert!(!finds("4", &t));
        // A bare number may also be part of the subject; `#` means the ticket.
        let other = ticket(7, "Error 42 on boot");
        assert!(finds("42", &other));
        assert!(!finds("#42", &other));
    }

    #[test]
    fn nothing_typed_and_too_much_typed_are_refused() {
        assert!(TicketSearch::parse("  ").is_err());
        assert!(TicketSearch::parse(&"a ".repeat(11)).is_err());
    }
}
