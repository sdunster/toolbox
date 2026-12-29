//! How many DynamoDB calls the finance pages' queries make, against **DynamoDB
//! Local**: a longer list must not mean more of them, nor a field more on a
//! draft invoice.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test finance_batching_dynamodb_local
//! ```
//!
//! Skips itself when no reachable local DynamoDB is configured.

use std::sync::Arc;
use std::time::Duration;

use async_graphql::Request;
use serde_json::{Value, json};
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db::{self, prelude::*};
use toolbox::request_metrics::{METRICS, RequestMetrics};
use toolbox::{app, dynamodb, graphql, mockmail, mockqueue, mockstorage};

type TestApp =
    app::MyApp<dynamodb::Handler, mockmail::Handler, mockstorage::Storage, mockqueue::Queue>;

struct World {
    app: Arc<TestApp>,
    schema: graphql::ToolboxSchema<TestApp>,
    instance_id: String,
    user_id: String,
}

fn unique(label: &str) -> String {
    let suffix: String = nanoid::nanoid!(16)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    format!("{label}-{suffix}").to_lowercase()
}

async fn setup() -> Option<World> {
    toolbox::local_dev::require_local_dynamodb_endpoint().ok()?;
    let prefix = std::env::var("DB_PREFIX").ok()?;
    let client = toolbox::local_dev::dynamodb_client().await;
    client.list_tables().send().await.ok()?;
    let db = dynamodb::Handler::new(&prefix, false).await;
    let (id, slug) = (unique("batching"), unique("batching-slug"));
    let kind = db::InstanceKind::Finance;
    let instance = db
        .create_instance(&id, &slug, "Fictional Trades", "", false, kind)
        .await
        .unwrap();
    let email = format!("{}@example.com", unique("batching"));
    let user = db.create_user(&email, "Agent").await.unwrap();
    let app = Arc::new(app::new(
        db,
        mockmail::Handler::new(),
        mockstorage::Storage::new(),
        mockqueue::Queue::new(),
        0,
    ));
    let webauthn = Arc::new(app::build_webauthn().unwrap());
    Some(World {
        schema: graphql::build_schema(app.clone(), webauthn),
        app,
        instance_id: instance.id,
        user_id: user.id,
    })
}

impl World {
    /// Run a query or mutation as a member: its data, and the DynamoDB calls made.
    async fn run(&self, query: &str) -> (Value, u64) {
        // Long enough for every row to have asked, on a busy machine too.
        let loader = graphql::get_dataloader(self.app.clone()).delay(Duration::from_millis(100));
        let auth = AuthInfo::User {
            id: self.user_id.clone(),
            memberships: vec![Membership {
                instance_id: self.instance_id.clone(),
                is_owner: false,
            }],
            is_superuser: false,
            token_id: None,
            grant_id: None,
        };
        let request = Request::new(query).data(loader).data(auth);
        let metrics = Arc::new(RequestMetrics::default());
        let response = METRICS
            .scope(metrics.clone(), self.schema.execute(request))
            .await;
        assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
        (response.data.into_json().unwrap(), metrics.ddb_calls())
    }

    async fn client_with_project(&self, name: &str) -> String {
        let db = &self.app.db;
        let fields = db::ClientFields {
            name: name.into(),
            ..Default::default()
        };
        let client = db.create_client(&self.instance_id, &fields).await.unwrap();
        let fields = db::ProjectFields {
            client_id: client.id,
            name: format!("Job for {name}"),
            ..Default::default()
        };
        let project = db.create_project(&self.instance_id, &fields).await.unwrap();
        project.id
    }
}

#[tokio::test]
async fn a_client_list_reads_the_projects_once() {
    let Some(w) = setup().await else { return };
    let query = format!(
        r#"{{ clients(instanceId: "{}") {{ name projects {{ name }} }} }}"#,
        w.instance_id
    );
    w.client_with_project("A").await;
    let (_, for_one) = w.run(&query).await;
    for name in ["B", "C", "D"] {
        w.client_with_project(name).await;
    }
    let (data, for_four) = w.run(&query).await;
    let expected: Vec<Value> = ["A", "B", "C", "D"]
        .iter()
        .map(|n| json!({ "name": n, "projects": [{ "name": format!("Job for {n}") }] }))
        .collect();
    assert_eq!(data["clients"], json!(expected));
    assert!(for_one > 0);
    assert_eq!(for_four, for_one);
}

#[tokio::test]
async fn an_expense_list_reads_the_rebilled_items_together() {
    let Some(w) = setup().await else { return };
    let project = w.client_with_project("A").await;
    let rebilled = async || {
        let create = format!(
            r#"mutation {{ createExpense(instanceId: "{}", input: {{ projectId: "{project}",
                date: "2026-08-19", category: MATERIALS, supplier: "Fictional Hardware",
                amountCents: 1000 }}) {{ id }} }}"#,
            w.instance_id
        );
        let (data, _) = w.run(&create).await;
        let id = data["createExpense"]["id"].as_str().unwrap().to_string();
        w.run(&format!(
            r#"mutation {{ rebillExpense(expenseId: "{id}") {{ id }} }}"#
        ))
        .await;
    };
    let query = format!(
        r#"{{ expenses(instanceId: "{}", first: 10) {{ edges {{ node {{ rebilledItem {{ id }} }} }} }} }}"#,
        w.instance_id
    );
    rebilled().await;
    let (_, for_one) = w.run(&query).await;
    for _ in 0..3 {
        rebilled().await;
    }
    let (data, for_four) = w.run(&query).await;
    let edges = data["expenses"]["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 4);
    for edge in edges {
        assert!(edge["node"]["rebilledItem"]["id"].is_string(), "{edge}");
    }
    assert_eq!(for_four, for_one);
}

#[tokio::test]
async fn a_draft_invoice_is_built_once_for_all_its_fields() {
    let Some(w) = setup().await else { return };
    let project = w.client_with_project("A").await;
    let create = format!(
        r#"mutation {{ createInvoice(projectId: "{project}", itemIds: [], newItems: [{{
            date: "2026-08-19", description: "Labour", quantity: "2", unitPriceCents: 5000 }}])
            {{ id }} }}"#
    );
    let (data, _) = w.run(&create).await;
    let id = data["createInvoice"]["id"].as_str().unwrap().to_string();
    let query = |fields: &str| format!(r#"{{ invoice(id: "{id}") {{ {fields} }} }}"#);

    let (_, for_one) = w.run(&query("totalCents")).await;
    let (data, for_all) = w
        .run(&query(
            "title billTo { name } reference seller { name } lines { description amountCents } \
             subtotalCents gstCents totalCents currency gstRegistered paymentDetails totalsProblem",
        ))
        .await;
    let invoice = &data["invoice"];
    assert_eq!(invoice["billTo"]["name"], "A");
    assert_eq!(invoice["lines"][0]["description"], "Labour");
    assert_eq!(invoice["totalCents"], 10_000);
    assert_eq!(invoice["totalsProblem"], Value::Null);
    assert_eq!(for_all, for_one);
}
