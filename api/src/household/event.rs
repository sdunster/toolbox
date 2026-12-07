//! Events: the one-offs a household's transactions can belong to (a trip, a
//! build). An event is a record on the instance row ([`db::HouseholdEvent`]);
//! a transaction names it by `name` in its enrichment, so the name is the
//! key and is checked here wherever a value is given.

use crate::db::{self, HouseholdEvent};

use super::enrich::MAX_EVENT_LEN;

/// A new event's name, trimmed and checked against the household's others —
/// archived ones included, since transactions may still carry their name —
/// ignoring case.
pub fn validate_new_name(raw: &str, events: &[HouseholdEvent]) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name.chars().count() > MAX_EVENT_LEN {
        return Err(format!(
            "name cannot be longer than {MAX_EVENT_LEN} characters"
        ));
    }
    if events.len() >= db::MAX_HOUSEHOLD_EVENTS {
        return Err(format!(
            "a household can have at most {} events",
            db::MAX_HOUSEHOLD_EVENTS
        ));
    }
    let lower = name.to_lowercase();
    if let Some(other) = events.iter().find(|e| e.name.to_lowercase() == lower) {
        return Err(format!(
            "there is already an event called {:?}{}",
            other.name,
            if other.archived { " (archived)" } else { "" }
        ));
    }
    Ok(name.to_string())
}

/// An event's description, trimmed; blank means none.
pub fn validate_description(raw: Option<&str>) -> Result<Option<String>, String> {
    super::optional_text(raw, "description", db::MAX_HOUSEHOLD_EVENT_DESCRIPTION_LEN)
}

/// Whether a transaction may be given the event `name`: it must be one of
/// the household's events, spelled exactly, and not archived. The name is
/// never corrected silently — totals group by the string.
pub fn check_assignable(name: &str, events: &[HouseholdEvent]) -> Result<(), String> {
    if let Some(event) = events.iter().find(|e| e.name == name) {
        return if event.archived {
            Err(format!("event {name:?} is archived"))
        } else {
            Ok(())
        };
    }
    let lower = name.to_lowercase();
    match events.iter().find(|e| e.name.to_lowercase() == lower) {
        Some(near) => Err(format!(
            "event {name:?} is not one of this household's events — did you mean {:?}? \
             (an event's name must match exactly)",
            near.name
        )),
        None => Err(format!(
            "event {name:?} is not one of this household's events: use one from the event \
             list, or create it first"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, archived: bool) -> HouseholdEvent {
        HouseholdEvent {
            id: name.to_lowercase(),
            name: name.into(),
            description: None,
            archived,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_new_name_is_trimmed_and_unique_ignoring_case() {
        let events = [event("Japan 2026", false), event("Old trip", true)];
        assert_eq!(
            validate_new_name("  Jetty build ", &events).unwrap(),
            "Jetty build"
        );
        assert!(validate_new_name("  ", &events).is_err());
        assert!(validate_new_name(&"e".repeat(MAX_EVENT_LEN + 1), &events).is_err());
        assert!(
            validate_new_name("japan 2026", &events)
                .unwrap_err()
                .contains("\"Japan 2026\"")
        );
        // An archived event still holds its name.
        assert!(
            validate_new_name("OLD TRIP", &events)
                .unwrap_err()
                .contains("archived")
        );
    }

    #[test]
    fn a_household_has_a_bounded_number_of_events() {
        let events: Vec<_> = (0..db::MAX_HOUSEHOLD_EVENTS)
            .map(|i| event(&format!("e{i}"), false))
            .collect();
        assert!(
            validate_new_name("one more", &events)
                .unwrap_err()
                .contains("at most")
        );
    }

    #[test]
    fn a_description_is_optional_and_bounded() {
        assert_eq!(validate_description(None).unwrap(), None);
        assert_eq!(validate_description(Some("  ")).unwrap(), None);
        assert_eq!(
            validate_description(Some(" 6-10 Aug 2026 "))
                .unwrap()
                .as_deref(),
            Some("6-10 Aug 2026")
        );
        let long = "d".repeat(db::MAX_HOUSEHOLD_EVENT_DESCRIPTION_LEN + 1);
        assert!(validate_description(Some(&long)).is_err());
    }

    #[test]
    fn a_transaction_takes_only_an_exact_unarchived_event() {
        let events = [event("Japan 2026", false), event("Old trip", true)];
        assert!(check_assignable("Japan 2026", &events).is_ok());
        assert!(
            check_assignable("japan 2026", &events)
                .unwrap_err()
                .contains("did you mean \"Japan 2026\"")
        );
        assert!(
            check_assignable("Old trip", &events)
                .unwrap_err()
                .contains("archived")
        );
        assert!(
            check_assignable("Bali", &events)
                .unwrap_err()
                .contains("create it first")
        );
    }
}
