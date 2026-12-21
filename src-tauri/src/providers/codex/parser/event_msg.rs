//! `event_msg` line handler for the Codex per-line dispatch. Split out of
//! `parser/mod.rs` for size; the per-event-kind `match` stays one unit.

use std::path::Path;

use serde_json::Value;

use crate::models::{Message, MessageRole, Provider};
use crate::provider::util::{ContentPartsRender, render_content_parts};
use crate::tool_metadata::{
    ToolCallFacts, ToolResultFacts, build_tool_metadata, enrich_tool_metadata,
};

use super::super::tools::*;
use super::usage::{codex_usage_from_info, extract_codex_model};
use super::value_helpers::{
    codex_call_id, codex_command_value, codex_content_items_text, codex_exec_command_event_result,
    codex_image_generation_result, codex_mcp_tool_call_event_result, codex_patch_event_result,
    dynamic_tool_input, dynamic_tool_result, enrich_existing_tool_message, push_system_event,
};
use super::{CodexLine, CodexScanAccum, PendingUsage};

impl CodexScanAccum {
    /// Handle one `token_count` event. Also called while the fork-context
    /// transcript skip is active, so usage never depends on transcript
    /// skipping heuristics.
    pub(super) fn handle_token_count(&mut self, entry: &CodexLine, payload: &Value, path: &Path) {
        if !self.owns_usage(entry, path) {
            if let Some(info) = payload.get("info") {
                let _ = codex_usage_from_info(info, &mut self.previous_token_totals);
            }
            return;
        }
        // Legacy copied history is written in a dense burst. Follow elapsed
        // time between records so crossing a second boundary keeps the same
        // inherited baseline. Typed boundaries end replay independently.
        if self.replay_usage_skip {
            let timestamp = entry
                .timestamp
                .as_deref()
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| ts.timestamp_millis());
            match (self.replay_last_timestamp_ms, timestamp) {
                (None, Some(current)) => self.replay_last_timestamp_ms = Some(current),
                (Some(previous), Some(current)) if (0..1_000).contains(&(current - previous)) => {
                    self.replay_last_timestamp_ms = Some(current);
                }
                (Some(previous), Some(current)) if current >= previous => {
                    self.replay_usage_skip = false;
                }
                _ => {
                    log::warn!(
                        "skipping Codex replay usage with missing, invalid, or decreasing timestamp in '{}' at {:?}",
                        path.display(),
                        entry.timestamp
                    );
                    self.parse_warning_count = self.parse_warning_count.saturating_add(1);
                }
            }
            if self.replay_usage_skip {
                if let Some(info) = payload.get("info") {
                    let _ = codex_usage_from_info(info, &mut self.previous_token_totals);
                }
                return;
            }
        }
        if let Some(info) = payload.get("info") {
            let Some((usage_model, usage_counts)) =
                codex_usage_from_info(info, &mut self.previous_token_totals)
            else {
                return;
            };
            let any_nonzero = usage_counts.any_nonzero();
            let resolved_model = extract_codex_model(info)
                .or_else(|| extract_codex_model(payload))
                .or_else(|| self.current_model.clone())
                .or_else(|| usage_model.clone());
            // Cost attribution needs a real model name, so an
            // unresolvable one drops BOTH the indexer event and the
            // per-message attachment: keeping one half would show
            // tokens with no provenance while daily totals undercount.
            let Some(resolved_model) = resolved_model else {
                if any_nonzero {
                    if self.pending_unresolved_usage.is_empty() {
                        log::debug!(
                            "first Codex token_count event without a resolvable model is at {:?} in '{}'",
                            entry.timestamp,
                            path.display()
                        );
                    }
                    // Defer instead of dropping: scan_lines backfills
                    // these once the file's model is known.
                    match entry.timestamp.as_ref() {
                        Some(ts) => self.pending_unresolved_usage.push(PendingUsage {
                            timestamp: ts.clone(),
                            turn_id: self.current_turn_id.clone(),
                            counts: usage_counts,
                            total_counts: self.previous_token_totals,
                            service_tier: self.service_tier.clone(),
                        }),
                        None => {
                            self.unresolved_usage_event_count =
                                self.unresolved_usage_event_count.saturating_add(1);
                        }
                    }
                }
                return;
            };
            self.models_seen.insert(resolved_model.clone());
            // Codex re-emits some token_count events verbatim. Count an
            // event identical in timestamp, model, usage, and snapshot once.
            if let Some(ts) = entry.timestamp.as_ref() {
                let key = (
                    ts.clone(),
                    resolved_model.clone(),
                    usage_counts,
                    self.previous_token_totals,
                );
                if !self.seen_token_events.insert(key) {
                    return;
                }
            }
            if any_nonzero && let Some(ts) = entry.timestamp.as_ref() {
                self.ingest_token_count_usage(
                    ts,
                    resolved_model.clone(),
                    usage_counts,
                    self.current_turn_id.clone(),
                    self.service_tier.clone(),
                );
            }
            self.current_model = Some(resolved_model);
        }
    }

    /// Handle an `event_msg` line. `return` means skip the line: this is the
    /// last action `scan_lines` takes for it.
    pub(super) fn handle_event_msg(&mut self, entry: &CodexLine, payload: &Value, path: &Path) {
        let event_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        // agent_message is a duplicate of response_item/message/assistant — skip
        match event_type {
            "task_started" => {
                // Usage can arrive before turn_context (e.g. compaction at
                // the start of a resumed turn). The lifecycle id is already
                // authoritative at this point.
                if let Some(turn_id) = payload.get("turn_id").and_then(Value::as_str) {
                    self.begin_usage_turn(Some(turn_id));
                }
            }
            "thread_settings_applied" => {
                self.update_service_tier(&payload["thread_settings"]);
                if let Some(model) = payload
                    .pointer("/thread_settings/model")
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                {
                    self.current_model = Some(model.to_string());
                    self.models_seen.insert(model.to_string());
                }
            }
            "thread_goal_updated" => {
                // Null means the goal was cleared; otherwise retain the
                // typed objective, status, and usage snapshot in the timeline.
                if let Some(goal) = payload.get("goal") {
                    push_system_event(
                        &mut self.messages,
                        entry.timestamp.clone(),
                        format!("[goal]\n{goal}"),
                    );
                } else {
                    log::warn!(
                        "skipping Codex thread_goal_updated without goal in '{}' at {:?}",
                        path.display(),
                        entry.timestamp
                    );
                    self.parse_warning_count = self.parse_warning_count.saturating_add(1);
                }
            }
            "user_message" => {
                let pending = self.pending_user_message.take();
                let fallback_content = pending.as_ref().map(|message| message.content.clone());
                let response_image_segments = pending
                    .as_ref()
                    .map(|message| message.image_segments.clone())
                    .unwrap_or_default();
                let timestamp = entry
                    .timestamp
                    .clone()
                    .or_else(|| pending.and_then(|message| message.timestamp));
                let built_content = build_codex_user_message(
                    payload,
                    &response_image_segments,
                    &mut self.embedded_images,
                );
                let content = if built_content.is_empty() {
                    fallback_content.unwrap_or_default()
                } else {
                    built_content
                };
                self.append_user_message(content, timestamp);
            }
            "item_completed" => {
                if payload.pointer("/item/type").and_then(Value::as_str) != Some("UserMessage") {
                    self.flush_pending_user_message();
                }
                self.handle_completed_item(entry, payload, path);
            }
            "thread_name_updated" => {
                if let Some(name) = payload
                    .get("thread_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    self.thread_name = Some(name.to_string());
                }
            }
            "error" => {
                let message = payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown error");
                let info = payload
                    .get("codex_error_info")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let detail = if info.is_empty() {
                    message.to_string()
                } else {
                    format!("{info}: {message}")
                };
                push_system_event(
                    &mut self.messages,
                    entry.timestamp.clone(),
                    format!("[error] {detail}"),
                );
            }
            "task_complete" => {
                if let Some(message) = payload
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    push_system_event(
                        &mut self.messages,
                        entry.timestamp.clone(),
                        format!("[turn_failed] {message}"),
                    );
                }
            }
            "turn_aborted" => {
                let reason = payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("aborted");
                let duration = payload
                    .get("duration_ms")
                    .and_then(|v| v.as_u64())
                    .map(|ms| format!(" ({:.1}s)", ms as f64 / 1000.0))
                    .unwrap_or_default();
                push_system_event(
                    &mut self.messages,
                    entry.timestamp.clone(),
                    format!("[turn_aborted] {reason}{duration}"),
                );
            }
            // A top-level `compacted` record carries the post-compaction
            // handoff summary. The event message is only a marker that
            // compaction happened, and rendering both creates a duplicate
            // "compacted" row with no useful body.
            "context_compacted" => {}
            "token_count" => self.handle_token_count(entry, payload, path),
            "web_search_end" => {
                let call_id = payload.get("call_id").and_then(|v| v.as_str());
                let action = payload.get("action");
                let query = payload.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let result = Some(payload.clone());

                if let Some(message) = self.call_id_map.message_mut(call_id, &mut self.messages) {
                    message.content = query.to_string();
                    if message.tool_input.is_none() {
                        message.tool_input = action.map(|value| value.to_string());
                    }
                    if let Some(metadata) = message.tool_metadata.as_mut() {
                        enrich_tool_metadata(
                            metadata,
                            ToolResultFacts {
                                raw_result: result.as_ref(),
                                is_error: None,
                                status: None,
                                artifact_path: None,
                                raw_output: None,
                            },
                        );
                    }
                    return;
                }

                let mut metadata = build_tool_metadata(ToolCallFacts {
                    provider: Provider::Codex,
                    raw_name: "web_search_call",
                    input: action,
                    call_id,
                    assistant_id: None,
                });
                enrich_tool_metadata(
                    &mut metadata,
                    ToolResultFacts {
                        raw_result: result.as_ref(),
                        is_error: None,
                        status: None,
                        artifact_path: None,
                        raw_output: None,
                    },
                );
                self.call_id_map.register(call_id, self.messages.len());
                if !query.is_empty() {
                    self.content_parts.push(query.to_string());
                }
                self.messages.push(Message {
                    timestamp: entry.timestamp.clone(),
                    tool_name: Some(metadata.canonical_name.clone()),
                    tool_input: action.map(|value| value.to_string()),
                    tool_metadata: Some(metadata),
                    ..Message::new(MessageRole::Tool, query.to_string())
                });
            }
            "image_generation_end" => {
                let Some(call_id) = codex_call_id(payload) else {
                    return;
                };
                // Older rollouts can persist only the typed completion event.
                // Its call id and revised prompt identify the image tool without
                // an outer response_item; later mirrors enrich this same row.
                if self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                    .is_none()
                {
                    self.push_event_only_tool_call(
                        "image_generation_call",
                        call_id,
                        payload
                            .get("revised_prompt")
                            .map(|prompt| serde_json::json!({"revised_prompt": prompt})),
                        entry.timestamp.clone(),
                    );
                }
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    self.record_unmatched_tool_event("image generation", call_id, path);
                    return;
                };

                if let Some(saved_path) = payload.get("saved_path").and_then(|v| v.as_str()) {
                    message.content = format!("[Image: source: {saved_path}]");
                }
                let result_value = codex_image_generation_result(payload);
                enrich_existing_tool_message(
                    message,
                    result_value,
                    None,
                    payload.get("status").and_then(|v| v.as_str()),
                );
            }
            "dynamic_tool_call_request" => {
                let input_value = dynamic_tool_input(payload);
                let raw_name = input_value
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dynamic_tool_call");
                let metadata = build_tool_metadata(ToolCallFacts {
                    provider: Provider::Codex,
                    raw_name,
                    input: Some(&input_value),
                    call_id: codex_call_id(payload),
                    assistant_id: None,
                });
                self.call_id_map
                    .register(codex_call_id(payload), self.messages.len());
                self.messages.push(Message {
                    timestamp: entry.timestamp.clone(),
                    tool_name: Some(metadata.canonical_name.clone()),
                    tool_input: Some(input_value.to_string()),
                    tool_metadata: Some(metadata),
                    ..Message::new(MessageRole::Tool, String::new())
                });
            }
            "dynamic_tool_call_response" => {
                let output = codex_content_items_text(payload);
                if !output.is_empty() {
                    self.content_parts.push(output.clone());
                }
                let result_value = dynamic_tool_result(payload);
                let is_error = payload
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .map(|success| !success);
                let status = payload
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .map(|success| if success { "success" } else { "error" });

                if let Some(message) = self
                    .call_id_map
                    .message_mut(codex_call_id(payload), &mut self.messages)
                {
                    message.content = output;
                    enrich_existing_tool_message(message, result_value, is_error, status);
                    return;
                }

                let input_value = dynamic_tool_input(payload);
                let raw_name = input_value
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dynamic_tool_call");
                let mut metadata = build_tool_metadata(ToolCallFacts {
                    provider: Provider::Codex,
                    raw_name,
                    input: Some(&input_value),
                    call_id: codex_call_id(payload),
                    assistant_id: None,
                });
                enrich_tool_metadata(
                    &mut metadata,
                    ToolResultFacts {
                        raw_result: Some(&result_value),
                        is_error,
                        status,
                        artifact_path: None,
                        raw_output: None,
                    },
                );
                self.messages.push(Message {
                    timestamp: entry.timestamp.clone(),
                    tool_name: Some(metadata.canonical_name.clone()),
                    tool_input: Some(input_value.to_string()),
                    tool_metadata: Some(metadata),
                    ..Message::new(MessageRole::Tool, output)
                });
            }
            "exec_command_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                if self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                    .is_none()
                {
                    // Some exec streams carry no response_item pair — this
                    // event is the only record, so materialize the call.
                    let mut input = serde_json::Map::new();
                    if let Some(command) = codex_command_value(payload) {
                        input.insert("command".to_string(), command);
                    }
                    if let Some(cwd) = payload.get("cwd") {
                        input.insert("cwd".to_string(), cwd.clone());
                    }
                    self.push_event_only_tool_call(
                        "exec_command",
                        call_id,
                        (!input.is_empty()).then_some(Value::Object(input)),
                        entry.timestamp.clone(),
                    );
                }
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    return;
                };

                let result_value = codex_exec_command_event_result(payload, &message.content);
                let status = payload.get("status").and_then(|v| v.as_str());
                let is_error = payload
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .map(|code| code != 0)
                    .or_else(|| status.map(|status| matches!(status, "failed" | "declined")));
                if (message.content.is_empty() || message.content.trim_start().starts_with('{'))
                    && let Some(formatted_output) = result_value
                        .get("formattedOutput")
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                        .or_else(|| {
                            result_value
                                .get("aggregatedOutput")
                                .and_then(|v| v.as_str())
                                .filter(|v| !v.is_empty())
                        })
                        .or_else(|| {
                            result_value
                                .get("stdout")
                                .and_then(|v| v.as_str())
                                .filter(|v| !v.is_empty())
                        })
                {
                    message.content = formatted_output.to_string();
                }
                enrich_existing_tool_message(message, result_value, is_error, status);
            }
            "mcp_tool_call_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                if self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                    .is_none()
                {
                    // Connector calls (Codex app integrations) never get a
                    // response_item pair — this event is the only record.
                    let invocation = payload.get("invocation");
                    let raw_name = match (
                        invocation
                            .and_then(|i| i.get("server"))
                            .and_then(Value::as_str),
                        invocation
                            .and_then(|i| i.get("tool"))
                            .and_then(Value::as_str),
                    ) {
                        (Some(server), Some(tool)) => format!("mcp__{server}__{tool}"),
                        _ => "mcp_tool_call".to_string(),
                    };
                    self.push_event_only_tool_call(
                        &raw_name,
                        call_id,
                        invocation.and_then(|i| i.get("arguments")).cloned(),
                        entry.timestamp.clone(),
                    );
                }
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    return;
                };

                let result_value = codex_mcp_tool_call_event_result(payload);
                let is_error = result_value
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .map(|success| !success);
                if message.content.is_empty()
                    && let Some(parts) = payload
                        .pointer("/result/Ok/content")
                        .and_then(Value::as_array)
                    && let ContentPartsRender::Rendered(text) = render_content_parts(parts)
                {
                    message.content = text;
                }
                if message.content.is_empty()
                    && let Some(error) = payload.pointer("/result/Err")
                {
                    message.content = error
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string());
                }
                enrich_existing_tool_message(
                    message,
                    result_value,
                    is_error,
                    payload.get("status").and_then(Value::as_str),
                );
            }
            "patch_apply_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                if self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                    .is_none()
                {
                    // Desktop-originated patch applies have no response_item
                    // pair — this event is the only record of the edit.
                    self.push_event_only_tool_call(
                        "apply_patch",
                        call_id,
                        None,
                        entry.timestamp.clone(),
                    );
                }
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    return;
                };

                let result_value = codex_patch_event_result(payload);
                let status = payload.get("status").and_then(|v| v.as_str());
                let is_error = payload.get("success").and_then(|v| v.as_bool()).map(|v| !v);
                if (message.content.is_empty() || message.content.trim_start().starts_with('{'))
                    && let Some(stdout) = result_value
                        .get("stdout")
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                {
                    message.content = stdout.to_string();
                }
                enrich_existing_tool_message(message, result_value, is_error, status);
            }
            "collab_agent_spawn_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    self.record_unmatched_tool_event("spawn_agent", call_id, path);
                    return;
                };

                let status = payload.get("status").and_then(|v| v.as_str());
                enrich_existing_tool_message(message, payload.clone(), None, status);
            }
            "collab_waiting_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    self.record_unmatched_tool_event("wait_agent", call_id, path);
                    return;
                };

                let status = message
                    .tool_metadata
                    .as_ref()
                    .and_then(|metadata| metadata.structured.as_ref())
                    .and_then(|value| value.get("timed_out"))
                    .and_then(|value| value.as_bool())
                    .map(|timed_out| if timed_out { "timed_out" } else { "completed" });
                let is_error = status.map(|status| status == "timed_out");
                enrich_existing_tool_message(message, payload.clone(), is_error, status);
            }
            // New multi-agent runtime (Codex 0.144+): subagent lifecycle
            // events. `event_id` is the triggering tool call's call_id;
            // `agent_thread_id` is the child SESSION id — surfacing it as
            // `agentId` lets the frontend's "Open subagent" resolve the child
            // directly (spawn_agent arguments are encrypted, so the old
            // nickname/description matching has nothing to work with).
            "sub_agent_activity" => {
                let Some(call_id) = payload.get("event_id").and_then(|v| v.as_str()) else {
                    return;
                };
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    // Activity pings for agents spawned from a sibling
                    // thread: the spawn call lives in that thread's file and
                    // the ping carries no content of its own.
                    log::debug!("Codex sub_agent_activity for foreign call_id {call_id}");
                    return;
                };
                let kind = payload.get("kind").and_then(|v| v.as_str());
                let mut result = serde_json::Map::new();
                if let Some(id) = payload.get("agent_thread_id").and_then(|v| v.as_str()) {
                    result.insert("agentId".to_string(), Value::String(id.to_string()));
                }
                if let Some(agent_path) = payload.get("agent_path").and_then(|v| v.as_str()) {
                    result.insert(
                        "agentPath".to_string(),
                        Value::String(agent_path.to_string()),
                    );
                }
                enrich_existing_tool_message(message, Value::Object(result), None, kind);
            }
            // Reasoning stream sections; consecutive sections merge into one
            // thinking block so a single model turn doesn't shatter into
            // dozens of rows (a tool call in between naturally splits them).
            "agent_reasoning" => {
                let text = payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .replace("<!-- -->", "");
                let text = text.trim();
                if text.is_empty() {
                    return;
                }
                if let Some(last) = self.messages.last_mut()
                    && last.role == MessageRole::System
                    && last.content.starts_with("[thinking]\n")
                {
                    // The legacy reasoning event and completed item can
                    // mirror the same section consecutively.
                    if last.content.strip_prefix("[thinking]\n") == Some(text)
                        || last.content.ends_with(&format!("\n\n{text}"))
                    {
                        return;
                    }
                    last.content.push_str("\n\n");
                    last.content.push_str(text);
                    return;
                }
                push_system_event(
                    &mut self.messages,
                    entry.timestamp.clone(),
                    format!("[thinking]\n{text}"),
                );
            }
            "thread_rolled_back" => {
                let Some(turns) = payload
                    .get("num_turns")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| usize::try_from(n).ok())
                else {
                    self.parse_warning_count = self.parse_warning_count.saturating_add(1);
                    log::warn!("invalid Codex rollback count in '{}'", path.display());
                    return;
                };
                self.rollback(turns);
                push_system_event(
                    &mut self.messages,
                    entry.timestamp.clone(),
                    format!("[turn_aborted] rolled back {turns} turn(s)"),
                );
            }
            "collab_agent_interaction_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    self.record_unmatched_tool_event("send_input", call_id, path);
                    return;
                };

                let status = payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .or(Some("completed"));
                enrich_existing_tool_message(message, payload.clone(), None, status);
            }
            "collab_close_end" => {
                let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
                    return;
                };
                let Some(message) = self
                    .call_id_map
                    .message_mut(Some(call_id), &mut self.messages)
                else {
                    self.record_unmatched_tool_event("close_agent", call_id, path);
                    return;
                };

                enrich_existing_tool_message(message, payload.clone(), None, Some("completed"));
            }
            _ => {
                self.flush_pending_user_message();
            }
        }
    }
}
