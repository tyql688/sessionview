//! System-record handling: turns `system` lines (turn durations, compaction
//! boundaries, API retries/errors, hook summaries, local commands,
//! informational notices) into timeline rows, and records Qoder's
//! `compactUsage` out-of-band usage.

use serde_json::Value;

use crate::models::{Message, MessageKind};
use crate::provider::UsageEvent;

use super::content::extract_token_usage;
use super::handlers::flush_pending;
use super::text_clean::{LocalCommandText, format_local_command_text};
use super::{ParseState, TranscriptFormat};

/// Handle a "system" line: emit human-readable summaries of system subtypes.
pub(super) fn handle_system_message(
    entry: &Value,
    state: &mut ParseState,
    timestamp: Option<String>,
) {
    flush_pending(state);

    let subtype = match entry.get("subtype").and_then(|s| s.as_str()) {
        Some(s) => s,
        None => return,
    };

    let content = match subtype {
        "turn_duration" => {
            let duration_ms = entry
                .get("durationMs")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let message_count = entry
                .get("messageCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!(
                "[turn_duration] {:.1}s, {} messages",
                duration_ms / 1000.0,
                message_count
            )
        }
        "compact_boundary" => {
            // Only Qoder writes `compactUsage`; Claude Code's boundary
            // records carry no usage, and its usage convention differs.
            if state.format == TranscriptFormat::Qoder {
                record_compaction_usage(entry, state, timestamp.as_deref());
                state.qoder.reset_context();
            }
            let pre_tokens = entry
                .get("compactMetadata")
                .and_then(|m| m.get("preTokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if pre_tokens < 1000 {
                format!("[compact_boundary] {} tokens", pre_tokens)
            } else {
                format!(
                    "[compact_boundary] {:.1}k tokens",
                    pre_tokens as f64 / 1000.0
                )
            }
        }
        "microcompact_boundary" => {
            let metadata = entry.get("microcompactMetadata");
            let pre_tokens = metadata
                .and_then(|m| m.get("preTokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let tokens_saved = metadata
                .and_then(|m| m.get("tokensSaved"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!(
                "[microcompact_boundary] {:.1}k tokens saved {:.1}k",
                pre_tokens as f64 / 1000.0,
                tokens_saved as f64 / 1000.0
            )
        }
        "stop_hook_summary" => {
            let hook_count = entry.get("hookCount").and_then(|v| v.as_u64()).unwrap_or(0);
            let hook_details: Vec<String> = entry
                .get("hookInfos")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|h| {
                            let cmd = h
                                .get("command")
                                .and_then(|c| c.as_str())
                                .unwrap_or("unknown");
                            let ms = h.get("durationMs").and_then(|d| d.as_u64()).unwrap_or(0);
                            format!("{cmd} ({ms}ms)")
                        })
                        .collect()
                })
                .unwrap_or_default();
            format!(
                "[stop_hook_summary] {} hooks: {}",
                hook_count,
                hook_details.join(", ")
            )
        }
        "api_error" => {
            let code = entry
                .get("cause")
                .and_then(|c| c.get("code"))
                .and_then(|c| c.as_str())
                .unwrap_or("Unknown");
            let retry = entry
                .get("retryAttempt")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let max_retries = entry
                .get("maxRetries")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!("[api_error] {code} (retry {retry}/{max_retries})")
        }
        // Qoder records retries as their own `api_retry` subtype: the
        // failure class is a flat `error` string and the counters are
        // snake_case (`attempt` / `max_retries`).
        "api_retry" if state.format == TranscriptFormat::Qoder => {
            let Some(code) = entry["error"].as_str().filter(|code| !code.is_empty()) else {
                log::warn!("missing Qoder retry error at {timestamp:?}");
                state.parse_warning_count = state.parse_warning_count.saturating_add(1);
                return;
            };
            match (entry["attempt"].as_u64(), entry["max_retries"].as_u64()) {
                (Some(retry), Some(limit)) => format!("[api_error] {code} (retry {retry}/{limit})"),
                _ => format!("[api_error] {code}"),
            }
        }
        "away_summary" => entry
            .get("content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|content| format!("[away_summary] {content}"))
            .unwrap_or_else(|| "[away_summary]".to_string()),
        "scheduled_task_fire" => entry
            .get("content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|content| format!("[scheduled_task_fire] {content}"))
            .unwrap_or_else(|| "[scheduled_task_fire]".to_string()),
        "local_command" => {
            let Some(command) = entry
                .get("content")
                .and_then(|v| v.as_str())
                .and_then(format_local_command_text)
            else {
                return;
            };
            append_local_command_message(state, command, timestamp);
            return;
        }
        "informational" => {
            let Some(content) = entry
                .get("content")
                .and_then(|v| v.as_str())
                .map(super::text_clean::clean_system_text)
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            format!("[informational] {content}")
        }
        _ => return,
    };

    append_system_message(state, content, timestamp);
}

pub(super) fn append_system_message(
    state: &mut ParseState,
    content: String,
    timestamp: Option<String>,
) {
    state.messages.push(Message {
        timestamp,
        ..Message::system(content)
    });
}

/// Qoder compactUsage includes cache reads and writes in its input total.
/// Keep model-less counts for session totals, with a warning for per-model stats.
fn record_compaction_usage(entry: &Value, state: &mut ParseState, timestamp: Option<&str>) {
    let Some(compact_usage) = entry.get("compactUsage").filter(|value| value.is_object()) else {
        return;
    };
    let Some(raw) = extract_token_usage(compact_usage) else {
        log::warn!("Qoder compactUsage carries no token counts");
        state.parse_warning_count = state.parse_warning_count.saturating_add(1);
        return;
    };
    let cache_read = u64::from(raw.cache_read_input_tokens);
    let cache_write = u64::from(raw.cache_creation_input_tokens);
    let input = u64::from(raw.input_tokens)
        .saturating_sub(cache_read)
        .saturating_sub(cache_write);
    let model = entry
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
        .or_else(|| state.qoder.active_model.clone())
        .unwrap_or_default();
    let timestamp = timestamp.unwrap_or_default().to_string();
    if model.is_empty() {
        log::warn!("Qoder compact usage has no model");
        state.parse_warning_count = state.parse_warning_count.saturating_add(1);
    }
    if timestamp.is_empty() {
        log::warn!("Qoder compact usage has no timestamp");
        state.parse_warning_count = state.parse_warning_count.saturating_add(1);
    }
    let usage_hash = entry
        .get("uuid")
        .and_then(Value::as_str)
        .filter(|uuid| !uuid.is_empty())
        .map(|uuid| format!("compact:{uuid}"));
    if let Some(key) = &usage_hash
        && !state.qoder.seen_compactions.insert(key.clone())
    {
        return;
    }
    state.qoder.events.push(UsageEvent {
        codex_service_tier: None,
        timestamp,
        model,
        turn_count: 1,
        input_tokens: input,
        output_tokens: u64::from(raw.output_tokens),
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_write,
        usage_hash,
        cost_usd: None,
        cost_is_estimate: false,
    });
}

pub(super) fn append_local_command_message(
    state: &mut ParseState,
    command: LocalCommandText,
    timestamp: Option<String>,
) {
    let message = match command.kind {
        MessageKind::CommandInput => Message::command_input(command.content),
        MessageKind::CommandOutput => Message::command_output(command.content),
    };
    state.messages.push(Message {
        timestamp,
        ..message
    });
}
