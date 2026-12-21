//! Message-content rendering, token-usage extraction, and deduplication hashes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::Value;

use crate::models::TokenUsage;
use crate::provider::EmbeddedImages;
use crate::provider::util::RenderedToolOutput;
use crate::tool_metadata::ToolResultFacts;

use super::super::images::{count_image_markers, normalize_image_source_segments};

pub(super) fn tool_result_facts<'a>(
    result_item: &'a Value,
    top_level_result: Option<&'a Value>,
    raw_output: bool,
) -> ToolResultFacts<'a> {
    // Async-Agent results carry a lifecycle marker
    // (`"async_launched"` / `"completed"` / …). Surface it so the UI
    // can distinguish "kicked off in background" from "finished",
    // instead of always showing the default success badge.
    let status = top_level_result
        .and_then(|v| v.get("status"))
        .and_then(|v| v.as_str());
    ToolResultFacts {
        raw_result: top_level_result,
        is_error: result_item.get("is_error").and_then(|v| v.as_bool()),
        status,
        artifact_path: top_level_result
            .and_then(|v| v.get("persistedOutputPath"))
            .and_then(|v| v.as_str()),
        raw_output: Some(raw_output),
    }
}

pub(super) fn unique_hash_from_entry(entry: &Value) -> Option<String> {
    let message_id = entry
        .get("message")
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    let request_id = entry
        .get("requestId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    Some(format!("{message_id}:{request_id}"))
}

pub(super) fn dedup_hash_from_entry(entry: &Value) -> Option<String> {
    let base = unique_hash_from_entry(entry).or_else(|| {
        entry["uuid"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| format!("block:{id}"))
    })?;
    // Hash the content rather than storing its full serialization in the dedup
    // set — keeps the block index small for sessions with large messages.
    let content_hash = match entry.get("message").and_then(|m| m.get("content")) {
        // `to_string` on an in-memory Value never fails in practice; if it ever
        // did, skip dedup for this entry (returns None) instead of panicking.
        Some(content) => {
            let serialized = serde_json::to_string(content).ok()?;
            let mut hasher = DefaultHasher::new();
            serialized.hash(&mut hasher);
            hasher.finish()
        }
        None => 0,
    };
    Some(format!("{base}:{content_hash:x}"))
}

/// Cache creation can be recorded as a flat count or split by TTL across main-model iterations.
pub(super) fn extract_token_usage(value: &Value) -> Option<TokenUsage> {
    fn split(value: &Value) -> Option<(u64, u64)> {
        let cache = value.get("cache_creation")?.as_object()?;
        let short = cache
            .get("ephemeral_5m_input_tokens")
            .and_then(Value::as_u64);
        let long = cache
            .get("ephemeral_1h_input_tokens")
            .and_then(Value::as_u64);
        (short.is_some() || long.is_some()).then(|| (short.unwrap_or(0), long.unwrap_or(0)))
    }

    let mut main = value["iterations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|it| it["type"] == "message")
        .peekable();
    let iterated = main
        .peek()
        .is_some()
        .then(|| {
            main.try_fold((0u64, 0u64), |(short, long), it| {
                let (s, l) = split(it)?;
                Some((short.saturating_add(s), long.saturating_add(l)))
            })
        })
        .flatten();
    let (short, long) = iterated.or_else(|| split(value)).unwrap_or_default();
    let cache_write = value["cache_creation_input_tokens"]
        .as_u64()
        .unwrap_or(0)
        .max(short.saturating_add(long));
    let mut counts = [0u32; 5];
    for (target, count) in counts.iter_mut().zip([
        value["input_tokens"].as_u64().unwrap_or(0),
        value["output_tokens"].as_u64().unwrap_or(0),
        value["cache_read_input_tokens"].as_u64().unwrap_or(0),
        cache_write,
        long,
    ]) {
        let Ok(count) = u32::try_from(count) else {
            log::warn!("Reported usage exceeds the supported token range");
            return None;
        };
        *target = count;
    }
    let [
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
        cache_creation_1h_input_tokens,
    ] = counts;
    let usage = TokenUsage {
        cache_creation_1h_input_tokens,
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    };
    (usage.total_tokens() > 0).then_some(usage)
}

/// Extract text content from a message object.
/// The `content` field can be a string or an array of typed blocks.
/// Handles both "text" and "tool_use" content blocks.
pub(super) fn extract_message_content(
    message: &Value,
    images: Option<&mut EmbeddedImages>,
) -> String {
    extract_content(message.get("content"), images)
}

pub(super) fn extract_content(
    content: Option<&Value>,
    mut images: Option<&mut EmbeddedImages>,
) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => {
            let mut parts = Vec::new();
            let mut image_block_count = 0usize;
            for item in arr {
                let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match item_type {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                            parts.push(normalize_image_source_segments(text));
                        }
                    }
                    "tool_use" => {
                        let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                        let input = item
                            .get("input")
                            .map(std::string::ToString::to_string)
                            .unwrap_or_default();
                        let end = if input.len() > 200 {
                            input.floor_char_boundary(200)
                        } else {
                            input.len()
                        };
                        parts.push(format!("[Tool: {}] {}", name, &input[..end]));
                    }
                    "tool_result" => {
                        if let Some(text) = item.get("content").and_then(|c| c.as_str()) {
                            let end = if text.len() > 200 {
                                text.floor_char_boundary(200)
                            } else {
                                text.len()
                            };
                            parts.push(format!("[Result] {}", &text[..end]));
                        }
                    }
                    "image" => {
                        if let Some(images) = images.as_deref_mut() {
                            parts.push(inline_image_marker(item, images));
                        } else {
                            image_block_count += 1;
                        }
                    }
                    other => {
                        log::debug!(
                            "unknown Claude assistant content block type '{other}' — skipped"
                        );
                    }
                }
            }
            let marker_count = parts
                .iter()
                .map(|part| count_image_markers(part))
                .sum::<usize>();
            for _ in marker_count..image_block_count {
                parts.push("[Image]".to_string());
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

/// Keep the original block position even when the image cannot be decoded.
fn inline_image_marker(item: &Value, images: &mut EmbeddedImages) -> String {
    let source = &item["source"];
    match source["type"].as_str() {
        Some("url") => {
            if let Some(url) = source["url"].as_str().map(str::trim)
                && (url.starts_with("https://")
                    || url.starts_with("http://")
                    || url.starts_with("data:image/"))
                && !url.contains([']', '\n', '\r'])
            {
                if url.starts_with("https://statics.qoder.com/") {
                    log::warn!("Qoder image has no usable local source");
                    return "[Image]".to_owned();
                }
                return images.image_marker(url);
            }
        }
        Some("base64") | None => {
            if let Some(key) = source["data"].as_str().and_then(|data| images.source(data)) {
                return format!("[Image: source: {key}]");
            }
        }
        Some(other) => log::warn!("unknown Qoder image type '{other}'"),
    }
    "[Image]".to_owned()
}

/// Check if a "user" message is actually a tool_result turn.
/// In the Anthropic API, tool results are sent as user-role messages
/// with content blocks of type "tool_result".
pub(super) fn is_tool_result_message(message: &Value) -> bool {
    match message.get("content") {
        Some(Value::Array(arr)) if !arr.is_empty() => arr
            .iter()
            .all(|item| item.get("type").and_then(|t| t.as_str()) == Some("tool_result")),
        _ => false,
    }
}

/// Extract text content from a single tool_result block.
/// The `content` field can be a string, an array of text blocks, or absent.
pub(super) fn extract_tool_result_content(
    result: &Value,
    tool_result: Option<&Value>,
    mut images: Option<&mut EmbeddedImages>,
) -> RenderedToolOutput {
    match result.get("content") {
        Some(Value::String(s)) => RenderedToolOutput::rendered(s.clone()),
        Some(Value::Array(arr)) => {
            let mut parts = Vec::new();
            let mut unsupported = false;
            for item in arr {
                match item.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        let Some(t) = item.get("text").and_then(Value::as_str) else {
                            unsupported = true;
                            continue;
                        };
                        parts.push(t.to_string());
                    }
                    Some("image") if let Some(images) = images.as_deref_mut() => {
                        parts.push(inline_image_marker(item, images));
                    }
                    Some("image") => {
                        let source = item.get("source");
                        let source_type = source
                            .and_then(|s| s.get("type"))
                            .and_then(|t| t.as_str())
                            .unwrap_or("base64");
                        match source_type {
                            "base64" => {
                                let data =
                                    source.and_then(|s| s.get("data")).and_then(|d| d.as_str());
                                let media = source
                                    .and_then(|s| s.get("media_type"))
                                    .and_then(|m| m.as_str())
                                    .unwrap_or("image/png");
                                if let Some(b64) = data {
                                    parts.push(format!(
                                        "[Image: source: data:{};base64,{}]",
                                        media, b64
                                    ));
                                } else {
                                    unsupported = true;
                                }
                            }
                            "url" => {
                                if let Some(url) =
                                    source.and_then(|s| s.get("url")).and_then(|u| u.as_str())
                                {
                                    parts.push(format!("[Image: source: {url}]"));
                                } else {
                                    unsupported = true;
                                }
                            }
                            other => {
                                log::debug!(
                                    "unknown Claude tool_result image source.type '{other}'"
                                );
                                unsupported = true;
                            }
                        }
                    }
                    Some("document") => {
                        let source = &item["source"];
                        match source["type"].as_str() {
                            Some("base64")
                                if source["media_type"] == "application/pdf"
                                    && source["data"].is_string() =>
                            {
                                let label = tool_result
                                    .filter(|v| v["type"] == "pdf")
                                    .and_then(|v| v.pointer("/file/filePath"))
                                    .and_then(Value::as_str)
                                    .or_else(|| item["title"].as_str());
                                parts.push(label.map_or_else(
                                    || "[PDF]".to_owned(),
                                    |path| format!("[PDF] {path}"),
                                ));
                            }
                            Some("text") if let Some(text) = source["data"].as_str() => {
                                parts.push(text.to_owned())
                            }
                            Some("url") if let Some(url) = source["url"].as_str() => {
                                parts.push(format!("[Document] {url}"))
                            }
                            _ => unsupported = true,
                        }
                    }
                    Some("tool_reference") => {
                        if let Some(name) = item.get("tool_name").and_then(Value::as_str) {
                            parts.push(format!("[Tool: {name}]"));
                        } else {
                            unsupported = true;
                        }
                    }
                    Some(other) => {
                        log::debug!(
                            "preserving Claude tool_result with unknown content block type '{other}' as raw"
                        );
                        unsupported = true;
                    }
                    None => unsupported = true,
                }
            }
            if unsupported && images.is_some() {
                log::warn!("skipping unsupported Qoder tool result blocks");
                RenderedToolOutput::rendered(parts.join("\n"))
            } else if unsupported {
                RenderedToolOutput::raw(serde_json::to_string(arr).unwrap_or_default())
            } else {
                RenderedToolOutput::rendered(parts.join("\n"))
            }
        }
        Some(value) => RenderedToolOutput::raw(serde_json::to_string(value).unwrap_or_default()),
        None => RenderedToolOutput::rendered(String::new()),
    }
}
