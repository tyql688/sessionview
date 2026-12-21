use super::{CANCEL_ERROR, build_session_messages_window, canceled_error};
use crate::error::CommandError;
use crate::models::{Message, TokenTotals};

/// The cancel sentinel must reach the command boundary unchanged so
/// the frontend's `isLoadCanceledError` (`msg.includes(...)`) keeps
/// suppressing the toast on tab-switch races. This locks the exact
/// serialized text the frontend matches against.
#[test]
fn canceled_error_serializes_with_cancel_sentinel() {
    let command: CommandError = canceled_error().into();
    let serialized = format!("{:#}", command.0);
    assert_eq!(serialized, CANCEL_ERROR);
    assert!(serialized.contains("__sessionview_load_canceled__"));
}

#[test]
fn build_session_messages_window_preserves_full_total() {
    let messages: Vec<Message> = (0..5)
        .map(|idx| Message::assistant(format!("message {idx}")))
        .collect();

    let window = build_session_messages_window(&messages, 2, TokenTotals::default(), -2, 2);

    assert_eq!(window.total, 5);
    assert_eq!(window.start, 3);
    assert_eq!(window.messages.len(), 2);
    assert_eq!(window.messages[0].content, "message 3");
    assert_eq!(window.parse_warning_count, 2);
}

#[test]
fn tail_requests_obey_offset_and_limit_even_with_sparse_transcripts() {
    use crate::indexer::Indexer;
    use crate::providers::claude::ClaudeProvider;
    use crate::services::events::NullEventBus;
    use std::sync::Arc;

    let home = tempfile::TempDir::new().unwrap();
    let dir = home.path().join(".claude/projects/example");
    std::fs::create_dir_all(&dir).unwrap();
    for (id, filler) in [("short", 0), ("sparse", 200)] {
        let mut text = String::new();
        for n in 0..8 {
            text.push_str(&format!(
                "{{\"type\":\"user\",\"message\":{{\"content\":\"turn {n}\"}}}}\n"
            ));
            if n == 6 {
                text.push_str(&"{\"type\":\"attachment\"}\n".repeat(filler));
            }
        }
        std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
    }
    let mut state = crate::build_app_state(home.path(), Arc::new(NullEventBus)).unwrap();
    state.indexer = Indexer::new(
        state.db.clone(),
        vec![Box::new(ClaudeProvider::with_home(home.path().to_owned()))],
        home.path().to_owned(),
    );
    assert_eq!(state.indexer.reindex().unwrap(), 2);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for id in ["short", "sparse"] {
        let open = runtime
            .block_on(super::get_session_open_window(
                id.into(),
                -5,
                2,
                None,
                None,
                state.clone(),
            ))
            .unwrap();
        assert_eq!((open.window.start, open.window.total), (3, 8));
        assert_eq!(open.window.messages.len(), 2);
        assert_eq!(open.window.messages[0].content, "turn 3");
    }
}
