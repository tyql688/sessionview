use super::{CodexProvider, parse_session_tail};
use crate::models::ToolResultMode;
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

#[test]
fn parse_session_surfaces_top_level_compacted_handoff_summary() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"cwd\":\"/tmp\",\"cli_version\":\"0.123.0\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"context_compacted\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"compacted\",\"payload\":{\"message\":\"Recap so far: did X and Y.\",\"replacement_history\":[]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"after compaction\"}]}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let compacted_messages: Vec<_> = parsed
        .messages
        .iter()
        .filter(|m| m.content.contains("[context_compacted]"))
        .collect();
    assert_eq!(
        compacted_messages.len(),
        1,
        "event marker must not duplicate the compacted handoff summary"
    );
    let compacted = compacted_messages.first().expect("compacted system event");
    assert!(
        compacted.content.contains("Recap so far: did X and Y."),
        "compacted handoff summary missing from {:?}",
        compacted.content
    );
}

#[test]
fn parse_session_backfills_usage_when_file_names_exactly_one_model() {
    // A subagent thread's turn_context can arrive after most of its
    // token_count events. Those events defer and bind to the file's model
    // once the scan proves it is the only one named — a late in-file fact,
    // never a fabricated default name (see
    // parse_session_skips_usage_event_with_no_resolvable_model).
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-3\",\"cwd\":\"/tmp\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":100,\"cached_input_tokens\":40,\"output_tokens\":10,\"reasoning_output_tokens\":0,\"total_tokens\":110}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:03Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.6-sol\"}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert_eq!(parsed.parse_warning_count, 0);
    assert_eq!(parsed.usage_events.len(), 1);
    let event = &parsed.usage_events[0];
    assert_eq!(event.model, "gpt-5.6-sol");
    assert_eq!(event.input_tokens, 60);
    assert_eq!(event.cache_read_input_tokens, 40);
    assert_eq!(event.output_tokens, 10);
}

#[test]
fn parse_session_skips_replay_burst_usage_in_fork_files() {
    // Fork/replay files re-dump the parent lineage's token_count events in
    // a dense burst. That usage belongs to the parent's own file; a later
    // pause separates the child session's own requests.
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-4\",\"cwd\":\"/tmp\",\"forked_from_id\":\"sess-0\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.6-sol\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"replayed\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100,\"reasoning_output_tokens\":0,\"total_tokens\":1100}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":2000,\"cached_input_tokens\":0,\"output_tokens\":200,\"reasoning_output_tokens\":0,\"total_tokens\":2200}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:05:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":50,\"cached_input_tokens\":0,\"output_tokens\":5,\"reasoning_output_tokens\":0,\"total_tokens\":55}}}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert_eq!(
        parsed.usage_events.len(),
        1,
        "replay-burst events are the parent's; got {:?}",
        parsed.usage_events
    );
    assert_eq!(parsed.usage_events[0].input_tokens, 50);
    assert_eq!(parsed.usage_events[0].output_tokens, 5);
}

#[test]
fn parse_session_skips_usage_event_with_no_resolvable_model() {
    // No turn_context, no info.model — resolved_model is None. We
    // must NOT fabricate "gpt-5"; we drop the usage event entirely.
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-2\",\"cwd\":\"/tmp\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":100,\"cached_input_tokens\":0,\"output_tokens\":10,\"reasoning_output_tokens\":0,\"total_tokens\":110}}}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert!(
        parsed.usage_events.is_empty(),
        "must NOT fabricate a model name when none resolves; got {:?}",
        parsed.usage_events
    );
    assert_eq!(parsed.parse_warning_count, 1);
    // Both paths must skip together: assistant message also gets no
    // phantom usage stamp when the model is unresolvable.
    let assistant = parsed
        .messages
        .iter()
        .find(|m| m.role == crate::models::MessageRole::Assistant)
        .expect("assistant message");
    assert!(
        assistant.token_usage.is_none(),
        "assistant must not carry usage with no resolved model; got {:?}",
        assistant.token_usage
    );
}

#[test]
fn parse_session_collects_usage_events_with_disjoint_input_and_cache() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let events = &parsed.usage_events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].model, "gpt-5.4");
    assert_eq!(events[0].input_tokens, 400);
    assert_eq!(events[0].cache_read_input_tokens, 600);
    assert_eq!(events[0].output_tokens, 50);
}

#[test]
fn parse_session_prefers_last_token_usage_when_both_last_and_total_are_present() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1700,\"cached_input_tokens\":1000,\"output_tokens\":70,\"reasoning_output_tokens\":25,\"total_tokens\":1770},\"last_token_usage\":{\"input_tokens\":700,\"cached_input_tokens\":400,\"output_tokens\":20,\"reasoning_output_tokens\":0,\"total_tokens\":720}}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let events = &parsed.usage_events;
    // E2 repeats E1's cumulative snapshot at a new timestamp. Only E1 and
    // E3 are new responses; E3 contributes its last usage, not its total.
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].input_tokens, 400);
    assert_eq!(events[0].cache_read_input_tokens, 600);
    assert_eq!(events[0].output_tokens, 50);
    assert_eq!(events[1].input_tokens, 300);
    assert_eq!(events[1].cache_read_input_tokens, 400);
    assert_eq!(events[1].output_tokens, 20);
}

#[test]
fn parse_session_file_deduplicates_repeated_snapshot_in_message_usage() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let assistant = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Assistant)
        .expect("assistant message");
    let usage = assistant.token_usage.as_ref().expect("token usage");

    assert_eq!(assistant.model.as_deref(), Some("gpt-5.4"));
    // Re-emitting the snapshot must not inflate the visible message either.
    assert_eq!(usage.input_tokens, 400);
    assert_eq!(usage.cache_read_input_tokens, 600);
    assert_eq!(usage.output_tokens, 50);
}

#[test]
fn parse_session_dedups_token_count_events_with_identical_timestamp_and_usage() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    // A and B are verbatim re-emits (same timestamp AND same usage), so B is
    // dropped. C is a distinct turn at a later timestamp.
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050},\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":50,\"reasoning_output_tokens\":25,\"total_tokens\":1050}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1700,\"cached_input_tokens\":1000,\"output_tokens\":70,\"reasoning_output_tokens\":25,\"total_tokens\":1770},\"last_token_usage\":{\"input_tokens\":700,\"cached_input_tokens\":400,\"output_tokens\":20,\"reasoning_output_tokens\":0,\"total_tokens\":720}}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let events = &parsed.usage_events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].input_tokens, 400);
    assert_eq!(events[0].cache_read_input_tokens, 600);
    assert_eq!(events[1].input_tokens, 300);
    assert_eq!(events[1].cache_read_input_tokens, 400);
}

#[test]
fn parse_session_file_counts_malformed_lines_without_aborting() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"first\"}}\n",
            "{ this is not valid json\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"second\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert_eq!(
        parsed.parse_warning_count, 1,
        "the single malformed line must be counted"
    );
    // The two well-formed user events should still produce messages.
    assert!(
        parsed.messages.len() >= 2,
        "well-formed lines must still produce messages; got {}",
        parsed.messages.len()
    );
}

#[test]
fn parse_session_file_materializes_event_only_tool_calls() {
    // Connector MCP calls, desktop patch applies, and some exec streams
    // have no response_item pair — the end event is the only on-disk
    // record, so it must become a tool message instead of a warning.
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"keep me\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"exec_command_end\",\"call_id\":\"exec_missing\",\"command\":\"echo hi\",\"stdout\":\"hi\",\"status\":\"completed\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"patch_apply_end\",\"call_id\":\"patch_missing\",\"stdout\":\"Success. Updated the following files:\\nM a.txt\\n\",\"success\":true,\"changes\":{\"a.txt\":{\"type\":\"update\",\"unified_diff\":\"-old\\n+new\\n\"}}}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"mcp_tool_call_end\",\"call_id\":\"mcp_missing\",\"invocation\":{\"server\":\"codex_apps\",\"tool\":\"github.search\",\"arguments\":{\"query\":\"x\"}},\"result\":{\"Ok\":{\"content\":[{\"type\":\"text\",\"text\":\"Action completed.\"}]}}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 0);
    let tools: Vec<_> = parsed
        .messages
        .iter()
        .filter(|message| message.role == crate::models::MessageRole::Tool)
        .collect();
    assert_eq!(tools.len(), 3);
    assert_eq!(
        tools[0]
            .tool_metadata
            .as_ref()
            .map(|metadata| metadata.canonical_name.as_str()),
        Some("Bash")
    );
    assert!(tools[1].content.contains("Success. Updated"));
    let mcp = tools[2].tool_metadata.as_ref().expect("mcp metadata");
    assert_eq!(
        mcp.mcp.as_ref().map(|mcp| mcp.tool.as_str()),
        Some("github.search")
    );
    assert_eq!(tools[2].content, "Action completed.");
}

#[test]
fn parse_session_file_handles_custom_tool_call_exec_with_part_array_output() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-07-20T03:24:05Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"status\":\"completed\",\"call_id\":\"call_1\",\"name\":\"exec\",\"input\":\"const r = await tools.exec_command({\\\"cmd\\\":\\\"echo hi\\\"});\\ntext(r.output);\\n\"}}\n",
            "{\"timestamp\":\"2026-07-20T03:24:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"call_1\",\"output\":[{\"type\":\"input_text\",\"text\":\"Script completed\"},{\"type\":\"input_text\",\"text\":\"hi\"}]}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    let tool = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Tool)
        .expect("exec must produce a tool message");
    let metadata = tool.tool_metadata.as_ref().expect("metadata");
    assert_eq!(metadata.canonical_name, "CodeExecution");
    let input_detail = metadata
        .presentation
        .as_ref()
        .and_then(|presentation| presentation.input_detail.as_ref())
        .expect("plain custom-tool input must remain presentable");
    assert_eq!(input_detail.lines.len(), 1);
    assert_eq!(input_detail.lines[0].label, "raw");
    assert!(input_detail.lines[0].value.contains("tools.exec_command"));
    assert!(tool.content.contains("hi"));
}

#[test]
fn parse_session_file_keeps_image_parts_in_custom_tool_call_output() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-07-20T03:24:05Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"status\":\"completed\",\"call_id\":\"call_1\",\"name\":\"exec\",\"input\":\"screenshot\"}}\n",
            "{\"timestamp\":\"2026-07-20T03:24:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"call_1\",\"output\":[{\"type\":\"input_text\",\"text\":\"captured\"},{\"type\":\"input_image\",\"image_url\":\"/tmp/shot.png\"}]}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    let tool = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Tool)
        .expect("tool message");
    assert!(tool.content.contains("captured"));
    assert!(
        tool.content.contains("[Image: source: /tmp/shot.png]"),
        "image parts must survive as markers, got {:?}",
        tool.content
    );
}

#[test]
fn parse_session_file_marks_unknown_custom_output_parts_as_raw() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-07-20T03:24:05Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"call_id\":\"call_1\",\"name\":\"exec\",\"input\":\"future\"}}\n",
            "{\"timestamp\":\"2026-07-20T03:24:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"call_1\",\"output\":[{\"type\":\"future_content\",\"payload\":{\"keep\":true}}]}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let tool = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Tool)
        .expect("tool message");
    assert_eq!(
        tool.tool_metadata
            .as_ref()
            .and_then(|metadata| metadata.presentation.as_ref())
            .map(|presentation| presentation.result_mode),
        Some(ToolResultMode::Raw)
    );
    let raw: serde_json::Value = serde_json::from_str(&tool.content).expect("raw output array");
    assert_eq!(raw[0]["type"], "future_content");
    assert_eq!(raw[0]["payload"]["keep"], true);
}

#[test]
fn parse_session_file_keeps_json_file_text_as_output() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-07-20T03:24:05Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"result.json\\\"}\"}}\n",
            "{\"timestamp\":\"2026-07-20T03:24:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"call_1\",\"output\":\"{\\\"output\\\":\\\"file value\\\"}\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let tool = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Tool)
        .expect("tool message");
    assert_eq!(tool.content, r#"{"output":"file value"}"#);
    assert_eq!(
        tool.tool_metadata
            .as_ref()
            .and_then(|metadata| metadata.presentation.as_ref())
            .map(|presentation| presentation.result_mode),
        Some(ToolResultMode::Output)
    );
}

#[test]
fn parse_session_file_emits_tool_metadata_for_web_search_end_event() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"search docs\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"web_search_end\",\"call_id\":\"ws_123\",\"query\":\"notify kqueue\",\"action\":{\"type\":\"search\",\"query\":\"notify kqueue\"}}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let tool = parsed
        .messages
        .iter()
        .find(|message| message.tool_metadata.is_some())
        .expect("web search tool message");
    let metadata = tool.tool_metadata.as_ref().expect("tool metadata");

    assert_eq!(tool.tool_name.as_deref(), Some("WebSearch"));
    assert_eq!(tool.content, "notify kqueue");
    assert_eq!(metadata.raw_name, "web_search_call");
    assert_eq!(metadata.canonical_name, "WebSearch");
    assert_eq!(metadata.status.as_deref(), Some("success"));
    assert_eq!(metadata.summary.as_deref(), Some("notify kqueue"));
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("action"))
            .and_then(|value| value.get("query"))
            .and_then(|value| value.as_str()),
        Some("notify kqueue")
    );
}

#[test]
fn parse_session_file_merges_exec_command_end_into_existing_tool_message() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"exec_command\",\"arguments\":\"{\\\"cmd\\\":\\\"pwd\\\"}\",\"call_id\":\"exec_123\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"exec_123\",\"output\":\"{\\\"output\\\":\\\"/tmp/project\\n\\\",\\\"metadata\\\":{\\\"exit_code\\\":0,\\\"duration_seconds\\\":0.2}}\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"exec_command_end\",\"call_id\":\"exec_123\",\"process_id\":\"42\",\"turn_id\":\"turn_1\",\"command\":[\"pwd\"],\"cwd\":\"/tmp/project\",\"parsed_cmd\":[],\"source\":\"agent\",\"stdout\":\"/tmp/project\\n\",\"stderr\":\"\",\"aggregated_output\":\"/tmp/project\\n\",\"exit_code\":0,\"duration\":{\"secs\":1,\"nanos\":500000000},\"formatted_output\":\"/tmp/project\\n\",\"status\":\"completed\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let tool = parsed
        .messages
        .iter()
        .find(|message| message.tool_name.as_deref() == Some("Bash"))
        .expect("bash tool message");
    let metadata = tool.tool_metadata.as_ref().expect("tool metadata");

    assert_eq!(tool.content, "/tmp/project\n");
    assert_eq!(metadata.status.as_deref(), Some("completed"));
    assert_eq!(metadata.result_kind.as_deref(), Some("terminal_output"));
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("cwd"))
            .and_then(|value| value.as_str()),
        Some("/tmp/project")
    );
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("source"))
            .and_then(|value| value.as_str()),
        Some("agent")
    );
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("exitCode"))
            .and_then(|value| value.as_i64()),
        Some(0)
    );
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("durationSeconds"))
            .and_then(|value| value.as_f64()),
        Some(1.5)
    );
}

#[test]
fn parse_session_file_merges_patch_apply_end_into_existing_tool_message() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"status\":\"completed\",\"call_id\":\"patch_123\",\"name\":\"apply_patch\",\"input\":\"*** Begin Patch\\n*** Update File: src/file.rs\\n@@\\n-old\\n+new\\n*** End Patch\\n\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"patch_123\",\"output\":\"{\\\"output\\\":\\\"Success. Updated the following files:\\\\nM src/file.rs\\\\n\\\",\\\"metadata\\\":{\\\"exit_code\\\":0,\\\"duration_seconds\\\":0.0}}\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"patch_apply_end\",\"call_id\":\"patch_123\",\"turn_id\":\"turn_1\",\"stdout\":\"Success. Updated the following files:\\nM src/file.rs\\n\",\"stderr\":\"\",\"success\":true,\"changes\":{\"src/file.rs\":{\"type\":\"update\",\"unified_diff\":\"@@ -1 +1 @@\\n-old\\n+new\\n\",\"move_path\":null}},\"status\":\"completed\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let tool = parsed
        .messages
        .iter()
        .find(|message| message.tool_name.as_deref() == Some("Edit"))
        .expect("apply patch tool message");
    let metadata = tool.tool_metadata.as_ref().expect("tool metadata");

    assert_eq!(metadata.status.as_deref(), Some("completed"));
    assert_eq!(metadata.result_kind.as_deref(), Some("file_patch"));
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("diff"))
            .and_then(|value| value.as_str())
            .map(|value| value.contains("*** Update File: src/file.rs")),
        Some(true)
    );
    assert_eq!(
        metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("patches"))
            .and_then(|value| value.as_array())
            .and_then(|patches| patches.first())
            .and_then(|patch| patch.get("files"))
            .and_then(|value| value.as_array())
            .and_then(|files| files.first())
            .and_then(|value| value.as_str()),
        Some("src/file.rs")
    );
}

#[test]
fn parse_session_file_handles_recent_codex_events_without_base64_output() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-28T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"thread-1\",\"cwd\":\"/tmp/project\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:01Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"thread_name_updated\",\"thread_id\":\"thread-1\",\"thread_name\":\"Generated image task\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"see image\",\"local_images\":[\"data:image/png;base64,USER_IMAGE\"]}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"missing_image\",\"output\":\"[{\\\"detail\\\":\\\"original\\\",\\\"image_url\\\":\\\"data:image/png;base64,TOOL_IMAGE\\\"}]\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:03Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"image_generation_call\",\"id\":\"ig_1\",\"status\":\"generating\",\"revised_prompt\":\"make an icon\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"image_generation_end\",\"call_id\":\"ig_1\",\"status\":\"completed\",\"revised_prompt\":\"make an icon\",\"saved_path\":\"/Users/alice/.codex/generated_images/ig_1.png\",\"base64\":\"SHOULD_NOT_APPEAR\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"dynamic_tool_call_request\",\"callId\":\"dyn_1\",\"tool\":\"load_workspace_dependencies\",\"arguments\":{}}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:06Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"dynamic_tool_call_response\",\"call_id\":\"dyn_1\",\"tool\":\"load_workspace_dependencies\",\"arguments\":{},\"content_items\":[{\"type\":\"inputText\",\"text\":\"Workspace dependencies are available\"}],\"success\":true,\"error\":null,\"duration\":{\"secs\":0,\"nanos\":1000000}}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:07Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"Plan\",\"id\":\"plan_1\",\"text\":\"# Plan\\n- Do the work\"}}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:08Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"error\",\"message\":\"unexpected status 502 Bad Gateway\",\"codex_error_info\":\"other\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:09Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"turn_id\":\"turn_1\",\"reason\":\"interrupted\",\"duration_ms\":1500}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:10Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"context_compacted\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:11Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"send_input\",\"arguments\":\"{\\\"target\\\":\\\"agent-1\\\",\\\"message\\\":\\\"continue\\\"}\",\"call_id\":\"send_1\"}}\n",
            "{\"timestamp\":\"2026-04-28T10:00:12Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"collab_agent_interaction_end\",\"call_id\":\"send_1\",\"status\":\"completed\",\"receiver_thread_id\":\"agent-1\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert_eq!(parsed.meta.title, "Generated image task");
    assert!(
        !parsed
            .messages
            .iter()
            .any(|message| message.content.contains(";base64,")),
        "base64 image payloads should not be stored in message content"
    );

    let image = parsed
        .messages
        .iter()
        .find(|message| message.tool_name.as_deref() == Some("ImageGeneration"))
        .expect("image generation tool");
    assert_eq!(
        image.content,
        "[Image: source: /Users/alice/.codex/generated_images/ig_1.png]"
    );
    assert!(!image.content.contains("SHOULD_NOT_APPEAR"));
    let image_metadata = image.tool_metadata.as_ref().expect("image metadata");
    assert_eq!(image_metadata.category, "media");
    assert_eq!(image_metadata.result_kind.as_deref(), Some("image"));
    assert_eq!(
        image_metadata
            .structured
            .as_ref()
            .and_then(|value| value.get("savedPath"))
            .and_then(|value| value.as_str()),
        Some("/Users/alice/.codex/generated_images/ig_1.png")
    );

    let dynamic = parsed
        .messages
        .iter()
        .find(|message| {
            message
                .tool_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.raw_name == "load_workspace_dependencies")
        })
        .expect("dynamic tool");
    assert_eq!(dynamic.tool_name.as_deref(), Some("DynamicTool"));
    assert_eq!(dynamic.content, "Workspace dependencies are available");
    assert_eq!(
        dynamic
            .tool_metadata
            .as_ref()
            .and_then(|metadata| metadata.status.as_deref()),
        Some("success")
    );

    assert!(
        parsed.messages.iter().any(
            |message| message.role == crate::models::MessageRole::Assistant
                && message.content.starts_with("# Plan")
        ),
        "Plan item should be emitted as a visible assistant message"
    );
    for marker in ["[error]", "[turn_aborted]"] {
        assert!(
            parsed
                .messages
                .iter()
                .any(|message| message.content.contains(marker)),
            "{marker} should be visible as a system event"
        );
    }
    assert!(
        !parsed
            .messages
            .iter()
            .any(|message| message.content.contains("[context_compacted]")),
        "empty context_compacted event markers should not render without a compacted summary"
    );

    let send_input = parsed
        .messages
        .iter()
        .find(|message| {
            message
                .tool_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.raw_name == "send_input")
        })
        .expect("send_input tool");
    assert_eq!(
        send_input
            .tool_metadata
            .as_ref()
            .and_then(|metadata| metadata.status.as_deref()),
        Some("completed")
    );
    assert_eq!(
        send_input
            .tool_metadata
            .as_ref()
            .and_then(|metadata| metadata.structured.as_ref())
            .and_then(|value| value.get("receiver_thread_id"))
            .and_then(|value| value.as_str()),
        Some("agent-1")
    );
}

#[test]
fn parse_session_tail_returns_only_the_last_n_messages() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let mut content = String::new();
    // Leading turn_context so the model is non-None for the bulk
    // of the file (matches real-world Codex JSONL layout).
    content.push_str(
        "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
    );
    for i in 0..200 {
        let ts = format!("2026-04-10T10:00:{:02}Z", i % 60);
        content.push_str(&format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"msg-{i}\"}}]}}}}\n"
        ));
    }
    fs::write(&file, content).unwrap();

    let tail = parse_session_tail(&file, 20).expect("tail parse");
    assert_eq!(tail.messages.len(), 20);
    let first = tail.messages.first().expect("first").content.clone();
    let last = tail.messages.last().expect("last").content.clone();
    assert!(
        first.contains("msg-180"),
        "first tail message should be msg-180, got {first:?}"
    );
    assert!(
        last.contains("msg-199"),
        "last tail message should be msg-199, got {last:?}"
    );
}

#[test]
fn parse_session_tail_returns_full_file_when_smaller_than_window() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let mut content = String::new();
    content.push_str(
        "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.4\"}}\n",
    );
    for i in 0..5 {
        content.push_str(&format!(
            "{{\"timestamp\":\"2026-04-10T10:00:0{i}Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"only-{i}\"}}]}}}}\n"
        ));
    }
    fs::write(&file, content).unwrap();

    let tail = parse_session_tail(&file, 100).expect("tail parse");
    assert_eq!(
        tail.messages.len(),
        5,
        "tail must return all messages when the file is smaller than the requested window"
    );
}

#[test]
fn parse_session_tail_primes_usage_model_from_preceding_turn_context() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let mut lines = vec![
        r#"{"timestamp":"2026-09-03T04:36:40Z","type":"turn_context","payload":{"turn_id":"turn-test","model":"gpt-5.6-sol"}}"#.to_string(),
    ];
    for ordinal in 0..130 {
        lines.push(format!(
            r#"{{"timestamp":"2026-09-03T04:36:41Z","type":"world_state","ordinal":{ordinal},"payload":{{}}}}"#
        ));
    }
    lines.push(
        r#"{"timestamp":"2026-09-03T04:36:42Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"tail answer"}]}}"#.to_string(),
    );
    lines.push(token_usage_record_line(
        "2026-09-03T04:36:43Z",
        "tail-response",
        100,
        40,
        10,
        20,
    ));
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

    let tail = parse_session_tail(&file, 1).expect("tail parse");

    assert_eq!(tail.parse_warning_count, 0);
    assert_eq!(tail.messages.len(), 1);
    assert_eq!(tail.messages[0].model.as_deref(), Some("gpt-5.6-sol"));
    let usage = tail.messages[0]
        .token_usage
        .as_ref()
        .expect("usage attached to tail message");
    assert_eq!(usage.input_tokens, 50);
    assert_eq!(usage.cache_read_input_tokens, 40);
    assert_eq!(usage.cache_creation_input_tokens, 10);
    assert_eq!(usage.output_tokens, 20);
}

#[test]
fn parse_session_links_sub_agent_activity_to_spawn_tool_call() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"cwd\":\"/tmp\",\"cli_version\":\"0.144.0\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"spawn_agent\",\"namespace\":\"collaboration\",\"arguments\":\"{\\\"task_name\\\":\\\"audit\\\"}\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"sub_agent_activity\",\"event_id\":\"call_1\",\"agent_thread_id\":\"child-thread-1\",\"agent_path\":\"/root/audit\",\"kind\":\"started\"}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let spawn = parsed
        .messages
        .iter()
        .find(|m| {
            m.tool_metadata
                .as_ref()
                .is_some_and(|meta| meta.raw_name == "spawn_agent")
        })
        .expect("spawn tool message");
    let structured = spawn
        .tool_metadata
        .as_ref()
        .and_then(|m| m.structured.as_ref())
        .expect("structured metadata");
    assert_eq!(
        structured.get("agentId").and_then(|v| v.as_str()),
        Some("child-thread-1"),
        "agent_thread_id must surface as agentId for Open-subagent resolution"
    );
    assert_eq!(
        structured.get("agentPath").and_then(|v| v.as_str()),
        Some("/root/audit")
    );
}

#[test]
fn parse_session_merges_consecutive_agent_reasoning_into_one_thinking_block() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"cwd\":\"/tmp\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_reasoning\",\"text\":\"**Plan step one**\\n\\n<!-- -->\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_reasoning\",\"text\":\"Step two details\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:03Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"call_2\",\"name\":\"exec\",\"arguments\":\"{}\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_reasoning\",\"text\":\"After the tool\"}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let thinking: Vec<_> = parsed
        .messages
        .iter()
        .filter(|m| m.content.starts_with("[thinking]\n"))
        .collect();
    assert_eq!(
        thinking.len(),
        2,
        "tool call splits reasoning into two blocks"
    );
    assert!(
        thinking[0].content.contains("**Plan step one**")
            && thinking[0].content.contains("Step two details"),
        "consecutive sections merge: {:?}",
        thinking[0].content
    );
    assert!(
        !thinking[0].content.contains("<!-- -->"),
        "section markers stripped"
    );
    assert!(thinking[1].content.contains("After the tool"));
}

#[test]
fn parse_session_renders_inter_agent_mail_readable_part() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"cwd\":\"/tmp\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"agent_message\",\"author\":\"/root\",\"recipient\":\"/root/review\",\"content\":[{\"type\":\"input_text\",\"text\":\"Message Type: NEW_TASK\"},{\"type\":\"encrypted_content\",\"encrypted_content\":\"gAAAA-opaque\"}]}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    let mail = parsed
        .messages
        .iter()
        .find(|m| m.content.starts_with("[agent_mail]"))
        .expect("agent mail row");
    assert!(mail.content.contains("/root \u{2192} /root/review"));
    assert!(mail.content.contains("Message Type: NEW_TASK"));
    assert!(
        !mail.content.contains("gAAAA-opaque"),
        "encrypted payload stays out"
    );
}

#[test]
fn parse_session_marks_thread_rollback() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-04-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\",\"cwd\":\"/tmp\"}}\n",
            "{\"timestamp\":\"2026-04-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"thread_rolled_back\",\"num_turns\":2}}\n"
        ),
    )
    .unwrap();
    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");
    assert!(
        parsed
            .messages
            .iter()
            .any(|m| m.content.contains("[turn_aborted] rolled back 2 turn(s)")),
        "rollback marker missing"
    );
}

fn token_usage_record_line(
    timestamp: &str,
    response_id: &str,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
) -> String {
    let usage = json!({
        "input_tokens": input,
        "cached_input_tokens": cache_read,
        "cache_write_input_tokens": cache_write,
        "output_tokens": output,
        "reasoning_output_tokens": 2,
        "total_tokens": input + output,
    });
    json!({
        "timestamp": timestamp,
        "type": "token_usage_record",
        "ordinal": 4,
        "payload": {
            "thread_id": "thread-test",
            "turn_id": "turn-test",
            "session_id": "session-test",
            "root_turn_id": "root-test",
            "response_id": response_id,
            "usage": usage,
            "turn_token_usage": usage,
            "thread_token_usage": usage,
        },
    })
    .to_string()
}

#[test]
fn token_usage_record_without_legacy_event_surfaces_usage() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let record = token_usage_record_line("2026-09-03T04:36:42Z", "response-only", 100, 40, 10, 10);
    let lines = [
        r#"{"timestamp":"2026-09-03T04:36:40Z","type":"turn_context","payload":{"turn_id":"turn-test","model":"gpt-5.6-sol"}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:41Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#.to_string(),
        record,
    ];
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 0);
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(parsed.usage_events[0].input_tokens, 50);
    assert_eq!(parsed.usage_events[0].cache_read_input_tokens, 40);
    assert_eq!(parsed.usage_events[0].cache_creation_input_tokens, 10);
    assert_eq!(parsed.usage_events[0].output_tokens, 10);
    assert_eq!(
        parsed.usage_events[0].usage_hash.as_deref(),
        Some("codex-response:response-only")
    );
    let assistant = parsed
        .messages
        .iter()
        .find(|message| message.role == crate::models::MessageRole::Assistant)
        .expect("assistant message");
    let usage = assistant.token_usage.as_ref().expect("display usage");
    assert_eq!(usage.input_tokens, 50);
    assert_eq!(usage.cache_read_input_tokens, 40);
    assert_eq!(usage.cache_creation_input_tokens, 10);
    assert_eq!(usage.output_tokens, 10);
}

#[test]
fn token_usage_record_before_legacy_event_is_deduplicated() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let record = token_usage_record_line("2026-09-03T04:36:42Z", "response-before", 100, 40, 0, 10);
    let lines = [
        r#"{"timestamp":"2026-09-03T04:36:40Z","type":"turn_context","payload":{"turn_id":"turn-test","model":"gpt-5.6-sol"}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:41Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#.to_string(),
        record,
        r#"{"timestamp":"2026-09-03T04:36:43Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}"#.to_string(),
    ];
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 0);
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(parsed.usage_events[0].input_tokens, 60);
    assert_eq!(
        parsed.usage_events[0].usage_hash.as_deref(),
        Some("codex-response:response-before")
    );
}

#[test]
fn token_usage_record_after_legacy_event_with_matching_totals_enriches_existing_usage() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let record = token_usage_record_line("2026-09-03T04:36:43Z", "response-after", 100, 40, 0, 10);
    let lines = [
        r#"{"timestamp":"2026-09-03T04:36:40Z","type":"turn_context","payload":{"turn_id":"turn-test","model":"gpt-5.6-sol"}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:41Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:42Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110},"total_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}"#.to_string(),
        record,
    ];
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 0);
    assert_eq!(parsed.usage_events.len(), 1);
    assert_eq!(
        parsed.usage_events[0].usage_hash.as_deref(),
        Some("codex-response:response-after")
    );
}

#[test]
fn token_usage_record_distinct_from_legacy_event_surfaces_both_calls() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    let record = token_usage_record_line("2026-09-03T04:36:43Z", "response-distinct", 30, 10, 0, 5);
    let lines = [
        r#"{"timestamp":"2026-09-03T04:36:40Z","type":"turn_context","payload":{"turn_id":"turn-test","model":"gpt-5.6-sol"}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:41Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#.to_string(),
        r#"{"timestamp":"2026-09-03T04:36:42Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}"#.to_string(),
        record,
    ];
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 0);
    assert_eq!(parsed.usage_events.len(), 2);
    assert_eq!(
        parsed
            .usage_events
            .iter()
            .map(|event| event.input_tokens)
            .sum::<u64>(),
        80
    );
    assert_eq!(
        parsed
            .usage_events
            .iter()
            .map(|event| event.output_tokens)
            .sum::<u64>(),
        15
    );
}

#[test]
fn malformed_token_usage_record_remains_a_parse_warning() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-09-03T04:36:40Z\",\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"turn-test\",\"model\":\"gpt-5.6-sol\"}}\n",
            "{\"timestamp\":\"2026-09-03T04:36:41Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n",
            "{\"timestamp\":\"2026-09-03T04:36:42Z\",\"type\":\"token_usage_record\",\"payload\":{\"turn_id\":\"turn-test\",\"response_id\":\"response-malformed\"}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 1);
    assert!(parsed.usage_events.is_empty());
}

#[test]
fn realtime_session_boundaries_are_metadata_and_unknown_items_still_warn() {
    let mut accum = super::CodexScanAccum::new();
    for (kind, warnings) in [
        ("realtime_session_started", 0),
        ("realtime_session_closed", 0),
        ("future_realtime_item", 1),
    ] {
        let line = serde_json::from_value(json!({
            "type": "realtime_item",
            "payload": {"type": kind, "id": "item-test", "realtime_session_id": "rt-test"},
        }))
        .unwrap();
        accum.scan_line(&line, std::path::Path::new("fixture.jsonl"));
        assert_eq!(accum.parse_warning_count, warnings, "{kind}");
    }
    assert!(accum.messages.is_empty());
    assert!(accum.usage_events.is_empty());
}

#[test]
fn unknown_top_level_record_remains_a_parse_warning() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("codex.jsonl");
    fs::write(
        &file,
        concat!(
            "{\"timestamp\":\"2026-09-03T04:36:40Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"hello\"}}\n",
            "{\"timestamp\":\"2026-09-03T04:36:41Z\",\"type\":\"future_record\",\"payload\":{}}\n"
        ),
    )
    .unwrap();

    let provider = CodexProvider {
        home_dir: PathBuf::from("/tmp"),
    };
    let parsed = provider.parse_session_file(&file).expect("parsed session");

    assert_eq!(parsed.parse_warning_count, 1);
}
