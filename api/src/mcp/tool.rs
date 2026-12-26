//! What a tool answers with, and how the protocol carries it.

use serde_json::{Value, json};

/// The result of running a tool: its data (as both `structuredContent` and a
/// pretty-printed text block), or why it was refused (as `isError` text). See
/// [`Self::into_json`].
#[derive(Debug)]
pub enum ToolOutcome {
    Ok(Value),
    /// Data plus further content blocks after its text (an image, an
    /// embedded file) — what a tool that returns a file itself uses. The
    /// blocks are in `content` only, never in `structuredContent`.
    OkWithContent(Value, Vec<Value>),
    Error(String),
}

impl ToolOutcome {
    pub fn into_json(self) -> Value {
        let (data, blocks) = match self {
            ToolOutcome::Ok(data) => (data, vec![]),
            ToolOutcome::OkWithContent(data, blocks) => (data, blocks),
            ToolOutcome::Error(message) => {
                return json!({
                    "content": [{ "type": "text", "text": message }],
                    "isError": true,
                });
            }
        };
        let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(blocks);
        json!({
            "content": content,
            "structuredContent": data,
            "isError": false,
        })
    }
}

impl From<Value> for ToolOutcome {
    fn from(data: Value) -> Self {
        ToolOutcome::Ok(data)
    }
}
