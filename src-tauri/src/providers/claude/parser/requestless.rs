//! Streamed assistant blocks without a request ID can still identify their response through transcript UUIDs.

use std::collections::HashMap;

use serde_json::Value;

use crate::models::TokenUsage;

#[derive(Default)]
pub(super) struct ResponseChains {
    nodes: HashMap<String, usize>,
    tools: HashMap<String, usize>,
    responses: Vec<Response>,
}

struct Response {
    session: Option<String>,
    message: String,
    inputs: [u32; 3],
    key: String,
}

impl ResponseChains {
    pub(super) fn usage_key(&mut self, entry: &Value, usage: &TokenUsage) -> Option<String> {
        let uuid = entry.get("uuid")?.as_str().filter(|id| !id.is_empty())?;
        let message = entry
            .pointer("/message/id")?
            .as_str()
            .filter(|id| !id.is_empty())?;
        let session = entry.get("sessionId").and_then(Value::as_str);
        let inputs = [
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
        ];
        let parent = entry.get("parentUuid").and_then(Value::as_str);
        let previous = self
            .nodes
            .get(uuid)
            .or_else(|| parent.and_then(|id| self.nodes.get(id)))
            .copied();
        let response = previous
            .filter(|&i| {
                let r = &self.responses[i];
                r.session.as_deref() == session && r.message == message && r.inputs == inputs
            })
            .unwrap_or_else(|| {
                let index = self.responses.len();
                self.responses.push(Response {
                    session: session.map(str::to_owned),
                    message: message.to_owned(),
                    inputs,
                    key: format!("claude-block:{uuid}:{message}"),
                });
                index
            });
        self.nodes.insert(uuid.to_owned(), response);
        if let Some(blocks) = entry.pointer("/message/content").and_then(Value::as_array) {
            for block in blocks {
                if matches!(block["type"].as_str(), Some("tool_use" | "server_tool_use"))
                    && let Some(id) = block["id"].as_str()
                {
                    self.tools.insert(id.to_owned(), response);
                }
            }
        }
        Some(self.responses[response].key.clone())
    }

    pub(super) fn link(&mut self, entry: &Value, kind: &str) {
        if self.nodes.is_empty() {
            return;
        }
        let (Some(uuid), Some(parent)) = (entry["uuid"].as_str(), entry["parentUuid"].as_str())
        else {
            return;
        };
        let Some(&response) = self.nodes.get(parent) else {
            return;
        };
        if self.responses[response].session.as_deref() != entry["sessionId"].as_str() {
            return;
        }
        if kind == "user" {
            let Some(blocks) = entry.pointer("/message/content").and_then(Value::as_array) else {
                return;
            };
            if blocks.is_empty()
                || !blocks.iter().all(|b| {
                    b["type"] == "tool_result"
                        && b["tool_use_id"].as_str().and_then(|id| self.tools.get(id))
                            == Some(&response)
                })
            {
                return;
            }
        } else if !matches!(kind, "attachment" | "progress" | "system") {
            return;
        }
        self.nodes.insert(uuid.to_owned(), response);
    }
}
