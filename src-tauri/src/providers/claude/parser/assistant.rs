//! Claude assistant content blocks and cumulative token usage for each model.

use serde_json::Value;

use crate::models::{Message, MessageRole, TokenUsage};
use crate::tool_metadata::{ToolCallFacts, build_tool_metadata, enrich_tool_metadata};

use super::ParseState;
use super::content::{
    dedup_hash_from_entry, extract_message_content, extract_token_usage, tool_result_facts,
    unique_hash_from_entry,
};
use super::handlers::flush_pending;

/// Handle an "assistant" line: split content into text, thinking, and tool_use messages.
pub(super) fn handle_assistant_message(
    entry: &Value,
    state: &mut ParseState,
    timestamp: Option<String>,
) {
    flush_pending(state);
    let msg = match entry.get("message") {
        Some(m) => m,
        None => return,
    };

    let per_message_model = msg
        .get("model")
        .and_then(|m| m.as_str())
        .map(|s| s.to_string());

    let usage = extract_token_usage(&msg["usage"]);
    let qoder = state.format == super::TranscriptFormat::Qoder;
    let id = msg["id"].as_str().filter(|id| !id.is_empty());
    let block = dedup_hash_from_entry(entry);
    let previous = block
        .as_ref()
        .and_then(|key| state.assistant_blocks.get(key))
        .copied();
    let start = state.messages.len();
    let mut target = match previous {
        Some(target) => target,
        None => {
            render_assistant_content(entry, msg, state, &timestamp, &per_message_model);
            (start..state.messages.len())
                .rev()
                .find(|&i| state.messages[i].role != MessageRole::System)
        }
    };
    // A usage record closes the call, not the stream of content blocks.
    // A tool or text block arriving later still belongs in the timeline.
    let counted = qoder
        && id.is_some_and(|id| {
            state
                .qoder
                .update_closed_call(id, usage.as_ref(), &mut state.messages)
        });
    let response = if qoder {
        id.map(str::to_owned)
    } else {
        unique_hash_from_entry(entry).or_else(|| {
            usage
                .as_ref()
                .and_then(|u| state.response_chains.usage_key(entry, u))
        })
    };
    if !counted && let Some(usage) = usage {
        target = Some(attach_usage(
            state,
            target,
            usage,
            response.clone(),
            per_message_model,
            &timestamp,
        ));
    }
    if let Some(block) = block {
        state.assistant_blocks.insert(block, target);
    }
    if counted {
        return;
    }
    if qoder {
        state.qoder.record_call(
            msg,
            timestamp.as_deref(),
            target.and_then(|i| state.messages[i].token_usage.as_ref()),
            target,
        );
        return;
    }
    for (i, advisor) in msg
        .pointer("/usage/iterations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item["type"] == "advisor_message")
        .enumerate()
    {
        let Some(model) = advisor["model"].as_str().filter(|s| !s.is_empty()) else {
            log::warn!("Claude advisor iteration without a model at {timestamp:?}");
            state.parse_warning_count = state.parse_warning_count.saturating_add(1);
            continue;
        };
        let Some(usage) = extract_token_usage(advisor) else {
            continue;
        };
        let key = response
            .as_deref()
            .or_else(|| entry["uuid"].as_str())
            .map(|id| format!("advisor:{id}:{i}"));
        let existing = key
            .as_ref()
            .and_then(|k| state.advisor_rows.get(k))
            .copied();
        let row = attach_usage(
            state,
            existing,
            usage,
            key.clone(),
            Some(model.to_owned()),
            &timestamp,
        );
        if let Some(key) = key {
            state.advisor_rows.insert(key, row);
        }
    }
}

fn render_assistant_content(
    entry: &Value,
    msg: &Value,
    state: &mut ParseState,
    timestamp: &Option<String>,
    per_message_model: &Option<String>,
) {
    let mut tool_indices = Vec::new();

    // Split assistant messages: text parts as assistant, tool_use as tool
    if let Some(Value::Array(arr)) = msg.get("content") {
        let mut text_parts = Vec::new();
        for item in arr {
            let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match item_type {
                "thinking" => {
                    if let Some(t) = item.get("thinking").and_then(|t| t.as_str())
                        && !t.trim().is_empty()
                    {
                        // Emit thinking as a separate assistant message with marker
                        state.messages.push(Message {
                            timestamp: timestamp.clone(),
                            ..Message::system(format!("[thinking]\n{t}"))
                        });
                    }
                }
                "text" => {
                    if let Some(t) = item.get("text").and_then(|t| t.as_str())
                        && !t.trim().is_empty()
                    {
                        text_parts.push(t.to_string());
                    }
                }
                "tool_use" | "server_tool_use" => {
                    // Flush accumulated text as assistant message
                    if !text_parts.is_empty() {
                        let text = text_parts.join("\n");
                        state.content_parts.push(text.clone());
                        state.messages.push(Message {
                            timestamp: timestamp.clone(),
                            model: per_message_model.clone(),
                            ..Message::assistant(text)
                        });
                        text_parts.clear();
                    }
                    // Emit tool_use as a Tool message
                    let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                    let use_id = item.get("id").and_then(|i| i.as_str());
                    let metadata = build_tool_metadata(ToolCallFacts {
                        provider: state.format.provider(),
                        raw_name: name,
                        input: item.get("input"),
                        call_id: use_id,
                        assistant_id: entry.get("uuid").and_then(|u| u.as_str()),
                    });
                    let canonical_name = metadata.canonical_name.clone();
                    let input = item.get("input").map(std::string::ToString::to_string);
                    let msg_idx = state.messages.len();
                    state.messages.push(Message {
                        timestamp: timestamp.clone(),
                        tool_name: Some(canonical_name),
                        tool_input: input,
                        tool_metadata: Some(metadata),
                        ..Message::new(MessageRole::Tool, String::new())
                    });
                    tool_indices.push(msg_idx);
                    // Record tool_use_id for merging results later
                    if let Some(id) = use_id {
                        state.tool_use_id_map.register(Some(id), msg_idx);
                        if let Some(pending) = state.pending_tool_results_by_use_id.remove(id) {
                            state.messages[msg_idx].content = pending.result_text;
                            if let Some(metadata) = state.messages[msg_idx].tool_metadata.as_mut() {
                                enrich_tool_metadata(
                                    metadata,
                                    tool_result_facts(
                                        &pending.result_item,
                                        pending.top_level_result.as_ref(),
                                        pending.is_raw,
                                    ),
                                );
                            }
                        }
                    }
                }
                "fallback" => {
                    let from = item.pointer("/from/model").and_then(Value::as_str);
                    let to = item.pointer("/to/model").and_then(Value::as_str);
                    let (Some(from), Some(to)) = (from, to) else {
                        log::warn!("Claude fallback block missing from/to models");
                        state.parse_warning_count = state.parse_warning_count.saturating_add(1);
                        continue;
                    };
                    state.messages.push(Message {
                        timestamp: timestamp.clone(),
                        ..Message::system(format!("[model_fallback] {from} \u{2192} {to}"))
                    });
                }
                "redacted_thinking" => {
                    state.messages.push(Message {
                        timestamp: timestamp.clone(),
                        ..Message::system("[thinking]\n(redacted)".to_string())
                    });
                }
                unknown => {
                    log::warn!("skipping unknown Claude assistant content block '{unknown}'");
                    state.parse_warning_count = state.parse_warning_count.saturating_add(1);
                }
            }
        }
        if let Some(uuid) = entry.get("uuid").and_then(|u| u.as_str())
            && !tool_indices.is_empty()
        {
            state
                .assistant_tool_indices_by_uuid
                .insert(uuid.to_string(), tool_indices);
        }
        // Flush remaining text
        if !text_parts.is_empty() {
            let text = text_parts.join("\n");
            state.content_parts.push(text.clone());
            state.messages.push(Message {
                timestamp: timestamp.clone(),
                model: per_message_model.clone(),
                ..Message::assistant(text)
            });
        }
    } else {
        // content is a plain string
        let text = extract_message_content(msg, state.inline_images());
        if !text.trim().is_empty() {
            state.content_parts.push(text.clone());
            state.messages.push(Message {
                timestamp: timestamp.clone(),
                model: per_message_model.clone(),
                ..Message::assistant(text)
            });
        }
    }
}

fn attach_usage(
    state: &mut ParseState,
    target: Option<usize>,
    usage: TokenUsage,
    hash: Option<String>,
    model: Option<String>,
    timestamp: &Option<String>,
) -> usize {
    let index = target.unwrap_or_else(|| {
        state.messages.push(Message::assistant(String::new()));
        state.messages.len() - 1
    });
    let message = &mut state.messages[index];
    if message
        .token_usage
        .as_ref()
        .is_none_or(|u| usage.cumulative_rank() > u.cumulative_rank())
    {
        message.token_usage = Some(usage);
        message.usage_hash = hash;
        message.model = model;
        message.timestamp.clone_from(timestamp);
    }
    index
}
