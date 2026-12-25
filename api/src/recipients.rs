//! Checking the addresses a caller asks Toolbox to put on a ticket or a
//! broadcast. Pure: no database, no instance.

use std::collections::HashSet;

use anyhow::{Result, anyhow};

/// `submitVerifiedTicket`'s combined `to`+`cc` cap, after normalization and
/// dedup. An integration token is long-lived and unattended — there's no
/// human in the loop to notice a misbehaving caller — so this is what stops
/// a leaked (or simply buggy) token from turning this mutation into a bulk
/// mail relay via one ticket's requester/CC lists.
pub const MAX_VERIFIED_TICKET_RECIPIENTS: usize = 20;

/// Trim, lowercase, and sanity-check an email address supplied to
/// `addTicketRequester`/`addTicketCc` — a minimal shape check (one `@`,
/// non-empty local/domain parts), not full RFC 5321 validation, matching how
/// little validation `inbound::routing::classify_for_storage` does for the
/// same reason: perfect email validation is famously not worth attempting,
/// and DynamoDB/SES will reject anything that matters more than this does.
pub fn normalize_ticket_email(raw: &str) -> Result<String> {
    let lower = raw.trim().to_lowercase();
    let Some((local, domain)) = lower.split_once('@') else {
        return Err(anyhow!(
            "{raw:?} is not a valid email address (missing '@')"
        ));
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(anyhow!("{raw:?} is not a valid email address"));
    }
    Ok(lower)
}

/// Normalize, dedupe, and cap `submitVerifiedTicket`'s `to`/`cc` lists — pure
/// (no DB, no instance), so it's testable on its own. Each address goes
/// through [`normalize_ticket_email`]; `to` keeps first-seen order with
/// duplicates dropped; `cc` does the same, *and* drops anything already
/// present in `to` (a requester doesn't also need to be a CC on their own
/// ticket). `to` must be non-empty after that — a ticket needs at least one
/// requester — and the combined, post-dedup length must not exceed
/// [`MAX_VERIFIED_TICKET_RECIPIENTS`].
///
/// **Does not check an instance's own inbound addresses** — that requires
/// the instance's `inbound_address` rows, which this function has no access
/// to; the caller (`submit_verified_ticket`) runs that check separately
/// after loading the instance, via `outbound::is_own_address`.
pub fn normalize_verified_recipients(
    to: &[String],
    cc: &[String],
) -> Result<(Vec<String>, Vec<String>)> {
    let mut to_norm = Vec::with_capacity(to.len());
    let mut seen: HashSet<String> = HashSet::new();
    for raw in to {
        let email = normalize_ticket_email(raw)?;
        if seen.insert(email.clone()) {
            to_norm.push(email);
        }
    }
    if to_norm.is_empty() {
        return Err(anyhow!("to must contain at least one address"));
    }

    let mut cc_norm = Vec::with_capacity(cc.len());
    for raw in cc {
        let email = normalize_ticket_email(raw)?;
        // `seen` already holds every `to` address, so this one check both
        // dedupes cc against itself and drops any cc that's also a to.
        if seen.insert(email.clone()) {
            cc_norm.push(email);
        }
    }

    if to_norm.len() + cc_norm.len() > MAX_VERIFIED_TICKET_RECIPIENTS {
        return Err(anyhow!(
            "too many recipients: {} exceeds the limit of {MAX_VERIFIED_TICKET_RECIPIENTS}",
            to_norm.len() + cc_norm.len()
        ));
    }

    Ok((to_norm, cc_norm))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(emails: &[&str]) -> Vec<String> {
        emails.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn an_address_is_trimmed_and_lowercased() {
        assert_eq!(
            normalize_ticket_email("  Bob@Example.COM ").unwrap(),
            "bob@example.com"
        );
    }

    #[test]
    fn a_malformed_address_is_refused_naming_it() {
        assert_eq!(
            normalize_ticket_email("bob").unwrap_err().to_string(),
            "\"bob\" is not a valid email address (missing '@')"
        );
        for bad in ["@example.com", "bob@", "bob@a@b"] {
            assert_eq!(
                normalize_ticket_email(bad).unwrap_err().to_string(),
                format!("{bad:?} is not a valid email address")
            );
        }
    }

    #[test]
    fn recipients_are_deduped_with_to_winning_over_cc() {
        let (to, cc) = normalize_verified_recipients(
            &list(&["B@x.test", "a@x.test", "b@x.test"]),
            &list(&["A@x.test", "c@x.test", "C@x.test"]),
        )
        .unwrap();
        assert_eq!(to, list(&["b@x.test", "a@x.test"]));
        assert_eq!(cc, list(&["c@x.test"]));
    }

    #[test]
    fn at_least_one_to_address_is_needed() {
        assert!(normalize_verified_recipients(&[], &list(&["a@x.test"])).is_err());
    }

    #[test]
    fn the_cap_counts_to_and_cc_together_after_dedup() {
        let to: Vec<String> = (0..MAX_VERIFIED_TICKET_RECIPIENTS)
            .map(|n| format!("p{n}@x.test"))
            .collect();
        assert!(normalize_verified_recipients(&to, &list(&["P0@x.test"])).is_ok());
        assert!(normalize_verified_recipients(&to, &list(&["extra@x.test"])).is_err());
    }
}
