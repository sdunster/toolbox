//! Events: the one-offs a household's transactions can belong to (a trip, a
//! build). An event is a record on the instance row ([`db::HouseholdEvent`]);
//! a transaction names it by id (`event_id` in its enrichment).

use std::collections::HashMap;

use crate::db::{self, HouseholdEvent, TxnEnrichment};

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

/// The event names stored on `e` from before events had ids — its own and
/// its split parts' — that still await [`migrate_names`].
pub fn legacy_names(e: &TxnEnrichment) -> Vec<&str> {
    e.legacy_event_name
        .as_deref()
        .into_iter()
        .chain(
            e.splits
                .iter()
                .filter_map(|p| p.values.legacy_event_name.as_deref()),
        )
        .collect()
}

/// Rewrite an enrichment stored before events had ids: each legacy event
/// name (the transaction's own and its split parts') becomes the id
/// `ids` gives for it — keyed by the name lowercased — and the name is
/// dropped. Provenance is untouched: the field's key is the same. `None`
/// when there is nothing to rewrite; an `Err` names a name `ids` lacks, and
/// nothing is changed. An id already set wins over a leftover name.
pub fn migrate_names(
    e: &TxnEnrichment,
    ids: &HashMap<String, String>,
) -> Result<Option<TxnEnrichment>, String> {
    if legacy_names(e).is_empty() {
        return Ok(None);
    }
    let resolve = |name: &str| {
        ids.get(&name.trim().to_lowercase())
            .cloned()
            .ok_or_else(|| format!("no event is called {name:?}"))
    };
    let mut out = e.clone();
    if let Some(name) = out.legacy_event_name.take()
        && out.event_id.is_none()
    {
        out.event_id = Some(resolve(&name)?);
    }
    for part in &mut out.splits {
        if let Some(name) = part.values.legacy_event_name.take()
            && part.values.event_id.is_none()
        {
            part.values.event_id = Some(resolve(&name)?);
        }
    }
    Ok(Some(out))
}

/// What [`migrate_stored_names`] found and did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NameMigration {
    /// Each legacy name (as first seen) with the event it maps to, whether
    /// that event had to be created, and how many transactions carry it.
    pub names: Vec<(String, String, bool, usize)>,
    /// Transactions rewritten (or, on a dry run, that would be).
    pub rewritten: usize,
    /// Rules whose `set` still names an event; they are not rewritten.
    pub rules_with_names: Vec<String>,
}

/// `cli household migrate-events`: move every transaction of a household
/// that still names its event (rows written before events had ids) onto the
/// event's id, creating an event record for any name that has none. Names
/// are matched ignoring case, so two spellings become one event. Safe to
/// repeat: a migrated row has nothing left to rewrite, and each rewrite is
/// conditioned on the row's `enrichment_version`. History rows are left as
/// they were written.
pub async fn migrate_stored_names(
    db: &impl db::Handler,
    instance: &db::Instance,
    dry_run: bool,
) -> anyhow::Result<NameMigration> {
    use anyhow::anyhow;
    let txns = db
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?;
    // Lowercased name → (first spelling, transactions carrying it).
    let mut seen: Vec<(String, String, usize)> = Vec::new();
    for txn in &txns {
        let mut counted: Vec<String> = Vec::new();
        for name in legacy_names(&txn.enrichment) {
            let name = name.trim();
            let lower = name.to_lowercase();
            if counted.contains(&lower) {
                continue;
            }
            match seen.iter_mut().find(|(l, _, _)| *l == lower) {
                Some(entry) => entry.2 += 1,
                None => seen.push((lower.clone(), name.to_string(), 1)),
            }
            counted.push(lower);
        }
    }
    let mut events = instance.household_events.clone();
    let mut ids = HashMap::new();
    let mut out = NameMigration::default();
    let now = crate::clock::now_sec();
    for (lower, name, count) in seen {
        let (id, created) = match events.iter().find(|e| e.name.to_lowercase() == lower) {
            Some(existing) => (existing.id.clone(), false),
            None => {
                check_room(&events).map_err(|e| anyhow!(e))?;
                let name = validate_name(&name, None, &events).map_err(|e| anyhow!(e))?;
                let id = crate::dynamodb::new_id();
                events.push(HouseholdEvent {
                    id: id.clone(),
                    name,
                    description: None,
                    archived: false,
                    created_at: now,
                    updated_at: now,
                });
                (id, true)
            }
        };
        ids.insert(lower, id.clone());
        out.names.push((name, id, created, count));
    }
    out.rules_with_names = db
        .list_household_rules_by_instance(&instance.id)
        .await?
        .into_iter()
        .filter(|r| r.fields.set.legacy_event_name.is_some())
        .map(|r| r.id)
        .collect();
    if !dry_run
        && events != instance.household_events
        && !db
            .set_household_events(&instance.id, &instance.household_events, &events)
            .await?
    {
        return Err(anyhow!(
            "the household's events changed while migrating — run it again"
        ));
    }
    for txn in txns {
        let Some(after) = migrate_names(&txn.enrichment, &ids).map_err(|e| anyhow!(e))? else {
            continue;
        };
        if !dry_run {
            let mut current = txn;
            let mut after = after;
            let mut done = false;
            for _ in 0..3 {
                if db
                    .rewrite_household_txn_enrichment(
                        &current.id,
                        current.enrichment_version,
                        &after,
                    )
                    .await?
                {
                    done = true;
                    break;
                }
                // Someone else wrote it in between: redo from what is there.
                current = db
                    .get_household_txns(&[current.id.as_str()])
                    .await?
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or_else(|| anyhow!("transaction {} disappeared", current.id))?;
                match migrate_names(&current.enrichment, &ids).map_err(|e| anyhow!(e))? {
                    Some(again) => after = again,
                    None => {
                        done = true;
                        break;
                    }
                }
            }
            if !done {
                return Err(anyhow!(
                    "transaction {} kept changing — run it again",
                    current.id
                ));
            }
        }
        out.rewritten += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn legacy_names_become_ids_and_provenance_stays() {
        let ids: HashMap<String, String> = [("japan 2026".to_string(), "ev1".to_string())].into();
        // What a row written before events had ids looks like.
        let stored: TxnEnrichment = serde_json::from_str(
            r#"{"kind":"spend","event":"Japan 2026",
                "splits":[{"amount_cents":-100,"event":"japan 2026"},{"amount_cents":-200}],
                "prov":{"event":{"source":"human","confidence":100,"confirmed":true}}}"#,
        )
        .unwrap();
        assert_eq!(stored.legacy_event_name.as_deref(), Some("Japan 2026"));
        assert_eq!(stored.event_id, None);
        assert_eq!(legacy_names(&stored), ["Japan 2026", "japan 2026"]);
        // It round-trips untouched until migrated.
        let again: TxnEnrichment =
            serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
        assert_eq!(again, stored);

        let migrated = migrate_names(&stored, &ids).unwrap().unwrap();
        assert_eq!(migrated.event_id.as_deref(), Some("ev1"));
        assert_eq!(migrated.legacy_event_name, None);
        assert_eq!(migrated.splits[0].values.event_id.as_deref(), Some("ev1"));
        assert_eq!(migrated.splits[0].values.legacy_event_name, None);
        assert_eq!(migrated.splits[1].values.event_id, None);
        assert_eq!(migrated.prov, stored.prov);
        let json = serde_json::to_string(&migrated).unwrap();
        assert!(json.contains(r#""event_id":"ev1""#), "{json}");
        assert!(!json.contains(r#""event":""#), "{json}");

        // Already migrated: nothing to do.
        assert_eq!(migrate_names(&migrated, &ids).unwrap(), None);
        // An unknown name changes nothing.
        assert!(
            migrate_names(&stored, &HashMap::new())
                .unwrap_err()
                .contains("Japan 2026")
        );
    }
}
