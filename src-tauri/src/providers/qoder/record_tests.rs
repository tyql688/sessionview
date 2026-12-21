//! Synthetic Qoder transcript parsing regressions: inline image sources,
//! call counts, recorded compaction usage, system rows, and titles.

use std::fs;

use tempfile::TempDir;

use super::QoderProvider;
use super::tests::{CHILD_AGENT_ID, SESSION_ID, sample_root_lines};
use crate::models::MessageRole;
use crate::provider::SessionProvider;
use crate::providers::claude::parser::{
    TranscriptFormat, parse_session_file_for, parse_session_tail_for,
};

#[test]
fn zero_counters_count_a_call_without_message_tokens() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    fs::write(&file, sample_root_lines().join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 1);
    let event = &parsed.usage_events[0];
    assert_eq!(event.turn_count, 1);
    assert_eq!(event.input_tokens, 0);
    assert_eq!(event.cache_read_input_tokens, 0);
    assert_eq!(event.cache_creation_input_tokens, 0);
    assert_eq!(event.output_tokens, 0);
    assert_eq!(event.model, "qmodel-example");
    assert_eq!(event.timestamp, "2026-06-01T10:00:01.000Z");
    assert_eq!(event.usage_hash.as_deref(), Some("msg-1"));

    let bash = parsed
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Tool)
        .expect("Bash tool message");
    assert!(bash.token_usage.is_none());

    // a2 carries no `message.usage` record, so it closes no call.
    let done = parsed
        .messages
        .iter()
        .find(|m| m.content == "Done.")
        .expect("second assistant message");
    assert!(done.token_usage.is_none());
}

#[test]
fn qoder_agent_result_links_child_and_keeps_structured_agent_id() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        sample_root_lines()[2].clone(),
        format!(
            r#"{{"type":"assistant","uuid":"a-tool","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-agent","role":"assistant","model":"qmodel-example","content":[{{"type":"tool_use","id":"call_agent_1","name":"Agent","input":{{"description":"Inspect repo","prompt":"Look around"}}}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"r-agent","timestamp":"2026-06-01T10:00:02.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call_agent_1","content":"Async agent launched successfully.\nagentId: {CHILD_AGENT_ID} (internal ID)"}}]}},"toolUseResult":{{"isAsync":true,"status":"async_launched","agentId":"{CHILD_AGENT_ID}","description":"Inspect repo","resolvedModel":"qmodel-example","prompt":"Look around"}},"sourceToolAssistantUUID":"a-tool","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let agent = parsed
        .messages
        .iter()
        .find(|m| m.tool_name.as_deref() == Some("Agent"))
        .expect("Agent tool message");
    let structured = agent
        .tool_metadata
        .as_ref()
        .unwrap()
        .structured
        .as_ref()
        .unwrap();
    assert_eq!(
        structured.get("agentId").and_then(|v| v.as_str()),
        Some(CHILD_AGENT_ID),
        "child id must stay reachable for the Open subagent action: {structured}"
    );
    assert_eq!(
        agent.tool_metadata.as_ref().unwrap().canonical_name,
        "Agent"
    );
}

#[test]
fn qoder_image_blocks_render_inline_markers_in_document_order() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"image","source":{{"type":"url","url":"https://example.com/one.png"}}}},{{"type":"text","text":"describe these"}},{{"type":"image","source":{{"type":"base64","media_type":"image/gif","data":"R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}}}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"m1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"A screenshot."}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let user = parsed
        .messages
        .iter()
        .find(|m| m.role == MessageRole::User)
        .expect("user message");
    let inline = user
        .content
        .strip_prefix("[Image: source: https://example.com/one.png]\ndescribe these\n")
        .unwrap();
    assert!(parsed.embedded_images.contains_marker(inline));
    // The rendered title keeps only the text between the markers.
    assert_eq!(parsed.meta.title, "describe these");
}

#[test]
fn qoder_image_block_without_source_keeps_placeholder() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let line = format!(
        r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"see this"}},{{"type":"image","source":{{"type":"url","url":""}}}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
    );
    fs::write(&file, line + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let user = &parsed.messages[0];
    assert!(
        user.content.contains("[Image]") && !user.content.contains("source:"),
        "unresolved image source must not fabricate a marker: {}",
        user.content
    );
}

#[test]
fn qoder_tool_result_image_blocks_render_url_markers() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"m1","role":"assistant","model":"qmodel-example","content":[{{"type":"tool_use","id":"call_shot","name":"Read","input":{{"file_path":"/tmp/shot.png"}}}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"r1","timestamp":"2026-06-01T10:00:02.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call_shot","content":[{{"type":"text","text":"Binary content provided (1 item(s))."}},{{"type":"image","source":{{"type":"url","url":"https://example.com/shot.png"}}}}]}}]}},"toolUseResult":{{"type":"image","file":{{"filePath":"/tmp/shot.png"}}}},"sourceToolAssistantUUID":"a1","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let tool = parsed
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Tool)
        .expect("tool message");
    assert!(
        tool.content
            .contains("[Image: source: https://example.com/shot.png]"),
        "tool result image should carry its URL source: {}",
        tool.content
    );
}

#[test]
fn qoder_system_records_render_retry_and_compaction_rows() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"first question"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"s1","timestamp":"2026-06-01T10:00:01.000Z","subtype":"api_retry","level":"error","content":"Model request failed, retrying in 1s...","attempt":2,"max_retries":4,"retry_delay_ms":604,"error":"unknown","error_status":null,"isSidechain":false,"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"s2","timestamp":"2026-06-01T10:00:02.000Z","subtype":"compact_boundary","level":"info","content":"Conversation compacted","isCompactSummary":true,"compactMetadata":{{"trigger":"auto","preTokens":120000,"messagesSummarized":42}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u2","timestamp":"2026-06-01T10:00:03.000Z","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"isCompactionPrefix":true,"message":{{"role":"user","content":[{{"type":"text","text":"This session is being continued from a previous conversation."}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let contents: Vec<&str> = parsed.messages.iter().map(|m| m.content.as_str()).collect();
    assert!(
        contents.contains(&"[api_error] unknown (retry 2/4)"),
        "{contents:?}"
    );
    assert!(
        contents.contains(&"[compact_boundary] 120.0k tokens"),
        "{contents:?}"
    );
    assert!(
        contents
            .iter()
            .any(|c| c.starts_with("[context_compacted]\nThis session is being continued")),
        "{contents:?}"
    );
    // The compaction summary is a system row, not user input, so the session
    // title still comes from the first real user turn.
    assert_eq!(parsed.meta.title, "first question");
    assert!(
        parsed.usage_events.is_empty(),
        "a compact_boundary without compactUsage records no usage"
    );
    assert_eq!(parsed.parse_warning_count, 0);
}

#[test]
fn qoder_compact_boundary_usage_event_normalises_cache_inclusive_input() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"runtime-config","sessionId":"{SESSION_ID}","model":"qmodel-example","reasoningEffort":null,"contextWindow":null,"generation":null,"timestamp":1700000000000}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"first question"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"cu-1","timestamp":"2026-06-01T10:00:02.000Z","subtype":"compact_boundary","level":"info","content":"Conversation compacted","isCompactSummary":true,"compactMetadata":{{"trigger":"auto","preTokens":931583,"messagesSummarized":2248}},"compactUsage":{{"input_tokens":930334,"output_tokens":8935,"cache_creation_input_tokens":1000,"cache_read_input_tokens":927363,"credits":5.49}},"modelRequestIds":["req-1"],"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 1);
    let event = &parsed.usage_events[0];
    assert_eq!(event.timestamp, "2026-06-01T10:00:02.000Z");
    assert_eq!(
        event.model, "qmodel-example",
        "the boundary names no model; the session's runtime-config supplies it"
    );
    assert_eq!(event.turn_count, 1);
    // input_tokens is the cache-inclusive prompt total; the disjoint uncached
    // remainder is what the stats model expects.
    assert_eq!(event.input_tokens, 930_334 - 927_363 - 1_000);
    assert_eq!(event.cache_read_input_tokens, 927_363);
    assert_eq!(event.cache_creation_input_tokens, 1_000);
    assert_eq!(event.output_tokens, 8_935);
    assert_eq!(event.cost_usd, None);
    assert_eq!(event.usage_hash.as_deref(), Some("compact:cu-1"));
    assert_eq!(parsed.parse_warning_count, 0);

    // With a model in effect the compaction call reaches the per-model stats,
    // so indexed totals and loaded totals agree.
    let provider = QoderProvider::with_projects_dir(dir.path().join("projects"));
    let rows = provider.compute_token_stats(&parsed, None, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model, "qmodel-example");
    assert_eq!(rows[0].turn_count, 1);
    assert_eq!(rows[0].input_tokens, 1_971);
    assert_eq!(rows[0].cache_read_tokens, 927_363);
    assert_eq!(rows[0].cache_write_tokens, 1_000);
    assert_eq!(rows[0].output_tokens, 8_935);
    let loaded = crate::provider::LoadedSession::from_parsed(parsed);
    assert_eq!(loaded.token_totals.input_tokens, 1_971);
    assert_eq!(loaded.token_totals.cache_read_tokens, 927_363);
    assert_eq!(loaded.token_totals.cache_write_tokens, 1_000);
    assert_eq!(loaded.token_totals.output_tokens, 8_935);

    let mut empty: serde_json::Value = serde_json::from_str(&lines[2]).unwrap();
    empty["compactUsage"] = serde_json::json!({"input_tokens":0,"output_tokens":0});
    let replay = [
        lines[0].clone(),
        lines[1].clone(),
        empty.to_string(),
        lines[2].clone(),
        empty.to_string(),
    ];
    fs::write(&file, replay.join("\n")).unwrap();
    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).unwrap();
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(parsed.usage_events[0].input_tokens, 1_971);
    assert_eq!(parsed.usage_events[0].cache_read_input_tokens, 927_363);
}

#[test]
fn qoder_compact_usage_without_any_session_model_stays_model_less_and_warns() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"first question"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"cu-1","timestamp":"2026-06-01T10:00:02.000Z","subtype":"compact_boundary","level":"info","content":"Conversation compacted","compactMetadata":{{"preTokens":931583}},"compactUsage":{{"input_tokens":930334,"output_tokens":8935,"cache_creation_input_tokens":1000,"cache_read_input_tokens":927363}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 1);
    let event = &parsed.usage_events[0];
    assert!(
        event.model.is_empty(),
        "no session model was ever seen, so the event stays model-less"
    );
    assert_eq!(
        parsed.parse_warning_count, 1,
        "the model-less usage is counted once"
    );

    // Totals keep the model-less event; per-model stats skip it.
    let provider = QoderProvider::with_projects_dir(dir.path().join("projects"));
    let rows = provider.compute_token_stats(&parsed, None, None);
    assert!(rows.is_empty(), "stats skip model-less compaction usage");
    let loaded = crate::provider::LoadedSession::from_parsed(parsed);
    assert_eq!(loaded.token_totals.input_tokens, 1_971);
    assert_eq!(loaded.token_totals.cache_read_tokens, 927_363);
    assert_eq!(loaded.token_totals.cache_write_tokens, 1_000);
    assert_eq!(loaded.token_totals.output_tokens, 8_935);
}

#[test]
fn qoder_compact_usage_follows_the_latest_assistant_model() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"runtime-config","sessionId":"{SESSION_ID}","model":"qmodel-config","contextWindow":null,"timestamp":1700000000000}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-live","content":[{{"type":"text","text":"working"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"cu-1","timestamp":"2026-06-01T10:00:02.000Z","subtype":"compact_boundary","level":"info","content":"Conversation compacted","compactMetadata":{{"preTokens":1000}},"compactUsage":{{"input_tokens":1000,"output_tokens":100,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    let compaction = parsed
        .usage_events
        .iter()
        .find(|event| event.usage_hash.as_deref() == Some("compact:cu-1"))
        .expect("compaction event");
    assert_eq!(
        compaction.model, "qmodel-live",
        "the last assistant model overrides the earlier runtime-config model"
    );
    assert_eq!(parsed.parse_warning_count, 0);
}

#[test]
fn split_records_count_each_call_once_without_inventing_usage() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let read_input = r#"{"path":"a"}"#;
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"hello"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"thinking","thinking":"look"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a2","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"doing it"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a3","timestamp":"2026-06-01T10:00:02.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"tool_use","id":"call_1","name":"Read","input":{read_input}}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001,"credits":0.1}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"r1","timestamp":"2026-06-01T10:00:03.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call_1","content":"ok"}}]}},"sourceToolAssistantUUID":"a3","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a4","timestamp":"2026-06-01T10:00:05.000Z","message":{{"id":"msg-2","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"done"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001,"credits":0.1}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 2);
    assert_eq!(parsed.usage_events[0].usage_hash.as_deref(), Some("msg-1"));
    assert_eq!(parsed.usage_events[1].usage_hash.as_deref(), Some("msg-2"));
    assert!(parsed.messages.iter().all(|m| m.token_usage.is_none()));
    let provider = QoderProvider::with_projects_dir(dir.path().join("projects"));
    let rows = provider.compute_token_stats(&parsed, None, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model, "qmodel-example");
    assert_eq!(rows[0].turn_count, 2);
    assert_eq!(rows[0].input_tokens, 0);
    assert_eq!(rows[0].cache_read_tokens, 0);
    assert_eq!(rows[0].cache_write_tokens, 0);
    assert_eq!(rows[0].output_tokens, 0);
    assert_eq!(rows[0].estimated_turns + rows[0].reported_turns, 0);
    assert_eq!(rows[0].cost_usd, 0.0);
    let loaded = crate::provider::LoadedSession::from_parsed(parsed);
    assert_eq!(loaded.token_totals, crate::models::TokenTotals::default());
}

#[test]
fn compaction_metadata_does_not_supply_missing_call_tokens() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"1234567890"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"a"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"system","uuid":"cu-1","timestamp":"2026-06-01T10:00:02.000Z","subtype":"compact_boundary","level":"info","content":"Conversation compacted","compactMetadata":{{"preTokens":1000}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u2","timestamp":"2026-06-01T10:00:03.000Z","isCompactSummary":true,"message":{{"role":"user","content":[{{"type":"text","text":"12345678901234567890"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a2","timestamp":"2026-06-01T10:00:04.000Z","message":{{"id":"msg-2","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"b"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 2);
    assert!(
        parsed
            .usage_events
            .iter()
            .all(|event| event.turn_count == 1)
    );
    assert_eq!(
        crate::provider::LoadedSession::from_parsed(parsed).token_totals,
        crate::models::TokenTotals::default()
    );
}

#[test]
fn time_between_calls_cannot_establish_cache_hits() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"1234567890"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"a"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u2","timestamp":"2026-06-01T10:00:30.000Z","message":{{"role":"user","content":[{{"type":"text","text":"123456789012345"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a2","timestamp":"2026-06-01T10:02:00.000Z","message":{{"id":"msg-2","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"b"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a3","timestamp":"2026-06-01T10:10:00.000Z","message":{{"id":"msg-3","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"c"}}],"usage":{{"input_tokens":0,"output_tokens":0,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 3);
    for event in parsed.usage_events {
        assert_eq!(event.cache_read_input_tokens, 0);
        assert_eq!(event.cache_creation_input_tokens, 0);
    }
}

#[test]
fn qoder_recorded_token_counts_are_disjoint() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"hello"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"answer"}}],"usage":{{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":500,"cache_creation_input_tokens":50,"context_usage_ratio":0.001}}}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.usage_events.len(), 1);
    let event = &parsed.usage_events[0];
    assert_eq!(event.input_tokens, 100);
    assert_eq!(event.output_tokens, 20);
    assert_eq!(event.cache_read_input_tokens, 500);
    assert_eq!(event.cache_creation_input_tokens, 50);
    assert_eq!(event.usage_hash.as_deref(), Some("msg-1"));
    let answer = parsed
        .messages
        .iter()
        .find(|m| m.content == "answer")
        .expect("assistant message");
    let usage = answer.token_usage.as_ref().expect("recorded usage");
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens
        ),
        (100, 20, 500, 50)
    );
    assert_eq!(parsed.parse_warning_count, 0);
}

#[test]
fn qoder_custom_title_record_overrides_first_prompt_title() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let mut lines = sample_root_lines();
    lines.push(format!(
        r#"{{"type":"custom-title","sessionId":"{SESSION_ID}","customTitle":"Renamed in Qoder","uuid":"t1","timestamp":"2026-06-01T10:00:05.000Z"}}"#
    ));
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let parsed = parse_session_file_for(&file, TranscriptFormat::Qoder).expect("parse");
    assert_eq!(parsed.meta.title, "Renamed in Qoder");
}

#[test]
fn qoder_tail_parse_keeps_inline_image_markers() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"earlier question"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u2","timestamp":"2026-06-01T10:00:05.000Z","message":{{"role":"user","content":[{{"type":"text","text":"what is this"}},{{"type":"image","source":{{"type":"url","url":"https://example.com/tail.png"}}}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ),
    ];
    fs::write(&file, lines.join("\n") + "\n").unwrap();

    let tail = parse_session_tail_for(&file, 5, TranscriptFormat::Qoder).expect("tail");
    let user = tail
        .messages
        .iter()
        .find(|m| m.role == MessageRole::User && m.content.contains("what is this"))
        .expect("tail user message");
    assert!(
        user.content
            .contains("[Image: source: https://example.com/tail.png]"),
        "tail parse must render Qoder inline image sources too: {}",
        user.content
    );
}

fn parse_rows(rows: &[serde_json::Value]) -> crate::provider::ParsedSession {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let lines = rows
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&file, lines).unwrap();
    parse_session_file_for(&file, TranscriptFormat::Qoder).expect("Qoder session")
}

#[test]
fn typed_prompt_preserves_system_like_text_but_compaction_is_not_a_turn() {
    use serde_json::json;
    let text = "What does sandbox_mode do in <environment_context>?";
    let parsed = parse_rows(&[
        json!({"type":"user", "origin":{"kind":"human"}, "message":{"content":text}}),
        json!({"type":"user", "isCompactSummary":true, "message":{"content":"summary"}}),
    ]);
    assert_eq!(parsed.meta.title, text);
    assert_eq!(parsed.messages[0].role, MessageRole::User);
    assert_eq!(parsed.messages[0].content, text);
    assert_eq!(parsed.messages[1].role, MessageRole::System);
    assert_eq!(parsed.content_text, text);
}

#[test]
fn desktop_routing_mode_keeps_compaction_tokens_without_pricing_an_unrelated_model() {
    use serde_json::json;
    let catalog = crate::pricing::parse_catalog(
        r#"{"kilo-auto/efficient":{"input_cost_per_token":1,"output_cost_per_token":1}}"#,
    )
    .unwrap();
    assert!(catalog.contains_key("efficient"));
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":"check this"}}),
        json!({"type":"assistant","timestamp":"2026-06-01T10:00:00Z",
            "message":{"model":"efficient","id":"one","content":[{"type":"text","text":"Done."}],
            "usage":{"input_tokens":0,"output_tokens":0}}}),
        json!({"type":"system","subtype":"compact_boundary","timestamp":"2026-06-01T10:00:01Z",
            "compactMetadata":{"trigger":"manual","preTokens":100},
            "compactUsage":{"input_tokens":90,"output_tokens":10}}),
    ]);
    let provider = QoderProvider::with_projects_dir(Default::default());
    let rows = provider.compute_token_stats(&parsed, Some(&catalog), None);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.turn_count, row.input_tokens, row.output_tokens),
        (2, 90, 10)
    );
    assert_eq!(row.estimated_turns + row.reported_turns, 0);
    assert_eq!(row.cost_usd, 0.0);
}

#[test]
fn desktop_error_is_visible_without_becoming_a_model_or_billed_call() {
    use serde_json::json;
    let parsed = parse_rows(&[
        json!({"type":"runtime-config","model":"auto","timestamp":1700000000000_i64}),
        json!({"type":"user","message":{"content":"check this"},"timestamp":"2026-06-01T10:00:00Z"}),
        json!({"type":"assistant","timestamp":"2026-06-01T10:00:01Z","isApiErrorMessage":true,
            "message":{"id":"failure","model":"<synthetic>","content":[{"type":"text","text":"Request failed"}]}}),
    ]);
    assert_eq!(parsed.meta.model.as_deref(), Some("auto"));
    assert_eq!(parsed.messages[1].role, MessageRole::System);
    assert_eq!(parsed.messages[1].content, "[api_error] Request failed");
    assert!(parsed.messages[1].model.is_none());
    assert!(parsed.usage_events.is_empty());
}

#[test]
fn images_and_visible_text_do_not_create_token_usage() {
    use serde_json::json;
    let data = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
    let image = json!({"type":"image","source":{"type":"base64","data":data}});
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":[image,{"type":"text","text":"四个汉字"},{"type":"image"}]}}),
        json!({"type":"assistant","timestamp":"2026-06-01T10:00:00Z","message":{"model":"test","id":"a",
            "content":[{"type":"tool_use","id":"tool","name":"Read","input":{}}],"usage":{"input_tokens":0,"output_tokens":0}}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool","content":[image]}]}}),
        json!({"type":"assistant","timestamp":"2026-06-01T10:00:01Z","message":{"model":"test","id":"b",
            "content":"四个汉字","usage":{"input_tokens":0,"output_tokens":0}}}),
    ]);
    assert!(!parsed.content_text.contains(data));
    let user = &parsed.messages[0].content;
    assert!(user.ends_with("\n四个汉字\n[Image]"));
    let key = user.lines().next().unwrap();
    assert!(parsed.embedded_images.contains_marker(key));
    assert_eq!(&parsed.messages[1].content, key);
    assert_eq!(parsed.usage_events.len(), 2);
    assert!(parsed.messages.iter().all(|m| m.token_usage.is_none()));
}

#[test]
fn replayed_calls_are_counted_once_across_models() {
    use serde_json::json;
    let close = json!({"type":"assistant","uuid":"u2","timestamp":"2026-06-01T10:00:01Z",
        "message":{"model":"second","id":"b","content":"done","usage":{"input_tokens":0,"output_tokens":0}}});
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":"test"}}),
        json!({"type":"assistant","uuid":"u1","timestamp":"2026-06-01T10:00:00Z",
            "message":{"model":"first","id":"a","content":"plan","usage":{"input_tokens":0,"output_tokens":0}}}),
        close.clone(),
        close,
    ]);
    assert_eq!(parsed.usage_events.len(), 2);
    assert_eq!(parsed.usage_events[0].model, "first");
    assert_eq!(parsed.usage_events[1].model, "second");
    assert_eq!(parsed.messages.len(), 3);
    assert_eq!(
        crate::provider::LoadedSession::from_parsed(parsed).token_totals,
        crate::models::TokenTotals::default()
    );
}

#[test]
fn partial_tail_and_full_parse_keep_only_recorded_tokens() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let mut rows = vec![r#"{"type":"user","message":{"content":"previous turn"}}"#; 70];
    rows.push(r#"{"type":"assistant","message":{"id":"a","model":"demo","content":"answer","usage":{"input_tokens":0,"output_tokens":0}},"timestamp":"2026-06-01T10:00:01Z"}"#);
    rows.push(r#"{"type":"assistant","message":{"id":"b","model":"demo","content":"next","usage":{"input_tokens":123,"output_tokens":4}},"timestamp":"2026-06-01T10:00:02Z"}"#);
    fs::write(&file, rows.join("\n")).unwrap();
    let tail = parse_session_tail_for(&file, 2, TranscriptFormat::Qoder).unwrap();
    assert!(tail.messages[0].token_usage.is_none());
    assert_eq!(
        tail.messages[1].token_usage.as_ref().unwrap().input_tokens,
        123
    );
    let full = parse_session_file_for(&file, TranscriptFormat::Qoder).unwrap();
    assert_eq!(full.usage_events.len(), 2);
    assert!(full.messages[full.messages.len() - 2].token_usage.is_none());
    let totals = crate::provider::LoadedSession::from_parsed(full).token_totals;
    assert_eq!(
        (
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_read_tokens,
            totals.cache_write_tokens
        ),
        (123, 4, 0, 0)
    );
}

#[test]
fn late_blocks_keep_their_tool_identity_without_counting_a_second_call() {
    use serde_json::json;
    let late = json!({"type":"assistant","uuid":"block-b","message":{"id":"one","model":"demo",
        "content":[{"type":"tool_use","id":"read","name":"Read","input":{}}]}});
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":"check"}}),
        json!({"type":"assistant","uuid":"block-a","message":{"id":"one","model":"demo",
            "content":"checking","usage":{"input_tokens":0,"output_tokens":0}}}),
        late.clone(),
        late,
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"read","content":"result"}]}}),
    ]);
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(parsed.messages.len(), 3);
    assert_eq!(parsed.messages[2].tool_name.as_deref(), Some("Read"));
    assert_eq!(parsed.messages[2].content, "result");
}

#[test]
fn replayed_measurement_fills_in_a_zeroed_call() {
    use serde_json::json;
    let zeroed = json!({"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01Z",
        "message":{"model":"test","id":"a","content":"answer","usage":{"input_tokens":0,"output_tokens":0}}});
    let mut measured = zeroed.clone();
    measured["message"]["usage"] = json!({"input_tokens":17,"output_tokens":3});
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":"test"}}),
        zeroed,
        measured,
    ]);
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(parsed.usage_events[0].input_tokens, 17);
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(
        parsed.messages[1]
            .token_usage
            .as_ref()
            .unwrap()
            .input_tokens,
        17
    );
}

#[test]
fn an_empty_usage_object_is_not_a_zeroed_call() {
    use serde_json::json;
    let parsed = parse_rows(&[
        json!({"type":"user","message":{"content":"test"}}),
        json!({"type":"assistant","timestamp":"2026-06-01T10:00:00Z","message":{
            "model":"test","id":"a","content":"answer","usage":{}}}),
    ]);
    assert!(parsed.usage_events.is_empty());
    assert!(parsed.messages[1].token_usage.is_none());
}
