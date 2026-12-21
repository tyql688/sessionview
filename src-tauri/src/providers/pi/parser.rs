//! Pi keeps pre-compaction entries in its JSONL tree. Compaction changes the
//! context sent to the model, not the transcript SessionView should display,
//! so message extraction always follows the complete active root-to-leaf branch.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::models::{Provider, SessionMeta};
use crate::provider::{LoadedSession, ParsedSession, UsageEvent, token_totals_from_usage_events};

use super::types::*;

/// Parse a Pi session JSONL file
pub(crate) fn parse_session_file(path: &Path) -> Option<ParsedSession> {
    let (header, entries, mut parse_warning_count) = parse_entries(path)?;

    let active_branch = build_active_branch(&entries);
    let messages = extract_messages(&entries, &active_branch);
    let title = extract_title(&entries, &active_branch, &header);
    let model = extract_model(&entries, &active_branch);
    let usage_events = extract_usage_events(&entries, path, &mut parse_warning_count);
    let token_totals = token_totals_from_usage_events(&usage_events);

    let created_at = match crate::provider::util::parse_rfc3339_epoch_seconds(&header.timestamp) {
        Some(ts) => ts,
        None => {
            log::warn!(
                "Skipping Pi session with malformed header timestamp '{}': {}",
                header.timestamp,
                path.display()
            );
            return None;
        }
    };
    let updated_at = extract_modified_at(&entries, path).unwrap_or(created_at);
    let parent_id = resolve_parent_session_id(header.parent_session.as_deref(), path);
    let is_sidechain = parent_id.is_some();

    let meta = SessionMeta {
        id: header.id.clone(),
        provider: Provider::Pi,
        title,
        project_path: header.cwd.clone(),
        project_name: extract_project_name(&header.cwd),
        created_at,
        updated_at,
        message_count: messages.len() as u32,
        file_size_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        source_path: path.to_string_lossy().to_string(),
        is_sidechain,
        variant_name: None,
        model,
        cc_version: None,
        git_branch: None,
        parent_id,
        input_tokens: token_totals.input_tokens,
        output_tokens: token_totals.output_tokens,
        cache_read_tokens: token_totals.cache_read_tokens,
        cache_write_tokens: token_totals.cache_write_tokens,
    };

    let content_text = messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some(ParsedSession {
        embedded_images: Default::default(),
        meta,
        messages,
        content_text,
        parse_warning_count,
        child_session_ids: Vec::new(),
        usage_events,
        source_mtime: std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(crate::provider::system_time_to_epoch_seconds)
            .unwrap_or(0),
    })
}

/// Load messages from a Pi session file (for detail view)
pub(crate) fn load_messages(path: &Path) -> Option<LoadedSession> {
    parse_session_file(path).map(LoadedSession::from_parsed)
}

fn parse_entries(path: &Path) -> Option<(PiSessionHeader, Vec<PiEntry>, u32)> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            log::warn!("Failed to read Pi session '{}': {error}", path.display());
            return None;
        }
    };
    if content.trim().is_empty() {
        return None;
    }
    let (header_line, entry_lines) = content.split_once('\n').unwrap_or((content.as_str(), ""));

    let mut header_value: Value = match serde_json::from_str(header_line) {
        Ok(header) => header,
        Err(error) => {
            log::warn!(
                "Failed to parse Pi session header '{}': {error}",
                path.display()
            );
            return None;
        }
    };
    // Extensions keep their own JSONL files under the sessions tree (e.g.
    // `<ext>/<id>/observation-pack/ledger.jsonl`); every Pi session, v1
    // included, opens with a `type: "session"` header.
    if header_value.get("type").and_then(Value::as_str) != Some("session") {
        log::debug!("Skipping non-session Pi JSONL: {}", path.display());
        return None;
    }
    let original_version = header_value
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
        .unwrap_or(1);
    if original_version > 3 {
        log::warn!(
            "Skipping unsupported Pi session v{}: {}",
            original_version,
            path.display()
        );
        return None;
    }
    migrate_pi_header_value(&mut header_value);

    let header: PiSessionHeader = match serde_json::from_value(header_value) {
        Ok(header) => header,
        Err(error) => {
            log::warn!(
                "Failed to parse Pi session header '{}': {error}",
                path.display()
            );
            return None;
        }
    };
    let mut entry_values = Vec::new();
    let mut parse_warning_count = 0u32;
    for (index, line) in entry_lines.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match parse_pi_json_value(line) {
            Ok(value) => entry_values.push(value),
            Err(error) => {
                parse_warning_count = parse_warning_count.saturating_add(1);
                log::warn!(
                    "skipping malformed Pi JSONL at line {} in '{}': {error}",
                    index + 2,
                    path.display()
                );
            }
        }
    }
    migrate_pi_entry_values(&mut entry_values, original_version);

    let mut entries: Vec<PiEntry> = Vec::new();
    for (i, value) in entry_values.into_iter().enumerate() {
        let link = value.get("id").and_then(Value::as_str).map(|id| {
            let parent_id = value.get("parentId").and_then(Value::as_str);
            (id.to_string(), parent_id.map(str::to_string))
        });
        match serde_json::from_value::<PiEntry>(value) {
            Ok(entry) => entries.push(entry),
            Err(error) => {
                parse_warning_count = parse_warning_count.saturating_add(1);
                log::warn!(
                    "Failed to parse Pi session entry at line {} in '{}': {error}",
                    i + 2,
                    path.display()
                );
                if let Some((id, parent_id)) = link {
                    entries.push(PiEntry::Unparsed { id, parent_id });
                }
            }
        }
    }

    Some((header, entries, parse_warning_count))
}

/// Pi persists strings through JavaScript's `JSON.stringify`, which permits
/// lone UTF-16 surrogate code units as `\uD800`-style escapes. Rust strings
/// cannot represent those code units and `serde_json` correctly rejects the
/// record, but dropping the whole message is unnecessarily destructive.
/// Retry only that narrow incompatibility after replacing each unpaired
/// surrogate with Unicode's replacement character; every other JSON error
/// still follows the normal warning-and-skip path.
fn parse_pi_json_value(line: &str) -> serde_json::Result<Value> {
    match serde_json::from_str(line) {
        Ok(value) => Ok(value),
        Err(original_error) => {
            let Some(repaired) = repair_unpaired_surrogate_escapes(line) else {
                return Err(original_error);
            };
            serde_json::from_str(&repaired).map_err(|_| original_error)
        }
    }
}

fn repair_unpaired_surrogate_escapes(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let parse_escape = |start: usize| -> Option<u16> {
        if bytes.get(start) != Some(&b'\\') || bytes.get(start + 1) != Some(&b'u') {
            return None;
        }
        let digits = std::str::from_utf8(bytes.get(start + 2..start + 6)?).ok()?;
        u16::from_str_radix(digits, 16).ok()
    };
    let mut repaired = String::with_capacity(line.len());
    let mut changed = false;
    let mut in_string = false;
    let mut index = 0usize;

    while index < bytes.len() {
        let byte = bytes[index];
        if byte >= 0x80 {
            let character = line[index..].chars().next()?;
            repaired.push(character);
            index += character.len_utf8();
            continue;
        }
        if byte == b'"' {
            in_string = !in_string;
            repaired.push('"');
            index += 1;
            continue;
        }
        if !in_string || byte != b'\\' {
            repaired.push(char::from(byte));
            index += 1;
            continue;
        }

        let Some(code_unit) = parse_escape(index) else {
            repaired.push('\\');
            index += 1;
            if let Some(&escaped) = bytes.get(index) {
                if escaped.is_ascii() {
                    repaired.push(char::from(escaped));
                    index += 1;
                } else {
                    let character = line[index..].chars().next()?;
                    repaired.push(character);
                    index += character.len_utf8();
                }
            }
            continue;
        };
        if (0xD800..=0xDBFF).contains(&code_unit)
            && parse_escape(index + 6).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low))
        {
            repaired.push_str(&line[index..index + 12]);
            index += 12;
            continue;
        }
        if (0xD800..=0xDFFF).contains(&code_unit) {
            repaired.push_str("\\uFFFD");
            changed = true;
        } else {
            repaired.push_str(&line[index..index + 6]);
        }
        index += 6;
    }

    changed.then_some(repaired)
}

fn migrate_pi_header_value(header: &mut Value) {
    let Some(obj) = header.as_object_mut() else {
        return;
    };
    obj.insert("version".to_string(), Value::from(3));
    if !obj.contains_key("parentSession")
        && let Some(branched_from) = obj.remove("branchedFrom")
    {
        obj.insert("parentSession".to_string(), branched_from);
    }
}

fn migrate_pi_entry_values(entries: &mut [Value], original_version: u32) {
    if original_version < 2 {
        let mut previous_id: Option<String> = None;

        for (entry_index, value) in entries.iter_mut().enumerate() {
            let id = format!("legacy-{entry_index:08}");
            if let Some(obj) = value.as_object_mut() {
                obj.insert("id".to_string(), Value::String(id.clone()));
                obj.insert(
                    "parentId".to_string(),
                    previous_id
                        .as_ref()
                        .map(|parent_id| Value::String(parent_id.clone()))
                        .unwrap_or(Value::Null),
                );
            }
            previous_id = Some(id);
        }
    }

    if original_version < 3 {
        for value in entries.iter_mut() {
            let Some(message) = value.get_mut("message").and_then(Value::as_object_mut) else {
                continue;
            };
            if message.get("role").and_then(Value::as_str) == Some("hookMessage") {
                message.insert("role".to_string(), Value::String("custom".to_string()));
            }
        }
    }
}

/// Build the active branch by walking from the last entry to root
fn build_active_branch(entries: &[PiEntry]) -> Vec<String> {
    if entries.is_empty() {
        return Vec::new();
    }

    // Find the last entry (leaf)
    let last_entry = match entries.last() {
        Some(e) => e,
        None => return Vec::new(),
    };
    let leaf_id = get_entry_id(last_entry);

    // Build parent map
    let mut parent_map: HashMap<String, String> = HashMap::new();
    for entry in entries {
        if let (Some(id), Some(parent_id)) = (get_entry_id(entry), get_entry_parent_id(entry)) {
            parent_map.insert(id, parent_id);
        }
    }

    // Walk from leaf to root
    let mut branch = Vec::new();
    let mut current = leaf_id;
    while let Some(id) = current {
        branch.push(id.clone());
        current = parent_map.get(&id).cloned();
    }

    branch.reverse();
    branch
}

/// Extract title from session
fn extract_title(entries: &[PiEntry], branch: &[String], header: &PiSessionHeader) -> String {
    let branch_set: HashSet<&str> = branch.iter().map(String::as_str).collect();

    // Look for the latest session_info entry. Empty/missing names clear the
    // custom title, so older custom names must not win after a clear.
    if let Some(info) = entries.iter().rev().find_map(|entry| match entry {
        PiEntry::SessionInfo(info) if branch_set.contains(info.base.id.as_str()) => Some(info),
        _ => None,
    }) && let Some(name) = info
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }

    // Fall back to first user message
    for entry in entries {
        if let PiEntry::Message(msg_entry) = entry
            && branch_set.contains(msg_entry.base.id.as_str())
            && let PiAgentMessage::User(user) = &msg_entry.message
        {
            let text = extract_content_text(&user.content);
            if !text.trim().is_empty() {
                return crate::provider::util::session_title(Some(&text));
            }
        }
    }

    format!("Session {}", header.id)
}

/// Extract model from entries
fn extract_model(entries: &[PiEntry], branch: &[String]) -> Option<String> {
    let branch_set: HashSet<&str> = branch.iter().map(String::as_str).collect();

    // Look for model_change entry
    for entry in entries.iter().rev() {
        if let PiEntry::ModelChange(model_change) = entry
            && branch_set.contains(model_change.base.id.as_str())
        {
            return Some(format!(
                "{}/{}",
                model_change.provider, model_change.model_id
            ));
        }
    }

    // Fall back to assistant message model
    for entry in entries.iter().rev() {
        if let PiEntry::Message(msg_entry) = entry
            && branch_set.contains(msg_entry.base.id.as_str())
            && let PiAgentMessage::Assistant(assistant) = &msg_entry.message
            && let Some(model) = &assistant.model
        {
            let provider = assistant.provider.as_deref().unwrap_or("unknown");
            return Some(format!("{}/{}", provider, model));
        }
    }

    None
}

/// Usage Pi counts toward session totals, across every branch: assistant
/// messages, `usage` entries, and the summaries Pi generates itself. Usage
/// with no attributable model (extension summaries, a tool's nested model
/// work) is skipped with a warning rather than attributed to a guess.
fn extract_usage_events(
    entries: &[PiEntry],
    path: &Path,
    parse_warning_count: &mut u32,
) -> Vec<UsageEvent> {
    let entry_by_id: HashMap<String, &PiEntry> = entries
        .iter()
        .filter_map(|entry| get_entry_id(entry).map(|id| (id, entry)))
        .collect();
    let mut events = Vec::new();
    let mut skipped: Vec<&str> = Vec::new();
    for entry in entries {
        if let PiEntry::Message(message) = entry
            && let PiAgentMessage::ToolResult(result) = &message.message
            && result.usage.is_some()
        {
            skipped.push(&message.base.id);
            continue;
        }
        let Some((base, model, usage)) = counted_usage(entry, &entry_by_id) else {
            continue;
        };
        let Some(model) = model.filter(|model| !model.is_empty()) else {
            skipped.push(&base.id);
            continue;
        };
        events.push(UsageEvent {
            timestamp: base.timestamp.clone(),
            model: model.to_string(),
            turn_count: 1,
            input_tokens: usage.input,
            output_tokens: usage.output,
            cache_read_input_tokens: usage.cache_read,
            cache_creation_input_tokens: usage.cache_write,
            usage_hash: None,
            // Pi calculates this locally from model rates (including in the
            // CommandCode extension). Missing rates also produce zero;
            // it is an estimate, not a service-reported bill.
            codex_service_tier: None,
            cost_is_estimate: true,
            cost_usd: usage.cost.as_ref().map(|c| c.total),
        });
    }
    if let Some(first) = skipped.first() {
        log::warn!(
            "skipping {} Pi usage record(s) without an attributable model in '{}' (first at entry {first})",
            skipped.len(),
            path.display()
        );
        *parse_warning_count = parse_warning_count.saturating_add(skipped.len() as u32);
    }
    events
}

/// An entry's counted usage and the model it ran on (`None` if unknown).
/// Pi's own summaries run on the session's current model: the one in effect
/// at a compaction's parent (the leaf it compacted) or at a branch summary's
/// `fromId` (the leaf being left).
fn counted_usage<'a>(
    entry: &'a PiEntry,
    entry_by_id: &HashMap<String, &'a PiEntry>,
) -> Option<(&'a PiEntryBase, Option<&'a str>, &'a PiUsage)> {
    match entry {
        PiEntry::Message(message) => match &message.message {
            PiAgentMessage::Assistant(assistant) => Some((
                &message.base,
                assistant.model.as_deref(),
                assistant.usage.as_ref()?,
            )),
            _ => None,
        },
        PiEntry::Usage(record) => Some((&record.base, Some(&record.model), &record.usage)),
        PiEntry::Compaction(compaction) => {
            let usage = compaction.usage.as_ref()?;
            let model = if compaction.from_hook {
                None
            } else {
                model_in_effect(compaction.base.parent_id.as_deref(), entry_by_id)
            };
            Some((&compaction.base, model, usage))
        }
        PiEntry::BranchSummary(summary) => {
            let usage = summary.usage.as_ref()?;
            let model = if summary.from_hook {
                None
            } else {
                model_in_effect(Some(&summary.from_id), entry_by_id)
            };
            Some((&summary.base, model, usage))
        }
        _ => None,
    }
}

/// The model in effect at `entry_id`: the nearest model change or assistant
/// model at or above it in the tree (not in file order — branches interleave).
fn model_in_effect<'a>(
    entry_id: Option<&str>,
    entry_by_id: &HashMap<String, &'a PiEntry>,
) -> Option<&'a str> {
    let mut current = entry_id.map(str::to_string);
    // Bounded so a malformed parent cycle cannot loop forever.
    for _ in 0..entry_by_id.len() {
        let entry = *entry_by_id.get(current.as_deref()?)?;
        match entry {
            PiEntry::ModelChange(change) => return Some(&change.model_id),
            PiEntry::Message(message) => {
                if let PiAgentMessage::Assistant(assistant) = &message.message
                    && let Some(model) = assistant.model.as_deref().filter(|m| !m.is_empty())
                {
                    return Some(model);
                }
            }
            _ => {}
        }
        current = get_entry_parent_id(entry);
    }
    None
}

/// Extract the Pi session-list `modified` timestamp as epoch seconds.
///
/// Pi derives this from the latest user/assistant message timestamp, not from
/// the last JSONL entry. Tool results, labels, and model changes do not update
/// the session-list activity time.
fn extract_modified_at(entries: &[PiEntry], path: &Path) -> Option<i64> {
    let mut modified_at = None;

    for entry in entries {
        let PiEntry::Message(message_entry) = entry else {
            continue;
        };
        let timestamp = match &message_entry.message {
            PiAgentMessage::User(user) => Some(user.timestamp),
            PiAgentMessage::Assistant(assistant) => Some(assistant.timestamp),
            _ => None,
        };
        let Some(timestamp) = timestamp else {
            continue;
        };

        match parse_millis_epoch_seconds(timestamp) {
            Some(timestamp) => {
                modified_at =
                    Some(modified_at.map_or(timestamp, |current: i64| current.max(timestamp)));
            }
            None => log::warn!(
                "Skipping invalid Pi activity timestamp '{}': {}",
                timestamp,
                path.display()
            ),
        }
    }

    modified_at
}

fn resolve_parent_session_id(parent_session: Option<&str>, child_path: &Path) -> Option<String> {
    let parent_session = parent_session?.trim();
    if parent_session.is_empty() {
        return None;
    }

    let parent_path = resolve_parent_session_path(parent_session, child_path);
    if parent_path == child_path {
        log::warn!(
            "Skipping Pi parentSession that points to itself: {}",
            child_path.display()
        );
        return None;
    }

    let file = match std::fs::File::open(&parent_path) {
        Ok(file) => file,
        Err(error) => {
            log::warn!(
                "Skipping unresolved Pi parentSession '{}': {error}",
                parent_path.display()
            );
            return None;
        }
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    if let Err(error) = reader.read_line(&mut line) {
        log::warn!(
            "Failed to read Pi parentSession header '{}': {error}",
            parent_path.display()
        );
        return None;
    }
    if line.trim().is_empty() {
        log::warn!(
            "Skipping Pi parentSession with empty header: {}",
            parent_path.display()
        );
        return None;
    }

    match serde_json::from_str::<PiSessionHeader>(&line) {
        Ok(header) => Some(header.id),
        Err(error) => {
            log::warn!(
                "Failed to parse Pi parentSession header '{}': {error}",
                parent_path.display()
            );
            None
        }
    }
}

fn resolve_parent_session_path(parent_session: &str, child_path: &Path) -> PathBuf {
    let raw_path = Path::new(parent_session);
    if raw_path.is_absolute() {
        return raw_path.to_path_buf();
    }

    child_path
        .parent()
        .map(|dir| dir.join(raw_path))
        .unwrap_or_else(|| raw_path.to_path_buf())
}

/// Get entry ID
pub(super) fn get_entry_id(entry: &PiEntry) -> Option<String> {
    match entry {
        PiEntry::Session(_) => None,
        PiEntry::Message(e) => Some(e.base.id.clone()),
        PiEntry::ModelChange(e) => Some(e.base.id.clone()),
        PiEntry::ThinkingLevelChange(e) => Some(e.base.id.clone()),
        PiEntry::Usage(e) => Some(e.base.id.clone()),
        PiEntry::Compaction(e) => Some(e.base.id.clone()),
        PiEntry::ContextEdit(e) => Some(e.base.id.clone()),
        PiEntry::BranchSummary(e) => Some(e.base.id.clone()),
        PiEntry::Custom(e) => Some(e.base.id.clone()),
        PiEntry::CustomMessage(e) => Some(e.base.id.clone()),
        PiEntry::Label(e) => Some(e.base.id.clone()),
        PiEntry::SessionInfo(e) => Some(e.base.id.clone()),
        PiEntry::Unparsed { id, .. } => Some(id.clone()),
    }
}

/// Get entry parent ID
fn get_entry_parent_id(entry: &PiEntry) -> Option<String> {
    match entry {
        PiEntry::Session(_) => None,
        PiEntry::Message(e) => e.base.parent_id.clone(),
        PiEntry::ModelChange(e) => e.base.parent_id.clone(),
        PiEntry::ThinkingLevelChange(e) => e.base.parent_id.clone(),
        PiEntry::Usage(e) => e.base.parent_id.clone(),
        PiEntry::Compaction(e) => e.base.parent_id.clone(),
        PiEntry::ContextEdit(e) => e.base.parent_id.clone(),
        PiEntry::BranchSummary(e) => e.base.parent_id.clone(),
        PiEntry::Custom(e) => e.base.parent_id.clone(),
        PiEntry::CustomMessage(e) => e.base.parent_id.clone(),
        PiEntry::Label(e) => e.base.parent_id.clone(),
        PiEntry::SessionInfo(e) => e.base.parent_id.clone(),
        PiEntry::Unparsed { parent_id, .. } => parent_id.clone(),
    }
}

fn parse_millis_datetime(timestamp_millis: u64) -> Option<DateTime<Utc>> {
    let timestamp_millis = i64::try_from(timestamp_millis).ok()?;
    crate::provider::util::epoch_ms_to_datetime(timestamp_millis)
}

fn parse_millis_epoch_seconds(timestamp_millis: u64) -> Option<i64> {
    parse_millis_datetime(timestamp_millis).map(|dt| dt.timestamp())
}

/// Normalize an entry-level RFC3339 timestamp to a UTC ISO string for messages.
pub(super) fn format_rfc3339_timestamp(ts: &str) -> Option<String> {
    match DateTime::parse_from_rfc3339(ts) {
        Ok(dt) => Some(dt.with_timezone(&Utc).to_rfc3339()),
        Err(error) => {
            log::warn!("Skipping malformed Pi message timestamp '{ts}': {error}");
            None
        }
    }
}

/// Format a Pi message timestamp. Pi stores message timestamps as Unix milliseconds.
pub(super) fn format_millis_timestamp(timestamp_millis: u64) -> Option<String> {
    match parse_millis_datetime(timestamp_millis) {
        Some(timestamp) => Some(timestamp.to_rfc3339()),
        None => {
            log::warn!("Skipping invalid Pi message timestamp '{timestamp_millis}'");
            None
        }
    }
}

/// Extract project name from path
fn extract_project_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

mod messages;

#[cfg(test)]
mod tests;

use messages::{extract_content_text, extract_messages};
