//! What holds for every MCP tool, whatever its product: who may use it. A test binary gives its tools and how to call each
//! ([`Family`]).

#![allow(dead_code)]

use serde_json::{Value, json};
use toolbox::access::READ_ONLY_REFUSAL;
use toolbox::mcp::typed::{self, Tool};
use toolbox::mcp::{finance, household, tickets, whoami};

use super::mcp::{Fixture, TestApp, call_tool, rpc};

const NO_SUCH_ID: &str = "no-such-id";

/// The tools that need no membership, so that nobody signed in is refused:
/// each answers with nothing of any instance the caller isn't in, which its
/// test checks.
const OPEN_TO_ANY_USER: [&str; 2] = ["whoami", "list_household_categories"];

/// The tools `mcp_tickets_access_dynamodb_local` covers. It and the two below
/// are together every tool there is, which `mcp_household_access`'s
/// `every_tool_is_in_one_access_test` checks.
pub fn ticket_tools() -> Vec<(String, bool)> {
    let mut tools = names(whoami::tools());
    tools.extend(names(tickets::tools()));
    tools
}

/// The tools `mcp_finance_access_dynamodb_local` covers.
pub fn finance_tools() -> Vec<(String, bool)> {
    names(finance::tools())
}

/// The tools `mcp_household_access_dynamodb_local` covers.
pub fn household_tools() -> Vec<(String, bool)> {
    names(household::tools())
}

/// Some tools, and arguments each would accept from a full member.
pub struct Family<'a> {
    pub f: &'a Fixture,
    /// Each tool, and whether it is annotated as only reading.
    pub tools: Vec<(String, bool)>,
    pub arguments: &'a dyn Fn(&str) -> Value,
}

/// The names of `tools`, each with whether it is annotated as only reading.
pub fn names(tools: Vec<Tool<TestApp>>) -> Vec<(String, bool)> {
    typed::catalogue(&tools)
        .iter()
        .map(|t| {
            let reads = t["annotations"]["readOnlyHint"] == json!(true);
            (t["name"].as_str().unwrap().to_string(), reads)
        })
        .collect()
}

/// Every record `args` names, however deep: `txnId`, each of `txnIds` or
/// `ids`, the `holdingId` of each of `events`.
fn records<'a>(args: &'a mut Value, named: bool, found: &mut Vec<&'a mut String>) {
    match args {
        Value::String(id) if named => found.push(id),
        Value::Array(list) => list.iter_mut().for_each(|v| records(v, named, found)),
        Value::Object(fields) => {
            for (key, value) in fields {
                let named =
                    key == "id" || key == "ids" || key.ends_with("Id") || key.ends_with("Ids");
                records(value, named, found);
            }
        }
        _ => {}
    }
}

/// `args` with every record it names swapped for one that doesn't exist, and
/// the ids that were there.
fn naming_nothing(args: &Value) -> (Value, Vec<String>) {
    let mut args = args.clone();
    let mut found = vec![];
    records(&mut args, false, &mut found);
    let ids = found
        .into_iter()
        .map(|id| std::mem::replace(id, NO_SUCH_ID.to_string()))
        .collect();
    (args, ids)
}

/// Whether `args` names a record besides its instance.
pub fn names_a_record(args: &Value) -> bool {
    let mut args = args.clone();
    args.as_object_mut().unwrap().remove("instanceId");
    !naming_nothing(&args).1.is_empty()
}

/// Whether a tool that does one thing after another refused each of them.
fn each_was_refused(answer: &Value) -> bool {
    let results = answer
        .as_object()
        .unwrap()
        .values()
        .find_map(|v| v["results"].as_array());
    results.is_some_and(|r| !r.is_empty() && r.iter().all(|one| one["error"].is_string()))
}

/// What a tool said instead of answering; one that reads a single record may
/// say it is `null`, and one that takes a list say it of each element.
pub fn refusal(answer: Result<Value, String>) -> Result<String, Value> {
    match answer {
        Err(refusal) => Ok(refusal),
        Ok(v) if each_was_refused(&v) => Ok(v.to_string()),
        Ok(v) if v.as_object().unwrap().values().all(Value::is_null) => Ok(v.to_string()),
        Ok(v) => Err(v),
    }
}

impl Family<'_> {
    /// Each tool that writes refuses this read-only connection, and isn't
    /// listed to it. The caller checks that nothing happened.
    pub async fn writes_are_refused_as_read_only(&self, token: &str) {
        let listed = self.listed(token).await;
        for (tool, _) in self.tools.iter().filter(|(_, reads)| !reads) {
            let refusal = call_tool(self.f, token, tool, (self.arguments)(tool)).await;
            assert_eq!(refusal, Err(READ_ONLY_REFUSAL.to_string()), "{tool}");
            assert!(!listed.contains(tool), "{tool} is listed");
        }
    }

    /// Each tool that reads works for this read-only connection, and is
    /// listed to it.
    pub async fn reads_work_read_only(&self, token: &str) {
        let listed = self.listed(token).await;
        for (tool, _) in self.tools.iter().filter(|(_, reads)| *reads) {
            let result = call_tool(self.f, token, tool, (self.arguments)(tool)).await;
            assert!(result.is_ok(), "{tool}: {result:?}");
            assert!(listed.contains(tool), "{tool} isn't listed");
        }
    }

    async fn listed(&self, token: &str) -> Vec<String> {
        let mut answer = rpc(self.f, token, "tools/list", json!({})).await;
        let tools = answer["result"]["tools"].take();
        let name = |t: &Value| t["name"].as_str().unwrap().to_string();
        tools.as_array().unwrap().iter().map(name).collect()
    }

    /// Every tool refuses `who`, and nothing says the record exists: the
    /// answer is the one for an id that is nobody's.
    pub async fn is_refused_like_a_missing_record(&self, who: &str, token: &str) {
        for (tool, _) in &self.tools {
            if OPEN_TO_ANY_USER.contains(&tool.as_str()) {
                continue;
            }
            let args = (self.arguments)(tool);
            let (nothing, ids) = naming_nothing(&args);
            let refused = refusal(call_tool(self.f, token, tool, args).await);
            let mut refused = refused.unwrap_or_else(|v| panic!("{who} got through {tool}: {v}"));
            for id in ids {
                refused = refused.replace(&id, NO_SUCH_ID);
            }
            let nothing = refusal(call_tool(self.f, token, tool, nothing).await);
            assert_eq!(Ok(refused), nothing, "{who}, {tool}");
        }
    }
}
