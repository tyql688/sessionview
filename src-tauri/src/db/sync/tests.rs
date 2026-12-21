use super::{Database, SessionMeta, TokenStatRow};
use crate::models::Provider;
use crate::provider::ParsedSession;
use tempfile::TempDir;

#[test]
fn cost_coverage_migration_preserves_existing_usage_and_favorites() {
    let dir = TempDir::new().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.with_transaction(|conn| {
            conn.execute_batch("ALTER TABLE session_token_stats DROP COLUMN estimated_turns;
                ALTER TABLE session_token_stats DROP COLUMN reported_turns;
                INSERT INTO sessions (id, provider, title, input_tokens) VALUES ('example', 'claude', 'Custom title', 100);
                INSERT INTO favorites (session_id, added_at) VALUES ('example', 1);
                INSERT INTO session_token_stats (session_id, bucket, model, turn_count, input_tokens, cost_usd) VALUES ('example', 0, 'example-model', 1, 100, 0.42);")
        }).unwrap();
    }
    let db = Database::open(dir.path()).unwrap();
    let row = db
        .usage_by_model(
            &["claude".into()],
            crate::db::queries::UsageBucketBounds::default(),
        )
        .unwrap()
        .remove(0);
    assert_eq!(row.cost_usd, 0.42);
    assert_eq!(row.input_tokens, 100);
    assert_eq!(row.estimated_turns + row.reported_turns, 0);
    db.with_transaction(|conn| {
        let title: String =
            conn.query_row("SELECT title FROM sessions WHERE id='example'", [], |r| {
                r.get(0)
            })?;
        let favorites: i64 = conn.query_row("SELECT COUNT(*) FROM favorites", [], |r| r.get(0))?;
        assert_eq!(title, "Custom title");
        assert_eq!(favorites, 1);
        Ok(())
    })
    .unwrap();
}

fn sample_meta(session_id: &str) -> SessionMeta {
    SessionMeta {
        id: session_id.to_string(),
        provider: Provider::Claude,
        title: "Test".into(),
        project_path: "/tmp/project".into(),
        project_name: "project".into(),
        created_at: 1_775_635_200,
        updated_at: 1_775_635_200,
        message_count: 1,
        file_size_bytes: 0,
        source_path: "/tmp/source.jsonl".into(),
        is_sidechain: false,
        variant_name: None,
        model: Some("claude-opus-4-6".into()),
        cc_version: None,
        git_branch: None,
        parent_id: None,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    }
}

#[test]
fn provider_snapshot_delete_guard_protects_empty_non_aggressive_scan() {
    assert!(!super::should_delete_provider_snapshot(
        &Provider::Claude,
        false,
        100,
        0,
        0,
    ));
}

#[test]
fn provider_snapshot_delete_guard_allows_empty_aggressive_scan() {
    assert!(super::should_delete_provider_snapshot(
        &Provider::Claude,
        true,
        100,
        0,
        0,
    ));
}

#[test]
fn provider_snapshot_delete_guard_counts_preserved_sources_as_alive() {
    assert!(super::should_delete_provider_snapshot(
        &Provider::Claude,
        false,
        100,
        0,
        75,
    ));
    assert!(!super::should_delete_provider_snapshot(
        &Provider::Claude,
        false,
        100,
        0,
        50,
    ));
}

#[test]
fn replace_token_stats_clears_existing_rows_when_empty() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let meta = sample_meta("session-1");
    db.sync_provider_snapshot(
        &Provider::Claude,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    db.replace_token_stats(
        &meta.id,
        &[TokenStatRow {
            bucket: crate::provider::timestamp_to_bucket("2026-04-09").unwrap(),
            model: "claude-opus-4-6".into(),
            turn_count: 1,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd: 0.01,
            ..Default::default()
        }],
    )
    .unwrap();

    db.replace_token_stats(&meta.id, &[]).unwrap();

    let conn = db.lock_read().unwrap();
    let count: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_token_stats WHERE session_id = ?1",
            [meta.id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn provider_snapshot_rolls_back_when_token_stats_fail() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    db.with_transaction(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER reject_token_stats
             BEFORE INSERT ON session_token_stats
             BEGIN
                 SELECT RAISE(ABORT, 'rejected token stats');
             END;",
        )
    })
    .unwrap();

    let meta = sample_meta("session-atomic");
    let parsed = ParsedSession {
        embedded_images: Default::default(),
        meta: meta.clone(),
        messages: Vec::new(),
        content_text: String::new(),
        parse_warning_count: 0,
        child_session_ids: Vec::new(),
        usage_events: Vec::new(),
        source_mtime: 42,
    };
    let stats = [TokenStatRow {
        bucket: crate::provider::timestamp_to_bucket("2026-07-19").unwrap(),
        model: "claude-opus-4-6".into(),
        turn_count: 1,
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_usd: 0.01,
        ..Default::default()
    }];
    let batch = [(meta.id.as_str(), &stats[..])];

    assert!(db
        .sync_provider_snapshot_with_token_stats(&Provider::Claude, &[parsed], true, &[], &batch,)
        .is_err());
    assert!(db.get_session(&meta.id).unwrap().is_none());
}

#[test]
fn transaction_commit_failure_rolls_back_connection() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    {
        let conn = db.lock_write().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE deferred_parent (id INTEGER PRIMARY KEY);
             CREATE TABLE deferred_child (
                parent_id INTEGER REFERENCES deferred_parent(id)
                    DEFERRABLE INITIALLY DEFERRED
             );",
        )
        .unwrap();
    }

    assert!(
        db.with_transaction(|conn| {
            conn.execute("INSERT INTO deferred_child VALUES (1)", [])?;
            Ok(())
        })
        .is_err()
    );

    db.with_transaction(|conn| {
        conn.execute("INSERT INTO deferred_parent VALUES (1)", [])?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn clear_usage_stats_preserves_sessions() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let meta = sample_meta("session-2");
    db.sync_provider_snapshot(
        &Provider::Claude,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();
    db.replace_token_stats(
        &meta.id,
        &[TokenStatRow {
            bucket: crate::provider::timestamp_to_bucket("2026-04-10").unwrap(),
            model: "claude-opus-4-6".into(),
            turn_count: 1,
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd: 0.001,
            ..Default::default()
        }],
    )
    .unwrap();

    db.clear_usage_stats().unwrap();

    assert!(db.get_session(&meta.id).unwrap().is_some());
    let conn = db.lock_read().unwrap();
    let usage_rows: u64 = conn
        .query_row("SELECT COUNT(*) FROM session_token_stats", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(usage_rows, 0);
}

#[test]
fn clear_usage_stats_resets_source_mtime_so_next_scan_reparses() {
    // Regression: `clear_usage_stats` used to leave `sessions.source_mtime`
    // intact. The next `Indexer::reindex` would then call
    // `scan_incremental(&known)`, every file's `(size, mtime)` would still
    // match the snapshot, and `partition_files_by_freshness` would route
    // them all into `unchanged_source_paths` — skipping the parse pass
    // that rewrites `session_token_stats`. Result: all token stats
    // permanently zero until the user manually edited every transcript.
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let meta = sample_meta("session-mtime");
    db.sync_provider_snapshot(
        &Provider::Claude,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 1_775_635_200,
        }],
        true,
        &[],
    )
    .unwrap();

    let known_before = db
        .source_states_for_provider(Provider::Claude.key())
        .unwrap();
    assert_eq!(
        known_before.get(&meta.source_path).map(|s| s.mtime),
        Some(1_775_635_200),
        "precondition: sync recorded the source mtime",
    );

    db.clear_usage_stats().unwrap();

    let known_after = db
        .source_states_for_provider(Provider::Claude.key())
        .unwrap();
    assert_eq!(
        known_after.get(&meta.source_path).map(|s| s.mtime),
        Some(0),
        "clear_usage_stats must invalidate the freshness snapshot \
         so scan_incremental reparses every file",
    );
}

#[test]
fn child_session_counts_returns_counts_for_requested_parents() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let parent_a = sample_meta("parent-a");
    let parent_b = sample_meta("parent-b");
    let mut child_a1 = sample_meta("child-a-1");
    child_a1.parent_id = Some(parent_a.id.clone());
    child_a1.is_sidechain = true;
    let mut child_a2 = sample_meta("child-a-2");
    child_a2.parent_id = Some(parent_a.id.clone());
    child_a2.is_sidechain = true;
    let mut child_b1 = sample_meta("child-b-1");
    child_b1.parent_id = Some(parent_b.id.clone());
    child_b1.is_sidechain = true;

    let parsed = [
        parent_a.clone(),
        parent_b.clone(),
        child_a1,
        child_a2,
        child_b1,
    ]
    .into_iter()
    .map(|meta| ParsedSession {
        embedded_images: Default::default(),
        meta,
        messages: Vec::new(),
        content_text: String::new(),
        parse_warning_count: 0,
        child_session_ids: Vec::new(),
        usage_events: Vec::new(),
        source_mtime: 0,
    })
    .collect::<Vec<_>>();
    db.sync_provider_snapshot(&Provider::Claude, &parsed, true, &[])
        .unwrap();

    let counts = db
        .child_session_counts(&[parent_a.id.clone(), parent_b.id.clone()])
        .unwrap();
    assert_eq!(counts.get(&parent_a.id), Some(&2));
    assert_eq!(counts.get(&parent_b.id), Some(&1));
}

#[test]
fn parent_backfills_child_when_parser_declares_child_ids() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();

    let child_id = "22222222-2222-4222-a222-222222222222";
    let parent_id = "11111111-1111-4111-a111-111111111111";

    // 1. Child indexed first with no parent / Unknown project.
    let mut child_meta = sample_meta(child_id);
    child_meta.project_path = String::new();
    child_meta.project_name = "Unknown Project".into();
    child_meta.parent_id = None;
    child_meta.is_sidechain = false;

    db.sync_provider_snapshot(
        &Provider::Antigravity,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: child_meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded_child = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded_child.parent_id, None);
    assert!(!loaded_child.is_sidechain);
    assert_eq!(loaded_child.project_name, "Unknown Project");

    // 2. Parent indexed with explicit child id list (the antigravity parser
    //    populates this from INVOKE_SUBAGENT step content). The child row
    //    must be back-filled with parent_id + inherited project metadata.
    let mut parent_meta = sample_meta(parent_id);
    parent_meta.project_path = "/tmp/sessionview".into();
    parent_meta.project_name = "sessionview".into();

    db.sync_provider_snapshot(
        &Provider::Antigravity,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: parent_meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: vec![child_id.to_string()],
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded_child_after = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded_child_after.parent_id, Some(parent_id.to_string()));
    assert!(loaded_child_after.is_sidechain);
    assert_eq!(loaded_child_after.project_path, "/tmp/sessionview");
    assert_eq!(loaded_child_after.project_name, "sessionview");

    // 3. A later incremental sync of the child (no parent info) must not
    //    clobber parent_id / is_sidechain / project metadata.
    db.sync_provider_snapshot(
        &Provider::Antigravity,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: child_meta.clone(),
            messages: Vec::new(),
            content_text: "Child updated content".into(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded_child_final = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded_child_final.parent_id, Some(parent_id.to_string()));
    assert!(loaded_child_final.is_sidechain);
    assert_eq!(loaded_child_final.project_path, "/tmp/sessionview");
    assert_eq!(loaded_child_final.project_name, "sessionview");
}

#[test]
fn pi_upsert_clears_stale_parent_when_parser_no_longer_resolves_it() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();

    let child_id = "22222222-2222-4222-a222-222222222222";
    let parent_id = "11111111-1111-4111-a111-111111111111";

    let mut child_meta = sample_meta(child_id);
    child_meta.provider = Provider::Pi;
    child_meta.parent_id = Some(parent_id.to_string());
    child_meta.is_sidechain = true;

    db.sync_provider_snapshot(
        &Provider::Pi,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: child_meta.clone(),
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded_child = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded_child.parent_id, Some(parent_id.to_string()));
    assert!(loaded_child.is_sidechain);

    child_meta.parent_id = None;
    child_meta.is_sidechain = false;

    db.sync_provider_snapshot(
        &Provider::Pi,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: child_meta,
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded_child_after = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded_child_after.parent_id, None);
    assert!(!loaded_child_after.is_sidechain);
}

#[test]
fn upsert_does_not_relink_when_child_already_has_parent() {
    // Regression guard: random UUIDs that happen to match an existing
    // session id must NOT steal it away from its real parent.
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();

    let child_id = "22222222-2222-4222-a222-222222222222";
    let true_parent = "11111111-1111-4111-a111-111111111111";
    let other = "44444444-4444-4444-a444-444444444444";

    // Real parent claims the child.
    let mut child_meta = sample_meta(child_id);
    child_meta.parent_id = Some(true_parent.into());
    child_meta.is_sidechain = true;
    let mut true_parent_meta = sample_meta(true_parent);
    true_parent_meta.project_path = "/tmp/real".into();
    true_parent_meta.project_name = "real".into();

    db.sync_provider_snapshot(
        &Provider::Antigravity,
        &[
            ParsedSession {
                embedded_images: Default::default(),
                meta: child_meta,
                messages: Vec::new(),
                content_text: String::new(),
                parse_warning_count: 0,
                child_session_ids: Vec::new(),
                usage_events: Vec::new(),
                source_mtime: 0,
            },
            ParsedSession {
                embedded_images: Default::default(),
                meta: true_parent_meta,
                messages: Vec::new(),
                content_text: String::new(),
                parse_warning_count: 0,
                child_session_ids: vec![child_id.into()],
                usage_events: Vec::new(),
                source_mtime: 0,
            },
        ],
        true,
        &[],
    )
    .unwrap();

    // An unrelated session that happens to mention the child id (e.g. a
    // long-running session whose transcript copy-pasted that uuid) must
    // not be allowed to override the existing parent.
    let other_meta = sample_meta(other);
    db.sync_provider_snapshot(
        &Provider::Antigravity,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: other_meta,
            messages: Vec::new(),
            content_text: String::new(),
            parse_warning_count: 0,
            child_session_ids: vec![child_id.into()],
            usage_events: Vec::new(),
            source_mtime: 0,
        }],
        true,
        &[],
    )
    .unwrap();

    let loaded = db.get_session(child_id).unwrap().unwrap();
    assert_eq!(loaded.parent_id, Some(true_parent.to_string()));
}

fn indexable_msg(
    role: crate::models::MessageRole,
    content: &str,
    tool_name: Option<&str>,
    tool_input: Option<&str>,
) -> crate::models::Message {
    crate::models::Message {
        tool_name: tool_name.map(str::to_string),
        tool_input: tool_input.map(str::to_string),
        ..crate::models::Message::new(role, content)
    }
}

#[test]
fn indexable_content_indexes_only_dialogue() {
    use crate::models::MessageRole;

    let messages = vec![
        indexable_msg(MessageRole::User, "用户问题", None, None),
        indexable_msg(MessageRole::Assistant, "助手回复", None, None),
        indexable_msg(
            MessageRole::Tool,
            "工具输出里有中文命中",
            Some("Bash"),
            Some(r#"{"command":"grep 配置 src/"}"#),
        ),
        indexable_msg(
            MessageRole::System,
            "[thinking]\n模型在思考问题",
            None,
            None,
        ),
        indexable_msg(MessageRole::System, "普通系统消息不索引", None, None),
    ];

    assert_eq!(
        super::indexable_content_text(&messages, "fallback"),
        "用户问题\n助手回复"
    );
}

#[test]
fn indexable_content_preserves_exact_part_separators_and_whitespace() {
    use crate::models::MessageRole;

    let messages = vec![
        indexable_msg(MessageRole::User, " user ", None, None),
        indexable_msg(MessageRole::Tool, "  result  ", Some("Bash"), Some(" cmd ")),
        indexable_msg(MessageRole::Assistant, " answer ", None, None),
    ];

    assert_eq!(
        super::indexable_content_text(&messages, "fallback"),
        " user \n answer "
    );
}

#[test]
fn indexable_content_never_falls_back_when_messages_carry_text() {
    use crate::models::MessageRole;

    // Providers that join every message into their content_text would carry
    // tool output and thinking back in through the fallback.
    let tool_only = vec![indexable_msg(
        MessageRole::Tool,
        "工具输出",
        Some("Bash"),
        Some("ls"),
    )];
    assert_eq!(
        super::indexable_content_text(&tool_only, "Bash ls 工具输出"),
        ""
    );
    let thinking_only = vec![indexable_msg(
        MessageRole::System,
        "[thinking]\n思考",
        None,
        None,
    )];
    assert_eq!(
        super::indexable_content_text(&thinking_only, "[thinking]\n思考"),
        ""
    );
}

#[test]
fn indexable_content_falls_back_for_message_stubs() {
    use crate::models::MessageRole;

    let stubs = vec![indexable_msg(MessageRole::Assistant, "", None, None)];
    assert_eq!(
        super::indexable_content_text(&stubs, "provider text"),
        "provider text"
    );
}

#[test]
fn indexable_content_retains_complete_dialogue() {
    use crate::models::{Message, MessageRole};

    // Long dialogue with a unique marker near the end. Global search should
    // index the full message text, not a capped prefix.
    let filler = "搜索内容 ".repeat(8000);
    let marker = "悬停飞出标记";
    let messages = vec![Message {
        role: MessageRole::Assistant,
        message_kind: None,
        content: format!("{filler}{marker}"),
        timestamp: None,
        tool_name: None,
        tool_input: None,
        tool_metadata: None,
        token_usage: None,
        model: None,
        usage_hash: None,
    }];

    let text = super::indexable_content_text(&messages, "");
    assert!(
        text.len() > 64 * 1024,
        "dialogue beyond the old 64 KiB cap must now be retained"
    );
    assert!(
        text.contains(marker),
        "a marker past the old cap must be indexable for global search"
    );
    assert_eq!(text.len(), filler.len() + marker.len());
}

/// Shared setup for the content-aware-upsert tests: one indexed session whose
/// searchable content is `content`.
fn db_with_session(content: &str) -> (TempDir, Database) {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    db.sync_provider_snapshot(
        &Provider::Claude,
        &[ParsedSession {
            embedded_images: Default::default(),
            meta: sample_meta("session-fts"),
            messages: Vec::new(),
            content_text: content.to_string(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 1,
        }],
        true,
        &[],
    )
    .unwrap();
    (dir, db)
}

fn fts_match_count(db: &Database, term: &str) -> u64 {
    let conn = db.lock_read().unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM sessions_fts WHERE sessions_fts MATCH ?1",
        [term],
        |row| row.get(0),
    )
    .unwrap()
}

/// FTS5 external-content integrity check: errors when the trigram index has
/// drifted from the sessions table (i.e. an update skipped FTS when it
/// should not have, or vice versa).
fn assert_fts_integrity(db: &Database) {
    let conn = db.lock_write().unwrap();
    conn.execute(
        "INSERT INTO sessions_fts(sessions_fts) VALUES('integrity-check')",
        [],
    )
    .unwrap();
}

#[test]
fn upsert_unchanged_content_updates_metadata_without_touching_fts() {
    let (_dir, db) = db_with_session("hello trigram world");

    let mut meta = sample_meta("session-fts");
    meta.updated_at += 100;
    meta.message_count = 7;
    let outcome = {
        let conn = db.lock_write().unwrap();
        super::upsert_session_on(&conn, &meta, "hello trigram world", &[], 42).unwrap()
    };

    assert_eq!(outcome, super::UpsertOutcome::MetadataOnly);
    {
        let conn = db.lock_read().unwrap();
        let (updated_at, message_count, source_mtime): (i64, i64, i64) = conn
            .query_row(
                "SELECT updated_at, message_count, source_mtime FROM sessions WHERE id = 'session-fts'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(updated_at, meta.updated_at);
        assert_eq!(message_count, 7);
        assert_eq!(source_mtime, 42);
    }
    assert_eq!(fts_match_count(&db, "trigram"), 1);
    assert_fts_integrity(&db);
}

#[test]
fn upsert_changed_content_rewrites_fts() {
    let (_dir, db) = db_with_session("hello trigram world");

    let meta = sample_meta("session-fts");
    let outcome = {
        let conn = db.lock_write().unwrap();
        super::upsert_session_on(&conn, &meta, "fresh needle content", &[], 42).unwrap()
    };

    assert_eq!(outcome, super::UpsertOutcome::IndexedContent);
    assert_eq!(fts_match_count(&db, "trigram"), 0);
    assert_eq!(fts_match_count(&db, "needle"), 1);
    assert_fts_integrity(&db);
}

#[test]
fn upsert_respects_custom_title_and_still_takes_metadata_path() {
    let (_dir, db) = db_with_session("hello trigram world");
    {
        let conn = db.lock_write().unwrap();
        conn.execute(
            "UPDATE sessions SET title = 'My Custom', title_custom = 1 WHERE id = 'session-fts'",
            [],
        )
        .unwrap();
    }

    // Incoming parse carries a different derived title, but the custom title
    // wins, so the effective searchable columns are unchanged.
    let mut meta = sample_meta("session-fts");
    meta.title = "Derived Title".into();
    let outcome = {
        let conn = db.lock_write().unwrap();
        super::upsert_session_on(&conn, &meta, "hello trigram world", &[], 42).unwrap()
    };

    assert_eq!(outcome, super::UpsertOutcome::MetadataOnly);
    let conn = db.lock_read().unwrap();
    let title: String = conn
        .query_row(
            "SELECT title FROM sessions WHERE id = 'session-fts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(title, "My Custom");
    drop(conn);
    assert_fts_integrity(&db);
}

#[test]
fn token_totals_update_leaves_fts_index_intact() {
    let (_dir, db) = db_with_session("hello trigram world");

    db.replace_token_stats(
        "session-fts",
        &[TokenStatRow {
            bucket: crate::provider::timestamp_to_bucket("2026-04-09").unwrap(),
            model: "claude-opus-4-6".into(),
            turn_count: 1,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd: 0.01,
            ..Default::default()
        }],
    )
    .unwrap();

    assert_eq!(fts_match_count(&db, "trigram"), 1);
    assert_fts_integrity(&db);
}

#[test]
fn aggressive_sync_only_deletes_sessions_whose_source_file_is_gone() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();

    // Session A: source file genuinely absent. Session B: source file exists
    // on disk but (as under transient I/O pressure) is missing from the scan.
    let existing_source = dir.path().join("still-here.jsonl");
    std::fs::write(&existing_source, "{}\n").unwrap();

    let mut meta_gone = sample_meta("session-gone");
    meta_gone.source_path = dir
        .path()
        .join("vanished.jsonl")
        .to_string_lossy()
        .into_owned();
    let mut meta_alive = sample_meta("session-alive");
    meta_alive.source_path = existing_source.to_string_lossy().into_owned();

    let as_parsed = |meta: &SessionMeta| ParsedSession {
        embedded_images: Default::default(),
        meta: meta.clone(),
        messages: Vec::new(),
        content_text: "hello".into(),
        parse_warning_count: 0,
        child_session_ids: Vec::new(),
        usage_events: Vec::new(),
        source_mtime: 1,
    };
    db.sync_provider_snapshot(
        &Provider::Claude,
        &[as_parsed(&meta_gone), as_parsed(&meta_alive)],
        true,
        &[],
    )
    .unwrap();

    // Aggressive re-sync that saw NEITHER file (e.g. every open failed).
    db.sync_provider_snapshot(&Provider::Claude, &[], true, &[])
        .unwrap();

    let conn = db.lock_read().unwrap();
    let surviving: Vec<String> = conn
        .prepare("SELECT id FROM sessions ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        surviving,
        vec!["session-alive".to_string()],
        "sessions with a still-existing source file must survive a lossy scan"
    );
}

#[test]
fn compact_if_bloated_skips_lean_files_and_shrinks_after_mass_delete() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();

    // The first pass records a baseline; a lean file then has nothing to reclaim.
    assert!(db.compact_if_bloated().unwrap());
    assert!(!db.compact_if_bloated().unwrap());

    // Index enough content that deleting it leaves a large freelist.
    let filler = "searchable content ".repeat(2000);
    let parsed: Vec<ParsedSession> = (0..200)
        .map(|i| ParsedSession {
            embedded_images: Default::default(),
            meta: sample_meta(&format!("bloat-{i}")),
            messages: Vec::new(),
            content_text: filler.clone(),
            parse_warning_count: 0,
            child_session_ids: Vec::new(),
            usage_events: Vec::new(),
            source_mtime: 0,
        })
        .collect();
    db.sync_provider_snapshot(&Provider::Claude, &parsed, true, &[])
        .unwrap();
    db.checkpoint_truncate().unwrap();
    let populated = std::fs::metadata(dir.path().join("sessions.db"))
        .unwrap()
        .len();

    db.clear_all().unwrap();
    db.checkpoint_truncate().unwrap();

    assert!(db.compact_if_bloated().unwrap());
    let compacted = std::fs::metadata(dir.path().join("sessions.db"))
        .unwrap()
        .len();
    assert!(
        compacted * 4 < populated,
        "expected VACUUM to shrink the file: populated={populated} compacted={compacted}"
    );

    // Second pass is a no-op: freelist already reclaimed.
    assert!(!db.compact_if_bloated().unwrap());
}

#[test]
fn compact_if_bloated_merges_an_fts_index_grown_by_rewrites() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let file_len = || {
        std::fs::metadata(dir.path().join("sessions.db"))
            .unwrap()
            .len()
    };
    let snapshot = |round: usize| -> Vec<ParsedSession> {
        (0..100)
            .map(|i| ParsedSession {
                embedded_images: Default::default(),
                meta: sample_meta(&format!("churn-{i}")),
                messages: Vec::new(),
                content_text: format!("round{round} words{i} ").repeat(400),
                parse_warning_count: 0,
                child_session_ids: Vec::new(),
                usage_events: Vec::new(),
                source_mtime: 0,
            })
            .collect()
    };
    db.sync_provider_snapshot(&Provider::Claude, &snapshot(0), true, &[])
        .unwrap();
    db.checkpoint_truncate().unwrap();
    assert!(db.compact_if_bloated().unwrap());
    let baseline = file_len();

    // Rewriting every session keeps the old postings in unmerged segments:
    // the file grows while the freelist stays small.
    for round in 1..=6 {
        db.sync_provider_snapshot(&Provider::Claude, &snapshot(round), true, &[])
            .unwrap();
        db.checkpoint_truncate().unwrap();
    }
    let grown = file_len();
    assert!(
        grown >= baseline * 2,
        "rewrites should grow the index: baseline={baseline} grown={grown}"
    );

    assert!(db.compact_if_bloated().unwrap());
    let compacted = file_len();
    assert!(
        compacted * 2 < grown,
        "expected the merged index to shrink the file: grown={grown} compacted={compacted}"
    );
    assert!(!db.compact_if_bloated().unwrap());
}
