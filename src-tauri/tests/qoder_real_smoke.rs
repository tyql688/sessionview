// Test code: clippy's allow-*-in-tests only covers `#[cfg(test)]` modules.
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Real-data smoke test for the Qoder provider.
//!
//! Run manually against a local Qoder install:
//!
//!   cargo test --test qoder_real_smoke -- --ignored
//!
//! `#[ignore]` so it never fires in normal `cargo test`. Read-only — only
//! scans the on-disk session files. Assertions are structural and the summary
//! prints aggregate counts only, never ids, paths, titles, or content.

#![cfg(test)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use sessionview_lib::models::{MessageRole, Provider};
use sessionview_lib::provider::SessionProvider;
use sessionview_lib::providers::qoder::QoderProvider;
use sha2::{Digest, Sha256};

#[test]
#[ignore = "requires a Qoder Desktop image Read"]
fn desktop_image_reads_match_the_payload_and_keep_signed_urls_private() {
    let provider = QoderProvider::new().expect("Qoder home");
    let mut reads = 0;
    for session in provider.scan_all().expect("scan_all") {
        let file = std::fs::File::open(&session.meta.source_path).expect("open transcript");
        for line in BufReader::new(file).lines() {
            let Ok(row) = serde_json::from_str::<Value>(&line.expect("read record")) else {
                continue;
            };
            if row["toolUseResult"]["type"] != "image" {
                continue;
            }
            let Some(encoded) = row["toolUseResult"]["file"]["base64"].as_str() else {
                continue;
            };
            let Some(id) = row["message"]["content"][0]["tool_use_id"].as_str() else {
                continue;
            };
            let message = session
                .messages
                .iter()
                .find(|m| {
                    m.role == MessageRole::Tool
                        && m.tool_metadata
                            .as_ref()
                            .and_then(|meta| meta.ids.get("tool_use_id"))
                            .is_some_and(|actual| actual == id)
                })
                .expect("image result must be paired to the originating tool call");
            let bytes = STANDARD.decode(encoded).expect("image bytes");
            let hash = base16ct::lower::encode_string(&Sha256::digest(bytes));
            let marker = format!("[Image: source: sessionview-image:{hash}.");
            assert!(
                message.content.contains(&marker),
                "image read must render its local bytes"
            );
            assert!(
                message
                    .tool_metadata
                    .as_ref()
                    .and_then(|meta| meta.structured.as_ref())
                    .and_then(|v| v.pointer("/file/base64"))
                    .is_none(),
                "tool metadata duplicates the binary payload"
            );
            reads += 1;
        }
        for message in &session.messages {
            assert!(
                !message
                    .content
                    .contains("[Image: source: https://statics.qoder.com/"),
                "a signed attachment URL escaped into the rendered transcript"
            );
        }
    }
    assert!(reads > 0, "this check requires a Qoder desktop image Read");
    eprintln!("Qoder desktop image payloads checked: {reads}");
}

#[test]
#[ignore = "requires a Qoder desktop session with measured compaction usage"]
fn compaction_events_match_uncached_usage_in_the_transcript() {
    let provider = QoderProvider::new().expect("Qoder home");
    let mut checked = 0;
    for session in provider.scan_all().expect("scan_all") {
        let file = std::fs::File::open(&session.meta.source_path).expect("open transcript");
        for line in BufReader::new(file).lines() {
            let row: Value = serde_json::from_str(&line.expect("read record")).expect("JSONL");
            let usage = &row["compactUsage"];
            if row["subtype"] != "compact_boundary"
                || usage["cache_read_input_tokens"] != 0
                || usage["cache_creation_input_tokens"] != 0
            {
                continue;
            }
            let id = format!("compact:{}", row["uuid"].as_str().expect("boundary id"));
            let mut matches = session
                .usage_events
                .iter()
                .filter(|e| e.usage_hash.as_ref() == Some(&id));
            let event = matches.next().expect("compaction must have an event");
            assert!(matches.next().is_none());
            assert_eq!(event.turn_count, 1);
            assert_eq!(Some(event.input_tokens), usage["input_tokens"].as_u64());
            assert_eq!(Some(event.output_tokens), usage["output_tokens"].as_u64());
            assert_eq!(
                event.cache_read_input_tokens + event.cache_creation_input_tokens,
                0
            );
            if event.input_tokens + event.output_tokens > 0 {
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "requires a measured uncached compaction");
    eprintln!("Qoder desktop compactions checked: {checked}");
}

#[test]
#[ignore = "requires Qoder Desktop text prompts"]
fn desktop_human_turns_survive_parsing_and_dialogue_extraction() {
    let provider = QoderProvider::new().expect("Qoder home");
    let mut checked = 0;
    for session in provider.scan_all().expect("scan_all") {
        let file = std::fs::File::open(&session.meta.source_path).expect("open transcript");
        for line in BufReader::new(file).lines() {
            let row: Value = serde_json::from_str(&line.expect("read record")).expect("JSONL");
            if row["type"] != "user" || row["origin"]["kind"] != "human" {
                continue;
            }
            let Some(text) = row["humanInput"]["text"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
            else {
                continue;
            };
            // For text-only turns both fields contain the same verbatim prompt.
            let content = &row["message"]["content"];
            if content.as_str() != Some(text)
                && !content.as_array().is_some_and(|blocks| matches!(blocks.as_slice(), [block] if block["type"] == "text" && block["text"] == text))
            {
                continue;
            }
            assert!(
                session
                    .messages
                    .iter()
                    .any(|m| m.role == MessageRole::User && m.content == text)
            );
            assert!(session.content_text.contains(text));
            checked += 1;
        }
    }
    assert!(checked > 0, "no text-only human turns checked");
    eprintln!("Qoder verbatim prompts checked: {checked}");
}

#[test]
#[ignore = "requires Qoder calls with zeroed counters"]
fn zeroed_desktop_calls_count_once_without_tokens() {
    let provider = QoderProvider::new().expect("Qoder home");
    let mut checked = 0;
    for session in provider.scan_all().expect("scan_all") {
        let file = std::fs::File::open(&session.meta.source_path).expect("open transcript");
        let mut calls = HashMap::new();
        for line in BufReader::new(file).lines() {
            let Ok(row) = serde_json::from_str::<Value>(&line.expect("read record")) else {
                continue;
            };
            let msg = &row["message"];
            if row["type"] != "assistant"
                || row["isApiErrorMessage"] == true
                || msg["model"] == "<synthetic>"
            {
                continue;
            }
            let Some(id) = msg["id"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let u = &msg["usage"];
            if u["input_tokens"].is_number() && u["output_tokens"].is_number() {
                let zero = u["input_tokens"] == 0
                    && u["output_tokens"] == 0
                    && u["cache_read_input_tokens"].as_u64().unwrap_or(0) == 0
                    && u["cache_creation_input_tokens"].as_u64().unwrap_or(0) == 0;
                *calls.entry(id.to_owned()).or_insert(true) &= zero;
            }
        }
        for (id, zero) in calls {
            if !zero {
                continue;
            }
            let mut events = session
                .usage_events
                .iter()
                .filter(|e| e.usage_hash.as_ref() == Some(&id));
            let event = events.next().expect("zeroed call must be counted");
            assert!(events.next().is_none());
            assert_eq!(event.turn_count, 1);
            assert_eq!(
                event.input_tokens
                    + event.output_tokens
                    + event.cache_read_input_tokens
                    + event.cache_creation_input_tokens,
                0
            );
            assert!(event.cost_usd.is_none());
            checked += 1;
        }
    }
    assert!(checked > 0, "no zeroed Qoder calls checked");
    eprintln!("Qoder calls without token counts checked: {checked}");
}

#[test]
#[ignore]
fn scan_real_qoder_projects_directory() {
    let Some(provider) = QoderProvider::new() else {
        eprintln!("skip: no home dir");
        return;
    };
    if provider.source_roots().iter().all(|root| !root.is_dir()) {
        eprintln!("skip: no Qoder projects directory");
        return;
    }

    let parsed = provider.scan_all().expect("scan_all");
    assert!(!parsed.is_empty(), "expected at least one Qoder session");

    let mut roots = 0usize;
    let mut children = 0usize;
    let mut with_tools = 0usize;
    let mut with_images = 0usize;
    let mut usage_events = 0usize;
    let mut assistant_events = 0usize;
    let mut compaction_events = 0usize;
    for session in &parsed {
        assert_eq!(session.meta.provider, Provider::Qoder);
        assert!(!session.meta.id.is_empty());
        assert_ne!(session.meta.model.as_deref(), Some("<synthetic>"));
        assert!(
            session
                .messages
                .iter()
                .all(|m| m.model.as_deref() != Some("<synthetic>"))
        );

        assert!(!session.meta.source_path.is_empty());
        assert!(
            session.meta.created_at > 0 && session.meta.updated_at >= session.meta.created_at,
            "timestamps invariant violated for a Qoder session"
        );
        assert_eq!(
            session.meta.message_count,
            session.messages.len() as u32,
            "message_count must match messages.len()"
        );
        if session.meta.is_sidechain {
            children += 1;
            assert!(
                session.meta.parent_id.is_some(),
                "sidechain Qoder session must carry a parent id"
            );
        } else {
            roots += 1;
        }
        if session
            .messages
            .iter()
            .any(|message| message.role == MessageRole::Tool)
        {
            with_tools += 1;
        }
        if session
            .messages
            .iter()
            .any(|message| message.content.contains("[Image: source:"))
        {
            with_images += 1;
        }
        for event in &session.usage_events {
            usage_events += 1;
            if event
                .usage_hash
                .as_deref()
                .is_some_and(|hash| hash.starts_with("compact:"))
            {
                compaction_events += 1;
            } else {
                assistant_events += 1;
            }
            assert!(
                !event.timestamp.is_empty(),
                "usage event must carry a timestamp for bucketing"
            );
            assert_eq!(event.turn_count, 1);
        }
        let loaded = provider
            .load_messages(&session.meta.id, &session.meta.source_path)
            .expect("load_messages must round-trip an indexed Qoder session");
        // A live session can grow between the scan and this reload
        // (append-only transcripts), so the reload never shrinks.
        assert!(
            loaded.messages.len() >= session.messages.len(),
            "load_messages round trip must keep the scanned messages"
        );
        assert!(!loaded.messages.is_empty());
    }
    assert!(roots > 0, "expected at least one root Qoder session");
    eprintln!(
        "qoder real smoke: sessions={} roots={} children={} with_tools={} with_images={} usage_events={} assistant={} compaction={}",
        parsed.len(),
        roots,
        children,
        with_tools,
        with_images,
        usage_events,
        assistant_events,
        compaction_events
    );
}
