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

use sessionview_lib::models::{MessageRole, Provider};
use sessionview_lib::provider::SessionProvider;
use sessionview_lib::providers::qoder::QoderProvider;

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
            assert!(
                event.input_tokens
                    + event.output_tokens
                    + event.cache_read_input_tokens
                    + event.cache_creation_input_tokens
                    > 0,
                "usage event must represent a real model call"
            );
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
