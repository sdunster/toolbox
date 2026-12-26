//! Reads by id through the DynamoDB store, against **DynamoDB Local**: an empty
//! id is one that isn't there, and an id asked for twice is answered twice.
//! DynamoDB itself refuses the whole request for either.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test db_reads_dynamodb_local
//! ```
//!
//! Skips itself when no reachable local DynamoDB is configured.

use toolbox::db::{self, prelude::*};
use toolbox::dynamodb;

async fn local_db() -> Option<dynamodb::Handler> {
    toolbox::local_dev::require_local_dynamodb_endpoint().ok()?;
    let prefix = std::env::var("DB_PREFIX").ok()?;
    let client = toolbox::local_dev::dynamodb_client().await;
    client.list_tables().send().await.ok()?;
    Some(dynamodb::Handler::new(&prefix, false).await)
}

fn unique(label: &str) -> String {
    format!("{label}-{}", nanoid::nanoid!(8)).to_lowercase()
}

#[tokio::test]
async fn a_batch_read_answers_each_id_in_its_place() {
    let Some(db) = local_db().await else { return };
    let mut made = vec![];
    for name in ["a", "b"] {
        let email = format!("{}@example.com", unique(name));
        made.push(db.create_user(&email, name).await.unwrap().id);
    }
    let (a, b) = (made[0].as_str(), made[1].as_str());
    let found = |rows: Vec<Option<db::User>>| -> Vec<Option<String>> {
        rows.into_iter().map(|r| r.map(|u| u.name)).collect()
    };
    let some = |name: &str| Some(name.to_string());

    let rows = db.get_users(&[b, "", a, b, "nobody", a]).await.unwrap();
    let expected = [some("b"), None, some("a"), some("b"), None, some("a")];
    assert_eq!(found(rows), expected);
    assert_eq!(found(db.get_users(&["", ""]).await.unwrap()), [None, None]);
    assert!(db.get_users::<&str>(&[]).await.unwrap().is_empty());

    // More than one request's worth, repeats included.
    let many: Vec<&str> = (0..250).map(|n| if n % 2 == 0 { a } else { b }).collect();
    let rows = db.get_users(&many).await.unwrap();
    assert_eq!(rows.len(), 250);
    assert!(rows.iter().all(Option::is_some));

    // The strongly consistent read, too.
    let rows = db.get_household_txns(&["", "x", "x"]).await.unwrap();
    assert_eq!(rows, [None, None, None]);
    let rows = db.get_household_txns(&[""; 0]).await.unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn an_empty_id_finds_nothing() {
    let Some(db) = local_db().await else { return };
    assert_eq!(db.get_invoice_consistent("").await.unwrap(), None);
    assert_eq!(db.get_credit_note_consistent("").await.unwrap(), None);
    assert_eq!(db.get_instance_id_by_slug("").await.unwrap(), None);
    // Lists of what belongs to it.
    assert!(db.list_memberships_by_user("").await.unwrap().is_empty());
    assert!(db.list_ticket_messages("").await.unwrap().is_empty());
    let txns = db
        .list_household_txns_by_account("", None, None)
        .await
        .unwrap();
    assert!(txns.is_empty());
}
