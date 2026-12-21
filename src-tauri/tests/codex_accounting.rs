// Integration tests use synthetic on-disk rollouts and temporary provider homes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use sessionview_lib::indexer::Indexer;
use sessionview_lib::provider::{SessionProvider, SourceState, token_totals_from_usage_events};
use sessionview_lib::providers::codex::CodexProvider;
use sessionview_lib::services::events::NullEventBus;

#[test]
fn appended_usage_is_visible_before_the_next_index_pass() {
    let id = "11111111-1111-4111-a111-111111111111";
    let rollout = include_str!(
        "fixtures/codex_accounting/sessions/rollout-2026-09-01T00-00-00-11111111-1111-4111-a111-111111111111.jsonl"
    );
    let home = tempfile::TempDir::new().unwrap();
    let dir = home.path().join(".codex/sessions");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-09-01T00-00-00-{id}.jsonl"));
    fs::write(
        &path,
        rollout.lines().take(6).collect::<Vec<_>>().join("\n"),
    )
    .unwrap();
    let mut state = sessionview_lib::build_app_state(home.path(), Arc::new(NullEventBus)).unwrap();
    state.indexer = Indexer::new(
        Arc::clone(&state.db),
        vec![Box::new(CodexProvider::with_home(home.path().to_owned()))],
        home.path().to_owned(),
    );
    assert_eq!(state.indexer.reindex().unwrap(), 1);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let detail = || {
        rt.block_on(sessionview_lib::commands::get_session_detail(
            id.into(),
            None,
            state.clone(),
        ))
        .unwrap()
    };
    assert_eq!(detail().meta.input_tokens, 50);

    // The second response adds usage without changing the visible message count.
    fs::write(&path, rollout).unwrap();
    let open = rt
        .block_on(sessionview_lib::commands::get_session_open_window(
            id.into(),
            -1,
            1,
            None,
            None,
            state.clone(),
        ))
        .unwrap();
    assert_eq!(open.window.token_totals.input_tokens, 100);
    let exported =
        sessionview_lib::command_test_helpers::get_session_detail(&state.db, id).unwrap();
    for meta in [open.meta, detail().meta, exported.meta] {
        assert_eq!(meta.input_tokens, 100);
        assert_eq!(meta.file_size_bytes, rollout.len() as u64);
    }
    assert_eq!(state.indexer.reindex().unwrap(), 1);
    assert_eq!(detail().meta.input_tokens, 100);
}

#[test]
fn codex_accounting_fixture_reconciles_scan_load_stats_and_incremental_reads() {
    check_accounting_fixture(false);
}

#[test]
fn compressed_codex_accounting_reconciles_scan_load_stats_and_incremental_reads() {
    check_accounting_fixture(true);
}

fn check_accounting_fixture(compressed: bool) {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex_accounting/sessions");
    let home = tempfile::TempDir::new().unwrap();
    let sessions_dir = home.path().join(".codex/sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    for entry in fs::read_dir(fixture).unwrap() {
        let entry = entry.unwrap();
        let target = sessions_dir.join(entry.file_name());
        if compressed {
            let bytes = fs::read(entry.path()).unwrap();
            fs::write(
                target.with_extension("jsonl.zst"),
                zstd::stream::encode_all(bytes.as_slice(), 0).unwrap(),
            )
            .unwrap();
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
    let provider = CodexProvider::with_home(home.path().to_path_buf());
    let sessions = provider.scan_all().unwrap();
    assert_eq!(sessions.len(), 5);
    // Input is disjoint from cache reads and writes; reasoning is part of output.
    let expected = HashMap::from([
        ("11111111-1111-4111-a111-111111111111", [100, 40, 80, 20]),
        ("22222222-2222-4222-a222-222222222222", [90, 20, 60, 0]),
        ("33333333-3333-4333-a333-333333333333", [20, 4, 10, 0]),
        ("44444444-4444-4444-a444-444444444444", [60, 10, 40, 0]),
        ("55555555-5555-4555-a555-555555555555", [15, 3, 5, 0]),
    ]);
    let mut seen = HashSet::new();
    for session in &sessions {
        assert_eq!(session.parse_warning_count, 0);
        let totals = token_totals_from_usage_events(&session.usage_events);
        let actual = [
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_read_tokens,
            totals.cache_write_tokens,
        ];
        assert_eq!(actual, expected[session.meta.id.as_str()]);
        let loaded = provider
            .load_messages(&session.meta.id, &session.meta.source_path)
            .unwrap();
        assert_eq!(loaded.token_totals, totals);
        let rows = provider.compute_token_stats(session, None, Some(&mut seen));
        let aggregate = rows.iter().fold([0; 4], |mut counts, row| {
            for (total, amount) in counts.iter_mut().zip([
                row.input_tokens,
                row.output_tokens,
                row.cache_read_tokens,
                row.cache_write_tokens,
            ]) {
                *total += amount;
            }
            counts
        });
        assert_eq!(aggregate, actual);
    }
    let known = sessions
        .iter()
        .map(|session| {
            (
                session.meta.source_path.clone(),
                SourceState {
                    session_ids: vec![session.meta.id.clone()],
                    size: session.meta.file_size_bytes,
                    mtime: session.source_mtime,
                    title: Some(session.meta.title.clone()),
                },
            )
        })
        .collect();
    let second = provider.scan_incremental(&known).unwrap();
    assert!(second.parsed.is_empty());
    assert_eq!(second.unchanged_source_paths.len(), 5);

    let data = tempfile::TempDir::new().unwrap();
    let mut state = sessionview_lib::build_app_state(data.path(), Arc::new(NullEventBus)).unwrap();
    state.indexer = Indexer::new(
        Arc::clone(&state.db),
        vec![Box::new(CodexProvider::with_home(
            home.path().to_path_buf(),
        ))],
        data.path().to_path_buf(),
    );
    assert_eq!(state.indexer.reindex().unwrap(), 5);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for session in &sessions {
        let detail = runtime
            .block_on(sessionview_lib::commands::get_session_detail(
                session.meta.id.clone(),
                None,
                state.clone(),
            ))
            .unwrap();
        assert_eq!(
            [
                detail.meta.input_tokens,
                detail.meta.output_tokens,
                detail.meta.cache_read_tokens,
                detail.meta.cache_write_tokens
            ],
            expected[session.meta.id.as_str()],
        );
    }
    for pass in 0..3 {
        if pass == 2 && !compressed {
            for entry in fs::read_dir(&sessions_dir).unwrap() {
                let path = entry.unwrap().path();
                fs::write(
                    path.with_extension("jsonl.zst"),
                    zstd::stream::encode_all(fs::read(&path).unwrap().as_slice(), 0).unwrap(),
                )
                .unwrap();
                fs::remove_file(path).unwrap();
            }
            assert_eq!(state.indexer.reindex_providers(None, false).unwrap(), 5);
            let detail = runtime
                .block_on(sessionview_lib::commands::get_session_detail(
                    "11111111-1111-4111-a111-111111111111".to_string(),
                    None,
                    state.clone(),
                ))
                .unwrap();
            assert!(detail.meta.source_path.ends_with(".jsonl.zst"));
            assert_eq!(detail.meta.input_tokens, 100);
        }
        let usage = runtime
            .block_on(sessionview_lib::commands::get_usage_stats(
                vec!["codex".to_string()],
                None,
                None,
                None,
                Some("Asia/Shanghai".to_string()),
                state.clone(),
            ))
            .unwrap();
        assert_eq!(usage.total_sessions, 5);
        assert_eq!(usage.total_turns, 7);
        assert_eq!(
            [
                usage.total_input_tokens,
                usage.total_output_tokens,
                usage.total_cache_read_tokens,
                usage.total_cache_write_tokens
            ],
            [285, 77, 195, 20],
        );
        assert_eq!(state.indexer.reindex_providers(None, false).unwrap(), 0);
    }
}
