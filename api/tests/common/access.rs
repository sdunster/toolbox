//! What holds for every MCP tool that calls a service itself, whatever its
//! product: who may use it. A test binary gives its tools and how to call each
//! ([`Family`]).

#![allow(dead_code)]

use serde_json::{Value, json};
use toolbox::access::READ_ONLY_REFUSAL;
use toolbox::mcp::typed::{self, Tool};

use super::mcp::{Fixture, TestApp, call_tool, rpc};

const NO_SUCH_ID: &str = "no-such-id";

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

fn names_a_record(key: &str) -> bool {
    key == "id" || key.ends_with("Id")
}

/// `args` with every record it names swapped for one that doesn't exist.
fn naming_nothing(args: &Value) -> Value {
    let mut args = args.clone();
    for (key, value) in args.as_object_mut().unwrap() {
        if names_a_record(key) {
            *value = json!(NO_SUCH_ID);
        }
    }
    args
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
            let args = (self.arguments)(tool);
            let refusal = call_tool(self.f, token, tool, args.clone()).await;
            let mut refusal = refusal.expect_err(&format!("{who} got through {tool}"));
            for (key, id) in args.as_object().unwrap() {
                if names_a_record(key) {
                    refusal = refusal.replace(id.as_str().unwrap(), NO_SUCH_ID);
                }
            }
            let nothing = call_tool(self.f, token, tool, naming_nothing(&args)).await;
            assert_eq!(refusal, nothing.unwrap_err(), "{who}, {tool}");
        }
    }
}
