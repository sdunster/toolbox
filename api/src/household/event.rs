//! Events: the one-offs a household's transactions can belong to (a trip, a
//! build). An event is a record on the instance row ([`db::HouseholdEvent`]);
//! a transaction names it by id (`event_id` in its enrichment).

use crate::db::{self, HouseholdEvent};

use super::enrich::MAX_EVENT_LEN;

/// An event's name, trimmed and checked against the household's others —
/// archived ones included — ignoring case. `self_id` is the event being
/// renamed.
pub fn validate_name(
    raw: &str,
    self_id: Option<&str>,
    events: &[HouseholdEvent],
) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name.chars().count() > MAX_EVENT_LEN {
        return Err(format!(
            "name cannot be longer than {MAX_EVENT_LEN} characters"
        ));
    }
    let lower = name.to_lowercase();
    if let Some(other) = events
        .iter()
        .find(|e| Some(e.id.as_str()) != self_id && e.name.to_lowercase() == lower)
    {
        return Err(format!(
            "there is already an event called {:?} ({}){}",
            other.name,
            other.id,
            if other.archived { ", archived" } else { "" }
        ));
    }
    Ok(name.to_string())
}

/// Whether the household has room for another event.
pub fn check_room(events: &[HouseholdEvent]) -> Result<(), String> {
    if events.len() >= db::MAX_HOUSEHOLD_EVENTS {
        return Err(format!(
            "a household can have at most {} events",
            db::MAX_HOUSEHOLD_EVENTS
        ));
    }
    Ok(())
}

/// An event's description, trimmed; blank means none.
pub fn validate_description(raw: Option<&str>) -> Result<Option<String>, String> {
    super::optional_text(raw, "description", db::MAX_HOUSEHOLD_EVENT_DESCRIPTION_LEN)
}

/// Whether a transaction may be given the event `id`: it must be one of the
/// household's, and not archived.
pub fn check_assignable(id: &str, events: &[HouseholdEvent]) -> Result<(), String> {
    match events.iter().find(|e| e.id == id) {
        Some(event) if event.archived => Err(format!(
            "event {:?} ({id}) is archived and can't be given to a transaction",
            event.name
        )),
        Some(_) => Ok(()),
        None => Err(format!(
            "eventId {id:?} is not an event of this household: use an id from the event list, \
             or create the event first"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TxnEnrichment;

    fn event(name: &str, archived: bool) -> HouseholdEvent {
        HouseholdEvent {
            id: name.to_lowercase().replace(' ', "-"),
            name: name.into(),
            description: None,
            archived,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_name_is_trimmed_and_unique_ignoring_case() {
        let events = [event("Japan 2026", false), event("Old trip", true)];
        assert_eq!(
            validate_name("  Jetty build ", None, &events).unwrap(),
            "Jetty build"
        );
        assert!(validate_name("  ", None, &events).is_err());
        assert!(validate_name(&"e".repeat(MAX_EVENT_LEN + 1), None, &events).is_err());
        assert!(
            validate_name("japan 2026", None, &events)
                .unwrap_err()
                .contains("\"Japan 2026\"")
        );
        // An archived event still holds its name.
        assert!(
            validate_name("OLD TRIP", None, &events)
                .unwrap_err()
                .contains("archived")
        );
        // Renaming an event to its own name (or its case) is fine.
        assert_eq!(
            validate_name("JAPAN 2026", Some("japan-2026"), &events).unwrap(),
            "JAPAN 2026"
        );
        assert!(validate_name("Old trip", Some("japan-2026"), &events).is_err());
    }

    #[test]
    fn a_household_has_a_bounded_number_of_events() {
        let events: Vec<_> = (0..db::MAX_HOUSEHOLD_EVENTS)
            .map(|i| event(&format!("e{i}"), false))
            .collect();
        assert!(check_room(&events).unwrap_err().contains("at most"));
        assert!(check_room(&events[1..]).is_ok());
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
    fn a_transaction_takes_only_an_unarchived_event_of_the_household() {
        let events = [event("Japan 2026", false), event("Old trip", true)];
        assert!(check_assignable("japan-2026", &events).is_ok());
        assert!(
            check_assignable("old-trip", &events)
                .unwrap_err()
                .contains("archived")
        );
        // A name is not an id.
        assert!(
            check_assignable("Japan 2026", &events)
                .unwrap_err()
                .contains("not an event of this household")
        );
    }

    /// The history, which is never rewritten, has enrichments from before events
    /// had ids: an event's name under `event`.
    #[test]
    fn an_enrichment_that_names_its_event_still_loads() {
        let stored: TxnEnrichment = serde_json::from_str(
            r#"{"kind":"spend","event":"Japan 2026",
                "splits":[{"amount_cents":-100,"event":"japan 2026"},{"amount_cents":-200}],
                "prov":{"event":{"source":"human","confidence":100,"confirmed":true}}}"#,
        )
        .unwrap();
        assert_eq!(stored.legacy_event_name.as_deref(), Some("Japan 2026"));
        assert_eq!(stored.event_id, None);
        assert_eq!(
            stored.splits[0].values.legacy_event_name.as_deref(),
            Some("japan 2026")
        );
        let again: TxnEnrichment =
            serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
        assert_eq!(again, stored);
    }
}
