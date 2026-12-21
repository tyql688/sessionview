use crate::db::Database;
use crate::models::{Message, MessageRole, Provider, SessionMeta, TokenUsage};
use crate::pricing::PricingCatalog;
use crate::provider::{
    LoadedSession, ParsedSession, ProviderError, SessionProvider, TokenStatRow, UsageEvent,
    default_compute_token_stats_from_messages,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

struct DefaultStatsProvider;

struct IncrementalCodexProvider;

impl SessionProvider for IncrementalCodexProvider {
    fn provider(&self) -> Provider {
        Provider::Codex
    }
    fn source_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        let mut message = Message::assistant("updated transcript");
        message.model = Some("gpt-5.4".into());
        message.timestamp = Some("2026-04-09T12:00:00Z".into());
        message.token_usage = token_usage(100, 50);
        let mut parsed = make_session(Some("gpt-5.4"), vec![message]);
        parsed.meta.provider = Provider::Codex;
        parsed.content_text = "updated transcript".into();
        Ok(vec![parsed])
    }
    fn scan_incremental(
        &self,
        known: &std::collections::HashMap<String, crate::provider::SourceState>,
    ) -> Result<crate::provider::ScanOutcome, ProviderError> {
        if known.contains_key("/tmp/source.jsonl") {
            Ok(crate::provider::ScanOutcome {
                parsed: Vec::new(),
                unchanged_source_paths: vec!["/tmp/source.jsonl".into()],
            })
        } else {
            Ok(crate::provider::ScanOutcome {
                parsed: self.scan_all()?,
                unchanged_source_paths: Vec::new(),
            })
        }
    }
    fn load_messages(
        &self,
        _session_id: &str,
        _source_path: &str,
    ) -> Result<LoadedSession, ProviderError> {
        Ok(LoadedSession::new(Vec::new()))
    }
}

#[test]
fn pricing_revision_reprices_unchanged_sources_and_survives_failed_refresh() {
    use crate::db::queries::UsageBucketBounds;
    use crate::pricing::{PRICING_CATALOG_JSON_KEY, PRICING_CATALOG_UPDATED_AT_KEY};
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let indexer = super::Indexer::new(
        db.clone(),
        vec![Box::new(IncrementalCodexProvider)],
        dir.path().to_path_buf(),
    );
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(indexer.reindex().unwrap(), 0);
    let rows = || {
        db.usage_by_model(&["codex".into()], UsageBucketBounds::default())
            .unwrap()
    };
    assert_eq!(rows()[0].cost_usd, 0.0);
    assert_eq!(rows()[0].estimated_turns, 0);
    db.set_meta(
        PRICING_CATALOG_JSON_KEY,
        r#"{"gpt-5.4":{"input_cost_per_token":0.01,"output_cost_per_token":0.02}}"#,
    )
    .unwrap();
    db.set_meta(PRICING_CATALOG_UPDATED_AT_KEY, "revision-1")
        .unwrap();
    // A scoped scan cannot claim that other providers have been repriced.
    assert_eq!(
        indexer
            .reindex_providers(Some(&[Provider::Pi]), false)
            .unwrap(),
        0
    );
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(rows()[0].cost_usd, 2.0);
    assert_eq!(rows()[0].estimated_turns, 1);
    assert_eq!(rows()[0].reported_turns, 0);
    assert_eq!(indexer.reindex().unwrap(), 0);
    db.set_meta(PRICING_CATALOG_UPDATED_AT_KEY, "revision-2")
        .unwrap();
    db.set_meta(PRICING_CATALOG_JSON_KEY, "invalid JSON")
        .unwrap();
    assert!(indexer.reindex().is_err());
    assert_eq!(rows()[0].cost_usd, 2.0);
    assert_eq!(
        db.get_meta("usage_pricing_revision:codex")
            .unwrap()
            .as_deref(),
        Some("1:revision-1")
    );
    db.set_meta(
        PRICING_CATALOG_JSON_KEY,
        r#"{"gpt-5.4":{"input_cost_per_token":0.02,"output_cost_per_token":0.04}}"#,
    )
    .unwrap();
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(rows()[0].cost_usd, 4.0);
    assert_eq!(rows()[0].input_tokens, 100);
    assert_eq!(rows()[0].output_tokens, 50);
}

#[test]
fn index_content_revision_refreshes_unchanged_sources_once() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let indexer = super::Indexer::new(
        db.clone(),
        vec![Box::new(IncrementalCodexProvider)],
        dir.path().to_path_buf(),
    );
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(indexer.reindex().unwrap(), 0);
    // Content stored under an older definition of what gets indexed, and a
    // compaction baseline no growth reaches: only the rewrite compacts.
    let revision_key = super::index_content_revision_key(&Provider::Codex);
    db.set_meta(&revision_key, "0").unwrap();
    let out_of_reach = i64::MAX.to_string();
    db.set_meta(crate::db::COMPACTED_PAGE_COUNT_KEY, &out_of_reach)
        .unwrap();
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(
        db.get_meta(&revision_key).unwrap().as_deref(),
        Some(crate::db::sync::INDEX_CONTENT_REVISION)
    );
    assert_ne!(
        db.get_meta(crate::db::COMPACTED_PAGE_COUNT_KEY)
            .unwrap()
            .as_deref(),
        Some(out_of_reach.as_str()),
        "a rewritten index is compacted"
    );
    assert_eq!(indexer.reindex().unwrap(), 0);
}

#[test]
fn claude_incremental_scan_counts_parent_usage_once_when_a_subagent_changes() {
    use crate::providers::claude::ClaudeProvider;

    let dir = TempDir::new().unwrap();
    check_subagent_usage(&dir, ".claude", || {
        Box::new(ClaudeProvider::with_home(dir.path().to_owned()))
    });
}

#[test]
fn mirror_incremental_scan_counts_parent_usage_once_when_a_subagent_changes() {
    use crate::providers::cc_mirror::CcMirrorProvider;

    let dir = TempDir::new().unwrap();
    check_subagent_usage(&dir, ".cc-mirror/example/config", || {
        Box::new(CcMirrorProvider::for_home(dir.path()))
    });
}

fn check_subagent_usage(
    dir: &TempDir,
    config: &str,
    provider: impl FnOnce() -> Box<dyn SessionProvider>,
) {
    use crate::db::queries::UsageBucketBounds;
    use std::fs;

    let project = dir.path().join(config).join("projects/example");
    let children = project.join("parent/subagents/workflows/workflow-a");
    fs::create_dir_all(&children).unwrap();
    let parent = project.join("parent.jsonl");
    let child = children.join("agent-example.jsonl");
    let response = |id: &str, output: u32| {
        serde_json::json!({
            "type": "assistant", "timestamp": "2026-09-01T00:00:00Z",
            "requestId": format!("request-{id}"),
            "message": {"id": id, "model": "claude-test", "content": "done",
                        "usage": {"input_tokens": 10, "output_tokens": output}}
        })
    };
    fs::write(&parent, response("shared", 50).to_string()).unwrap();
    fs::write(&child, response("shared", 2).to_string()).unwrap();
    fs::write(
        project.join("other.jsonl"),
        response("other", 5).to_string(),
    )
    .unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let provider = provider();
    let providers = [provider.provider().key().to_owned()];
    let indexer = super::Indexer::new(db.clone(), vec![provider], dir.path().to_owned());
    let totals = || {
        let rows = db
            .usage_by_model(&providers, UsageBucketBounds::default())
            .unwrap();
        (rows[0].input_tokens, rows[0].output_tokens)
    };
    assert_eq!(indexer.reindex().unwrap(), 3);
    assert_eq!(totals(), (20, 55));
    assert_eq!(indexer.reindex().unwrap(), 0);
    let detail = crate::commands::load_session_detail_for_tests(&db, "agent-example").unwrap();
    assert_eq!(detail.meta.input_tokens, 0);
    assert!(!crate::exporter::markdown::render(&detail).contains("### Token Usage"));

    fs::write(
        &child,
        format!("{}\n{}", response("shared", 2), response("own", 8)),
    )
    .unwrap();
    let live = crate::commands::load_session_detail_for_tests(&db, "agent-example").unwrap();
    assert_eq!((live.meta.input_tokens, live.meta.output_tokens), (10, 8));
    let changed = indexer.reindex().unwrap();
    assert_eq!(totals(), (30, 63));
    assert_eq!(changed, 2);
    assert_eq!(indexer.reindex().unwrap(), 0);
    let detail = crate::commands::load_session_detail_for_tests(&db, "agent-example").unwrap();
    assert_eq!(detail.meta.input_tokens, 10);

    fs::rename(parent, dir.path().join("archived.jsonl")).unwrap();
    assert_eq!(indexer.reindex().unwrap(), 1);
    assert_eq!(totals(), (30, 15));
}

#[test]
fn empty_agents_do_not_invalidate_the_parent_but_agent_titles_do() {
    use crate::providers::claude::ClaudeProvider;
    use std::fs;
    let dir = TempDir::new().unwrap();
    let project = dir.path().join(".claude/projects/example");
    let children = project.join("parent/subagents");
    fs::create_dir_all(&children).unwrap();
    let prompt = r#"{"type":"user","message":{"role":"user","content":"find usages"}}"#;
    fs::write(project.join("parent.jsonl"), prompt).unwrap();
    fs::write(children.join("agent-placeholder.jsonl"), "").unwrap();
    fs::write(children.join("agent-example.jsonl"), prompt).unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let provider = ClaudeProvider::with_home(dir.path().to_owned());
    let indexer = super::Indexer::new(db.clone(), vec![Box::new(provider)], dir.path().to_owned());
    assert_eq!(indexer.reindex().unwrap(), 2);
    assert_eq!(indexer.reindex().unwrap(), 0);
    fs::write(
        children.join("agent-example.meta.json"),
        r#"{"description":"Review files"}"#,
    )
    .unwrap();
    indexer.reindex().unwrap();
    assert_eq!(
        db.get_session("agent-example").unwrap().unwrap().title,
        "Review files"
    );
    assert_eq!(indexer.reindex().unwrap(), 0);
}

#[test]
fn codex_parser_revision_refreshes_unchanged_sources_once() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let mut old = make_session(Some("gpt-5.4"), Vec::new());
    old.meta.provider = Provider::Codex;
    db.sync_provider_snapshot(&Provider::Codex, &[old], false, &[])
        .unwrap();
    let revision_key = super::parser_revision_key(&Provider::Codex);
    db.set_meta(&revision_key, "1").unwrap();
    let indexer = super::Indexer::new(
        db.clone(),
        vec![Box::new(IncrementalCodexProvider)],
        dir.path().to_path_buf(),
    );
    assert_eq!(
        indexer
            .reindex_providers(Some(&[Provider::Codex]), false)
            .unwrap(),
        1
    );
    assert_eq!(db.list_sessions().unwrap()[0].message_count, 1);
    assert_eq!(
        db.get_meta(&revision_key).unwrap().as_deref(),
        Provider::Codex.descriptor().parser_revision()
    );
    assert_eq!(
        indexer
            .reindex_providers(Some(&[Provider::Codex]), false)
            .unwrap(),
        0
    );
}

impl SessionProvider for DefaultStatsProvider {
    fn provider(&self) -> Provider {
        Provider::Claude
    }

    fn source_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        Ok(Vec::new())
    }

    fn load_messages(
        &self,
        _session_id: &str,
        _source_path: &str,
    ) -> Result<LoadedSession, ProviderError> {
        Ok(LoadedSession::new(Vec::new()))
    }
}

/// Drives the default per-message aggregation path that all
/// non-Codex providers use through the trait. Tests stay focused on
/// the dedup/timestamp/model logic without dragging in a real
/// provider runtime.
fn compute_token_stats(parsed: &ParsedSession) -> Vec<TokenStatRow> {
    default_compute_token_stats_from_messages(parsed, None, None)
}

fn compute_token_stats_with_catalog_dedup(
    parsed: &ParsedSession,
    pricing_catalog: Option<&PricingCatalog>,
    seen_hashes: &mut HashSet<String>,
) -> Vec<TokenStatRow> {
    default_compute_token_stats_from_messages(parsed, pricing_catalog, Some(seen_hashes))
}

fn make_session(meta_model: Option<&str>, messages: Vec<Message>) -> ParsedSession {
    ParsedSession {
        embedded_images: Default::default(),
        meta: SessionMeta {
            id: "session-1".into(),
            provider: Provider::Claude,
            title: "Test".into(),
            project_path: "/tmp/project".into(),
            project_name: "project".into(),
            created_at: 1_775_635_200,
            updated_at: 1_775_635_200,
            message_count: messages.len() as u32,
            file_size_bytes: 0,
            source_path: "/tmp/source.jsonl".into(),
            is_sidechain: false,
            variant_name: None,
            model: meta_model.map(str::to_string),
            cc_version: None,
            git_branch: None,
            parent_id: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
        messages,
        content_text: String::new(),
        parse_warning_count: 0,
        child_session_ids: Vec::new(),
        usage_events: Vec::new(),
        source_mtime: 0,
    }
}

fn token_usage(input: u32, output: u32) -> Option<TokenUsage> {
    Some(TokenUsage {
        cache_creation_1h_input_tokens: 0,
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    })
}

fn usage_message(hash: &str) -> Message {
    Message {
        role: MessageRole::Assistant,
        message_kind: None,
        content: String::new(),
        timestamp: Some("2026-04-09T12:00:00Z".into()),
        tool_name: None,
        tool_input: None,
        token_usage: token_usage(100, 50),
        model: Some("claude-opus-4-6".into()),
        usage_hash: Some(hash.into()),
        tool_metadata: None,
    }
}

fn tree_session(session_id: &str, updated_at: i64, created_at: i64) -> ParsedSession {
    let mut parsed = make_session(None, Vec::new());
    parsed.meta.id = session_id.into();
    parsed.meta.title = session_id.into();
    parsed.meta.created_at = created_at;
    parsed.meta.updated_at = updated_at;
    parsed.meta.message_count = 0;
    parsed.meta.source_path = format!("/tmp/{session_id}.jsonl");
    parsed
}

#[test]
fn build_tree_preserves_session_child_and_orphan_order() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());

    let parent_new = tree_session("parent-new", 300, 100);
    let parent_old = tree_session("parent-old", 200, 90);

    let mut child_late = tree_session("child-late", 500, 30);
    child_late.meta.parent_id = Some(parent_new.meta.id.clone());
    child_late.meta.is_sidechain = true;

    let mut orphan = tree_session("orphan", 250, 20);
    orphan.meta.parent_id = Some("missing-parent".into());
    orphan.meta.is_sidechain = true;

    let mut child_early = tree_session("child-early", 100, 10);
    child_early.meta.parent_id = Some(parent_new.meta.id.clone());
    child_early.meta.is_sidechain = true;

    db.sync_provider_snapshot(
        &Provider::Claude,
        &[child_late, parent_old, orphan, child_early, parent_new],
        true,
        &[],
    )
    .unwrap();

    let indexer = super::Indexer::new(db, Vec::new(), dir.path().join("data"));
    let tree = indexer.build_tree().unwrap();
    let project_node = &tree[0].children[0];
    let session_ids: Vec<&str> = project_node
        .children
        .iter()
        .map(|node| node.id.as_str())
        .collect();

    assert_eq!(session_ids, vec!["parent-new", "parent-old", "orphan"]);

    let parent_new_node = &project_node.children[0];
    let child_ids: Vec<&str> = parent_new_node
        .children
        .iter()
        .map(|node| node.id.as_str())
        .collect();

    assert_eq!(child_ids, vec!["child-early", "child-late"]);
    assert!(
        parent_new_node
            .children
            .iter()
            .all(|child| child.is_sidechain)
    );
    assert!(project_node.children[2].is_sidechain);
    assert_eq!(project_node.count, 3);
}

#[test]
fn epoch_millis_rejects_times_before_unix_epoch() {
    let error = super::epoch_millis(std::time::UNIX_EPOCH - std::time::Duration::from_millis(1))
        .expect_err("pre-epoch time must be an explicit error");

    assert!(error.to_string().contains("system clock is before"));
}

#[test]
fn build_token_stats_batch_processes_parents_before_children_for_dedup() {
    let mut parent = make_session(Some("claude-opus-4-6"), vec![usage_message("usage-1")]);
    parent.meta.id = "parent".into();
    let mut child = make_session(Some("claude-opus-4-6"), vec![usage_message("usage-1")]);
    child.meta.id = "child".into();
    child.meta.parent_id = Some(parent.meta.id.clone());
    child.meta.is_sidechain = true;

    let provider = DefaultStatsProvider;
    let batch = super::build_token_stats_batch(&provider, &[child, parent], None);

    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].0, "parent");
    assert_eq!(batch[0].1.len(), 1);
    assert_eq!(batch[1].0, "child");
    assert!(batch[1].1.is_empty());
}

#[test]
fn compute_token_stats_skips_usage_without_message_model() {
    let parsed = make_session(
        Some("claude-opus-4-6"),
        vec![Message {
            role: MessageRole::Assistant,
            message_kind: None,
            content: String::new(),
            timestamp: Some("2026-04-09T12:00:00Z".into()),
            tool_name: None,
            tool_input: None,
            token_usage: token_usage(100, 50),
            model: None,
            usage_hash: None,
            tool_metadata: None,
        }],
    );

    let rows = compute_token_stats(&parsed);
    assert!(rows.is_empty());
}

#[test]
fn compute_token_stats_skips_usage_without_message_timestamp() {
    let parsed = make_session(
        Some("gpt-5.4"),
        vec![Message {
            role: MessageRole::Assistant,
            message_kind: None,
            content: String::new(),
            timestamp: None,
            tool_name: None,
            tool_input: None,
            token_usage: token_usage(25, 10),
            model: None,
            usage_hash: None,
            tool_metadata: None,
        }],
    );

    let rows = compute_token_stats(&parsed);
    assert!(rows.is_empty());
}

#[test]
fn compute_token_stats_skips_tool_usage_without_explicit_message_model() {
    let parsed = make_session(
        Some("claude-haiku-4-5-20251001"),
        vec![
            Message {
                role: MessageRole::Assistant,
                message_kind: None,
                content: String::new(),
                timestamp: Some("2026-04-09T12:00:00Z".into()),
                tool_name: None,
                tool_input: None,
                token_usage: None,
                model: Some("claude-opus-4-6".into()),
                usage_hash: None,
                tool_metadata: None,
            },
            Message {
                role: MessageRole::Tool,
                message_kind: None,
                content: String::new(),
                timestamp: Some("2026-04-09T12:00:01Z".into()),
                tool_name: Some("Bash".into()),
                tool_input: None,
                token_usage: token_usage(100, 50),
                model: None,
                usage_hash: None,
                tool_metadata: None,
            },
        ],
    );

    let rows = compute_token_stats(&parsed);
    assert!(rows.is_empty());
}

#[test]
fn compute_token_stats_groups_into_utc_buckets() {
    let ts = "2026-04-08T16:37:00Z";
    let expected_bucket = crate::provider::timestamp_to_bucket(ts).unwrap();

    let parsed = make_session(
        Some("claude-opus-4-6"),
        vec![Message {
            role: MessageRole::Assistant,
            message_kind: None,
            content: String::new(),
            timestamp: Some(ts.into()),
            tool_name: None,
            tool_input: None,
            token_usage: token_usage(10, 5),
            model: Some("claude-opus-4-6".into()),
            usage_hash: None,
            tool_metadata: None,
        }],
    );

    let rows = compute_token_stats(&parsed);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].bucket, expected_bucket);
}

#[test]
fn compute_token_stats_dedups_same_usage_hash_across_sessions() {
    let make_message = || Message {
        role: MessageRole::Assistant,
        message_kind: None,
        content: String::new(),
        timestamp: Some("2026-04-09T12:00:00Z".into()),
        tool_name: None,
        tool_input: None,
        token_usage: token_usage(100, 50),
        model: Some("claude-opus-4-6".into()),
        usage_hash: Some("msg-1:req-1".into()),
        tool_metadata: None,
    };

    let first = make_session(Some("claude-opus-4-6"), vec![make_message()]);
    let second = make_session(Some("claude-opus-4-6"), vec![make_message()]);
    let mut seen_hashes = HashSet::new();

    let first_rows = compute_token_stats_with_catalog_dedup(&first, None, &mut seen_hashes);
    let second_rows = compute_token_stats_with_catalog_dedup(&second, None, &mut seen_hashes);

    assert_eq!(first_rows.len(), 1);
    assert!(second_rows.is_empty());
}

#[test]
fn usage_events_dedup_same_hash_across_sessions() {
    let make_session_with_event = || {
        let mut parsed = make_session(None, Vec::new());
        parsed.usage_events.push(UsageEvent {
            timestamp: "2026-04-09T12:00:00Z".into(),
            model: "gpt-5.4".into(),
            turn_count: 1,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_input_tokens: 25,
            cache_creation_input_tokens: 0,
            usage_hash: Some("shared-call".into()),
            codex_service_tier: None,
            cost_is_estimate: false,
            cost_usd: None,
        });
        parsed
    };
    let mut seen_hashes = HashSet::new();

    let first = DefaultStatsProvider.compute_token_stats(
        &make_session_with_event(),
        None,
        Some(&mut seen_hashes),
    );
    let second = DefaultStatsProvider.compute_token_stats(
        &make_session_with_event(),
        None,
        Some(&mut seen_hashes),
    );

    assert_eq!(first.len(), 1);
    assert_eq!(first[0].input_tokens, 100);
    assert_eq!(first[0].cache_read_tokens, 25);
    assert!(second.is_empty());
}

#[test]
fn compute_token_stats_keeps_max_cumulative_usage_per_hash() {
    // Claude Code streams cumulative usage: the JSONL lines of one API
    // call share a messageId:requestId and output_tokens grows line
    // over line. Counting the first line undercounts the call; the
    // largest entry is its final total.
    let make_message = |output: u32| Message {
        role: MessageRole::Assistant,
        message_kind: None,
        content: String::new(),
        timestamp: Some("2026-06-07T12:00:00Z".into()),
        tool_name: None,
        tool_input: None,
        token_usage: token_usage(100, output),
        model: Some("claude-opus-4-8".into()),
        usage_hash: Some("msg-1:req-1".into()),
        tool_metadata: None,
    };

    let parsed = make_session(
        Some("claude-opus-4-8"),
        vec![make_message(5), make_message(480), make_message(60)],
    );

    let rows = compute_token_stats(&parsed);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turn_count, 1);
    assert_eq!(rows[0].input_tokens, 100);
    assert_eq!(rows[0].output_tokens, 480);
}

#[test]
fn compute_token_stats_skips_synthetic_model() {
    // Claude emits usage entries with model="<synthetic>" as internal
    // placeholders (continuation stubs, retry shells, etc.). They
    // don't represent real API calls and must be excluded from aggregates.
    let parsed = make_session(
        Some("<synthetic>"),
        vec![Message {
            role: MessageRole::Assistant,
            message_kind: None,
            content: String::new(),
            timestamp: Some("2026-04-09T12:00:00Z".into()),
            tool_name: None,
            tool_input: None,
            token_usage: token_usage(500, 200),
            model: Some("<synthetic>".into()),
            usage_hash: Some("msg-x:req-x".into()),
            tool_metadata: None,
        }],
    );

    let rows = compute_token_stats(&parsed);
    assert!(
        rows.is_empty(),
        "<synthetic> entries must not contribute to token stats"
    );
}

#[test]
fn session_subtree_nests_multi_level_subagents() {
    use crate::indexer::build_session_subtree;
    use std::collections::HashMap;

    let mk = |id: &str, parent: Option<&str>, created: i64| SessionMeta {
        id: id.into(),
        provider: Provider::Codex,
        title: id.into(),
        project_path: "/tmp/project".into(),
        project_name: "project".into(),
        created_at: created,
        updated_at: created,
        message_count: 0,
        file_size_bytes: 0,
        source_path: format!("/tmp/{id}.jsonl"),
        is_sidechain: parent.is_some(),
        variant_name: None,
        model: None,
        cc_version: None,
        git_branch: None,
        parent_id: parent.map(str::to_string),
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    };

    let root = mk("root", None, 1);
    let child = mk("child", Some("root"), 2);
    let grandchild = mk("grandchild", Some("child"), 3);

    let mut children_by_parent: HashMap<&str, Vec<&SessionMeta>> = HashMap::new();
    children_by_parent.insert("root", vec![&child]);
    children_by_parent.insert("child", vec![&grandchild]);

    let tree = build_session_subtree(&root, &mut children_by_parent, &Provider::Codex, false);
    assert_eq!(tree.children.len(), 1, "depth-1 subagent under root");
    assert_eq!(tree.children[0].id, "child");
    assert_eq!(
        tree.children[0].children.len(),
        1,
        "depth-2 subagent must nest under its spawning agent, not flatten"
    );
    assert_eq!(tree.children[0].children[0].id, "grandchild");
    assert!(tree.children[0].children[0].is_sidechain);
    assert!(children_by_parent.is_empty(), "all children consumed");
}
