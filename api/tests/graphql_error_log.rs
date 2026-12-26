//! What is logged and counted of a failed root field.
//!
//! In a test binary of its own, with one test: `tracing` remembers for the whole
//! process whether anything listens to a log line, so a test beside this one that
//! failed a field first could leave the line switched off here.

use std::sync::Arc;

use async_graphql::{Request, Response, Value};
use toolbox::auth::AuthInfo;
use toolbox::request_metrics::{METRICS, RequestMetrics};
use toolbox::{app, mockdb, mockmail, mockqueue, mockstorage};

fn error_code(response: &Response) -> Option<String> {
    let extensions = response.errors.first()?.extensions.as_ref()?;
    match extensions.get("code")? {
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Collects what a `tracing` subscriber writes.
#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `QueryRoot` and `MutationRoot` are merged from an object per topic. What is
/// recorded of a failed root field must still name the field and the root, not
/// the object it came from: one field here from every product, on each root.
#[tokio::test]
async fn a_failed_root_field_is_recorded_under_the_merged_roots_name() {
    let my_app = Arc::new(app::new(
        mockdb::Handler::new(),
        mockmail::Handler::new(),
        mockstorage::Storage::new(),
        mockqueue::Queue::new(),
        0,
    ));
    let webauthn = Arc::new(app::build_webauthn().expect("WebAuthn build failed"));
    let schema = toolbox::graphql::build_schema(my_app, webauthn);
    let captured = Captured::default();
    let writer = captured.clone();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();
    let metrics = Arc::new(RequestMetrics::default());

    // Each beside a field that succeeds, of which nothing is recorded, and under
    // an alias, which isn't what's recorded.
    let queries = [
        r#"{ version x: me { id } }"#,
        r#"{ version x: tickets(instanceId: "i") { edges { cursor } } }"#,
        r#"{ version x: projects(instanceId: "i") { id } }"#,
        r#"{ version x: householdPeople(instanceId: "i") { id } }"#,
    ];
    // Some fail at their guard and some in the resolver: the last is run by a
    // superuser, who passes the guard, and fails on the slug.
    let mutations = [
        (r#"mutation { deletePasskey(id: "p") }"#, "UNAUTHENTICATED"),
        (
            r#"mutation { assignTicket(ticketId: "t") { id } }"#,
            "UNAUTHENTICATED",
        ),
        (r#"mutation { deleteExpense(id: "e") }"#, "FORBIDDEN"),
        (
            r#"mutation { deleteHouseholdHolding(id: "h") }"#,
            "UNAUTHENTICATED",
        ),
        (
            r#"mutation { createInstance(name: "A", slug: "Not a slug", publicSubmissionEnabled: false) { id } }"#,
            "FORBIDDEN",
        ),
    ];
    let superuser = AuthInfo::User {
        id: "su".into(),
        memberships: vec![],
        is_superuser: true,
        token_id: None,
        grant_id: None,
    };
    METRICS
        .scope(metrics.clone(), async {
            for query in queries {
                let response = schema.execute(query).await;
                assert_eq!(
                    error_code(&response).as_deref(),
                    Some("UNAUTHENTICATED"),
                    "{query}"
                );
            }
            for (mutation, code) in mutations {
                let mut request = Request::new(mutation);
                if mutation.contains("createInstance") {
                    request = request.data(superuser.clone());
                }
                let response = schema.execute(request).await;
                assert_eq!(error_code(&response).as_deref(), Some(code), "{response:?}");
            }
        })
        .await;

    assert_eq!(metrics.query_failures(), 4);
    assert_eq!(metrics.mutation_failures(), 5);
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let recorded: Vec<(&str, &str)> = log
        .lines()
        .filter(|l| l.contains("graphql_error"))
        .map(|l| {
            let value = |key: &str| {
                let rest = l.split_once(key).expect(l).1;
                rest.split_once('"').expect(l).0
            };
            (value(" field=\""), value(" parent_type=\""))
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("me", "QueryRoot"),
            ("tickets", "QueryRoot"),
            ("projects", "QueryRoot"),
            ("householdPeople", "QueryRoot"),
            ("deletePasskey", "MutationRoot"),
            ("assignTicket", "MutationRoot"),
            ("deleteExpense", "MutationRoot"),
            ("deleteHouseholdHolding", "MutationRoot"),
            ("createInstance", "MutationRoot"),
        ]
    );
}
